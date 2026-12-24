//! Pausing and resuming all tasks, for the command line and the MCP tools.

use serde::Serialize;
use sluice_core::protocol::Command;
use sluice_core::{TaskId, TaskState, TaskView};

/// What came of a change to all tasks.
#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    pub changed: Vec<TaskId>,
    /// Refused, for example because the task had just ended.
    pub failed: Vec<TaskId>,
}

impl Outcome {
    pub fn note(&mut self, id: TaskId, worked: bool) {
        if worked {
            self.changed.push(id);
        } else {
            self.failed.push(id);
        }
    }
}

/// The tasks to pause. Waiting ones come first: pausing a running one would
/// otherwise start the next in line.
pub fn to_pause(tasks: &[TaskView]) -> Vec<(TaskId, Command)> {
    let fits = |t: &&TaskView| t.state == TaskState::Queued || t.state.is_active();
    let mut ids: Vec<_> = tasks
        .iter()
        .filter(fits)
        .map(|t| (t.state.is_active(), t.id))
        .collect();
    ids.sort_by_key(|(active, id)| (*active, id.0));
    ids.into_iter()
        .map(|(_, id)| (id, Command::Pause { id }))
        .collect()
}

/// The tasks to resume, also those that wait for the network.
pub fn to_resume(tasks: &[TaskView]) -> Vec<(TaskId, Command)> {
    let fits = |t: &&TaskView| {
        t.retry.is_some() || matches!(t.state, TaskState::Paused | TaskState::Failed { .. })
    };
    let mut ids: Vec<_> = tasks.iter().filter(fits).map(|t| t.id).collect();
    ids.sort_by_key(|id| id.0);
    ids.into_iter()
        .map(|id| (id, Command::Resume { id }))
        .collect()
}
