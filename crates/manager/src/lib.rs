//! Queue and task life cycle. Knows engines only through `sluice_core::Engine`.

use std::sync::Arc;
use std::time::Duration;

use priority::QueuePriority;
use sluice_core::{
    BoxFuture, Engine, Error, ErrorKind, Result, Settings,
    protocol::{Command, Event, Reply},
};
use sluice_store::Store;
use tokio::sync::{broadcast, mpsc, oneshot};

mod actor;
pub use actor::persist::StoreSessionPersist;
pub mod batch;
pub mod batch_sink;
mod capture;
mod choose;
mod cleanup;
mod commands;
mod date;
pub mod identity;
mod lifecycle;
mod name;
pub mod priority;
mod progress;
pub mod recovery;
mod relink;
mod retry;
mod runner;
pub mod site_policy;
mod state;

/// Makes engines for the current settings; called again when the proxy changes.
/// Running tasks keep the engine they started with.
pub type EngineFactory = Box<dyn Fn(&Settings) -> Result<Vec<Arc<dyn Engine>>> + Send + Sync>;

/// How many events a subscriber may lag behind before seeing `Lagged`.
const EVENT_BUFFER: usize = 1024;
/// Public shutdown limit.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Manager {
    tx: mpsc::UnboundedSender<actor::Msg>,
    events: broadcast::Sender<Event>,
    persistence: mpsc::UnboundedSender<actor::persist::LocalOperation>,
}

impl Manager {
    /// Loads stored tasks. Ones that were active when the process died come back queued.
    pub async fn start(store: Arc<Store>, engines: EngineFactory) -> Result<Self> {
        let settings = store.load_settings()?;
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let mut actor = actor::Actor::new(store, engines, settings, tx.clone(), events.clone())?;
        actor.load_stored()?;
        let (persistence, operations) = mpsc::unbounded_channel();
        tokio::spawn(actor::run_actor(actor, rx, operations));
        Ok(Self {
            tx,
            events,
            persistence,
        })
    }

    /// Handles every command except `Subscribe`, `ShowWindow` and `Quit` (daemon's job).
    /// Failures are `Reply::Error`, never a panic.
    pub fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        let tx = self.tx.clone();
        Box::pin(async move {
            match command {
                Command::Subscribe | Command::ShowWindow | Command::Quit => Reply::Error {
                    error: Error::new(
                        ErrorKind::InvalidInput,
                        "无法执行操作：这个命令由后台主程序处理",
                    ),
                },
                other => {
                    let (reply_tx, reply_rx) = oneshot::channel();
                    let msg = actor::Msg::Command {
                        command: Box::new(other),
                        reply: reply_tx,
                    };
                    if tx.send(msg).is_err() {
                        return Reply::Error {
                            error: Error::new(ErrorKind::Internal, "无法执行操作：后台任务已停止"),
                        };
                    }
                    match reply_rx.await {
                        Ok(Ok(reply)) => reply,
                        Ok(Err(error)) => Reply::Error { error },
                        Err(_) => Reply::Error {
                            error: Error::new(ErrorKind::Internal, "无法执行操作：后台任务已停止"),
                        },
                    }
                }
            }
        })
    }

    /// Evaluates a capture request through the duplicate-identity decision table
    /// without blocking the actor on disk checks. Re-checks policy, task revision,
    /// target existence, and filename reservation before creating a task.
    pub fn capture_checked(
        &self,
        request: identity::CaptureRequest,
    ) -> BoxFuture<'_, identity::CaptureOutcome> {
        let tx = self.tx.clone();
        let correlation = request.correlation.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(actor::Msg::CaptureChecked {
                    request: Box::new(request),
                    reply: reply_tx,
                })
                .is_err()
            {
                return identity::CaptureOutcome::error(
                    identity::decide_duplicate(&identity::DuplicateRequest {
                        policy: identity::PolicyOutcome::Decline,
                        correlation_hit: None,
                        short_cache_hit: None,
                        intent: identity::CaptureIntent::Normal,
                        incoming: &identity::SourceIdentity::from_parts(
                            &sluice_core::RequestSpec::new(""),
                            sluice_core::TaskKind::Http,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                        ),
                        candidates: &[],
                    }),
                    Error::new(ErrorKind::Internal, "无法执行操作：后台任务已停止"),
                );
            }
            let outcome = reply_rx.await.unwrap_or_else(|_| {
                identity::CaptureOutcome::error(
                    identity::decide_duplicate(&identity::DuplicateRequest {
                        policy: identity::PolicyOutcome::Decline,
                        correlation_hit: None,
                        short_cache_hit: None,
                        intent: identity::CaptureIntent::Normal,
                        incoming: &identity::SourceIdentity::from_parts(
                            &sluice_core::RequestSpec::new(""),
                            sluice_core::TaskKind::Http,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                        ),
                        candidates: &[],
                    }),
                    Error::new(ErrorKind::Internal, "无法执行操作：后台任务已停止"),
                )
            });
            self.verify_capture_receipt(correlation, outcome).await
        })
    }

    /// Read-only duplicate check for batch previews (09) and candidate prompts.
    pub fn check_duplicate(
        &self,
        request: identity::CaptureRequest,
    ) -> BoxFuture<'_, Result<identity::DuplicateDecision>> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(actor::Msg::CheckDuplicate {
                    request: Box::new(request),
                    reply: reply_tx,
                })
                .is_err()
            {
                return Err(Error::new(
                    ErrorKind::Internal,
                    "无法执行操作：后台任务已停止",
                ));
            }
            reply_rx.await.unwrap_or_else(|_| {
                Err(Error::new(
                    ErrorKind::Internal,
                    "无法执行操作：后台任务已停止",
                ))
            })
        })
    }

    /// Revalidates an action taken on a previously shown candidate prompt against live state.
    pub fn revalidate_candidate(
        &self,
        id: sluice_core::TaskId,
        expected_rev: u64,
        action: identity::CandidateAction,
    ) -> BoxFuture<'_, identity::RevalidateResult> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(actor::Msg::RevalidateCandidate {
                    id,
                    expected_rev,
                    action,
                    reply: reply_tx,
                })
                .is_err()
            {
                return identity::RevalidateResult::TaskRemoved;
            }
            reply_rx
                .await
                .unwrap_or(identity::RevalidateResult::TaskRemoved)
        })
    }

    /// Returns the stored privacy-safe `SourceIdentity` and current task revision (for 05 and 09).
    pub fn task_identity(
        &self,
        id: sluice_core::TaskId,
    ) -> BoxFuture<'_, Result<(identity::SourceIdentity, u64)>> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(actor::Msg::TaskIdentity {
                    id,
                    reply: reply_tx,
                })
                .is_err()
            {
                return Err(Error::new(
                    ErrorKind::Internal,
                    "无法执行操作：后台任务已停止",
                ));
            }
            reply_rx.await.unwrap_or_else(|_| {
                Err(Error::new(
                    ErrorKind::Internal,
                    "无法执行操作：后台任务已停止",
                ))
            })
        })
    }

    /// Applies one batch of queue preferences on the scheduling actor.
    /// Returns the number of eligible tasks whose tier changed.
    pub async fn set_queue_priority(
        &self,
        ids: Vec<sluice_core::TaskId>,
        prioritized: bool,
    ) -> Result<usize> {
        let (reply, received) = oneshot::channel();
        let stopped = || Error::new(ErrorKind::Internal, "无法更改优先级：后台任务已停止");
        self.tx
            .send(actor::Msg::QueuePriority {
                ids,
                prioritized,
                reply,
            })
            .map_err(|_| stopped())?;
        received.await.map_err(|_| stopped())?
    }

    /// Returns the current tiers of actionable queued tasks in creation order.
    /// Active, paused, blocked and removing tasks are absent from this snapshot.
    pub async fn queue_priorities(&self) -> Result<Vec<(sluice_core::TaskId, QueuePriority)>> {
        let (reply, received) = oneshot::channel();
        let stopped = || Error::new(ErrorKind::Internal, "无法读取优先级：后台任务已停止");
        self.tx
            .send(actor::Msg::QueuePriorities(reply))
            .map_err(|_| stopped())?;
        received.await.map_err(|_| stopped())
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Stops all tasks with checkpoints saved; at most 5 s. They resume on next start.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(actor::Msg::Shutdown(tx)).is_err() {
            return;
        }
        let _ = tokio::time::timeout(SHUTDOWN_LIMIT, rx).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Manager>();
    }
}
