//! Named pipe transport for `sluice_core::protocol`.

mod client;
mod framing;
mod proto;
#[cfg(windows)]
mod server;
#[cfg(test)]
mod timeout_tests;
#[cfg(windows)]
mod win;

use std::sync::Arc;

use sluice_core::protocol::{Command, Event, Reply};
use sluice_core::{BoxFuture, Error, ErrorKind, Result};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

pub use client::Client;

/// `\\.\pipe\sluice-<hash of user SID>`; `SLUICE_PIPE` replaces it in tests.
pub fn pipe_name() -> Result<String> {
    if let Some(name) = std::env::var_os("SLUICE_PIPE") {
        let name = name.to_string_lossy();
        if !name.trim().is_empty() {
            return Ok(proto::pipe_path(name.trim()));
        }
    }
    let sid = win::current_user_sid_string().map_err(|e| {
        Error::new(
            ErrorKind::Internal,
            format!("cannot read the current user SID: {e}"),
        )
    })?;
    Ok(format!(r"\\.\pipe\sluice-{}", proto::sid_hash(&sid)))
}

pub trait Handler: Send + Sync + 'static {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply>;
    fn events(&self) -> broadcast::Receiver<Event>;
}

/// Serves until `stop`. Only the current user can connect, never over the network.
/// Errors at once if another process already owns the pipe.
pub async fn serve(name: &str, handler: Arc<dyn Handler>, stop: CancellationToken) -> Result<()> {
    server::serve(name, handler, stop).await
}
