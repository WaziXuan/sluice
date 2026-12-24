//! Pure task state machine (docs/DESIGN.md section 5).
//!
//! Every transition the manager performs on a task's state goes through
//! [`apply`], so the allowed moves live in one table that can be tested alone.

use sluice_core::{Error, ErrorKind, Result, TaskState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Transition {
    /// The user confirmed a captured task.
    Confirm,
    /// A queued task takes an active slot and starts probing.
    Start,
    /// Probing finished; the engine starts running.
    Probed,
    /// HLS engine started joining pieces.
    Merge,
    /// The engine finished the file.
    Complete,
    /// The user paused the task.
    Pause,
    /// The user asked to continue (from Paused or Failed).
    Resume,
    /// A paused or failed task got a new link that matches the old file.
    Relink,
    /// The network went away; tried again later.
    Wait,
    /// Probing or running failed.
    Fail { error: Error },
}

/// Returns the next state, or `None` when the move is not allowed.
pub(crate) fn next_state(current: &TaskState, transition: &Transition) -> Option<TaskState> {
    use TaskState::*;
    use Transition::*;
    let next = match (current, transition) {
        (AwaitingConfirm, Confirm) => Queued,
        (Queued, Start) => Probing,
        (Probing, Probed) => Running,
        (Running, Merge) => Merging,
        (Running | Merging, Complete) => Done,
        (Queued | Probing | Running | Merging, Pause) => Paused,
        (Paused | Failed { .. }, Resume) => Queued,
        (Paused | Failed { .. }, Relink) => Queued,
        (Probing | Running | Merging, Wait) => Queued,
        (Probing | Running | Merging, Fail { error }) => Failed {
            error: error.clone(),
        },
        _ => return None,
    };
    Some(next)
}

/// Like [`next_state`], with a user-facing error when the move is refused.
pub(crate) fn apply(current: &TaskState, transition: &Transition) -> Result<TaskState> {
    next_state(current, transition)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, denied_message(current, transition)))
}

fn denied_message(current: &TaskState, transition: &Transition) -> String {
    use TaskState::*;
    use Transition::*;
    let reason = match (current, transition) {
        (Done, Resume | Pause) => "任务已经完成",
        (Queued, Resume) => "任务已经在队列中",
        (Paused, Pause) => "任务已经暂停",
        (Running | Merging | Probing, Resume) => "任务正在运行",
        (AwaitingConfirm, _) => "任务正在等待确认",
        (_, Relink) => "只有暂停或失败的任务可以更换链接",
        (_, Confirm) => "任务不在等待确认状态",
        (s, Pause) if s.is_finished() => "任务已经结束",
        _ => "当前状态不允许这个操作",
    };
    format!("无法执行操作：{reason}")
}

/// State a stored task gets when the process starts (or stops cleanly):
/// tasks that were active go back to the queue, everything else stays.
pub(crate) fn recovered_state(state: &TaskState) -> TaskState {
    if state.is_active() {
        TaskState::Queued
    } else {
        state.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states() -> Vec<TaskState> {
        vec![
            TaskState::AwaitingConfirm,
            TaskState::Queued,
            TaskState::Probing,
            TaskState::Running,
            TaskState::Merging,
            TaskState::Paused,
            TaskState::Done,
            TaskState::Failed {
                error: Error::new(ErrorKind::Network, "boom"),
            },
        ]
    }

    fn transitions() -> Vec<Transition> {
        vec![
            Transition::Confirm,
            Transition::Start,
            Transition::Probed,
            Transition::Merge,
            Transition::Complete,
            Transition::Pause,
            Transition::Resume,
            Transition::Relink,
            Transition::Wait,
            Transition::Fail {
                error: Error::new(ErrorKind::Internal, "fail"),
            },
        ]
    }

    fn expected(current: &TaskState, transition: &Transition) -> Option<TaskState> {
        use TaskState::*;
        use Transition::*;
        Some(match (current, transition) {
            (AwaitingConfirm, Confirm) => Queued,
            (Queued, Start) => Probing,
            (Probing, Probed) => Running,
            (Running, Merge) => Merging,
            (Running | Merging, Complete) => Done,
            (Queued | Probing | Running | Merging, Pause) => Paused,
            (Paused | Failed { .. }, Resume) => Queued,
            (Paused | Failed { .. }, Relink) => Queued,
            (Probing | Running | Merging, Wait) => Queued,
            (Probing | Running | Merging, Fail { error }) => Failed {
                error: error.clone(),
            },
            _ => return None,
        })
    }

    #[test]
    fn transition_table_is_exact() {
        let mut allowed = 0;
        for state in states() {
            for transition in transitions() {
                let got = next_state(&state, &transition);
                let want = expected(&state, &transition);
                assert_eq!(
                    got, want,
                    "state {state:?} + {transition:?} should be {want:?}, got {got:?}"
                );
                if want.is_some() {
                    allowed += 1;
                }
            }
        }
        assert_eq!(allowed, 20, "the table size changed");
    }

    #[test]
    fn done_task_cannot_resume_or_relink() {
        for transition in [
            Transition::Resume,
            Transition::Relink,
            Transition::Pause,
            Transition::Start,
            Transition::Confirm,
        ] {
            let err = apply(&TaskState::Done, &transition).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidInput);
            assert!(err.message.starts_with("无法"), "{}", err.message);
        }
        let err = apply(&TaskState::Done, &Transition::Resume).unwrap_err();
        assert!(err.message.contains("已经完成"), "{}", err.message);
    }

    #[test]
    fn denied_moves_report_invalid_input() {
        let denied = [
            (
                TaskState::AwaitingConfirm,
                Transition::Start,
                "等待确认",
                TaskState::Queued,
            ),
            (
                TaskState::AwaitingConfirm,
                Transition::Resume,
                "等待确认",
                TaskState::Paused,
            ),
            (
                TaskState::Paused,
                Transition::Pause,
                "已经暂停",
                TaskState::Paused,
            ),
            (
                TaskState::Running,
                Transition::Resume,
                "正在运行",
                TaskState::Running,
            ),
            (
                TaskState::Queued,
                Transition::Resume,
                "队列中",
                TaskState::Queued,
            ),
            (
                TaskState::Queued,
                Transition::Relink,
                "失败的任务",
                TaskState::Queued,
            ),
            (
                TaskState::Done,
                Transition::Relink,
                "失败的任务",
                TaskState::Done,
            ),
            (
                TaskState::Running,
                Transition::Confirm,
                "等待确认",
                TaskState::Running,
            ),
        ];
        for (state, transition, needle, _) in denied {
            let err = apply(&state, &transition).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidInput);
            assert!(err.message.starts_with("无法"), "{}", err.message);
            assert!(err.message.contains(needle), "{}", err.message);
        }
    }

    #[test]
    fn recovery_maps_only_active_states_to_queued() {
        let table = [
            (TaskState::AwaitingConfirm, TaskState::AwaitingConfirm),
            (TaskState::Queued, TaskState::Queued),
            (TaskState::Probing, TaskState::Queued),
            (TaskState::Running, TaskState::Queued),
            (TaskState::Merging, TaskState::Queued),
            (TaskState::Paused, TaskState::Paused),
            (TaskState::Done, TaskState::Done),
            (
                TaskState::Failed {
                    error: Error::new(ErrorKind::LinkExpired, "expired"),
                },
                TaskState::Failed {
                    error: Error::new(ErrorKind::LinkExpired, "expired"),
                },
            ),
        ];
        for (before, after) in table {
            assert_eq!(recovered_state(&before), after, "{before:?}");
        }
    }
}
