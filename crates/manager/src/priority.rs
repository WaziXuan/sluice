//! Queue admission policy. Display sorting and persistence live outside this module.

use sluice_core::{TaskId, TaskState};

const PRIORITY_BURST: u8 = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QueuePriority {
    #[default]
    Normal,
    Priority,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueIntent {
    pub task: TaskId,
    pub priority: QueuePriority,
    /// Original creation key. Changing tier does not assign a new sequence.
    pub sequence: (u64, u64),
    pub temporary_yield: Option<TemporaryYield>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemporaryYield {
    pub owner: TaskId,
    pub reason: YieldReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YieldReason {
    MakeRoomForPriority,
    WaitsForNetwork,
}

#[derive(Debug, Default)]
pub struct QueueSchedule {
    normal_waiter: Option<TaskId>,
    priority_starts: u8,
}

impl QueueSchedule {
    /// End this task's wait even if a slot does not free before it queues again.
    pub fn forget_waiter(&mut self, id: TaskId) {
        if self.normal_waiter == Some(id) {
            *self = Self::default();
        }
    }

    /// Selects and records one admission. The caller must reserve the slot
    /// before calling again. Even an admission that fails to launch is charged.
    pub fn admit(
        &mut self,
        busy: usize,
        max_active: usize,
        shutting_down: bool,
        queued: impl IntoIterator<Item = QueueIntent>,
    ) -> Option<TaskId> {
        if shutting_down || busy >= max_active {
            return None;
        }
        let mut normal: Option<QueueIntent> = None;
        let mut priority: Option<QueueIntent> = None;
        for intent in queued {
            if intent.temporary_yield.is_some() {
                continue;
            }
            let oldest = match intent.priority {
                QueuePriority::Normal => &mut normal,
                QueuePriority::Priority => &mut priority,
            };
            if oldest.is_none_or(|current| intent.sequence < current.sequence) {
                *oldest = Some(intent);
            }
        }

        let waiter = normal.map(|intent| intent.task);
        if self.normal_waiter != waiter {
            self.normal_waiter = waiter;
            self.priority_starts = 0;
        }
        if let Some(preferred) = priority
            && (waiter.is_none() || self.priority_starts < PRIORITY_BURST)
        {
            if waiter.is_some() {
                self.priority_starts += 1;
            }
            return Some(preferred.task);
        }
        *self = Self::default();
        waiter
    }
}

impl crate::actor::Actor {
    pub(crate) fn queue_priorities(&self) -> Vec<(TaskId, QueuePriority)> {
        if self.shutting_down {
            return Vec::new();
        }
        self.order
            .iter()
            .filter_map(|id| self.tasks.get(id)?.queue_intent())
            .map(|intent| (intent.task, intent.priority))
            .collect()
    }

    pub(crate) fn clear_queue_preference(&mut self, id: TaskId) {
        if let Some(task) = self.tasks.get_mut(&id) {
            task.queue_priority = QueuePriority::Normal;
        }
        self.queue_schedule.forget_waiter(id);
    }

    pub(crate) fn set_queue_priority(
        &mut self,
        ids: Vec<TaskId>,
        prioritized: bool,
    ) -> sluice_core::Result<usize> {
        if self.shutting_down {
            return Err(sluice_core::Error::new(
                sluice_core::ErrorKind::InvalidInput,
                "无法更改优先级：后台正在退出",
            ));
        }
        let tier = if prioritized {
            QueuePriority::Priority
        } else {
            QueuePriority::Normal
        };
        let mut changed = 0;
        for id in ids {
            if let Some(task) = self.tasks.get_mut(&id)
                && task.queue_eligible()
                && task.queue_priority != tier
            {
                let previous = task.queue_priority;
                task.queue_priority = tier;
                if let Err(error) = self.persist_task_checked(&self.tasks[&id]) {
                    if let Some(task) = self.tasks.get_mut(&id) {
                        task.queue_priority = previous;
                    }
                    return Err(error);
                }
                self.queue_schedule.forget_waiter(id);
                changed += 1;
            }
        }
        if changed > 0 {
            self.dispatch();
        }
        Ok(changed)
    }
}

impl crate::actor::Task {
    pub(crate) fn queue_eligible(&self) -> bool {
        *self.state() == TaskState::Queued
            && self.probe_slot.is_none()
            && self.run_slot.is_none()
            && self.removing.is_none()
    }

    pub(crate) fn queue_intent(&self) -> Option<QueueIntent> {
        self.queue_eligible().then_some(QueueIntent {
            task: self.id,
            priority: self.queue_priority,
            sequence: (self.record.view.created_unix, self.id.0),
            temporary_yield: self.retry.due.map(|_| TemporaryYield {
                owner: self.id,
                reason: YieldReason::WaitsForNetwork,
            }),
        })
    }
}

#[cfg(test)]
#[path = "priority_tests.rs"]
mod tests;
