use std::collections::HashMap;

use sluice_core::protocol::{QueuePriorityEntry, QueueTier};
use sluice_core::{TaskId, TaskState};

use crate::i18n::Lang;

pub type Priorities = HashMap<TaskId, QueueTier>;

pub fn project(entries: Vec<QueuePriorityEntry>) -> Priorities {
    entries
        .into_iter()
        .map(|entry| (entry.id, entry.tier))
        .collect()
}

pub fn tier(priorities: Option<&Priorities>, id: TaskId, state: &TaskState) -> Option<QueueTier> {
    if *state != TaskState::Queued {
        return None;
    }
    priorities?.get(&id).copied()
}

pub fn label(lang: Lang, key: &str) -> &'static str {
    match key {
        "priority.set_next" => lang.t("排到下一个", "Move to next"),
        "priority.restore_normal" => lang.t("恢复普通优先级", "Restore normal priority"),
        "priority.waiting_for_slot" => lang.t("优先 · 等待空位", "Priority · Waiting for a slot"),
        "priority.only_queued" => lang.t(
            "无法调整优先级：只能调整排队中的任务",
            "Couldn't change priority: only queued downloads can be moved",
        ),
        _ => unreachable!("unknown priority text key"),
    }
}

pub fn waiting_text(
    lang: Lang,
    state: &TaskState,
    tier: Option<QueueTier>,
) -> Option<&'static str> {
    (*state == TaskState::Queued && tier == Some(QueueTier::Priority))
        .then(|| label(lang, "priority.waiting_for_slot"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_requires_a_successful_projection_and_queued_state() {
        let id = TaskId(7);
        assert_eq!(tier(None, id, &TaskState::Queued), None);
        let priorities = project(vec![QueuePriorityEntry {
            id,
            tier: QueueTier::Priority,
        }]);
        assert_eq!(
            tier(Some(&priorities), id, &TaskState::Queued),
            Some(QueueTier::Priority)
        );
        assert_eq!(tier(Some(&priorities), id, &TaskState::Running), None);
        assert_eq!(tier(Some(&priorities), TaskId(8), &TaskState::Queued), None);
    }

    #[test]
    fn waiting_label_is_only_for_a_queued_priority_task() {
        assert_eq!(
            waiting_text(Lang::Zh, &TaskState::Queued, Some(QueueTier::Priority)),
            Some("优先 · 等待空位")
        );
        assert_eq!(
            waiting_text(Lang::En, &TaskState::Queued, Some(QueueTier::Normal)),
            None
        );
        assert_eq!(waiting_text(Lang::En, &TaskState::Queued, None), None);
        for state in [
            TaskState::AwaitingConfirm,
            TaskState::Paused,
            TaskState::Running,
            TaskState::Done,
        ] {
            assert_eq!(
                waiting_text(Lang::En, &state, Some(QueueTier::Priority)),
                None
            );
        }
    }
}
