//! What happens to each task, one line per change, for the log. Of a link only the host
//! is named, and of an error only its kind: messages and file names stay out.

use std::collections::HashMap;

use sluice_core::{Error, TaskId, TaskState, TaskView};

#[derive(Default)]
pub struct Journal {
    last: HashMap<TaskId, String>,
}

impl Journal {
    /// A task from an earlier run is not news.
    pub fn known(&mut self, task: &TaskView) {
        self.last.insert(task.id, describe(task));
    }

    /// The line for `task`, unless it is still in the same state.
    pub fn line(&mut self, task: &TaskView) -> Option<String> {
        let now = describe(task);
        let before = self.last.insert(task.id, now.clone());
        match before {
            Some(before) if before == now => None,
            Some(_) => Some(format!("task {}: {now}", task.id)),
            None => Some(format!(
                "task {}: new, {:?} from {}, {now}",
                task.id,
                task.kind,
                host(&task.url)
            )),
        }
    }

    pub fn removed(&mut self, id: TaskId) -> String {
        self.last.remove(&id);
        format!("task {id}: removed")
    }
}

fn describe(task: &TaskView) -> String {
    if let Some(wait) = &task.retry {
        return format!("waits to try again, {}", kind(&wait.error));
    }
    match &task.state {
        TaskState::AwaitingConfirm => "waits for the user".into(),
        TaskState::Queued => "queued".into(),
        TaskState::Probing => "looking at the link".into(),
        TaskState::Running => "running".into(),
        TaskState::Merging => "joining".into(),
        TaskState::Paused => "paused".into(),
        TaskState::Done => format!("done, {} bytes", task.done),
        TaskState::Failed { error } => format!("failed, {}", kind(error)),
    }
}

fn kind(error: &Error) -> String {
    match error.status {
        Some(status) => format!("{:?} {status}", error.kind),
        None => format!("{:?}", error.kind),
    }
}

fn host(url: &str) -> String {
    let url = reqwest::Url::parse(url).ok();
    let host = url.as_ref().and_then(reqwest::Url::host_str);
    host.unwrap_or("an unknown host").to_owned()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use sluice_core::ErrorKind;

    /// A task as others see it, for the tests of this program.
    pub fn task(id: u64, state: TaskState) -> TaskView {
        let mut task: TaskView = serde_json::from_value(serde_json::json!({
            "id": id, "kind": "http", "url": "https://host.test/private/name.zip",
            "dir": "", "file_name": "name.zip", "state": "queued", "total": null, "done": 0,
            "bytes_per_sec": 0, "eta_secs": null, "connections": 1, "speed_limit": 0,
            "resumable": true, "created_unix": 0, "finished_unix": null,
        }))
        .expect("task");
        task.state = state;
        task
    }

    pub fn waiting(id: u64) -> TaskView {
        let mut task = task(id, TaskState::Queued);
        let error = Error::new(ErrorKind::HttpStatus, "secret words").with_status(503);
        task.retry = Some(sluice_core::WaitingRetry { at_unix: 1, error });
        task
    }

    #[test]
    fn each_change_is_one_line_without_names() {
        let mut journal = Journal::default();
        let running = task(1, TaskState::Running);
        let failed = TaskState::Failed {
            error: Error::new(ErrorKind::DiskFull, "secret words"),
        };
        let lines: Vec<_> = [
            task(1, TaskState::Queued),
            running.clone(),
            TaskView {
                done: 5,
                ..running.clone()
            },
            waiting(1),
            waiting(1),
            running,
            task(1, failed),
        ]
        .iter()
        .filter_map(|task| journal.line(task))
        .collect();
        assert_eq!(
            lines,
            [
                "task 1: new, Http from host.test, queued",
                "task 1: running",
                "task 1: waits to try again, HttpStatus 503",
                "task 1: running",
                "task 1: failed, DiskFull",
            ]
        );
        assert_eq!(journal.removed(TaskId(1)), "task 1: removed");
    }

    #[test]
    fn tasks_from_an_earlier_run_are_not_news() {
        let mut journal = Journal::default();
        journal.known(&task(1, TaskState::Paused));
        assert_eq!(journal.line(&task(1, TaskState::Paused)), None);
        let line = journal.line(&task(1, TaskState::Queued));
        assert_eq!(line.as_deref(), Some("task 1: queued"));
    }
}
