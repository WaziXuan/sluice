//! Launching `sluice-window.exe` (the main window and the confirm window).
//! Only the copy next to the running daemon is used.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use sluice_core::TaskId;

use crate::logs::Log;

/// More progress windows than this at once would only be in the way.
const MAX_PROGRESS: usize = 4;

#[derive(Clone)]
pub struct WindowLauncher {
    /// `None` when disabled (`--no-window`) or when the program is missing.
    exe: Option<PathBuf>,
    disabled: bool,
    log: Arc<Log>,
    /// Tasks that have a confirm or progress window right now.
    open: Arc<Mutex<HashSet<TaskId>>>,
    /// Single-instance guard for the post-download countdown window.
    after_open: Arc<AtomicBool>,
}

impl WindowLauncher {
    pub fn new(exe: Option<PathBuf>, disabled: bool, log: Arc<Log>) -> Self {
        Self {
            exe,
            disabled,
            log,
            open: Arc::default(),
            after_open: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Opens the main window: `sluice-window.exe` with no arguments.
    pub fn show(&self) {
        self.launch(&[], None);
    }

    /// Opens the main window and focuses `id`: `sluice-window.exe --focus <id>`.
    pub fn show_task(&self, id: TaskId) {
        self.launch(&["--focus".to_string(), id.to_string()], None);
    }

    /// Opens the confirm window for `id`: `sluice-window.exe --confirm <id>`.
    pub fn confirm(&self, id: TaskId) {
        if self.claim(id, usize::MAX) {
            self.launch(&["--confirm".to_string(), id.to_string()], Some(id));
        }
    }

    /// Opens the progress window for `id`, unless it already has a small window:
    /// `sluice-window.exe --progress <id>`.
    pub fn progress(&self, id: TaskId) {
        if self.claim(id, MAX_PROGRESS) {
            self.launch(&["--progress".to_string(), id.to_string()], Some(id));
        }
    }

    /// Whether `id` has a confirm or progress window, which then also tells the end.
    pub fn is_open(&self, id: TaskId) -> bool {
        self.open().contains(&id)
    }

    /// Opens the post-download countdown window: `sluice-window.exe --after-all`.
    /// At most one instance is spawned at a time.
    pub fn after_all(&self) {
        if self
            .after_open
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.launch_inner(&["--after-all".to_string()], None, true);
        }
    }

    /// Whether a window is open that an update would get in the way of. The window of a
    /// task in `finished` only says so and may stay up for days.
    pub fn in_use(&self, finished: impl Fn(TaskId) -> bool) -> bool {
        let small = self.open().iter().any(|id| !finished(*id));
        small || self.after_open.load(Ordering::SeqCst) || (!self.disabled && main_window_open())
    }

    fn open(&self) -> std::sync::MutexGuard<'_, HashSet<TaskId>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn claim(&self, id: TaskId, most: usize) -> bool {
        let mut open = self.open();
        open.len() < most && open.insert(id)
    }

    fn release(&self, id: Option<TaskId>) {
        if let Some(id) = id {
            self.open().remove(&id);
        }
    }

    /// Opens the "finished" window for `id`: `sluice-window.exe --done <id>`.
    pub fn done(&self, id: TaskId) {
        self.launch(&["--done".to_string(), id.to_string()], None);
    }

    /// `claimed` is given back when the window closes or could not be opened.
    fn launch(&self, args: &[String], claimed: Option<TaskId>) {
        self.launch_inner(args, claimed, false);
    }

    fn release_claim(&self, claimed: Option<TaskId>, after_claim: bool) {
        self.release(claimed);
        if after_claim {
            self.after_open.store(false, Ordering::SeqCst);
        }
    }

    fn launch_inner(&self, args: &[String], claimed: Option<TaskId>, after_claim: bool) {
        if self.disabled {
            return self.release_claim(claimed, after_claim);
        }
        let Some(exe) = &self.exe else {
            self.log
                .warn("cannot open a window: sluice-window.exe is not next to sluice.exe");
            return self.release_claim(claimed, after_claim);
        };
        let mut command = Command::new(exe);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        match command.spawn() {
            Ok(mut child) => {
                // The window is its own process; reap it so no zombie lingers.
                let this = self.clone();
                let spawned = std::thread::Builder::new()
                    .name("sluice-window-wait".to_string())
                    .spawn(move || {
                        let _ = child.wait();
                        this.release_claim(claimed, after_claim);
                    });
                if spawned.is_err() {
                    self.release_claim(claimed, after_claim);
                }
            }
            Err(err) => {
                self.release_claim(claimed, after_claim);
                self.log.error(&format!(
                    "cannot start {}: {err}",
                    exe.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| exe.display().to_string())
                ));
            }
        }
    }
}

/// The main window may have been started without us; it holds this name while it runs.
#[cfg(windows)]
fn main_window_open() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let name: Vec<u16> = "Local\\Sluice.Window\0".encode_utf16().collect();
    // SAFETY: `name` is NUL-terminated and outlives the call; the handle is closed once.
    unsafe {
        let handle = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
    }
    true
}

#[cfg(not(windows))]
fn main_window_open() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn disabled_launcher_starts_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let log = Arc::new(Log::open(dir.path().join("logs")).expect("log"));
        let launcher = WindowLauncher::new(None, true, log);
        launcher.show();
        launcher.confirm(TaskId(1));
        assert!(!launcher.is_open(TaskId(1)));
    }

    #[test]
    fn a_task_has_one_small_window_and_only_a_few_show_progress() {
        let dir = tempfile::tempdir().expect("dir");
        let log = Arc::new(Log::open(dir.path().join("logs")).expect("log"));
        let launcher = WindowLauncher::new(None, false, log);
        for id in 1..=MAX_PROGRESS as u64 {
            assert!(launcher.claim(TaskId(id), MAX_PROGRESS));
            assert!(!launcher.claim(TaskId(id), MAX_PROGRESS));
        }
        assert!(!launcher.claim(TaskId(99), MAX_PROGRESS));
        launcher.release(Some(TaskId(1)));
        assert!(launcher.claim(TaskId(99), MAX_PROGRESS));
    }

    #[test]
    fn the_window_of_a_finished_task_does_not_hold_up_an_update() {
        let dir = tempfile::tempdir().expect("dir");
        let log = Arc::new(Log::open(dir.path().join("logs")).expect("log"));
        let mut launcher = WindowLauncher::new(None, false, log);
        assert!(launcher.claim(TaskId(1), MAX_PROGRESS));
        // Leaves the main window of the computer the test runs on out of it.
        launcher.disabled = true;
        assert!(launcher.in_use(|_| false));
        assert!(!launcher.in_use(|id| id == TaskId(1)));
        assert!(launcher.claim(TaskId(2), MAX_PROGRESS));
        assert!(launcher.in_use(|id| id == TaskId(1)));
    }

    #[test]
    fn missing_program_is_reported_once_per_call() {
        let dir = tempfile::tempdir().expect("dir");
        let log = Arc::new(Log::open(dir.path().join("logs")).expect("log"));
        let launcher = WindowLauncher::new(Some(dir.path().join("nope.exe")), false, log.clone());
        launcher.show();
        let text = fs::read_to_string(dir.path().join("logs").join("sluice.log")).expect("read");
        assert!(text.contains("cannot start nope.exe"), "{text}");
    }

    #[test]
    fn show_task_respects_disabled_and_reports_missing_program() {
        let dir = tempfile::tempdir().expect("dir");
        let log = Arc::new(Log::open(dir.path().join("logs")).expect("log"));
        let disabled = WindowLauncher::new(Some(dir.path().join("nope.exe")), true, log.clone());
        disabled.show_task(TaskId(7));
        let log_path = dir.path().join("logs").join("sluice.log");
        assert!(!log_path.exists());

        let enabled = WindowLauncher::new(Some(dir.path().join("nope.exe")), false, log);
        enabled.show_task(TaskId(7));
        let text = fs::read_to_string(log_path).expect("read");
        assert!(text.contains("cannot start nope.exe"), "{text}");
        assert!(!enabled.is_open(TaskId(7)));
    }
}
