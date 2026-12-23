//! Videos whose sound needs work: it comes from a second link, or it is all that is wanted.
//! Wraps the engine for ordinary files, which does the downloading.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sluice_core::engine::Progress;
use sluice_core::{
    BoxFuture, CheckpointSink, Engine, Error, ErrorKind, Job, JobContext, Outcome, PieceView,
    ProbeInfo, RequestSpec, Result, Sound, TaskId, TaskKind,
};
use tokio::sync::watch;

use crate::{join, run};

const REPORT: Duration = Duration::from_millis(200);

pub struct SoundEngine {
    inner: Arc<dyn Engine>,
    ffmpeg: Option<PathBuf>,
}

impl SoundEngine {
    /// `inner` downloads ordinary files.
    pub fn new(inner: Arc<dyn Engine>, ffmpeg: Option<PathBuf>) -> Self {
        Self { inner, ffmpeg }
    }

    fn ffmpeg(&self) -> Result<&Path> {
        self.ffmpeg.as_deref().ok_or_else(needs_ffmpeg)
    }

    async fn probe_sound(&self, request: &RequestSpec, sound: &Sound) -> Result<ProbeInfo> {
        let mut info = self.inner.probe(&plain(request)).await?;
        let Sound::From(link) = sound else {
            // A playlist goes to its own engine, which often finds the sound by itself.
            if info.kind == TaskKind::Http {
                self.ffmpeg()?;
                refuse_page(&info)?;
            }
            return Ok(info);
        };
        self.ffmpeg()?;
        let audio = self.inner.probe(link).await?;
        for part in [&info, &audio] {
            if part.kind != TaskKind::Http {
                return Err(playlist_refused());
            }
            refuse_page(part)?;
        }
        info.file_name = container_name(&info);
        info.total = info.total.zip(audio.total).map(|(a, b)| a + b);
        info.resumable &= audio.resumable;
        // Both files have to stay the same; a weak tag proves nothing here either.
        let strong = |tag: Option<String>| tag.filter(|tag| !tag.starts_with("W/"));
        info.etag = strong(info.etag)
            .zip(strong(audio.etag))
            .map(|(a, b)| format!("{a} {b}"));
        Ok(info)
    }

    async fn run_sound(&self, job: Job, ctx: JobContext) -> Result<Outcome> {
        let ffmpeg = self.ffmpeg()?;
        let part_dir = run::part_path(&job.target);
        run::claim_part_dir(&part_dir, job.id).await?;

        let mut links = vec![("video", plain(&job.request))];
        if let Some(link) = job.request.sound_link() {
            links.push(("audio", link.clone()));
        }
        let saved = job
            .checkpoint
            .clone()
            .and_then(|saved| serde_json::from_value(saved).ok());
        let saves = Arc::new(Saves {
            outer: Arc::clone(&ctx.checkpoints),
            state: Mutex::new(saved.unwrap_or_default()),
        });

        // What is there, and how much there is to do in all.
        let mut parts = Vec::new();
        for (index, (name, request)) in links.into_iter().enumerate() {
            let file = part_dir.join(name);
            let state = saves.part(index);
            let on_disk = tokio::fs::metadata(&file).await.ok().map(|m| m.len());
            let done = state.bytes.filter(|bytes| on_disk == Some(*bytes));
            let probe = match done {
                Some(_) => None,
                None => {
                    let probe = tokio::select! {
                        biased;
                        _ = ctx.cancel.cancelled() => return Err(crate::fetch::cancelled_error()),
                        probe = self.inner.probe(&request) => probe?,
                    };
                    if probe.kind != TaskKind::Http {
                        return Err(playlist_refused());
                    }
                    refuse_page(&probe)?;
                    Some(probe)
                }
            };
            parts.push(Part {
                file,
                request,
                checkpoint: state.checkpoint,
                size: done.or_else(|| probe.as_ref().and_then(|p| p.total)),
                probe,
            });
        }
        let total = parts.iter().map(|part| part.size).sum::<Option<u64>>();

        let mut before = 0;
        for (index, part) in parts.iter_mut().enumerate() {
            let bytes = match part.probe.take() {
                None => part.size.unwrap_or_default(),
                Some(probe) => {
                    let of = Of { before, total };
                    let sink = Arc::new(PartSaves {
                        all: Arc::clone(&saves),
                        index,
                    });
                    self.fetch(part, probe, &job, &ctx, sink, of).await?
                }
            };
            before += bytes;
        }

        let merging = Progress {
            done: before,
            total: Some(before),
            merging: true,
            ..Progress::default()
        };
        let _ = ctx.progress.send(merging);
        let made = match parts.as_slice() {
            [video, audio] => {
                let ext = job.target.extension().and_then(|e| e.to_str());
                let wanted = ext.unwrap_or_default().to_ascii_lowercase();
                let (video, audio) = (&video.file, &audio.file);
                join::merge_sound(ffmpeg, video, audio, &wanted, &part_dir, &ctx.cancel).await?
            }
            parts => join::take_sound(ffmpeg, &parts[0].file, &part_dir, &ctx.cancel).await?,
        };
        let path = run::publish_unique(&made.file, &job.target, made.ext).await?;
        let bytes = tokio::fs::metadata(&path).await.map_or(0, |m| m.len());
        let _ = tokio::fs::remove_dir_all(&part_dir).await;
        let _ = ctx.progress.send(Progress {
            done: bytes,
            total: Some(bytes),
            ..Progress::default()
        });
        Ok(Outcome { path, bytes })
    }

    /// Downloads one of the files and returns its size.
    async fn fetch(
        &self,
        part: &Part,
        probe: ProbeInfo,
        job: &Job,
        ctx: &JobContext,
        sink: Arc<PartSaves>,
        of: Of,
    ) -> Result<u64> {
        // The folder is this task's own, so what is not on record is a leftover.
        remove(&part.file).await?;
        if part.checkpoint.is_none() {
            remove(&run::part_path(&part.file)).await?;
        }
        let (progress, seen) = watch::channel(Progress::default());
        let inner = Job {
            id: job.id,
            request: part.request.clone(),
            probe,
            variant: None,
            target: part.file.clone(),
            connections: *ctx.connections.borrow(),
            checkpoint: part.checkpoint.clone(),
            remux_mp4: false,
        };
        let context = JobContext {
            cancel: ctx.cancel.clone(),
            progress,
            limiter: Arc::clone(&ctx.limiter),
            connections: ctx.connections.clone(),
            checkpoints: Arc::clone(&sink) as Arc<dyn CheckpointSink>,
        };
        let mut running = self.inner.run(inner, context);
        let mut tick = tokio::time::interval(REPORT);
        let outcome = loop {
            tokio::select! {
                biased;
                outcome = &mut running => break outcome,
                _ = tick.tick() => {
                    let _ = ctx.progress.send(of.shown(&seen.borrow()));
                }
            }
        };
        let _ = ctx.progress.send(of.shown(&seen.borrow()));
        let outcome = outcome?;
        let (id, bytes) = (job.id, outcome.bytes);
        let part = PartState {
            bytes: Some(bytes),
            checkpoint: None,
        };
        tokio::task::spawn_blocking(move || sink.all.save(id, sink.index, part))
            .await
            .map_err(|_| Error::new(ErrorKind::Internal, "无法保存下载状态"))??;
        Ok(bytes)
    }
}

impl Engine for SoundEngine {
    fn kind(&self) -> TaskKind {
        self.inner.kind()
    }
    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>> {
        match &request.sound {
            Some(sound) => Box::pin(self.probe_sound(request, sound)),
            None => self.inner.probe(request),
        }
    }
    fn preflight_relink<'a>(
        &'a self,
        request: &'a RequestSpec,
        variant: Option<&'a str>,
        checkpoint: &'a Value,
        cancel: &'a tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'a, Result<Value>> {
        self.inner
            .preflight_relink(request, variant, checkpoint, cancel)
    }
    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>> {
        match job.request.sound {
            Some(_) => Box::pin(self.run_sound(job, ctx)),
            None => self.inner.run(job, ctx),
        }
    }
}

/// One of the files a task is made of.
struct Part {
    file: PathBuf,
    request: RequestSpec,
    checkpoint: Option<Value>,
    size: Option<u64>,
    /// `None` once it is on the disk.
    probe: Option<ProbeInfo>,
}

/// Where a file stands within the whole.
struct Of {
    before: u64,
    total: Option<u64>,
}

impl Of {
    fn shown(&self, part: &Progress) -> Progress {
        let pieces = part.pieces.iter().map(|piece| PieceView {
            start: piece.start + self.before,
            end: piece.end + self.before,
            ..*piece
        });
        Progress {
            done: part.done + self.before,
            total: self.total,
            pieces: pieces.collect(),
            pieces_done: None,
            merging: false,
        }
    }
}

/// How far each file is.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PartState {
    /// Its size, once it is complete.
    bytes: Option<u64>,
    checkpoint: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct State {
    parts: Vec<PartState>,
}

struct Saves {
    outer: Arc<dyn CheckpointSink>,
    state: Mutex<State>,
}

impl Saves {
    fn part(&self, index: usize) -> PartState {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.parts.get(index).cloned().unwrap_or_default()
    }
    fn save(&self, id: TaskId, index: usize, part: PartState) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.parts.len() <= index {
            state.parts.resize_with(index + 1, PartState::default);
        }
        state.parts[index] = part;
        let value = serde_json::to_value(&*state)
            .map_err(|_| Error::new(ErrorKind::Internal, "无法保存下载状态"))?;
        self.outer.save(id, value)
    }
}

/// What the inner engine saves goes into its file's place.
struct PartSaves {
    all: Arc<Saves>,
    index: usize,
}

impl CheckpointSink for PartSaves {
    fn save(&self, id: TaskId, data: Value) -> Result<()> {
        let part = PartState {
            bytes: None,
            checkpoint: Some(data),
        };
        self.all.save(id, self.index, part)
    }
}

pub(crate) fn needs_ffmpeg() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "无法处理声音：这需要 ffmpeg，但电脑上没有找到",
    )
}

fn playlist_refused() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "无法合并：m3u8 的声音会自动加上，不能另外指定音频链接",
    )
}

pub(crate) fn no_second_link(request: &RequestSpec) -> Result<()> {
    match request.sound_link() {
        Some(_) => Err(playlist_refused()),
        None => Ok(()),
    }
}

/// A sign-in or error page is not what anybody wants the sound of.
fn refuse_page(info: &ProbeInfo) -> Result<()> {
    let kind = info.content_type.as_deref().unwrap_or_default().trim();
    if kind
        .get(..5)
        .is_some_and(|k| k.eq_ignore_ascii_case("text/"))
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法处理声音：这个链接给出的是网页，不是视频或音频",
        ));
    }
    Ok(())
}

/// The same request for the file alone.
fn plain(request: &RequestSpec) -> RequestSpec {
    RequestSpec {
        sound: None,
        ..request.clone()
    }
}

/// The video's name with the ending of the file that comes out.
fn container_name(info: &ProbeInfo) -> String {
    let kind = info.content_type.as_deref().unwrap_or_default();
    let (stem, ext) = match info.file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext.to_ascii_lowercase()),
        _ => (info.file_name.as_str(), String::new()),
    };
    let ending = match ext.as_str() {
        "webm" | "mkv" | "mp4" => ext.as_str(),
        _ if kind.contains("webm") => "webm",
        _ => "mp4",
    };
    format!("{stem}.{ending}")
}

async fn remove(file: &Path) -> Result<()> {
    match tokio::fs::remove_file(file).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
