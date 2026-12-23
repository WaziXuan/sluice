//! Shared helpers for the HLS engine integration tests.

#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use sluice_core::{
    CheckpointSink, Job, JobContext, ProbeInfo, RateLimiter, RequestSpec, TaskId, TaskKind,
    engine::Progress,
};
use tempfile::TempDir;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

pub fn encrypt_aes128(plain: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    let mut buf = vec![0u8; plain.len() + 16];
    buf[..plain.len()].copy_from_slice(plain);
    let n = Aes128CbcEnc::new(&(*key).into(), &(*iv).into())
        .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
        .expect("encrypt")
        .len();
    buf.truncate(n);
    buf
}

pub fn sequence_iv(sequence: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..].copy_from_slice(&sequence.to_be_bytes());
    iv
}

pub fn iv_from_hex(hex: &str) -> [u8; 16] {
    assert_eq!(hex.len(), 32);
    let mut iv = [0u8; 16];
    for (i, slot) in iv.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex");
    }
    iv
}

/// Remembers the last checkpoint saved by the engine.
#[derive(Default)]
pub struct TestSink {
    pub saved: Mutex<Vec<serde_json::Value>>,
}

impl CheckpointSink for TestSink {
    fn save(&self, _id: TaskId, data: serde_json::Value) -> sluice_core::Result<()> {
        self.saved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(data);
        Ok(())
    }
}

impl TestSink {
    pub fn last(&self) -> Option<serde_json::Value> {
        self.saved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned()
    }
    pub fn all(&self) -> Vec<serde_json::Value> {
        self.saved.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct RunParts {
    /// Wanted connections while running.
    pub connections: watch::Sender<u8>,
    pub ctx: JobContext,
    pub cancel: CancellationToken,
    pub progress: watch::Receiver<Progress>,
    pub sink: Arc<TestSink>,
}

pub fn job_context(checkpoint: Option<serde_json::Value>) -> RunParts {
    let cancel = CancellationToken::new();
    let (progress_tx, progress_rx) = watch::channel(Progress::default());
    let sink = Arc::new(TestSink::default());
    if let Some(cp) = checkpoint {
        sink.saved.lock().unwrap().push(cp);
    }
    let (connections, _) = watch::channel(0u8);
    RunParts {
        ctx: JobContext {
            cancel: cancel.clone(),
            progress: progress_tx,
            limiter: Arc::new(RateLimiter::new(0)),
            connections: connections.subscribe(),
            checkpoints: sink.clone(),
        },
        cancel,
        progress: progress_rx,
        connections,
        sink,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn make_job(
    url: &str,
    headers: Vec<(&str, &str)>,
    dir: &Path,
    file_name: &str,
    connections: u8,
    remux: bool,
    checkpoint: Option<serde_json::Value>,
    variant: Option<&str>,
) -> Job {
    Job {
        id: TaskId(1),
        request: RequestSpec {
            url: url.to_string(),
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            post: None,
            sound: None,
        },
        probe: ProbeInfo {
            kind: TaskKind::Hls,
            file_name: file_name.to_string(),
            total: None,
            resumable: true,
            content_type: None,
            etag: None,
            last_modified: None,
            variants: Vec::new(),
        },
        variant: variant.map(str::to_string),
        target: dir.join(file_name),
        connections,
        checkpoint,
        remux_mp4: remux,
    }
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder().build().expect("client")
}

pub fn part_dir_for(target: &Path) -> PathBuf {
    let mut name = target.file_name().expect("name").to_os_string();
    name.push(".part");
    target.with_file_name(name)
}

/// Finds a working program on PATH. Returns None when it is not installed.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let output = Command::new("where").arg(name).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(PathBuf::from)
}

/// Runs ffprobe on `path`; returns (duration seconds, stream codec types).
pub fn ffprobe(ffprobe: &Path, path: &Path) -> (f64, Vec<String>) {
    let duration = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(path)
        .output()
        .expect("ffprobe duration");
    assert!(
        duration.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&duration.stderr)
    );
    let duration: f64 = String::from_utf8_lossy(&duration.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|_| {
            panic!(
                "bad ffprobe duration output: {:?}",
                String::from_utf8_lossy(&duration.stdout)
            )
        });
    let streams = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe streams");
    assert!(streams.status.success());
    let kinds = String::from_utf8_lossy(&streams.stdout)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    (duration, kinds)
}

/// Where ffmpeg-generated test media is written.
pub fn media_dir() -> TempDir {
    tempfile::tempdir().expect("tempdir")
}

pub type Segments = Vec<(String, Vec<u8>)>;

/// Generates a short TS stream with video and audio using lavfi, returning
/// (segments, playlist body) or None when ffmpeg is missing.
pub fn generate_ts_media(ffmpeg: &Path, dir: &Path) -> Option<(Segments, String)> {
    let status = Command::new(ffmpeg)
        .current_dir(dir)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=4:size=160x120:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "20",
            "-c:a",
            "aac",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_list_size",
            "0",
            "-hls_segment_filename",
            "ts_seg%d.ts",
            "ts.m3u8",
        ])
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let playlist = std::fs::read_to_string(dir.join("ts.m3u8")).ok()?;
    let mut segments = Vec::new();
    let mut index = 0;
    loop {
        let path = dir.join(format!("ts_seg{index}.ts"));
        match std::fs::read(&path) {
            Ok(bytes) => {
                segments.push((format!("ts_seg{index}.ts"), bytes));
                index += 1;
            }
            Err(_) => break,
        }
    }
    Some((segments, playlist))
}

/// Generates an fMP4 stream with one init segment using lavfi.
pub fn generate_fmp4_media(ffmpeg: &Path, dir: &Path) -> Option<(Segments, String, Vec<u8>)> {
    let status = Command::new(ffmpeg)
        .current_dir(dir)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=4:size=160x120:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "20",
            "-c:a",
            "aac",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_list_size",
            "0",
            "-hls_segment_type",
            "fmp4",
            "-hls_fmp4_init_filename",
            "init.mp4",
            "-hls_segment_filename",
            "fseg%d.m4s",
            "fmp4.m3u8",
        ])
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let playlist = std::fs::read_to_string(dir.join("fmp4.m3u8")).ok()?;
    let init = std::fs::read(dir.join("init.mp4")).ok()?;
    let mut segments = Vec::new();
    let mut index = 0;
    loop {
        let path = dir.join(format!("fseg{index}.m4s"));
        match std::fs::read(&path) {
            Ok(bytes) => {
                segments.push((format!("fseg{index}.m4s"), bytes));
                index += 1;
            }
            Err(_) => break,
        }
    }
    Some((segments, playlist, init))
}

/// Generates separate video and audio renditions plus a master playlist.
pub fn generate_separate_media(ffmpeg: &Path, dir: &Path) -> Option<(Segments, String)> {
    let status = Command::new(ffmpeg)
        .current_dir(dir)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=4:size=160x120:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "20",
            "-c:a",
            "aac",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_list_size",
            "0",
            "-master_pl_name",
            "master.m3u8",
            "-var_stream_map",
            "v:0,agroup:aud,name:video a:0,agroup:aud,name:audio",
            "-hls_segment_filename",
            "%v_seg%d.ts",
            "%v.m3u8",
        ])
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let master = std::fs::read_to_string(dir.join("master.m3u8")).ok()?;
    let mut files = vec![
        ("master.m3u8".to_string(), master.into_bytes()),
        (
            "video.m3u8".to_string(),
            std::fs::read(dir.join("video.m3u8")).ok()?,
        ),
        (
            "audio.m3u8".to_string(),
            std::fs::read(dir.join("audio.m3u8")).ok()?,
        ),
    ];
    for prefix in ["video", "audio"] {
        let mut index = 0;
        loop {
            let name = format!("{prefix}_seg{index}.ts");
            match std::fs::read(dir.join(&name)) {
                Ok(bytes) => {
                    files.push((name, bytes));
                    index += 1;
                }
                Err(_) => break,
            }
        }
    }
    Some((files, String::new()))
}
