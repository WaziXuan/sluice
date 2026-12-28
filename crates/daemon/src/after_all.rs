//! One-shot post-download sleep / shutdown state machine and Windows power executor.
//! State is strictly session-only (never persisted to `settings.json`) and resets to
//! `AfterAction::None` before executing, so completing once can never repeat.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sluice_core::protocol::{AfterAction, AfterStatus};
use sluice_core::{TaskId, TaskState, TaskView};

/// Grace period between the last active download finishing and executing the power action.
pub const COUNTDOWN_SECS: u64 = 60;

/// True while a task still needs the machine awake or is waiting to retry/confirm.
/// `Queued` with `retry: Some(...)` IS busy so we never sleep/shutdown during backoff.
/// `Paused` tasks are NOT busy.
pub fn is_busy(task: &TaskView) -> bool {
    matches!(
        task.state,
        TaskState::Probing
            | TaskState::Running
            | TaskState::Merging
            | TaskState::Queued
            | TaskState::AwaitingConfirm
    )
}

/// Side effect requested by the pure state machine after a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterEffect {
    None,
    /// All downloads finished while armed; start the 60s countdown UI & notification.
    StartCountdown,
    /// Action has been disarmed (one-shot); execute it now.
    Execute(AfterAction),
}

/// Pure, clock-injected state machine for post-download sleep / shutdown.
#[derive(Debug, Default)]
pub struct AfterAllState {
    action: AfterAction,
    completed_since_arm: bool,
    deadline: Option<Instant>,
    busy_tasks: HashSet<TaskId>,
    screen_busy: bool,
}

impl AfterAllState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Arm a one-shot action, or pass `AfterAction::None` to cancel and clear state.
    pub fn set(&mut self, action: AfterAction) {
        self.action = action;
        self.completed_since_arm = false;
        self.deadline = None;
    }

    pub fn action(&self) -> AfterAction {
        self.action
    }

    pub fn is_armed(&self) -> bool {
        self.action != AfterAction::None
    }

    pub fn status(&self, now: Instant) -> AfterStatus {
        let countdown_secs = if self.action == AfterAction::None {
            None
        } else {
            self.deadline.map(|deadline| {
                let rem = deadline.saturating_duration_since(now);
                let secs = if rem.is_zero() {
                    0
                } else {
                    rem.as_secs()
                        .saturating_add(u64::from(rem.subsec_nanos() > 0))
                };
                secs.min(u8::MAX as u64) as u8
            })
        };
        AfterStatus {
            action: self.action,
            countdown_secs,
        }
    }

    /// Reconcile the set of currently busy tasks (e.g. startup or after event lag).
    /// Does not mark previously-done tasks as completed since arming.
    pub fn sync_all(&mut self, tasks: &[TaskView], screen_busy: bool, now: Instant) -> AfterEffect {
        self.busy_tasks = tasks.iter().filter(|t| is_busy(t)).map(|t| t.id).collect();
        self.screen_busy = screen_busy;
        self.evaluate(now)
    }

    /// Observe a task update. `newly_done` must be true only on a fresh transition to `Done`.
    pub fn on_task(
        &mut self,
        task: &TaskView,
        newly_done: bool,
        screen_busy: bool,
        now: Instant,
    ) -> AfterEffect {
        if is_busy(task) {
            self.busy_tasks.insert(task.id);
        } else {
            self.busy_tasks.remove(&task.id);
        }
        if self.action != AfterAction::None && newly_done && task.state == TaskState::Done {
            self.completed_since_arm = true;
        }
        self.screen_busy = screen_busy;
        self.evaluate(now)
    }

    /// Observe task removal. Removing the last task with zero completions never triggers.
    pub fn on_removed(&mut self, id: TaskId, screen_busy: bool, now: Instant) -> AfterEffect {
        self.busy_tasks.remove(&id);
        self.screen_busy = screen_busy;
        self.evaluate(now)
    }

    /// Advance the countdown check at `now`.
    pub fn tick(&mut self, screen_busy: bool, now: Instant) -> AfterEffect {
        self.screen_busy = screen_busy;
        self.evaluate(now)
    }

    /// Immediately consume the armed action (if any) and disarm before executing.
    pub fn run_now(&mut self) -> AfterEffect {
        if self.action == AfterAction::None {
            return AfterEffect::None;
        }
        AfterEffect::Execute(self.disarm())
    }

    fn disarm(&mut self) -> AfterAction {
        let action = self.action;
        self.action = AfterAction::None;
        self.completed_since_arm = false;
        self.deadline = None;
        action
    }

    fn evaluate(&mut self, now: Instant) -> AfterEffect {
        if self.action == AfterAction::None {
            self.completed_since_arm = false;
            self.deadline = None;
            return AfterEffect::None;
        }
        // Any busy task (including retrying Queued) or full-screen app cancels an active
        // countdown while staying armed and keeping `completed_since_arm`.
        if !self.busy_tasks.is_empty() || self.screen_busy {
            self.deadline = None;
            return AfterEffect::None;
        }
        if !self.completed_since_arm {
            self.deadline = None;
            return AfterEffect::None;
        }
        match self.deadline {
            None => {
                self.deadline = Some(now + Duration::from_secs(COUNTDOWN_SECS));
                AfterEffect::StartCountdown
            }
            Some(deadline) if now >= deadline => AfterEffect::Execute(self.disarm()),
            Some(_) => AfterEffect::None,
        }
    }
}

/// Shared handle connecting the IPC handler, event watcher, and tray menu.
#[derive(Clone)]
pub struct AfterAll {
    state: Arc<Mutex<AfterAllState>>,
    /// Mirrors `state.action` so the tray menu can read it without locking the full state.
    menu_action: Arc<Mutex<AfterAction>>,
}

impl AfterAll {
    pub fn new(menu_action: Arc<Mutex<AfterAction>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(AfterAllState::new())),
            menu_action,
        }
    }

    pub fn set(&self, action: AfterAction) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.set(action);
        *self.menu_action.lock().unwrap_or_else(|e| e.into_inner()) = state.action();
    }

    pub fn status(&self) -> AfterStatus {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status(Instant::now())
    }

    pub fn needs_tick(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_armed()
    }

    pub fn sync_all(&self, tasks: &[TaskView], screen_busy: bool) -> AfterEffect {
        let effect = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sync_all(tasks, screen_busy, Instant::now());
        self.sync_menu(&effect);
        effect
    }

    pub fn on_task(&self, task: &TaskView, newly_done: bool, screen_busy: bool) -> AfterEffect {
        let effect = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_task(task, newly_done, screen_busy, Instant::now());
        self.sync_menu(&effect);
        effect
    }

    pub fn on_removed(&self, id: TaskId, screen_busy: bool) -> AfterEffect {
        let effect = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_removed(id, screen_busy, Instant::now());
        self.sync_menu(&effect);
        effect
    }

    pub fn tick(&self, screen_busy: bool) -> AfterEffect {
        let effect = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tick(screen_busy, Instant::now());
        self.sync_menu(&effect);
        effect
    }

    pub fn run_now(&self) -> Option<AfterAction> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let effect = state.run_now();
        drop(state);
        self.sync_menu(&effect);
        match effect {
            AfterEffect::Execute(action) => Some(action),
            _ => None,
        }
    }

    fn sync_menu(&self, effect: &AfterEffect) {
        if matches!(effect, AfterEffect::Execute(_)) {
            *self.menu_action.lock().unwrap_or_else(|e| e.into_inner()) = AfterAction::None;
        }
    }
}

/// Runs `action` through the injected closure so tests never invoke real power APIs.
#[cfg(test)]
pub fn execute_with(
    action: AfterAction,
    mut exec: impl FnMut(AfterAction) -> Result<(), String>,
) -> Result<(), String> {
    if action == AfterAction::None {
        return Ok(());
    }
    exec(action)
}

/// Real Windows power executor (Sleep via `SetSuspendState`, Shutdown via `ExitWindowsEx`).
/// Never called from unit tests.
#[cfg(windows)]
pub fn execute_system(action: AfterAction) -> Result<(), String> {
    match action {
        AfterAction::None => Ok(()),
        AfterAction::Sleep => suspend_windows(),
        AfterAction::Shutdown => shutdown_windows(),
    }
}

#[cfg(not(windows))]
pub fn execute_system(_action: AfterAction) -> Result<(), String> {
    Err("power actions are only supported on Windows".into())
}

#[cfg(windows)]
fn suspend_windows() -> Result<(), String> {
    use windows_sys::Win32::System::Power::SetSuspendState;
    // SAFETY: `SetSuspendState(false, false, false)` asks Windows to enter sleep (not hibernate),
    // non-forced, with wake events kept enabled. No pointers are passed.
    let ok = unsafe { SetSuspendState(false, false, false) };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "SetSuspendState failed: {}",
            std::io::Error::last_os_error()
        ))
    }
}

#[cfg(windows)]
fn shutdown_windows() -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, GetLastError, HANDLE, LUID};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Shutdown::{
        EWX_POWEROFF, ExitWindowsEx, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_APPLICATION,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was opened by `OpenProcessToken` and is closed once here.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle; `token` is a valid out pointer.
    let opened = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    };
    if opened == 0 {
        return Err(format!(
            "OpenProcessToken failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let token = HandleGuard(token);

    let mut luid = LUID::default();
    // SAFETY: `SE_SHUTDOWN_NAME` is a static NUL-terminated UTF-16 string and `luid` is a valid out pointer.
    let looked_up = unsafe { LookupPrivilegeValueW(std::ptr::null(), SE_SHUTDOWN_NAME, &mut luid) };
    if looked_up == 0 {
        return Err(format!(
            "LookupPrivilegeValueW failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: `token.0` is an open token handle with TOKEN_ADJUST_PRIVILEGES; `tp` is initialized and lives through the call.
    let adjusted = unsafe {
        AdjustTokenPrivileges(
            token.0,
            0,
            &tp,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    // SAFETY: reading GetLastError immediately after AdjustTokenPrivileges on the same thread.
    let err = unsafe { GetLastError() };
    if adjusted == 0 || err != ERROR_SUCCESS {
        return Err(format!("AdjustTokenPrivileges failed: os error {err}"));
    }

    // SAFETY: `SE_SHUTDOWN_NAME` has just been enabled on this process token.
    let ok = unsafe {
        ExitWindowsEx(
            EWX_POWEROFF,
            SHTDN_REASON_MAJOR_APPLICATION | SHTDN_REASON_FLAG_PLANNED,
        )
    };
    if ok == 0 {
        return Err(format!(
            "ExitWindowsEx failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::tests::{task, waiting};
    use sluice_core::Error;
    use sluice_core::TaskState::{
        AwaitingConfirm, Done, Failed, Merging, Paused, Probing, Queued, Running,
    };

    fn failed_task(id: u64) -> TaskView {
        task(
            id,
            Failed {
                error: Error::new(sluice_core::ErrorKind::Network, "boom"),
            },
        )
    }

    #[test]
    fn busy_matches_required_states_including_retry_queued() {
        for state in [Probing, Running, Merging, Queued, AwaitingConfirm] {
            assert!(is_busy(&task(1, state.clone())), "{state:?}");
        }
        assert!(is_busy(&waiting(1)), "queued retry must stay busy");
        assert!(!is_busy(&task(1, Paused)));
        assert!(!is_busy(&task(1, Done)));
        assert!(!is_busy(&failed_task(1)));
    }

    #[test]
    fn unarmed_never_fires_even_after_tasks_complete() {
        let now = Instant::now();
        let mut s = AfterAllState::new();
        let mut ran = Vec::new();
        assert_eq!(
            s.on_task(&task(1, Running), false, false, now),
            AfterEffect::None
        );
        assert_eq!(
            s.on_task(&task(1, Done), true, false, now),
            AfterEffect::None
        );
        assert_eq!(
            s.tick(false, now + Duration::from_secs(120)),
            AfterEffect::None
        );
        if let AfterEffect::Execute(a) = s.run_now() {
            execute_with(a, |act| {
                ran.push(act);
                Ok(())
            })
            .unwrap();
        }
        assert!(ran.is_empty());
        assert_eq!(s.status(now).action, AfterAction::None);
    }

    #[test]
    fn arming_on_empty_queue_does_not_fire() {
        let now = Instant::now();
        let mut s = AfterAllState::new();
        s.set(AfterAction::Shutdown);
        assert_eq!(s.sync_all(&[], false, now), AfterEffect::None);
        assert_eq!(
            s.tick(false, now + Duration::from_secs(300)),
            AfterEffect::None
        );
        assert_eq!(s.status(now).action, AfterAction::Shutdown);
        assert_eq!(s.status(now).countdown_secs, None);
    }

    #[test]
    fn pausing_or_removing_last_task_with_zero_completions_does_not_fire() {
        let now = Instant::now();
        let mut s = AfterAllState::new();
        s.set(AfterAction::Sleep);
        assert_eq!(
            s.on_task(&task(1, Running), false, false, now),
            AfterEffect::None
        );
        assert_eq!(
            s.on_task(&task(1, Paused), false, false, now),
            AfterEffect::None
        );
        assert_eq!(
            s.tick(false, now + Duration::from_secs(120)),
            AfterEffect::None
        );

        assert_eq!(
            s.on_task(&task(2, Running), false, false, now),
            AfterEffect::None
        );
        assert_eq!(s.on_removed(TaskId(2), false, now), AfterEffect::None);
        assert_eq!(
            s.tick(false, now + Duration::from_secs(120)),
            AfterEffect::None
        );

        // Terminal failure alone with zero Done also does not trigger.
        assert_eq!(
            s.on_task(&task(3, Running), false, false, now),
            AfterEffect::None
        );
        assert_eq!(
            s.on_task(&failed_task(3), false, false, now),
            AfterEffect::None
        );
        assert_eq!(
            s.tick(false, now + Duration::from_secs(120)),
            AfterEffect::None
        );
        assert_eq!(s.status(now).countdown_secs, None);
    }

    #[test]
    fn retrying_queued_task_blocks_countdown_and_firing() {
        let now = Instant::now();
        let mut s = AfterAllState::new();
        s.set(AfterAction::Shutdown);
        assert_eq!(
            s.on_task(&task(1, Running), false, false, now),
            AfterEffect::None
        );
        assert_eq!(s.on_task(&waiting(2), false, false, now), AfterEffect::None);
        assert_eq!(
            s.on_task(&task(1, Done), true, false, now),
            AfterEffect::None
        );
        assert_eq!(
            s.tick(false, now + Duration::from_secs(120)),
            AfterEffect::None
        );
        assert_eq!(s.status(now).countdown_secs, None);

        // Once the retrying task finishes, countdown starts.
        assert_eq!(
            s.on_task(&task(2, Done), true, false, now),
            AfterEffect::StartCountdown
        );
        assert_eq!(s.status(now).countdown_secs, Some(60));
    }

    #[test]
    fn new_task_during_countdown_cancels_countdown_and_keeps_armed() {
        let t0 = Instant::now();
        let mut s = AfterAllState::new();
        s.set(AfterAction::Sleep);
        assert_eq!(
            s.on_task(&task(1, Running), false, false, t0),
            AfterEffect::None
        );
        assert_eq!(
            s.on_task(&task(1, Done), true, false, t0),
            AfterEffect::StartCountdown
        );
        assert_eq!(
            s.status(t0 + Duration::from_secs(20)).countdown_secs,
            Some(40)
        );

        // New browser download arrives during countdown.
        let t1 = t0 + Duration::from_secs(25);
        assert_eq!(
            s.on_task(&task(2, AwaitingConfirm), false, false, t1),
            AfterEffect::None
        );
        assert_eq!(s.status(t1).action, AfterAction::Sleep);
        assert_eq!(s.status(t1).countdown_secs, None);

        // Even past the original deadline, it must not fire.
        assert_eq!(
            s.tick(false, t0 + Duration::from_secs(90)),
            AfterEffect::None
        );

        // Once task 2 completes, a fresh 60s countdown starts.
        let t2 = t0 + Duration::from_secs(100);
        assert_eq!(
            s.on_task(&task(2, Done), true, false, t2),
            AfterEffect::StartCountdown
        );
        assert_eq!(s.status(t2).countdown_secs, Some(60));
    }

    #[test]
    fn full_screen_defers_countdown_and_cancels_active_countdown() {
        let t0 = Instant::now();
        let mut s = AfterAllState::new();
        s.set(AfterAction::Shutdown);
        assert_eq!(
            s.on_task(&task(1, Running), false, true, t0),
            AfterEffect::None
        );
        assert_eq!(s.on_task(&task(1, Done), true, true, t0), AfterEffect::None);
        assert_eq!(
            s.tick(true, t0 + Duration::from_secs(120)),
            AfterEffect::None
        );
        assert_eq!(s.status(t0).action, AfterAction::Shutdown);
        assert_eq!(s.status(t0).countdown_secs, None);

        // Leaving full-screen starts a fresh 60s countdown.
        let t1 = t0 + Duration::from_secs(130);
        assert_eq!(s.tick(false, t1), AfterEffect::StartCountdown);
        assert_eq!(s.status(t1).countdown_secs, Some(60));

        // Re-entering full-screen cancels countdown and keeps armed.
        let t2 = t1 + Duration::from_secs(10);
        assert_eq!(s.tick(true, t2), AfterEffect::None);
        assert_eq!(s.status(t2).action, AfterAction::Shutdown);
        assert_eq!(s.status(t2).countdown_secs, None);

        // Past the old deadline while still full-screen: never fires.
        assert_eq!(
            s.tick(true, t1 + Duration::from_secs(120)),
            AfterEffect::None
        );
    }

    #[test]
    fn countdown_expiry_fires_exactly_once_and_resets_to_none() {
        let t0 = Instant::now();
        let mut s = AfterAllState::new();
        let mut ran = Vec::new();
        s.set(AfterAction::Shutdown);
        s.on_task(&task(1, Running), false, false, t0);
        assert_eq!(
            s.on_task(&task(1, Done), true, false, t0),
            AfterEffect::StartCountdown
        );
        assert_eq!(
            s.tick(false, t0 + Duration::from_secs(59)),
            AfterEffect::None
        );
        assert_eq!(
            s.status(t0 + Duration::from_secs(59)).countdown_secs,
            Some(1)
        );

        let effect = s.tick(false, t0 + Duration::from_secs(60));
        assert_eq!(effect, AfterEffect::Execute(AfterAction::Shutdown));
        if let AfterEffect::Execute(action) = effect {
            execute_with(action, |a| {
                ran.push(a);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(ran, vec![AfterAction::Shutdown]);
        assert_eq!(
            s.status(t0 + Duration::from_secs(60)).action,
            AfterAction::None
        );
        assert_eq!(s.status(t0 + Duration::from_secs(60)).countdown_secs, None);

        // Subsequent ticks and completions do not fire again.
        assert_eq!(
            s.on_task(&task(2, Done), true, false, t0 + Duration::from_secs(61)),
            AfterEffect::None
        );
        assert_eq!(
            s.tick(false, t0 + Duration::from_secs(180)),
            AfterEffect::None
        );
        assert_eq!(s.run_now(), AfterEffect::None);
        assert_eq!(ran.len(), 1);
    }

    #[test]
    fn run_now_fires_once_and_resets() {
        let now = Instant::now();
        let mut s = AfterAllState::new();
        let mut ran = Vec::new();
        s.set(AfterAction::Sleep);
        let first = s.run_now();
        assert_eq!(first, AfterEffect::Execute(AfterAction::Sleep));
        if let AfterEffect::Execute(a) = first {
            execute_with(a, |act| {
                ran.push(act);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(s.action(), AfterAction::None);
        assert_eq!(s.run_now(), AfterEffect::None);
        assert_eq!(
            s.tick(false, now + Duration::from_secs(120)),
            AfterEffect::None
        );
        assert_eq!(ran, vec![AfterAction::Sleep]);
    }
}
