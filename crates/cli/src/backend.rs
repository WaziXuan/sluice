//! Connecting to the background process, starting it from the same folder when needed.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::time::{Duration, Instant};

use sluice_core::{Error, ErrorKind, Result};
use sluice_ipc::Client;

use crate::lang::pick;

/// How long `sluicectl` waits for a freshly started daemon.
pub const AUTOSTART_WAIT: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_millis(100);
/// Win32 `CREATE_NO_WINDOW`: the child never shows a console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The daemon that sits next to `exe`. Never searched on PATH.
pub fn sibling_daemon(exe: &Path) -> Option<PathBuf> {
    let candidate = exe.parent()?.join("sluice.exe");
    candidate.is_file().then_some(candidate)
}

fn autostart_disabled() -> bool {
    env::var_os("SLUICE_NO_AUTOSTART").is_some()
}

/// Error for "no daemon is listening", with a user-facing message.
pub fn not_running_error() -> Error {
    Error::new(
        ErrorKind::NotFound,
        pick(
            "无法连接后台：后台没有运行",
            "Cannot reach Sluice: it is not running",
        ),
    )
}

fn map_not_running(error: Error) -> Error {
    if error.kind == ErrorKind::NotFound {
        not_running_error()
    } else {
        error
    }
}

/// Connects to the running daemon. Never starts one; used by `sluice-host`.
pub async fn connect_direct() -> Result<Client> {
    let name = sluice_ipc::pipe_name()?;
    Client::connect(&name).await.map_err(map_not_running)
}

fn spawn_daemon(path: &Path) -> Option<Child> {
    let mut command = ProcessCommand::new(path);
    command
        .arg("--background")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn().ok()
}

/// Connects; if nothing is listening, starts the sibling `sluice.exe --background`
/// and waits up to five seconds for its pipe. Only the same folder is tried.
pub async fn connect_with_autostart() -> Result<Client> {
    let name = sluice_ipc::pipe_name()?;
    match Client::connect(&name).await {
        Ok(client) => return Ok(client),
        Err(error) if error.kind == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if autostart_disabled() {
        return Err(not_running_error());
    }
    let Ok(exe) = env::current_exe() else {
        return Err(not_running_error());
    };
    let Some(daemon) = sibling_daemon(&exe) else {
        return Err(not_running_error());
    };
    // The handle is dropped on purpose: the daemon outlives `sluicectl`.
    let _child = spawn_daemon(&daemon);
    let deadline = Instant::now() + AUTOSTART_WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(not_running_error());
        }
        match tokio::time::timeout(remaining, Client::connect(&name)).await {
            Ok(Ok(client)) => return Ok(client),
            Ok(Err(error)) if error.kind == ErrorKind::NotFound => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(not_running_error());
                }
                tokio::time::sleep(RETRY_DELAY.min(left)).await;
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(not_running_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_daemon_only_looks_next_to_the_exe() {
        let base = std::env::temp_dir().join(format!(
            "sluice-cli-sibling-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let bin_dir = base.join("bin");
        let other_dir = base.join("other");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(other_dir.join("sluice.exe"), b"x").unwrap();
        let fake_exe = bin_dir.join("sluicectl.exe");
        std::fs::write(&fake_exe, b"x").unwrap();

        // The other folder is ignored, even though a sluice.exe exists there.
        assert_eq!(sibling_daemon(&fake_exe), None);

        std::fs::write(bin_dir.join("sluice.exe"), b"x").unwrap();
        assert_eq!(sibling_daemon(&fake_exe), Some(bin_dir.join("sluice.exe")));

        let _ = std::fs::remove_dir_all(&base);
    }
}
