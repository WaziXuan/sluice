//! Deciding whether a notification or a window may pop up.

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
    match said_by_a_test() {
        Some(said) => said.split(' ').next()?.parse().ok(),
        None => foreground_state(),
    }
}

/// `<state>`, `<state> browser`, or `@<file>` that holds one of these.
fn said_by_a_test() -> Option<String> {
    let said = std::env::var("SLUICE_DESKTOP_STATE").ok()?;
    match said.strip_prefix('@') {
        Some(file) => Some(std::fs::read_to_string(file).unwrap_or_default()),
        None => Some(said),
    }
}

/// What the user is doing, as far as a question must know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desktop {
    pub state: Option<i32>,
    /// A browser is in front.
    pub browser: bool,
}

impl Desktop {
    pub fn now() -> Self {
        let state = desktop_state();
        let browser = match said_by_a_test() {
            Some(said) => said.ends_with("browser"),
            None => foreground_program().is_some_and(|name| is_browser(&name)),
        };
        Self { state, browser }
    }

    /// Whether a question may open. Unlike a notification it is something the user began,
    /// so only a full screen or an empty chair holds it.
    pub fn may_ask(&self, just_clicked: bool) -> bool {
        match self.state {
            Some(QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN) => just_clicked && self.browser,
            Some(QUNS_NOT_PRESENT | QUNS_PRESENTATION_MODE) => false,
            _ => true,
        }
    }
}

fn is_browser(program: &str) -> bool {
    const BROWSERS: [&str; 10] = [
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "chromium.exe",
        "arc.exe",
        "360chrome.exe",
        "qqbrowser.exe",
    ];
    BROWSERS
        .iter()
        .any(|name| program.eq_ignore_ascii_case(name))
}

/// File name of the program whose window is in front.
#[cfg(windows)]
fn foreground_program() -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let mut pid = 0;
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: the out pointers are valid for each call, `len` is the size of `path`, and the
    // handle is closed once.
    let ok = unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok
    };
    let path = String::from_utf16_lossy(path.get(..len as usize)?);
    (ok != 0).then(|| path.rsplit('\\').next().unwrap_or_default().to_owned())
}

#[cfg(not(windows))]
fn foreground_program() -> Option<String> {
    None
}

/// Whether something may come up now. `state` is `None` when Windows could not tell; then
/// it does.
pub fn may_announce(state: Option<i32>) -> bool {
    !state.is_some_and(suppress_for_state)
}

/// True when a full-screen game, film or presentation owns the desktop: post-download
/// sleep/shutdown waits until it ends. Lock screen and quiet hours do not block it.
pub fn full_screen_busy(state: Option<i32>) -> bool {
    matches!(
        state,
        Some(QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
    )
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
    fn a_question_waits_for_a_game_but_not_for_a_click_in_the_browser() {
        let may = |state, browser, clicked| Desktop { state, browser }.may_ask(clicked);
        for state in [2, 3] {
            assert!(!may(Some(state), false, true), "game {state}");
            assert!(may(Some(state), true, true), "click {state}");
            assert!(!may(Some(state), true, false), "film {state}");
        }
        for state in [1, 4] {
            assert!(!may(Some(state), true, true), "state {state}");
        }
        for state in [Some(5), Some(6), Some(7), None] {
            assert!(may(state, false, false), "state {state:?}");
        }
        assert!(is_browser("Chrome.exe") && !is_browser("game.exe"));
    }

    #[test]
    fn a_desktop_that_nobody_knows_counts_as_free() {
        assert!(!may_announce(Some(3)));
        assert!(may_announce(Some(5)));
        assert!(may_announce(None));
    }

    #[test]
    fn full_screen_busy_blocks_only_games_films_and_presentations() {
        for state in [2, 3, 4] {
            assert!(full_screen_busy(Some(state)), "state {state}");
        }
        for state in [1, 5, 6, 7, 0] {
            assert!(!full_screen_busy(Some(state)), "state {state}");
        }
        assert!(!full_screen_busy(None));
    }
}
