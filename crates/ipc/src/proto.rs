//! Small shared pieces of the pipe protocol: line encoding, timeouts, names.

use std::time::Duration;

use serde::Serialize;
use sluice_core::protocol::{Command, Envelope, Reply, ServerMessage};
use sluice_core::{Error, ErrorKind};

pub(crate) const MAX_CONNECTIONS: usize = 32;
pub(crate) const MAX_IN_FLIGHT: usize = 32;
/// One bounded queue for replies and events of a connection.
pub(crate) const OUT_QUEUE: usize = 128;
/// Client mailbox between the reader task and the caller of `subscribe`.
pub(crate) const EVENT_QUEUE: usize = 256;
/// Extra time the client waits on top of the server timeout before giving up.
pub(crate) const CLIENT_GRACE: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT_MS: u64 = 30_000;
const PROBE_TIMEOUT_MS: u64 = 60_000;
/// A plugin may take a minute itself, and may have to wait for its turn.
const PLUGIN_TIMEOUT_MS: u64 = 90_000;

/// Test hook: scales server timeouts down so timeout paths can be exercised
/// without minute-long waits. Zero means "use the real values".
#[cfg(test)]
pub(crate) static TIMEOUT_SCALE_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// How long a request may take before the server answers `ErrorKind::Timeout`.
/// `Probe` gets twice the normal budget.
pub(crate) fn request_timeout(command: &Command) -> Duration {
    #[cfg(test)]
    {
        let probe = matches!(command, Command::Probe { .. });
        let scale = TIMEOUT_SCALE_MS.load(std::sync::atomic::Ordering::SeqCst);
        if scale > 0 {
            return Duration::from_millis(if probe { scale * 2 } else { scale });
        }
    }
    full_timeout(command)
}

fn full_timeout(command: &Command) -> Duration {
    Duration::from_millis(match command {
        Command::Probe { .. } => PROBE_TIMEOUT_MS,
        Command::GetQueuePriorities => 2_000,
        Command::Resolve { .. } | Command::InspectPlugin { .. } => PLUGIN_TIMEOUT_MS,
        _ => REQUEST_TIMEOUT_MS,
    })
}

/// JSON plus a newline. `None` only when serialization itself fails.
pub(crate) fn encode_line<T: Serialize>(msg: &T) -> Option<Vec<u8>> {
    let mut bytes = serde_json::to_vec(msg).ok()?;
    bytes.push(b'\n');
    Some(bytes)
}

pub(crate) fn error_message(
    seq: u64,
    kind: ErrorKind,
    message: impl Into<String>,
) -> ServerMessage {
    ServerMessage::Reply(Envelope {
        seq,
        body: Reply::Error {
            error: Error::new(kind, message),
        },
    })
}

/// Full path of a pipe, accepting either a bare name or `\\.\pipe\<name>`.
pub(crate) fn pipe_path(name: &str) -> String {
    const PREFIX: &str = r"\\.\pipe\";
    if name
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    {
        name.to_string()
    } else {
        format!("{PREFIX}{name}")
    }
}

/// Short stable hash so the pipe name does not expose the SID itself.
pub(crate) fn sid_hash(sid: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in sid.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeouts_match_the_brief() {
        assert_eq!(full_timeout(&Command::List), Duration::from_secs(30));
        assert_eq!(full_timeout(&Command::Subscribe), Duration::from_secs(30));
        assert_eq!(
            full_timeout(&Command::Probe {
                request: sluice_core::RequestSpec::new("https://example.test/x")
            }),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn pipe_path_adds_prefix_once() {
        assert_eq!(pipe_path("sluice-a"), r"\\.\pipe\sluice-a");
        assert_eq!(pipe_path(r"\\.\pipe\sluice-a"), r"\\.\pipe\sluice-a");
        assert_eq!(pipe_path(r"\\.\PIPE\sluice-a"), r"\\.\PIPE\sluice-a");
    }

    #[test]
    fn sid_hash_is_stable_and_short() {
        let a = sid_hash("S-1-5-21-1-2-3-1001");
        assert_eq!(a, sid_hash("S-1-5-21-1-2-3-1001"));
        assert_ne!(a, sid_hash("S-1-5-21-1-2-3-1002"));
        assert_eq!(a.len(), 16);
    }
}
