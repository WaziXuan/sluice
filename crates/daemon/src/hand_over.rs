//! The last thing an old version does: put the new one in its place and see it start.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use sluice_core::protocol::{Command as Ask, PROTOCOL_VERSION, Reply};

use crate::logs::Log;
use crate::swap;
use crate::update::{VERSION, remember_failure};

/// How long the new version has to answer.
const START_LIMIT: Duration = Duration::from_secs(45);

/// A checked version that only waits for the service to end.
#[derive(Debug, Clone)]
pub struct Plan {
    pub dir: PathBuf,
    pub stage: PathBuf,
    pub version: String,
    pub automatic: bool,
}

fn quiet(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// What `--version` prints, if the program runs at all.
pub fn says_version(exe: &Path) -> Option<String> {
    let mut child = quiet(exe)
        .arg("--version")
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    for _ in 0..200 {
        if child.try_wait().ok()?.is_some() {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
            return Some(text.trim().to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    None
}

/// Runs after the service has ended. If the new version does not come up, the old one
/// gets its place back and is started. `release` gives up the claim to be the one running
/// service; until then nobody else can start it while files are missing.
pub async fn run(
    plan: Plan,
    pipe: &str,
    flags: &[&str],
    home: &Path,
    log: &Log,
    release: impl FnOnce(),
) {
    let (dir, version) = (&plan.dir, &plan.version);
    let swapped = swap::swap(dir, &plan.stage, VERSION, version, plan.automatic);
    release();
    let start = || {
        quiet(&dir.join("sluice.exe"))
            .args(flags)
            .stdout(Stdio::null())
            .spawn()
    };
    match swapped {
        Ok(()) => {
            let why = match start() {
                Ok(mut child) => match answers(pipe, version, &mut child).await {
                    Ok(()) => return log.info(&format!("{version} is running")),
                    Err(why) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        why
                    }
                },
                Err(e) => e.to_string(),
            };
            log.error(&format!("{version} did not start: {why}"));
            if let Err(e) = swap::take_back(dir) {
                log.error(&format!("cannot put {VERSION} back: {e}"));
            }
        }
        Err(e) => log.error(&format!("cannot replace the program files: {e}")),
    }
    // Without this it would be tried again and again.
    remember_failure(home, version, log);
    if let Err(e) = start() {
        log.error(&format!("cannot start the service again: {e}"));
    }
}

/// Waits until the service on `pipe` says that it is `version`.
async fn answers(pipe: &str, version: &str, child: &mut Child) -> Result<(), String> {
    let until = Instant::now() + START_LIMIT;
    while Instant::now() < until {
        let ended = child.try_wait().ok().flatten();
        if let Ok(client) = sluice_ipc::Client::connect(pipe).await {
            let hello = Ask::Hello {
                version: PROTOCOL_VERSION,
            };
            if let Ok(Reply::Hello { app_version, .. }) = client.request(hello).await {
                return if app_version == version {
                    Ok(())
                } else {
                    Err(format!("{app_version} answers instead"))
                };
            }
        }
        if let Some(status) = ended {
            return Err(format!("it ended with {status}"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("no answer".into())
}
