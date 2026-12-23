//! Test stand-in for a newer `sluice.exe`. The last line of its own file says which version
//! it is and whether it works: `FAKE 9.9.9 good` or `FAKE 9.9.9 dead`.

use std::sync::Arc;
use std::time::Duration;

use sluice_core::protocol::{Command, Event, Reply};
use sluice_core::{BoxFuture, CaptureMode};
use sluice_ipc::Handler;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

struct Service {
    version: String,
    events: broadcast::Sender<Event>,
    stop: CancellationToken,
}

impl Handler for Service {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        let reply = match command {
            Command::Hello { version } => Reply::Hello {
                version,
                app_version: self.version.clone(),
                capture: CaptureMode::Ask,
                capture_min_bytes: 0,
                capture_skip_ext: Vec::new(),
                features: Vec::new(),
            },
            Command::Quit => {
                stop_after(self.stop.clone(), Duration::from_millis(100));
                Reply::Ok
            }
            _ => Reply::Ok,
        };
        Box::pin(async move { reply })
    }
    fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }
}

fn stop_after(stop: CancellationToken, wait: Duration) {
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        stop.cancel();
    });
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let own = std::env::current_exe().and_then(std::fs::read);
    let own = own.unwrap_or_default();
    let tail = String::from_utf8_lossy(&own[own.len().saturating_sub(200)..]).into_owned();
    let mut words = tail.lines().last().unwrap_or_default().split(' ').skip(1);
    let version = words.next().unwrap_or_default().to_string();
    if std::env::args().any(|a| a == "--version") {
        println!("{version}");
        return;
    }
    if words.next() != Some("good") {
        std::process::exit(3);
    }
    let Ok(pipe) = sluice_ipc::pipe_name() else {
        return;
    };
    let stop = CancellationToken::new();
    // A test that fails half-way must not leave this behind for good.
    stop_after(stop.clone(), Duration::from_secs(60));
    let service = Service {
        version,
        events: broadcast::channel(1).0,
        stop: stop.clone(),
    };
    let _ = sluice_ipc::serve(&pipe, Arc::new(service), stop).await;
}
