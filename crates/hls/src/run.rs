//! Running an HLS task: resolve the media playlist, download pieces into
//! `<target>.part\` with retries and checkpoints, join, optionally remux, then
//! move the result into place without overwriting anything.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use sluice_core::{
    Error, ErrorKind, Job, JobContext, Outcome, RateLimiter, Result, TaskId, engine::Progress,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Semaphore},
};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    crypto::decrypt_aes128_cbc,
    fetch::{
        self, MAX_ATTEMPTS, backoff_delay, build_headers, cancelled_error, fetch_bytes,
        fetch_playlist, io_error, map_reqwest_error, origin_of, retry_after_from_headers,
        safe_url_of, sleep_or_cancel, status_error,
    },
    inspect,
    join::{self, PieceFile, StreamFiles},
    playlist::{self, ByteRange, MediaPlaylist, Playlist, sequence_iv},
    probe::fetch_media_playlist,
    tracks::Quality,
};

const CHECKPOINT_VERSION: u32 = 3;
/// Its fingerprint is what `addresses` is now, followed by the chosen quality.
const OLD_CHECKPOINT_VERSION: u32 = 2;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 32;
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// With so many missing pieces and none that came in between, the link is dead.
const MISSING_IN_A_ROW: usize = 40;
const KEY_MAX_BYTES: usize = 4096;
const PIECE_MAX_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Checkpoint {
    v: u32,
    /// What the stored pieces belong to.
    fingerprint: String,
    /// Where they came from, without what a new link changes anyway.
    #[serde(default)]
    addresses: String,
    /// The sizes of some stored pieces on the server, to recognise the video when it
    /// comes from other addresses. Audio pieces are numbered after the video ones.
    #[serde(default)]
    sizes: Vec<(u32, u64)>,
    /// The chosen quality, for when the playlist has new ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quality: Option<Quality>,
    /// Finished video pieces (indices into the video playlist).
    done: Vec<u32>,
    /// Finished audio pieces, when there is a separate audio rendition.
    #[serde(default)]
    audio_done: Vec<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    relink_verified: bool,
}

/// What the pieces of a run belong to, for its checkpoints.
struct Identity {
    fingerprint: String,
    addresses: String,
    quality: Option<Quality>,
}

/// State shared by every worker of one run. Pieces are numbered 0..n for the
/// video stream and n.. for the optional audio stream, so one queue and one
/// progress list cover both.
struct Shared {
    strict_relink: bool,
    client: reqwest::Client,
    /// Host that the browser's request went to: only it gets Cookie/Authorization.
    origin: Url,
    /// Browser headers, re-filtered per request target.
    spec_headers: Vec<(String, String)>,
    video: MediaPlaylist,
    audio: Option<MediaPlaylist>,
    part_dir: PathBuf,
    cancel: CancellationToken,
    limiter: Arc<RateLimiter>,
    /// Dynamic connection limit; a 503/429 halves `target_limit`, and permits
    /// returned above it are retired so full concurrency shrinks cleanly too.
    permits: Arc<Semaphore>,
    active_limit: AtomicUsize,
    target_limit: AtomicUsize,
    regrow: sluice_core::Regrow,
    keys: Mutex<Vec<Option<[u8; 16]>>>,
    audio_keys: Mutex<Vec<Option<[u8; 16]>>>,
    done: Mutex<DoneState>,
    missing: Mutex<Missing>,
    /// Bytes of pieces that are still on their way.
    in_flight: AtomicU64,
    /// Bytes for the progress bar, including pieces from before resume.
    shown_bytes: AtomicU64,
}

/// Bytes that have arrived for one piece; they no longer count when it is dropped.
struct Arriving<'a> {
    shared: &'a Shared,
    bytes: u64,
}

impl Arriving<'_> {
    fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        self.shared.in_flight.fetch_add(bytes, Ordering::Relaxed);
    }
    fn restart(&mut self) {
        let bytes = std::mem::take(&mut self.bytes);
        self.shared.in_flight.fetch_sub(bytes, Ordering::Relaxed);
    }
}

impl Drop for Arriving<'_> {
    fn drop(&mut self) {
        self.restart();
    }
}

/// Pieces that the server did not have.
#[derive(Default)]
struct Missing {
    pieces: Vec<usize>,
    in_a_row: usize,
}

#[derive(Default)]
struct DoneState {
    /// The stored pieces and their lengths.
    pieces: HashMap<u32, u64>,
    bytes: u64,
}

impl Shared {
    fn count(&self) -> usize {
        self.video.pieces.len() + self.audio.as_ref().map_or(0, |a| a.pieces.len())
    }
    fn is_audio(&self, index: usize) -> bool {
        index >= self.video.pieces.len()
    }
    fn playlist_for(&self, index: usize) -> Result<&MediaPlaylist> {
        if self.is_audio(index) {
            self.audio
                .as_ref()
                .ok_or_else(|| Error::new(ErrorKind::Internal, "无法下载：音频列表缺失"))
        } else {
            Ok(&self.video)
        }
    }
    fn piece(&self, index: usize) -> Result<&playlist::Piece> {
        if self.is_audio(index) {
            let audio = self
                .audio
                .as_ref()
                .ok_or_else(|| Error::new(ErrorKind::Internal, "无法下载：音频列表缺失"))?;
            audio
                .pieces
                .get(index - self.video.pieces.len())
                .ok_or_else(|| Error::new(ErrorKind::Internal, "无法下载：片段编号无效"))
        } else {
            self.video
                .pieces
                .get(index)
                .ok_or_else(|| Error::new(ErrorKind::Internal, "无法下载：片段编号无效"))
        }
    }
    fn piece_path(&self, index: usize) -> PathBuf {
        if self.is_audio(index) {
            self.audio_piece_path(index - self.video.pieces.len())
        } else {
            self.part_dir.join(piece_name(index as u32))
        }
    }
    fn audio_piece_path(&self, index: usize) -> PathBuf {
        self.part_dir.join(audio_piece_name(index as u32))
    }
    fn map_path(&self, audio: bool, index: usize) -> PathBuf {
        if audio {
            self.part_dir.join(format!("aud_map_{index}.seg"))
        } else {
            self.part_dir.join(format!("map_{index}.seg"))
        }
    }
    fn keys_for(&self, audio: bool) -> &Mutex<Vec<Option<[u8; 16]>>> {
        if audio { &self.audio_keys } else { &self.keys }
    }
    fn arriving(&self) -> Arriving<'_> {
        Arriving {
            shared: self,
            bytes: 0,
        }
    }
    /// While running. A piece that starts again does not turn the bar back.
    fn progress_now(&self, done: &DoneState) -> Progress {
        let now = done.bytes + self.in_flight.load(Ordering::Relaxed);
        self.shown_bytes.fetch_max(now, Ordering::Relaxed);
        self.progress(done, false)
    }
    /// Only what is on the disk, for when nothing is on its way.
    fn progress_stored(&self, done: &DoneState, merging: bool) -> Progress {
        self.shown_bytes.store(done.bytes, Ordering::Relaxed);
        self.progress(done, merging)
    }
    fn progress(&self, done: &DoneState, merging: bool) -> Progress {
        let total = self.count();
        // Do not emit per-segment `PieceView` entries: a 100k-segment HLS task
        // would exceed the IPC 4 MiB line limit. `pieces_done` carries progress.
        Progress {
            done: self.shown_bytes.load(Ordering::Relaxed),
            // The size of an HLS stream is unknown up front and estimates are
            // not reported as a total.
            total: None,
            pieces: Vec::new(),
            pieces_done: Some((
                done.pieces.len().min(u32::MAX as usize) as u32,
                total.min(u32::MAX as usize) as u32,
            )),
            merging,
        }
    }
}

/// Makes the `.part` folder of a task, or takes it up again when it is its own.
pub(crate) async fn claim_part_dir(part_dir: &Path, id: TaskId) -> Result<()> {
    let owner_file = part_dir.join(".sluice-owner");
    let expected_owner = id.0.to_string();
    // The download folder may have been deleted since the last run.
    if let Some(parent) = part_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| io_error("无法创建下载目录", e))?;
    }
    // Atomically claim a fresh `.part` directory, or reuse it only when our own
    // owner marker proves that an earlier run of this task created it.
    match tokio::fs::create_dir(part_dir).await {
        Ok(()) => {
            if let Err(e) = tokio::fs::write(&owner_file, expected_owner.as_bytes()).await {
                let _ = tokio::fs::remove_dir_all(part_dir).await;
                return Err(io_error("无法写入临时目录归属标记", e));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let owner = tokio::fs::read_to_string(&owner_file).await.ok();
            if owner.as_deref().map(str::trim) != Some(expected_owner.as_str()) {
                return Err(Error::new(
                    ErrorKind::Io,
                    "无法创建临时文件夹：同名临时目录已被占用",
                ));
            }
        }
        Err(e) => {
            return Err(io_error("无法创建临时文件夹", e));
        }
    }
    Ok(())
}

pub async fn run(
    client: &reqwest::Client,
    ffmpeg: Option<&Path>,
    job: Job,
    ctx: JobContext,
) -> Result<Outcome> {
    let cancel = ctx.cancel.clone();
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }

    let known = match (
        known_quality(job.checkpoint.as_ref()),
        job.variant.as_deref(),
    ) {
        (None, Some(id)) => Quality::known(id, &job.probe.variants),
        (known, _) => known,
    };
    let selected = resolve_playlist(
        client,
        &job.request,
        job.variant.as_deref(),
        known.as_ref(),
        &cancel,
    )
    .await?;
    let audio_only = selected.audio_only;
    let sound_missing = selected.sound_missing;

    // Taken out of the joined file at the end; better to say now that it cannot be.
    let extract = job.request.sound_only() && !audio_only;
    let must_join = selected.audio.is_some()
        || selected.video.needs_ffmpeg()
        || (audio_only && selected.video.is_fmp4());
    if (extract || must_join) && ffmpeg.is_none() {
        return Err(Error::needs_ffmpeg());
    }

    let part_dir = part_path(&job.target);
    let checkpoint = load_checkpoint(
        client,
        job.checkpoint.as_ref(),
        &selected,
        Some(&part_dir),
        &cancel,
    )
    .await?;
    let strict_relink = job
        .checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.get("relink_verified"))
        .is_some_and(|flag| flag != false);
    if strict_relink && checkpoint.is_none() {
        return Err(relink_identity_changed());
    }
    claim_part_dir(&part_dir, job.id).await?;

    let identity = Identity {
        fingerprint: selected.fingerprint(),
        addresses: selected.addresses(),
        quality: selected.quality.clone(),
    };
    let ResolvedPlaylist {
        video,
        audio,
        initial,
        spec_headers,
        ..
    } = selected;
    let connections = job.connections.clamp(1, 32) as usize;
    let total_keys = video.keys.len();
    let audio_keys = audio.as_ref().map_or(0, |a| a.keys.len());
    let shared = Arc::new(Shared {
        strict_relink,
        client: client.clone(),
        origin: initial,
        spec_headers,
        video,
        audio,
        part_dir: part_dir.clone(),
        cancel: cancel.clone(),
        limiter: Arc::clone(&ctx.limiter),
        permits: Arc::new(Semaphore::new(connections)),
        active_limit: AtomicUsize::new(connections),
        target_limit: AtomicUsize::new(connections),
        regrow: sluice_core::Regrow::new(connections),
        keys: Mutex::new(vec![None; total_keys]),
        audio_keys: Mutex::new(vec![None; audio_keys]),
        done: Mutex::new(DoneState::default()),
        missing: Mutex::new(Missing::default()),
        in_flight: AtomicU64::new(0),
        shown_bytes: AtomicU64::new(0),
    });

    resume(&shared, checkpoint).await?;
    download_maps(&shared).await?;
    {
        let done = shared.done.lock().await;
        let _ = ctx.progress.send(shared.progress(&done, false));
    }

    let workers_result = run_workers(&shared, &ctx, job.id, &identity).await;
    // The checkpoint records exactly what is durably on disk, success or not.
    save_checkpoint(&shared, &ctx, job.id, &identity).await;
    if let Err(e) = workers_result {
        let done = shared.done.lock().await;
        let _ = ctx.progress.send(shared.progress_stored(&done, false));
        return Err(e);
    }

    // Joining.
    {
        let done = shared.done.lock().await;
        let _ = ctx.progress.send(shared.progress_stored(&done, true));
    }
    let video_files = stream_files(&shared, false)?;
    if sound_missing && inspect::is_silent(&video_files).await? {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法合并：播放列表里缺少音轨，视频里也没有声音",
        ));
    }
    let audio_files = match shared.audio.as_ref() {
        Some(_) => Some(stream_files(&shared, true)?),
        None => None,
    };
    // Bytes put together keep the times that start anew, and so would the sound from them.
    let remux = match extract {
        true => video_files.runs().len() > 1,
        false => job.remux_mp4,
    };
    let produced = if audio_only {
        join::join_audio_only(&part_dir, video_files, ffmpeg, &cancel).await?
    } else {
        join::join(&part_dir, video_files, audio_files, ffmpeg, remux, &cancel).await?
    };
    let produced = match ffmpeg {
        Some(ffmpeg) if extract => {
            join::take_sound(ffmpeg, &produced.file, &part_dir, &cancel).await?
        }
        _ => produced,
    };

    let final_path = publish_unique(&produced.file, &job.target, produced.ext).await?;
    let bytes = tokio::fs::metadata(&final_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);

    // Only a successful run removes the piece folder.
    let _ = tokio::fs::remove_dir_all(&part_dir).await;

    let pieces = shared.count() as u32;
    let _ = ctx.progress.send(Progress {
        done: bytes,
        total: Some(bytes),
        pieces: Vec::new(),
        pieces_done: Some((pieces, pieces)),
        merging: false,
    });

    Ok(Outcome {
        path: final_path,
        bytes,
    })
}

struct ResolvedPlaylist {
    video: MediaPlaylist,
    audio: Option<MediaPlaylist>,
    scope: Option<String>,
    quality: Option<Quality>,
    audio_only: bool,
    /// The playlist names a sound that it does not have.
    sound_missing: bool,
    initial: Url,
    spec_headers: Vec<(String, String)>,
}

impl ResolvedPlaylist {
    fn fingerprint(&self) -> String {
        playlist_fingerprint(&self.video, self.audio.as_ref(), self.scope.as_deref())
    }

    fn addresses(&self) -> String {
        let mut addresses = self.video.addresses();
        if let Some(audio) = &self.audio {
            addresses.push(':');
            addresses.push_str(&audio.addresses());
        }
        addresses
    }

    fn piece(&self, index: u32) -> Option<&playlist::Piece> {
        let audio = self.audio.iter().flat_map(|audio| &audio.pieces);
        self.video.pieces.iter().chain(audio).nth(index as usize)
    }
}

async fn resolve_playlist(
    client: &reqwest::Client,
    request: &sluice_core::RequestSpec,
    variant: Option<&str>,
    known: Option<&Quality>,
    cancel: &CancellationToken,
) -> Result<ResolvedPlaylist> {
    let (initial, spec_headers) = origin_of(request)?;
    let initial_headers = build_headers(&spec_headers, &initial, Some(&initial), None);
    let fetched = fetch_playlist(client, &initial, &initial_headers, Some(cancel)).await?;
    let final_url = fetched.final_url.clone();
    let parsed = playlist::parse(&fetched.body, &final_url)?;

    let mut quality = None;
    let mut sound_missing = false;
    let (video, audio, scope, audio_only) = match parsed {
        Playlist::Media(media) if variant.is_none() => (media, None, None, false),
        Playlist::Media(_) => return Err(crate::tracks::stale_selection()),
        Playlist::Master(master) => {
            let version = variant
                .filter(|id| id.starts_with("v1:"))
                .map(|_| crate::tracks::master_version(&final_url, &fetched.body));
            let selection = crate::tracks::select(&master, variant, version.as_deref(), known)?;
            quality = Some(Quality::of(&selection));
            sound_missing = selection.variant.audio_group.is_some() && selection.track.is_none();
            let (video, audio, scope, audio_only) = resolve_master(
                client,
                selection,
                request.sound_only(),
                &final_url,
                &initial,
                &spec_headers,
                cancel,
            )
            .await?;
            (video, audio, Some(scope), audio_only)
        }
    };

    Ok(ResolvedPlaylist {
        video,
        audio,
        scope,
        quality,
        audio_only,
        sound_missing,
        initial,
        spec_headers,
    })
}

pub(crate) async fn check_relink(
    client: &reqwest::Client,
    request: &sluice_core::RequestSpec,
    variant: Option<&str>,
    checkpoint: &serde_json::Value,
    cancel: &CancellationToken,
) -> Result<serde_json::Value> {
    let known = known_quality(Some(checkpoint)).or_else(|| Quality::known(variant?, &[]));
    let selected = resolve_playlist(client, request, variant, known.as_ref(), cancel).await?;
    let mut verified = load_checkpoint(client, Some(checkpoint), &selected, None, cancel)
        .await?
        .ok_or_else(relink_identity_changed)?;
    verified.relink_verified = true;
    serde_json::to_value(verified).map_err(|_| relink_identity_changed())
}

fn playlist_fingerprint(
    video: &MediaPlaylist,
    audio: Option<&MediaPlaylist>,
    scope: Option<&str>,
) -> String {
    let mut fingerprint = video.fingerprint();
    if let Some(audio) = audio {
        fingerprint.push(':');
        fingerprint.push_str(&audio.fingerprint());
    }
    if let Some(scope) = scope {
        fingerprint.push(':');
        fingerprint.push_str(scope);
    }
    fingerprint
}

async fn resolve_master(
    client: &reqwest::Client,
    selection: crate::tracks::Selection<'_>,
    sound_only: bool,
    master_url: &Url,
    origin: &Url,
    spec_headers: &[(String, String)],
    cancel: &CancellationToken,
) -> Result<(MediaPlaylist, Option<MediaPlaylist>, String, bool)> {
    use crate::tracks::{checkpoint_scope, external_audio};

    let chosen = selection.variant;
    let audio_url = external_audio(selection.track, chosen);
    // Without a track of its own the sound is inside the video.
    let audio_only = selection.audio_only || (sound_only && audio_url.is_some());
    let mut scope = checkpoint_scope(chosen, selection.track);
    if selection.explicit
        && (audio_url.is_some_and(|url| url.origin() != master_url.origin())
            || (!audio_only && chosen.uri.origin() != master_url.origin()))
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法选择：子播放列表与主播放列表不同源",
        ));
    }
    if audio_only {
        scope.push_str(":audio-only");
        let url = audio_url.ok_or_else(crate::tracks::stale_selection)?;
        let headers = build_headers(spec_headers, url, Some(origin), None);
        let audio = fetch_media_playlist(client, url, &headers, Some(cancel)).await?;
        return Ok((audio, None, scope, true));
    }
    let video_headers = build_headers(spec_headers, &chosen.uri, Some(origin), None);
    let video = fetch_media_playlist(client, &chosen.uri, &video_headers, Some(cancel)).await?;
    let audio = match audio_url {
        Some(audio_url) => {
            let audio_headers = build_headers(spec_headers, audio_url, Some(origin), None);
            Some(fetch_media_playlist(client, audio_url, &audio_headers, Some(cancel)).await?)
        }
        None => None,
    };
    Ok((video, audio, scope, false))
}

// ---------------------------------------------------------------------------
// Resume and checkpoints

fn known_quality(checkpoint: Option<&serde_json::Value>) -> Option<Quality> {
    serde_json::from_value(checkpoint?.get("quality")?.clone()).ok()
}

/// The checkpoint, when its pieces are pieces of this video. An error when they are of
/// another one, so that nothing stored is lost without a word; `None` when there is
/// nothing to lose. `part_dir` is where the pieces are, if they may be looked at.
async fn load_checkpoint(
    client: &reqwest::Client,
    value: Option<&serde_json::Value>,
    selected: &ResolvedPlaylist,
    part_dir: Option<&Path>,
    cancel: &CancellationToken,
) -> Result<Option<Checkpoint>> {
    let Some(mut checkpoint) =
        value.and_then(|value| serde_json::from_value::<Checkpoint>(value.clone()).ok())
    else {
        return Ok(None);
    };
    let (fingerprint, addresses) = (selected.fingerprint(), selected.addresses());
    let (same_video, same_addresses) = match checkpoint.v {
        CHECKPOINT_VERSION => (
            Some(checkpoint.fingerprint == fingerprint),
            checkpoint.addresses == addresses,
        ),
        OLD_CHECKPOINT_VERSION => {
            let rest = checkpoint.fingerprint.strip_prefix(&addresses);
            let same = rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
                && (checkpoint.audio_done.is_empty() || selected.audio.is_some());
            // It does not tell another link from another video.
            ((same || checkpoint.relink_verified).then_some(same), same)
        }
        _ => return Ok(None),
    };
    if same_video != Some(true) || !same_addresses {
        if let Some(part_dir) = part_dir {
            let stored = stored_pieces(&checkpoint, selected, part_dir).await;
            if stored.is_empty() && !checkpoint.relink_verified {
                return Ok(None);
            }
            if checkpoint.sizes.is_empty() {
                let encrypted = |i| selected.piece(i).is_some_and(|p| p.key.is_some());
                checkpoint.sizes = samples(&stored, encrypted, selected.video.pieces.len() as u32);
            }
        }
        let nothing = checkpoint.done.is_empty() && checkpoint.audio_done.is_empty();
        if same_video == Some(true) && nothing {
            // No piece to compare, and none to lose.
        } else if same_video == Some(false)
            || !same_sizes(client, &checkpoint.sizes, selected, cancel).await?
        {
            return Err(relink_identity_changed());
        }
    }
    checkpoint.v = CHECKPOINT_VERSION;
    checkpoint.fingerprint = fingerprint;
    checkpoint.addresses = addresses;
    Ok(Some(checkpoint))
}

/// The pieces of the checkpoint that are in the folder, with their lengths.
async fn stored_pieces(
    checkpoint: &Checkpoint,
    selected: &ResolvedPlaylist,
    part_dir: &Path,
) -> HashMap<u32, u64> {
    let first_audio = selected.video.pieces.len() as u32;
    let video = checkpoint
        .done
        .iter()
        .map(|index| (*index, piece_name(*index)));
    let audio = checkpoint.audio_done.iter().map(|index| {
        let name = audio_piece_name(*index);
        (index.saturating_add(first_audio), name)
    });
    let mut stored = HashMap::new();
    for (index, name) in video.chain(audio) {
        if let Ok(meta) = tokio::fs::metadata(part_dir.join(name)).await {
            stored.insert(index, meta.len());
        }
    }
    stored
}

/// Some of the stored pieces, with their sizes on the server. Different videos often
/// begin and end with the same pictures, so they are taken from all over.
fn samples(
    stored: &HashMap<u32, u64>,
    encrypted: impl Fn(u32) -> bool,
    first_audio: u32,
) -> Vec<(u32, u64)> {
    let mut indices: Vec<u32> = stored.keys().copied().collect();
    indices.sort_unstable();
    let (video, audio) = indices.split_at(indices.partition_point(|index| *index < first_audio));
    let mut chosen = Vec::new();
    for part in [video, audio] {
        for at in [0, part.len() / 2, part.len().saturating_sub(1)] {
            if let Some(index) = part.get(at)
                && !chosen.contains(index)
            {
                chosen.push(*index);
            }
        }
    }
    let size = |index: u32| {
        let length = *stored.get(&index)?;
        // Encryption always adds 1 to 16 bytes.
        let whole = (length / 16 + 1) * 16;
        Some((index, if encrypted(index) { whole } else { length }))
    };
    chosen.into_iter().filter_map(size).collect()
}

/// Whether the pieces are as long on the server as those that were stored.
async fn same_sizes(
    client: &reqwest::Client,
    sizes: &[(u32, u64)],
    selected: &ResolvedPlaylist,
    cancel: &CancellationToken,
) -> Result<bool> {
    for (index, size) in sizes {
        let Some(piece) = selected.piece(*index) else {
            return Ok(false);
        };
        let now = match piece.byte_range {
            Some(range) => Some(range.length),
            None => {
                let headers = build_headers(
                    &selected.spec_headers,
                    &piece.uri,
                    Some(&selected.initial),
                    None,
                );
                match fetch::remote_size(client, &piece.uri, &headers, cancel).await? {
                    // The server does not say it before it has sent everything.
                    None => {
                        let limit = PIECE_MAX_BYTES;
                        let got =
                            fetch_bytes(client, &piece.uri, &headers, limit, "片段", Some(cancel));
                        Some(got.await?.body.len() as u64)
                    }
                    size => size,
                }
            }
        };
        if now != Some(*size) {
            return Ok(false);
        }
    }
    Ok(!sizes.is_empty())
}

fn piece_name(index: u32) -> String {
    format!("piece_{index:06}.seg")
}

fn audio_piece_name(index: u32) -> String {
    format!("aud_piece_{index:06}.seg")
}

/// Verifies a relinked HLS playlist against an existing checkpoint before
/// touching the `.part` folder. Any sequence, segment, key, map or variant
/// change fails with `ErrorKind::RemoteChanged` so saved pieces remain intact.
pub fn verify_relink_identity(
    value: Option<&serde_json::Value>,
    video: &playlist::MediaPlaylist,
    audio: Option<&playlist::MediaPlaylist>,
) -> Result<()> {
    let Some(value) = value else {
        return Ok(());
    };
    let Ok(checkpoint) = serde_json::from_value::<Checkpoint>(value.clone()) else {
        return Ok(());
    };
    if checkpoint.v != CHECKPOINT_VERSION {
        return Ok(());
    }
    if checkpoint.done.is_empty() && checkpoint.audio_done.is_empty() {
        return Ok(());
    }
    if checkpoint.fingerprint != playlist_fingerprint(video, audio, None) {
        return Err(relink_identity_changed());
    }
    Ok(())
}

fn relink_identity_changed() -> Error {
    Error::new(
        ErrorKind::RemoteChanged,
        "无法继续下载：播放列表序列或分片已改变，已保留原进度",
    )
}

/// Reconciles the part folder with the checkpoint. Without one it starts from
/// zero and empties the folder so stale pieces can never be joined. Temp files and pieces outside the plan are
/// always removed.
async fn resume(shared: &Arc<Shared>, checkpoint: Option<Checkpoint>) -> Result<()> {
    let total = shared.count();
    let resumed = checkpoint.is_some();
    let mut keep = HashMap::new();
    let mut shown = 0u64;
    if let Some(checkpoint) = checkpoint {
        // Audio pieces were numbered after the video ones when saved.
        let video_count = shared.video.pieces.len() as u32;
        let mut claimed: Vec<u32> = checkpoint.done;
        claimed.extend(
            checkpoint
                .audio_done
                .into_iter()
                .map(|index| index.saturating_add(video_count)),
        );
        for index in claimed {
            if (index as usize) < total {
                let path = shared.piece_path(index as usize);
                if let Ok(meta) = tokio::fs::metadata(&path).await {
                    keep.insert(index, meta.len());
                    shown += meta.len();
                }
            }
        }
    }

    // Everything unexpected goes: old pieces, .tmp leftovers, join outputs.
    // Propagate directory enumeration errors so stale files cannot slip through.
    let mut remove = Vec::new();
    let mut entries = tokio::fs::read_dir(&shared.part_dir)
        .await
        .map_err(|e| io_error("无法读取临时文件夹", e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| io_error("无法读取临时文件夹", e))?
    {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let kept = if let Some(rest) = name.strip_prefix("piece_") {
            rest.strip_suffix(".seg")
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|i| keep.contains_key(&i))
        } else if let Some(rest) = name.strip_prefix("aud_piece_") {
            rest.strip_suffix(".seg")
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|i| {
                    keep.contains_key(&(i.saturating_add(shared.video.pieces.len() as u32)))
                })
        } else if name == ".sluice-owner" {
            true
        } else {
            // Maps are only valid for the playlist whose fingerprint matched
            // (their addresses and active key index are part of it). Old key
            // files from v1 are always dropped since keys live in memory (M13).
            resumed && (name.starts_with("map_") || name.starts_with("aud_map_"))
        };
        if !kept {
            remove.push(entry.path());
        }
    }
    for path in remove {
        if let Err(e) = tokio::fs::remove_file(&path).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(io_error("无法清理旧的临时文件", e));
        }
    }

    let mut done = shared.done.lock().await;
    done.pieces = keep;
    done.bytes = shown;
    shared.shown_bytes.store(shown, Ordering::Relaxed);
    Ok(())
}

async fn save_checkpoint(
    shared: &Arc<Shared>,
    ctx: &JobContext,
    task_id: TaskId,
    identity: &Identity,
) {
    let video_count = shared.video.pieces.len() as u32;
    let (mut done_video, mut done_audio, sizes) = {
        let done = shared.done.lock().await;
        let (video, audio): (Vec<u32>, Vec<u32>) =
            done.pieces.keys().partition(|index| **index < video_count);
        (
            video,
            audio,
            samples(
                &done.pieces,
                |i| shared.piece(i as usize).is_ok_and(|p| p.key.is_some()),
                video_count,
            ),
        )
    };
    done_video.sort_unstable();
    done_audio.sort_unstable();
    for index in &mut done_audio {
        *index -= video_count;
    }
    let checkpoint = Checkpoint {
        v: CHECKPOINT_VERSION,
        fingerprint: identity.fingerprint.clone(),
        addresses: identity.addresses.clone(),
        sizes,
        quality: identity.quality.clone(),
        done: done_video,
        audio_done: done_audio,
        relink_verified: shared.strict_relink,
    };
    if let Ok(value) = serde_json::to_value(&checkpoint) {
        // A failed save only costs re-downloading a few pieces on resume.
        let _ = ctx.checkpoints.save(task_id, value);
    }
}

// ---------------------------------------------------------------------------
// Workers

/// Downloads everything that is not there yet. Pieces the server does not have are left
/// out at first, so that the others are kept, and asked for once more at the end.
async fn run_workers(
    shared: &Arc<Shared>,
    ctx: &JobContext,
    task_id: TaskId,
    identity: &Identity,
) -> Result<()> {
    let queue: Vec<usize> = {
        let done = shared.done.lock().await;
        let wanted = |index: &usize| {
            !done.pieces.contains_key(&(*index as u32))
                && shared.piece(*index).is_ok_and(|piece| !piece.gap)
        };
        (0..shared.count()).filter(wanted).collect()
    };
    run_queue(shared, ctx, task_id, identity, queue).await?;
    let missing = std::mem::take(&mut *shared.missing.lock().await).pieces;
    if !missing.is_empty() {
        sleep_or_cancel(&shared.cancel, Duration::from_secs(1)).await?;
        run_queue(shared, ctx, task_id, identity, missing).await?;
    }
    let total = shared.count();
    let missing = total - shared.done.lock().await.pieces.len();
    if missing > 0 {
        return Err(Error::new(
            ErrorKind::NotFound,
            format!(
                "{}{missing} 个片段（共 {total} 个），其余的已经下载好",
                sluice_core::error::PIECES_MISSING
            ),
        ));
    }
    Ok(())
}

async fn run_queue(
    shared: &Arc<Shared>,
    ctx: &JobContext,
    task_id: TaskId,
    identity: &Identity,
    queue: Vec<usize>,
) -> Result<()> {
    if queue.is_empty() {
        return Ok(());
    }
    // As many workers as the user could ever ask for; `permits` decides how many work.
    let workers = queue.len().min(MAX_CONNECTIONS);
    let queue = Arc::new(Mutex::new(queue.into_iter()));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..workers {
        let shared = Arc::clone(shared);
        let ctx = ctx.clone();
        let queue = Arc::clone(&queue);
        tasks.spawn(async move {
            loop {
                if shared.cancel.is_cancelled() {
                    return Err(cancelled_error());
                }
                let next = queue.lock().await.next();
                let Some(index) = next else {
                    return Ok(());
                };
                // A 503/429 lowers `target_limit`; permits returned above it are forgotten
                // so concurrency shrinks even when every permit was busy.
                let permit = match shared.permits.acquire().await {
                    Ok(permit) => permit,
                    Err(_) => return Err(cancelled_error()),
                };
                let result = download_piece(&shared, index).await;
                if should_retire_permit(&shared) {
                    permit.forget();
                } else {
                    drop(permit);
                }
                result?;
                // The manager samples and rate limits what reaches clients.
                let done = shared.done.lock().await;
                let _ = ctx.progress.send(shared.progress_now(&done));
            }
        });
    }

    let mut wanted = ctx.connections.clone();
    let mut wanted_open = true;
    let mut last_checkpoint = Instant::now();
    let result: Result<()> = loop {
        if tasks.is_empty() {
            break Ok(());
        }
        tokio::select! {
            _ = shared.cancel.cancelled() => break Err(cancelled_error()),
            changed = wanted.changed(), if wanted_open => {
                wanted_open = changed.is_ok();
                set_parallelism(shared, usize::from(*wanted.borrow_and_update()));
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                {
                    let done = shared.done.lock().await;
                    let _ = ctx.progress.send(shared.progress_now(&done));
                }
                if last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL {
                    last_checkpoint = Instant::now();
                    recover_parallelism(shared);
                    save_checkpoint(shared, ctx, task_id, identity).await;
                }
            }
            joined = tasks.join_next() => {
                match joined {
                    None => break Ok(()),
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(e))) => break Err(e),
                    Some(Err(e)) => {
                        break Err(Error::new(ErrorKind::Internal, format!("无法下载片段：{e}")));
                    }
                }
            }
        }
    };
    if result.is_err() {
        // Workers observe the token inside every await, so aborting them cannot
        // leave a half-written file: pieces are written to a temp name first.
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
    result
}

async fn download_maps(shared: &Arc<Shared>) -> Result<()> {
    let mut streams: Vec<(bool, &MediaPlaylist)> = vec![(false, &shared.video)];
    if let Some(audio) = &shared.audio {
        streams.push((true, audio));
    }
    for (audio, playlist) in streams {
        for (index, map) in playlist.maps.iter().enumerate() {
            if shared.cancel.is_cancelled() {
                return Err(cancelled_error());
            }
            let path = shared.map_path(audio, index);
            if tokio::fs::metadata(&path).await.is_ok() {
                continue;
            }
            let mut bytes = fetch_piece(
                shared,
                &map.uri,
                map.byte_range,
                "初始化段",
                &mut shared.arriving(),
            )
            .await?;
            if let Some(key_index) = map.key {
                let key = ensure_key(shared, playlist, audio, key_index).await?;
                let iv = playlist.keys[key_index].iv.ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidInput,
                        "无法解密：加密初始化段缺少 IV（不符合 HLS 规范）",
                    )
                })?;
                bytes = decrypt_aes128_cbc(&bytes, &key, &iv)?;
            }
            write_atomic(&path, &bytes).await?;
        }
    }
    Ok(())
}

async fn download_piece(shared: &Arc<Shared>, index: usize) -> Result<()> {
    let audio = shared.is_audio(index);
    let piece = shared.piece(index)?.clone();
    let playlist = shared.playlist_for(index)?;
    let mut arriving = shared.arriving();
    let fetched = fetch_piece(shared, &piece.uri, piece.byte_range, "片段", &mut arriving);
    let mut raw = match fetched.await {
        Err(e) if matches!(e.status, Some(404 | 410)) => return miss(shared, index, e).await,
        fetched => fetched?,
    };
    if let Some(key_index) = piece.key {
        let key = ensure_key(shared, playlist, audio, key_index).await?;
        let iv = playlist.keys[key_index]
            .iv
            .unwrap_or_else(|| sequence_iv(piece.sequence));
        raw = decrypt_aes128_cbc(&raw, &key, &iv)?;
    }
    write_atomic(&shared.piece_path(index), &raw).await?;
    let mut done = shared.done.lock().await;
    let length = raw.len() as u64;
    if done.pieces.insert(index as u32, length).is_none() {
        done.bytes += length;
    }
    drop(arriving);
    drop(done);
    shared.missing.lock().await.in_a_row = 0;
    Ok(())
}

/// Notes a missing piece. An error when there is no use in going on.
async fn miss(shared: &Arc<Shared>, index: usize, error: Error) -> Result<()> {
    let nothing_yet = shared.done.lock().await.pieces.is_empty();
    let mut missing = shared.missing.lock().await;
    missing.pieces.push(index);
    missing.in_a_row += 1;
    let all = nothing_yet && missing.pieces.len() == shared.count();
    if all || missing.in_a_row >= MISSING_IN_A_ROW {
        return Err(error);
    }
    Ok(())
}

/// Fetches the key once (memory, then the part folder, then the network).
/// Secrets follow the same host rule as any other request, and key bytes are
/// never written into the checkpoint or an error message.
async fn ensure_key(
    shared: &Arc<Shared>,
    playlist: &MediaPlaylist,
    audio: bool,
    key_index: usize,
) -> Result<[u8; 16]> {
    let cache = shared.keys_for(audio);
    // Hold the cache lock while fetching so concurrent workers never race on
    // the same key file, and each key is requested once.
    let mut keys = cache.lock().await;
    if let Some(Some(key)) = keys.get(key_index) {
        return Ok(*key);
    }
    let key_spec = &playlist.keys[key_index];
    let headers = build_headers(
        &shared.spec_headers,
        &key_spec.uri,
        Some(&shared.origin),
        None,
    );
    let fetched = fetch_bytes(
        &shared.client,
        &key_spec.uri,
        &headers,
        KEY_MAX_BYTES,
        "密钥",
        Some(&shared.cancel),
    )
    .await?;
    // Keep AES-128 keys in memory only; never write raw key bytes to disk.
    let bytes = fetched.body;
    if bytes.len() != 16 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解密：密钥长度不是 16 字节",
        ));
    }
    let mut key = [0u8; 16];
    key.copy_from_slice(&bytes);
    keys[key_index] = Some(key);
    Ok(key)
}

/// Fetches one piece or map with the http engine's retry rules: retryable
/// failures, 429 and 5xx only; at most 8 attempts; exponential backoff with
/// jitter; `Retry-After` honoured up to 60 s. Pieces are all-or-nothing, so
/// the unit of progress that resets the budget is a finished piece: every
/// piece starts with a fresh budget of 8 attempts.
async fn fetch_piece(
    shared: &Arc<Shared>,
    url: &Url,
    byte_range: Option<ByteRange>,
    what: &str,
    arriving: &mut Arriving<'_>,
) -> Result<Vec<u8>> {
    let safe = safe_url_of(url);
    let mut failures: u32 = 0;
    loop {
        if shared.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        arriving.restart();
        match fetch_piece_once(shared, url, byte_range, &safe, what, arriving).await {
            Ok(bytes) => return Ok(bytes),
            Err(fail) if fail.retryable => {
                failures += 1;
                if failures >= MAX_ATTEMPTS {
                    return Err(fail.error);
                }
                let delay = fail.retry_after.unwrap_or_else(|| backoff_delay(failures));
                sleep_or_cancel(&shared.cancel, delay).await?;
            }
            Err(fail) => return Err(fail.error),
        }
    }
}

struct PieceFail {
    error: Error,
    retryable: bool,
    retry_after: Option<Duration>,
}

fn fail(error: Error, retryable: bool) -> PieceFail {
    PieceFail {
        error,
        retryable,
        retry_after: None,
    }
}

async fn fetch_piece_once(
    shared: &Arc<Shared>,
    url: &Url,
    byte_range: Option<ByteRange>,
    safe: &str,
    what: &str,
    arriving: &mut Arriving<'_>,
) -> std::result::Result<Vec<u8>, PieceFail> {
    let headers = build_headers(&shared.spec_headers, url, Some(&shared.origin), None);
    let mut map = fetch::header_map(&headers);
    map.insert(
        reqwest::header::ACCEPT_ENCODING,
        reqwest::header::HeaderValue::from_static("identity"),
    );
    if let Some(range) = byte_range {
        let Some(value) = playlist::range_header_value(range) else {
            return Err(fail(
                Error::new(
                    ErrorKind::InvalidInput,
                    format!("无法下载{what}：数据范围过大"),
                ),
                false,
            ));
        };
        if let Ok(value) = value.parse() {
            map.insert(reqwest::header::RANGE, value);
        }
    }
    let response = tokio::select! {
        _ = shared.cancel.cancelled() => return Err(fail(cancelled_error(), false)),
        result = fetch::open(&shared.client, url, &map) => result,
    };
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            let retryable = error.retryable();
            return Err(fail(error, retryable));
        }
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let retry_after = retry_after_from_headers(response.headers());
        let retryable = status == 429 || (500..=599).contains(&status);
        if status == 503 || status == 429 {
            reduce_parallelism(shared);
        }
        return Err(PieceFail {
            error: status_error(status, safe),
            retryable,
            retry_after: if retryable { retry_after } else { None },
        });
    }
    if let Some(range) = byte_range {
        // A range request answered with 200 is a full body; using it would
        // write the wrong bytes into the piece.
        let range_ok = status == 206
            && response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| content_range_matches(value, range));
        if !range_ok {
            return Err(fail(
                Error::new(
                    ErrorKind::HttpStatus,
                    format!("无法下载{what}（{safe}）：服务器没有按请求的范围返回数据"),
                ),
                false,
            ));
        }
    } else if status != 200 {
        return Err(fail(
            Error::new(
                ErrorKind::HttpStatus,
                format!("无法下载{what}（{safe}）：服务器返回了意外的状态 {status}"),
            ),
            false,
        ));
    }

    let expected = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    let mut stall = Box::pin(tokio::time::sleep(STALL_TIMEOUT));
    loop {
        use futures_util::StreamExt;
        let next = tokio::select! {
            _ = shared.cancel.cancelled() => return Err(fail(cancelled_error(), false)),
            _ = &mut stall => {
                return Err(fail(
                    Error::new(ErrorKind::Timeout, format!("无法下载{what}（{safe}）：服务器长时间没有响应")),
                    true,
                ));
            }
            item = stream.next() => item,
        };
        match next {
            None => break,
            Some(Ok(chunk)) => {
                body.extend_from_slice(&chunk);
                if body.len() > PIECE_MAX_BYTES {
                    return Err(fail(
                        Error::new(
                            ErrorKind::InvalidInput,
                            format!("无法下载{what}：单个片段超过 1 GiB"),
                        ),
                        false,
                    ));
                }
                let length = chunk.len() as u64;
                arriving.add(length);
                tokio::select! {
                    _ = shared.cancel.cancelled() => return Err(fail(cancelled_error(), false)),
                    _ = shared.limiter.acquire(length) => {}
                }
                stall
                    .as_mut()
                    .reset(tokio::time::Instant::now() + STALL_TIMEOUT);
            }
            Some(Err(e)) => {
                let error = map_reqwest_error(e, safe);
                let retryable = error.retryable();
                return Err(fail(error, retryable));
            }
        }
    }
    if let Some(range) = byte_range
        && body.len() as u64 != range.length
    {
        return Err(fail(
            Error::new(
                ErrorKind::Network,
                format!("无法下载{what}（{safe}）：返回字节数与请求范围不符"),
            ),
            true,
        ));
    }
    if let Some(expected) = expected
        && body.len() as u64 != expected
    {
        // The server closed mid-body without an error; truncated data is not saved.
        return Err(fail(
            Error::new(
                ErrorKind::Network,
                format!("无法下载{what}（{safe}）：连接中断，数据不完整"),
            ),
            true,
        ));
    }
    Ok(body)
}

fn content_range_matches(value: &str, range: ByteRange) -> bool {
    let Some(rest) = value.trim().strip_prefix("bytes ") else {
        return false;
    };
    let Some((span, total)) = rest.split_once('/') else {
        return false;
    };
    let Some((start, end)) = span.split_once('-') else {
        return false;
    };
    let (Ok(start), Ok(end)) = (start.trim().parse::<u64>(), end.trim().parse::<u64>()) else {
        return false;
    };
    let Some(expected_end) = range.end() else {
        return false;
    };
    start == range.offset
        && end == expected_end
        && (total == "*" || total.parse::<u64>().is_ok_and(|t| t > end))
}

/// 503/429: halve the target concurrency, never below one.
fn reduce_parallelism(shared: &Arc<Shared>) {
    shared.regrow.refused();
    let _ = shared
        .target_limit
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            let next = (cur / 2).max(1);
            (next < cur).then_some(next)
        });
}

/// More again, when pieces have been arriving for a while.
fn recover_parallelism(shared: &Arc<Shared>) {
    let now = shared.target_limit.load(Ordering::Acquire);
    let done = shared.shown_bytes.load(Ordering::Relaxed);
    if let Some(more) = shared.regrow.next(now, done) {
        apply_parallelism(shared, more);
    }
}

/// The user chose another number of connections while the task runs.
fn set_parallelism(shared: &Arc<Shared>, wanted: usize) {
    let wanted = wanted.clamp(1, MAX_CONNECTIONS);
    shared.regrow.want(wanted);
    apply_parallelism(shared, wanted);
}

fn apply_parallelism(shared: &Arc<Shared>, wanted: usize) {
    shared.target_limit.store(wanted, Ordering::Release);
    let before = shared.active_limit.fetch_max(wanted, Ordering::AcqRel);
    if wanted > before {
        shared.permits.add_permits(wanted - before);
        return;
    }
    // Idle permits go at once, busy ones when their piece is finished.
    while let Ok(permit) = shared.permits.try_acquire() {
        if !should_retire_permit(shared) {
            break;
        }
        permit.forget();
    }
}

fn should_retire_permit(shared: &Arc<Shared>) -> bool {
    let target = shared.target_limit.load(Ordering::Acquire);
    shared
        .active_limit
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
            (active > target).then_some(active - 1)
        })
        .is_ok()
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| io_error("无法写入片段", e))?;
    file.write_all(bytes)
        .await
        .map_err(|e| io_error("无法写入片段", e))?;
    file.flush()
        .await
        .map_err(|e| io_error("无法写入片段", e))?;
    file.sync_all()
        .await
        .map_err(|e| io_error("无法写入片段", e))?;
    drop(file);
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| io_error("无法保存片段", e))?;
    Ok(())
}

fn stream_files(shared: &Arc<Shared>, audio: bool) -> Result<StreamFiles> {
    let (playlist, offset) = if audio {
        let playlist = shared
            .audio
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Internal, "无法合并：音频列表缺失"))?;
        (playlist, shared.video.pieces.len())
    } else {
        (&shared.video, 0)
    };
    let pieces = playlist
        .pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| PieceFile {
            file: shared.piece_path(offset + index),
            map: piece.map,
            duration: piece.duration,
            discontinuity: piece.discontinuity,
        })
        .collect();
    let maps = (0..playlist.maps.len())
        .map(|index| shared.map_path(audio, index))
        .collect();
    Ok(StreamFiles {
        pieces,
        maps,
        is_fmp4: playlist.is_fmp4(),
    })
}

pub(crate) fn part_path(target: &Path) -> PathBuf {
    let mut name = target
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "video".into());
    name.push(".part");
    target.with_file_name(name)
}

#[cfg(windows)]
fn move_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" {
        fn MoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
    }
    let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    // flags = 0 refuses to replace an existing file.
    let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Publishes `src` atomically without overwriting or leaving an empty placeholder.
pub(crate) async fn publish_unique(src: &Path, target: &Path, ext: &str) -> Result<PathBuf> {
    static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);
    // The service tries again and logs it: some drives have no place for the mark.
    let unmarked = src.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || sluice_core::motw::mark(&unmarked)).await;
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("video");
    for n in 0u32..10_000 {
        let candidate = if n == 0 {
            parent.join(format!("{stem}.{ext}"))
        } else {
            parent.join(format!("{stem} ({}).{ext}", n + 1))
        };
        match tokio::fs::hard_link(src, &candidate).await {
            Ok(()) => {
                let _ = tokio::fs::remove_file(src).await;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Cross-volume or filesystem without hard links: copy to a unique
                // staging file via create_new, then move without replacing.
                let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
                let staging =
                    parent.join(format!(".sluice-publish-{}-{seq}.tmp", std::process::id()));
                let src_copy = src.to_path_buf();
                let staging_copy = staging.clone();
                let copy_res = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                    use std::io;
                    let mut reader = std::fs::File::open(&src_copy)?;
                    let mut writer = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&staging_copy)?;
                    let res = (|| -> std::io::Result<()> {
                        io::copy(&mut reader, &mut writer)?;
                        writer.sync_all()?;
                        Ok(())
                    })();
                    drop(writer);
                    let _ = sluice_core::motw::mark(&staging_copy);
                    if res.is_err() {
                        // Only remove the staging file after `create_new` succeeded.
                        let _ = std::fs::remove_file(&staging_copy);
                    }
                    res
                })
                .await
                .map_err(|_| Error::new(ErrorKind::Internal, "无法保存文件"))?;
                if let Err(e) = copy_res {
                    return Err(io_error("无法保存文件", e));
                }
                #[cfg(windows)]
                let move_res = move_no_replace(&staging, &candidate);
                #[cfg(not(windows))]
                let move_res = if candidate.exists() {
                    Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
                } else {
                    std::fs::rename(&staging, &candidate)
                };
                match move_res {
                    Ok(()) => {
                        let _ = tokio::fs::remove_file(src).await;
                        return Ok(candidate);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        let _ = tokio::fs::remove_file(&staging).await;
                        continue;
                    }
                    Err(e) => {
                        let _ = tokio::fs::remove_file(&staging).await;
                        return Err(io_error("无法保存文件", e));
                    }
                }
            }
        }
    }
    Err(Error::new(ErrorKind::Io, "无法保存文件：同名文件过多"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_must_match_the_requested_span() {
        let range = ByteRange {
            offset: 10,
            length: 50,
        };
        assert!(content_range_matches("bytes 10-59/100", range));
        assert!(content_range_matches("bytes 10-59/*", range));
        assert!(!content_range_matches("bytes 0-49/100", range));
        assert!(!content_range_matches("bytes 10-60/100", range));
        assert!(!content_range_matches("items 10-59/100", range));
        assert!(!content_range_matches("bytes 10-59", range));
        assert!(!content_range_matches("", range));
    }

    #[test]
    fn part_path_appends_to_the_file_name() {
        assert_eq!(
            part_path(Path::new("C:/dl/movie.mp4")),
            PathBuf::from("C:/dl/movie.mp4.part")
        );
        assert_eq!(
            part_path(Path::new("C:/dl/noext")),
            PathBuf::from("C:/dl/noext.part")
        );
    }

    #[test]
    fn unique_final_path_never_overwrites() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("movie.mp4");
        std::fs::write(&target, b"existing").expect("write existing");
        let src1 = dir.path().join("src1.tmp");
        let src2 = dir.path().join("src2.tmp");
        std::fs::write(&src1, b"first").expect("write src1");
        std::fs::write(&src2, b"second").expect("write src2");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let first = rt
            .block_on(publish_unique(&src1, &target, "mp4"))
            .expect("first");
        assert_eq!(first, dir.path().join("movie (2).mp4"));
        assert_eq!(std::fs::read(&first).expect("first bytes"), b"first");
        let second = rt
            .block_on(publish_unique(&src2, &target, "mp4"))
            .expect("second");
        assert_eq!(second, dir.path().join("movie (3).mp4"));
        if cfg!(windows) {
            assert!(sluice_core::motw::read(&first).is_some(), "marked at once");
            assert_eq!(sluice_core::motw::read(&target), None, "not ours");
        }
        assert_eq!(std::fs::read(&second).expect("second bytes"), b"second");
        assert_eq!(std::fs::read(&target).expect("still there"), b"existing");
    }

    #[tokio::test]
    async fn checkpoint_round_trip_and_fingerprint_check() {
        let list = "#EXTM3U\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n";
        let url = Url::parse("http://127.0.0.1:1/x.m3u8").unwrap();
        let Playlist::Media(video) = playlist::parse(list.as_bytes(), &url).unwrap() else {
            panic!("expected media");
        };
        let selected = ResolvedPlaylist {
            video,
            audio: None,
            scope: None,
            quality: None,
            audio_only: false,
            sound_missing: false,
            initial: url,
            spec_headers: Vec::new(),
        };
        let checkpoint = Checkpoint {
            v: CHECKPOINT_VERSION,
            fingerprint: selected.fingerprint(),
            addresses: selected.addresses(),
            sizes: vec![(0, 5)],
            quality: None,
            done: vec![0, 1],
            audio_done: vec![],
            relink_verified: false,
        };
        let client = reqwest::Client::new();
        let cancel = CancellationToken::new();
        let load = |value: Option<serde_json::Value>| {
            let (client, selected, cancel) = (&client, &selected, &cancel);
            async move { load_checkpoint(client, value.as_ref(), selected, None, cancel).await }
        };
        let value = serde_json::to_value(&checkpoint).expect("json");
        assert_eq!(
            load(Some(value.clone())).await,
            Ok(Some(checkpoint.clone()))
        );
        // The version before had one digest of everything.
        for fingerprint in [
            selected.addresses(),
            format!("{}:scope", selected.addresses()),
        ] {
            let old = serde_json::json!({"v": 2, "fingerprint": fingerprint, "done": [0, 1]});
            let loaded = load(Some(old)).await.unwrap().unwrap();
            assert_eq!(loaded.done, checkpoint.done);
            assert_eq!(loaded.fingerprint, checkpoint.fingerprint);
        }
        let mut other = value;
        other["fingerprint"] = "other".into();
        assert_eq!(load(Some(other)).await, Err(relink_identity_changed()));
        assert_eq!(load(None).await, Ok(None));
        let garbage = serde_json::json!({"v": "x"});
        assert_eq!(load(Some(garbage)).await, Ok(None));
        let older = serde_json::json!({"v": 0, "fingerprint": "abc", "done": []});
        assert_eq!(load(Some(older)).await, Ok(None));
    }

    #[test]
    fn hls_relink_rejects_sequence_or_segment_change_before_touching_part() {
        let v1 = playlist::parse(
            b"#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:10\n#EXTINF:2.0,\na.ts?token=s1\n#EXTINF:2.0,\nb.ts?token=s1\n#EXT-X-ENDLIST\n",
            &Url::parse("http://127.0.0.1/live/index.m3u8?token=s1").unwrap(),
        )
        .unwrap();
        let v1_new_token = playlist::parse(
            b"#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:10\n#EXTINF:2.0,\na.ts?token=s2\n#EXTINF:2.0,\nb.ts?token=s2\n#EXT-X-ENDLIST\n",
            &Url::parse("http://127.0.0.1/live/index.m3u8?token=s2").unwrap(),
        )
        .unwrap();
        let v2_seq = playlist::parse(
            b"#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:11\n#EXTINF:2.0,\na.ts?token=s2\n#EXTINF:2.0,\nb.ts?token=s2\n#EXT-X-ENDLIST\n",
            &Url::parse("http://127.0.0.1/live/index.m3u8?token=s2").unwrap(),
        )
        .unwrap();
        let (Playlist::Media(m1), Playlist::Media(m1t), Playlist::Media(m2)) =
            (v1, v1_new_token, v2_seq)
        else {
            panic!("expected media playlists");
        };
        let fp = m1.fingerprint();
        let cp = serde_json::json!({
            "v": CHECKPOINT_VERSION,
            "fingerprint": fp,
            "done": [0],
            "audio_done": [],
        });
        assert!(verify_relink_identity(Some(&cp), &m1t, None).is_ok());
        let err = verify_relink_identity(Some(&cp), &m2, None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::RemoteChanged);
        assert!(err.message.starts_with("无法"));
        assert!(!err.message.contains("s2"));
    }

    #[tokio::test]
    async fn relink_preflight_checks_selected_checkpoint_without_fetching_pieces() {
        use sluice_testserver::{Route, TestServer};

        let server = TestServer::start().await;
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=200\nhigh.m3u8\n";
        let media = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:10\n#EXTINF:2,\npart.ts\n#EXT-X-ENDLIST\n";
        for (path, body) in [
            ("/master.m3u8", master),
            ("/high.m3u8", media),
            ("/low.m3u8", media),
        ] {
            server.set(
                path,
                Route {
                    body: body.into(),
                    ..Route::default()
                },
            );
        }
        let master_url = Url::parse(&server.url("/master.m3u8")).unwrap();
        let playlist::Playlist::Master(parsed) =
            playlist::parse(master.as_bytes(), &master_url).unwrap()
        else {
            panic!("expected master");
        };
        let selected = crate::tracks::select(&parsed, None, None, None).unwrap();
        let scope = crate::tracks::checkpoint_scope(selected.variant, selected.track);
        let playlist::Playlist::Media(parsed) = playlist::parse(
            media.as_bytes(),
            &Url::parse(&server.url("/high.m3u8")).unwrap(),
        )
        .unwrap() else {
            panic!("expected media");
        };
        let checkpoint = serde_json::json!({
            "v": CHECKPOINT_VERSION,
            "fingerprint": format!("{}:{scope}", parsed.fingerprint()),
            "addresses": parsed.addresses(),
            "done": [0],
            "audio_done": [],
        });

        let engine =
            crate::HlsEngine::new(reqwest::Client::builder().no_proxy().build().unwrap(), None);
        let request = sluice_core::RequestSpec::new(master_url.as_str());
        let cancel = CancellationToken::new();
        let verifier: &dyn sluice_core::Engine = &engine;
        let verified = verifier
            .preflight_relink(&request, None, &checkpoint, &cancel)
            .await
            .unwrap();
        assert_eq!(verified["relink_verified"], true);
        assert_eq!(verified["done"], checkpoint["done"]);

        server.set(
            "/high.m3u8",
            Route {
                body: media.replace("SEQUENCE:10", "SEQUENCE:11").into(),
                ..Route::default()
            },
        );
        let error = engine
            .check_relink(&request, None, &checkpoint, &cancel)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::RemoteChanged);
        assert_eq!(server.seen().len(), 4);
    }
}
