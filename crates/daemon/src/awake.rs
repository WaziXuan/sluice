//! Keeps the computer awake while something downloads. The display may turn off.

use std::collections::HashSet;

use sluice_core::{TaskId, TaskView};

/// A download that waits for the network or for its turn needs no computer that is awake.
fn needs_the_computer(task: &TaskView) -> bool {
    task.state.is_active() && task.retry.is_none()
}

/// Follows the tasks and holds the power request while one of them is at work.
#[derive(Default)]
pub struct Awake {
    at_work: HashSet<TaskId>,
    /// Released when dropped.
    request: Option<request::Request>,
}

impl Awake {
    pub fn see(&mut self, task: &TaskView) {
        if needs_the_computer(task) {
            self.at_work.insert(task.id);
        } else {
            self.at_work.remove(&task.id);
        }
        self.apply();
    }

    pub fn forget(&mut self, id: TaskId) {
        self.at_work.remove(&id);
        self.apply();
    }

    /// The whole list at once, after events were lost.
    pub fn see_all(&mut self, tasks: &[TaskView]) {
        let at_work = tasks.iter().filter(|task| needs_the_computer(task));
        self.at_work = at_work.map(|task| task.id).collect();
        self.apply();
    }

    fn apply(&mut self) {
        if self.at_work.is_empty() {
            self.request = None;
        } else if self.request.is_none() {
            self.request = request::Request::new();
        }
    }
}

#[cfg(windows)]
mod request {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Power::{
        PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
    };
    use windows_sys::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
    };

    /// Windows does not go to sleep by itself while this exists.
    pub struct Request(HANDLE);

    // SAFETY: the handle belongs to the process, not to a thread, and is closed once.
    unsafe impl Send for Request {}

    impl Request {
        pub fn new() -> Option<Self> {
            // Shown by `powercfg /requests`.
            let mut reason: Vec<u16> = "Sluice is downloading\0".encode_utf16().collect();
            let context = REASON_CONTEXT {
                Version: 0,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 {
                    SimpleReasonString: reason.as_mut_ptr(),
                },
            };
            // SAFETY: `context` and its text outlive the call, which copies them.
            let handle = unsafe { PowerCreateRequest(&context) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return None;
            }
            let request = Self(handle);
            // SAFETY: a live power request handle.
            let set = unsafe { PowerSetRequest(request.0, PowerRequestSystemRequired) };
            (set != 0).then_some(request)
        }
    }

    impl Drop for Request {
        fn drop(&mut self) {
            // SAFETY: closing the only handle also ends the request.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(not(windows))]
mod request {
    pub struct Request;

    impl Request {
        pub fn new() -> Option<Self> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::{Error, ErrorKind};

    fn task(id: u64, state: &str, waits: bool) -> TaskView {
        let mut task = serde_json::json!({
            "id": id, "kind": "http", "url": "http://127.0.0.1/a", "dir": "", "file_name": "a",
            "state": state, "total": null, "done": 0, "bytes_per_sec": 0,
            "eta_secs": null, "connections": 1, "speed_limit": 0, "resumable": true,
            "pieces": [], "variants": [], "created_unix": 0, "finished_unix": null,
        });
        if waits {
            let error = Error::new(ErrorKind::Network, "gone");
            task["retry"] = serde_json::json!({ "at_unix": 1, "error": error });
        }
        serde_json::from_value(task).expect("task")
    }

    #[test]
    fn only_a_download_at_work_needs_the_computer() {
        for state in ["probing", "running", "merging"] {
            assert!(needs_the_computer(&task(1, state, false)), "{state}");
        }
        for state in ["queued", "paused", "awaiting_confirm", "done"] {
            assert!(!needs_the_computer(&task(1, state, false)), "{state}");
        }
        assert!(!needs_the_computer(&task(1, "queued", true)));
    }

    #[test]
    fn the_request_lives_as_long_as_the_last_download() {
        let mut awake = Awake::default();
        awake.see(&task(1, "running", false));
        awake.see(&task(2, "running", false));
        assert_eq!(awake.request.is_some(), cfg!(windows));
        awake.see(&task(1, "done", false));
        assert_eq!(awake.request.is_some(), cfg!(windows));
        awake.see(&task(2, "queued", true));
        assert!(awake.request.is_none());
        awake.see(&task(2, "running", false));
        awake.forget(TaskId(2));
        assert!(awake.request.is_none());
        awake.see(&task(3, "running", false));
        awake.see_all(&[task(4, "paused", false)]);
        assert!(awake.request.is_none());
    }
}
