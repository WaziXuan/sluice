//! What happens to a download when the network goes away: it waits in the queue and is
//! tried again by itself, without keeping a place from others.

use std::time::Duration;

use sluice_core::{Error, TaskId, TaskKind, TaskState, WaitingRetry};
use tokio::time::Instant;

use crate::actor::{Actor, Task, now_unix};
use crate::state::Transition;

const WAITS: [u64; 4] = [5, 15, 30, 60];
/// Without any progress for this long it fails after all.
const GIVE_UP: Duration = Duration::from_secs(12 * 3600);
/// The same when a server answers, but only that it is busy or broken.
const GIVE_UP_SERVER: Duration = Duration::from_secs(3600);
/// A download that cannot go on starts over each time, so it is not tried for hours.
const STARTS_OVER: usize = 5;

#[derive(Debug, Default)]
pub(crate) struct Retry {
    /// Waiting until then.
    pub(crate) due: Option<Instant>,
    tries: usize,
    since: Option<Instant>,
    done: u64,
}

impl Task {
    /// Ends the wait. True if there was one.
    pub(crate) fn stop_waiting(&mut self) -> bool {
        self.record.view.retry = None;
        self.retry.due.take().is_some()
    }
}

impl Actor {
    /// Puts a task that lost the network back into the queue for later. False when
    /// waiting will not help, so that it fails.
    pub(crate) fn retry_later(&mut self, id: TaskId, error: &Error) -> bool {
        if self.shutting_down || !(error.retryable() || error.server_trouble()) {
            return false;
        }
        let others_wait = self.tasks.values().any(|t| t.retry.due.is_some());
        let Some(task) = self.tasks.get_mut(&id) else {
            return false;
        };
        // A new link that never answered is more likely wrong than offline, unless
        // others are waiting for the network as well.
        let worked = task.record.probe.is_some() || task.restored || others_wait;
        if !worked || task.removing.is_some() || !task.state().is_active() {
            return false;
        }
        let now = Instant::now();
        let view = &task.record.view;
        let goes_on = view.resumable || view.kind == TaskKind::Hls || view.done == 0;
        if goes_on && view.done > task.retry.done {
            task.retry = Retry::default();
        }
        task.retry.done = view.done;
        let since = *task.retry.since.get_or_insert(now);
        let give_up = if error.server_trouble() {
            GIVE_UP_SERVER
        } else {
            GIVE_UP
        };
        if now - since > give_up || (!goes_on && task.retry.tries >= STARTS_OVER) {
            task.retry = Retry::default();
            return false;
        }
        let wait = WAITS[task.retry.tries.min(WAITS.len() - 1)];
        task.retry.tries += 1;
        if self.apply_transition(id, Transition::Wait).is_err() {
            return false;
        }
        if let Some(task) = self.tasks.get_mut(&id) {
            task.retry.due = Some(now + Duration::from_secs(wait));
            let view = &mut task.record.view;
            view.pieces.clear();
            view.retry = Some(WaitingRetry {
                at_unix: now_unix() + wait,
                error: error.clone(),
            });
        }
        self.force_view(id);
        self.persist(id);
        true
    }

    /// Lets the tasks go on whose wait is over, or all that wait.
    pub(crate) fn end_waits(&mut self, all: bool) {
        let now = Instant::now();
        let ready: Vec<TaskId> = self
            .tasks
            .values_mut()
            .filter(|t| t.retry.due.is_some_and(|due| all || due <= now))
            .map(|t| {
                t.stop_waiting();
                t.id
            })
            .collect();
        for id in &ready {
            self.force_view(*id);
        }
        if !ready.is_empty() {
            self.dispatch();
        }
    }

    /// "Try now". False when the task is not waiting.
    pub(crate) fn try_now(&mut self, id: TaskId) -> bool {
        let waited = self
            .tasks
            .get_mut(&id)
            .is_some_and(|t| *t.state() == TaskState::Queued && t.stop_waiting());
        if waited {
            self.force_view(id);
            self.persist(id);
            self.dispatch();
        }
        waited
    }
}
