//! Deciding whether a completion notification may pop up.

/// `SHQueryUserNotificationState` values, kept numeric so the logic can be
/// tested without Windows.
const QUNS_NOT_PRESENT: i32 = 1;
const QUNS_BUSY: i32 = 2;
const QUNS_RUNNING_D3D_FULL_SCREEN: i32 = 3;
const QUNS_PRESENTATION_MODE: i32 = 4;
const QUNS_QUIET_TIME: i32 = 6;

/// True when a full-screen program, presentation or lock screen owns the
/// desktop, or when the user asked for quiet hours: no balloon then.
pub fn suppress_for_state(state: i32) -> bool {
    matches!(
        state,
        QUNS_NOT_PRESENT
            | QUNS_BUSY
            | QUNS_RUNNING_D3D_FULL_SCREEN
            | QUNS_PRESENTATION_MODE
            | QUNS_QUIET_TIME
    )
}

/// `foreground_state`, unless a test says what the desktop is doing: whoever runs the
/// tests may have a game open.
pub fn desktop_state() -> Option<i32> {
    match std::env::var("SLUICE_DESKTOP_STATE") {
        Ok(state) => state.parse().ok(),
        Err(_) => foreground_state(),
    }
}

/// Whether a "download finished" notification should be shown.
/// `state` is `None` when Windows could not tell; then we show it.
pub fn should_notify(no_tray: bool, notify_done: bool, state: Option<i32>) -> bool {
    if no_tray || !notify_done {
        return false;
    }
    match state {
        Some(state) => !suppress_for_state(state),
        None => true,
    }
}

/// Current `SHQueryUserNotificationState`; `None` when the call fails.
#[cfg(windows)]
pub fn foreground_state() -> Option<i32> {
    let mut state: windows_sys::Win32::UI::Shell::QUERY_USER_NOTIFICATION_STATE = 0;
    // SAFETY: `state` is a valid out pointer for the duration of the call.
    let hr = unsafe { windows_sys::Win32::UI::Shell::SHQueryUserNotificationState(&mut state) };
    (hr >= 0).then_some(state)
}

#[cfg(not(windows))]
pub fn foreground_state() -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_screen_states_suppress_notifications() {
        for state in [1, 2, 3, 4, 6] {
            assert!(suppress_for_state(state), "state {state}");
        }
        // QUNS_ACCEPTS_NOTIFICATIONS (5) and QUNS_APP (7) allow balloons.
        for state in [5, 7, 0] {
            assert!(!suppress_for_state(state), "state {state}");
        }
    }

    #[test]
    fn tray_and_setting_gates() {
        assert!(!should_notify(true, true, Some(5)));
        assert!(!should_notify(false, false, Some(5)));
        assert!(!should_notify(false, true, Some(3)));
        assert!(should_notify(false, true, Some(5)));
        assert!(should_notify(false, true, None));
    }
}
