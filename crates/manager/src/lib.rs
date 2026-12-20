//! Queue and task life cycle. Knows engines only through `sluice_core::Engine`.

use std::sync::Arc;
use std::time::Duration;

use sluice_core::{
    BoxFuture, Engine, Error, ErrorKind, Result, Settings,
    protocol::{Command, Event, Reply},
};
use sluice_store::Store;
use tokio::sync::{broadcast, mpsc, oneshot};

mod actor;
mod capture;
mod choose;
mod cleanup;
mod commands;
mod lifecycle;
mod name;
mod progress;
mod relink;
mod runner;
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
}

impl Manager {
    /// Loads stored tasks. Ones that were active when the process died come back queued.
    pub async fn start(store: Arc<Store>, engines: EngineFactory) -> Result<Self> {
        let settings = store.load_settings()?;
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let mut actor = actor::Actor::new(store, engines, settings, tx.clone(), events.clone())?;
        actor.load_stored()?;
        tokio::spawn(actor::run_actor(actor, rx));
        Ok(Self { tx, events })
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
