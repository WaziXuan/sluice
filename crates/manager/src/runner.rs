//! Spawned engine work: probing and running, each in its own tokio task, with
//! panics caught and reported as results.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::FutureExt;
use serde_json::Value;
use sluice_core::engine::Progress;
use sluice_core::protocol::Reply;
use sluice_core::{
    CheckpointSink, Engine, Error, ErrorKind, Job, JobContext, ProbeInfo, RateLimiter, RequestSpec,
    Result, TaskId, TaskKind,
};
use sluice_store::Store;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::actor::{Msg, PendingDupCheck};

/// Engines available for new work, keyed by kind.
#[derive(Clone, Default)]
pub(crate) struct Engines {
    http: Option<Arc<dyn Engine>>,
    hls: Option<Arc<dyn Engine>>,
    /// Ends the probes that use these engines.
    stop: CancellationToken,
}

impl Engines {
    pub(crate) fn from_list(list: Vec<Arc<dyn Engine>>) -> Self {
        let mut engines = Self::default();
        for engine in list {
            match engine.kind() {
                TaskKind::Http => {
                    if engines.http.is_none() {
                        engines.http = Some(engine);
                    }
                }
                TaskKind::Hls => {
                    if engines.hls.is_none() {
                        engines.hls = Some(engine);
                    }
                }
            }
        }
        engines
    }

    /// `stop_probes` on these also ends what still uses the `older` ones.
    pub(crate) fn stop_with(&mut self, older: &Engines) {
        self.stop = older.stop.clone();
    }

    /// Probes under way answer with an error.
    pub(crate) fn stop_probes(&self) {
        self.stop.cancel();
    }

    pub(crate) fn get(&self, kind: TaskKind) -> Result<Arc<dyn Engine>> {
        let found = match kind {
            TaskKind::Http => self.http.clone(),
            TaskKind::Hls => self.hls.clone(),
        };
        found.ok_or_else(|| {
            let label = match kind {
                TaskKind::Http => "HTTP",
                TaskKind::Hls => "HLS",
            };
            Error::new(
                ErrorKind::Internal,
                format!("无法开始任务：当前没有可用的 {label} 引擎"),
            )
        })
    }
}

/// Probes with the engine for `kind`. With `allow_switch` (the task had no
/// explicit kind), a probe that says the link is the other kind is repeated
/// with that engine — an HLS playlist found by the HTTP engine.
pub(crate) async fn run_probe(
    engines: Engines,
    kind: TaskKind,
    request: RequestSpec,
    allow_switch: bool,
) -> Result<ProbeInfo> {
    let stop = engines.stop.clone();
    tokio::select! {
        biased;
        _ = stop.cancelled() => Err(Error::new(
            ErrorKind::Cancelled,
            "无法探测链接：代理设置刚刚改变，请再试一次",
        )),
        result = probe_once(engines, kind, request, allow_switch) => result,
    }
}

async fn probe_once(
    engines: Engines,
    kind: TaskKind,
    request: RequestSpec,
    allow_switch: bool,
) -> Result<ProbeInfo> {
    let engine = engines.get(kind)?;
    let info = engine.probe(&request).await?;
    if allow_switch && info.kind != engine.kind() {
        let other = engines.get(info.kind)?;
        return other.probe(&request).await;
    }
    Ok(info)
}

pub(crate) fn probe_panicked() -> Error {
    Error::new(ErrorKind::Internal, "无法探测链接：引擎内部错误")
}

/// Starts a probe for a task; the result comes back as `Msg::ProbeDone`.
pub(crate) fn spawn_probe(
    tx: UnboundedSender<Msg>,
    engines: Engines,
    kind: TaskKind,
    request: RequestSpec,
    id: TaskId,
    epoch: u64,
    allow_switch: bool,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = AssertUnwindSafe(run_probe(engines, kind, request, allow_switch))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(probe_panicked()));
        let _ = tx.send(Msg::ProbeDone { id, epoch, result });
    })
}

/// Starts a standalone probe for `Command::Probe`; replies with `Msg::FreeProbeDone`.
pub(crate) fn spawn_free_probe(
    tx: UnboundedSender<Msg>,
    engines: Engines,
    request: RequestSpec,
    epoch: u64,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = AssertUnwindSafe(run_probe(engines, TaskKind::Http, request, true))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(probe_panicked()));
        let _ = tx.send(Msg::FreeProbeDone { epoch, result });
    })
}

/// Looks at a captured file before the browser is told anything. One that takes longer
/// than `limit` is given up.
pub(crate) fn spawn_look(
    tx: UnboundedSender<Msg>,
    engines: Engines,
    pending: Box<PendingDupCheck>,
    request: RequestSpec,
    limit: Duration,
) {
    let kind = pending.request.capture.kind;
    tokio::spawn(async move {
        let probe = run_probe(
            engines,
            kind.unwrap_or(TaskKind::Http),
            request,
            kind.is_none(),
        );
        let look = tokio::time::timeout(limit, AssertUnwindSafe(probe).catch_unwind()).await;
        let info = match look {
            Ok(Ok(Ok(info))) => Some(info),
            _ => None,
        };
        let _ = tx.send(Msg::CaptureLooked { pending, info });
    });
}

pub(crate) type RelinkProbe = (ProbeInfo, Option<Value>);

pub(crate) struct HlsRelink {
    pub(crate) variant: Option<String>,
    pub(crate) checkpoint: Option<Value>,
}

/// Re-probes a new link for `Relink`; replies with `Msg::RelinkDone`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_relink_probe(
    tx: UnboundedSender<Msg>,
    engines: Engines,
    kind: TaskKind,
    id: TaskId,
    request: RequestSpec,
    old_probe: Option<ProbeInfo>,
    hls: Option<HlsRelink>,
    reply: tokio::sync::oneshot::Sender<Result<Reply>>,
) {
    tokio::spawn(async move {
        let result = AssertUnwindSafe(async {
            let checkpoint = if let Some(hls) = hls {
                let checkpoint = hls.checkpoint.ok_or_else(|| {
                    Error::new(
                        ErrorKind::RemoteChanged,
                        "无法验证新链接：缺少播放列表检查点，已保留原进度",
                    )
                })?;
                let engine = engines.get(TaskKind::Hls)?;
                Some(
                    engine
                        .preflight_relink(
                            &request,
                            hls.variant.as_deref(),
                            &checkpoint,
                            &engines.stop,
                        )
                        .await?,
                )
            } else {
                None
            };
            let probe = run_probe(engines, kind, request.clone(), false).await?;
            Ok((probe, checkpoint))
        })
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(probe_panicked()));
        let _ = tx.send(Msg::RelinkDone {
            id,
            request,
            old_probe: Box::new(old_probe),
            result,
            reply,
        });
    });
}

/// Result of one engine run, including a caught panic.
#[derive(Debug)]
pub(crate) enum RunResult {
    Done(sluice_core::Outcome),
    Failed(Error),
    Panicked,
}

/// Writes engine checkpoints straight to the store and keeps the latest value
/// in memory for the next run of the same task.
struct TaskSink {
    store: Arc<Store>,
    id: TaskId,
    latest: Arc<Mutex<Option<Value>>>,
}

impl CheckpointSink for TaskSink {
    fn save(&self, id: TaskId, data: serde_json::Value) -> Result<()> {
        if id != self.id {
            return Err(Error::new(
                ErrorKind::Internal,
                "无法保存检查点：任务编号不匹配",
            ));
        }
        self.store.save(self.id, data.clone())?;
        *lock(&self.latest) = Some(data);
        Ok(())
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct RunHandles {
    pub(crate) cancel: CancellationToken,
    pub(crate) progress: watch::Receiver<Progress>,
    /// This run's own limit, below the global one.
    pub(crate) limiter: Arc<RateLimiter>,
    pub(crate) connections: watch::Sender<u8>,
    pub(crate) join: JoinHandle<()>,
}

/// Spawns `engine.run` on its own task. `done` is the progress shown so far.
/// `job.checkpoint` is filled from `checkpoint`; new checkpoints flow through the sink.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_run(
    tx: UnboundedSender<Msg>,
    engines: &Engines,
    kind: TaskKind,
    mut job: Job,
    done: u64,
    limiter: Arc<RateLimiter>,
    store: Arc<Store>,
    checkpoint: Arc<Mutex<Option<Value>>>,
    id: TaskId,
    epoch: u64,
) -> Result<RunHandles> {
    let engine = engines.get(kind)?;
    job.checkpoint = lock(&checkpoint).clone();
    let cancel = CancellationToken::new();
    // The old count stands until the engine knows how much of it can be used.
    let (progress_tx, progress_rx) = watch::channel(Progress {
        done,
        ..Progress::default()
    });
    let (connections, wanted) = watch::channel(job.connections);
    let ctx = JobContext {
        cancel: cancel.clone(),
        progress: progress_tx,
        limiter: Arc::clone(&limiter),
        connections: wanted,
        checkpoints: Arc::new(TaskSink {
            store,
            id,
            latest: checkpoint,
        }),
    };
    let join = tokio::spawn(async move {
        let result = AssertUnwindSafe(engine.run(job, ctx)).catch_unwind().await;
        let result = match result {
            Ok(Ok(outcome)) => RunResult::Done(outcome),
            Ok(Err(error)) => RunResult::Failed(error),
            Err(_) => RunResult::Panicked,
        };
        let _ = tx.send(Msg::RunDone { id, epoch, result });
    });
    Ok(RunHandles {
        cancel,
        progress: progress_rx,
        limiter,
        connections,
        join,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_map_lookup_and_missing_kind() {
        let engines = Engines::from_list(Vec::new());
        let err = match engines.get(TaskKind::Http) {
            Err(err) => err,
            Ok(_) => panic!("missing engine must fail"),
        };
        assert_eq!(err.kind, ErrorKind::Internal);
        assert!(err.message.starts_with("无法"), "{}", err.message);
        let err = match engines.get(TaskKind::Hls) {
            Err(err) => err,
            Ok(_) => panic!("missing engine must fail"),
        };
        assert_eq!(err.kind, ErrorKind::Internal);
    }
}
