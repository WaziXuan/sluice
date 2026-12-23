//! Timeout behavior tests that need the scaled-timeout test hook, so they live
//! inside the crate instead of in `tests/`.

use std::sync::Arc;
use std::time::Duration;

use sluice_core::protocol::{Command, Event, Reply};
use sluice_core::{BoxFuture, ErrorKind, RequestSpec};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::proto::TIMEOUT_SCALE_MS;
use crate::{Client, Handler, serve};

struct SleepyHandler {
    delay: Duration,
    /// The server answers hello through this handler too, so it stays fast.
    tx: broadcast::Sender<Event>,
}

impl Handler for SleepyHandler {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        let delay = self.delay;
        Box::pin(async move {
            match command {
                Command::Hello { .. } => Reply::Hello {
                    version: sluice_core::protocol::PROTOCOL_VERSION,
                    app_version: "0.1.0".into(),
                    capture: sluice_core::CaptureMode::Ask,
                    capture_min_bytes: 0,
                    capture_skip_ext: Vec::new(),
                    features: Vec::new(),
                },
                Command::Probe { .. } => {
                    tokio::time::sleep(delay).await;
                    Reply::Ok
                }
                _ => {
                    tokio::time::sleep(delay).await;
                    Reply::Ok
                }
            }
        })
    }
    fn events(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }
}

async fn start(
    prefix: &str,
    delay: Duration,
) -> (String, CancellationToken, tokio::task::JoinHandle<()>) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!("sluice-unit-{prefix}-{nanos:x}");
    let (tx, _) = broadcast::channel(16);
    let handler: Arc<dyn Handler> = Arc::new(SleepyHandler { delay, tx });
    let stop = CancellationToken::new();
    let s2 = stop.clone();
    let n2 = name.clone();
    let join = tokio::spawn(async move {
        serve(&n2, handler, s2).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    (name, stop, join)
}

/// One test, because the timeout scale is process-wide.
#[tokio::test]
async fn request_and_probe_timeouts_are_enforced_with_probe_twice() {
    // Server budget: 300 ms for ordinary requests, 600 ms for Probe.
    TIMEOUT_SCALE_MS.store(300, std::sync::atomic::Ordering::SeqCst);

    // Handler needs 450 ms: longer than the ordinary budget, shorter than Probe's.
    let (name, stop, join) = start("timeouts", Duration::from_millis(450)).await;
    let client = Client::connect(&name).await.unwrap();

    let err = client
        .request(Command::List)
        .await
        .expect_err("an ordinary request must time out");
    assert_eq!(err.kind, ErrorKind::Timeout, "{err}");

    let reply = client
        .request(Command::Probe {
            request: RequestSpec::new("https://example.test/a.bin"),
        })
        .await
        .expect("Probe gets twice the budget and must succeed");
    assert_eq!(reply, Reply::Ok);

    stop.cancel();
    join.await.unwrap();
    TIMEOUT_SCALE_MS.store(0, std::sync::atomic::Ordering::SeqCst);
}
