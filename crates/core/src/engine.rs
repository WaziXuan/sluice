use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{
    Error, ErrorKind, PieceView, ProbeInfo, RateLimiter, RequestSpec, Result, TaskId, TaskKind,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A probed task, ready to run.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: TaskId,
    pub request: RequestSpec,
    pub probe: ProbeInfo,
    pub variant: Option<String>,
    /// Final path. The engine writes `<target>.part` (a file, or a folder for HLS)
    /// and renames it only when everything is complete.
    pub target: PathBuf,
    pub connections: u8,
    /// Whatever this engine last passed to `CheckpointSink::save`.
    pub checkpoint: Option<serde_json::Value>,
    pub remux_mp4: bool,
}

/// Latest progress; the manager samples it, so engines can update it freely.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: Option<u64>,
    pub pieces: Vec<PieceView>,
    pub pieces_done: Option<(u32, u32)>,
    pub merging: bool,
}

pub trait CheckpointSink: Send + Sync {
    /// Durable when it returns. Call only after the bytes it describes were flushed.
    fn save(&self, id: TaskId, data: serde_json::Value) -> Result<()>;
}

#[derive(Clone)]
pub struct JobContext {
    /// Cancelled on pause, delete and exit. Engines stop within 2 s, save a
    /// checkpoint and return `ErrorKind::Cancelled`.
    pub cancel: CancellationToken,
    pub progress: watch::Sender<Progress>,
    pub limiter: Arc<RateLimiter>,
    /// Wanted connections, starting with `Job::connections`; may change while running.
    pub connections: watch::Receiver<u8>,
    pub checkpoints: Arc<dyn CheckpointSink>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// May differ from `Job::target` (an HLS task can end as .ts instead of .mp4).
    pub path: PathBuf,
    pub bytes: u64,
}

pub trait Engine: Send + Sync {
    fn kind(&self) -> TaskKind;
    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>>;
    /// Read-only check that saved bytes belong to the selected new source.
    /// Returns a replacement checkpoint to commit atomically with the request.
    fn preflight_relink<'a>(
        &'a self,
        _request: &'a RequestSpec,
        _variant: Option<&'a str>,
        _checkpoint: &'a serde_json::Value,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<serde_json::Value>> {
        Box::pin(async {
            Err(Error::new(
                ErrorKind::RemoteChanged,
                "无法验证新链接与已保存的数据是否一致，已保留原进度",
            ))
        })
    }

    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>>;
}
