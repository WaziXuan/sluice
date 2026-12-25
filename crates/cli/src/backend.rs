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

/// Outlives a browser that ends everything it started, where that is allowed.
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

fn spawn_daemon(path: &Path) -> Option<Child> {
    let command = |_flags: u32| {
        let mut command = ProcessCommand::new(path);
        command
            .arg("--background")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, _flags);
        command
    };
    #[cfg(windows)]
    {
        keep_own_pipes();
        command(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
            .or_else(|_| command(CREATE_NO_WINDOW).spawn())
            .ok()
    }
    #[cfg(not(windows))]
    command(0).spawn().ok()
}

/// The service must not hold the pipes to whoever started this program: they would wait
/// for their end as long as it runs.
#[cfg(windows)]
fn keep_own_pipes() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let ours = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in ours {
        // SAFETY: only changes a flag of a handle of this program; an invalid one is refused.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

/// For a download in the browser: like `connect_with_autostart`, but what was ended on
/// purpose stays ended.
pub async fn connect_for_download() -> Result<Client> {
    match connect_direct().await {
        Err(error) if error.kind == ErrorKind::NotFound => {
            if sluice_core::home::stopped(&sluice_core::home::home_dir_from_env()) {
                return Err(error);
            }
            connect_with_autostart().await
        }
        other => other,
    }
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
