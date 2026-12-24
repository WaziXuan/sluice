//! When the "start this download?" windows open: not over a full-screen game, and one
//! after another when several wait. A question is held back, never dropped.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sluice_core::TaskId;

use crate::notify::Desktop;

/// So soon after a click the user expects the question, also in a full-screen browser.
const JUST_CLICKED: Duration = Duration::from_secs(5);

struct Question {
    id: TaskId,
    /// `None`: it waited since before Sluice started.
    since: Option<Instant>,
}

#[derive(Default)]
pub struct Questions {
    waiting: VecDeque<Question>,
    /// Has the turn: the next one from the queue comes when this one is answered or closed.
    asked: Option<TaskId>,
}

impl Questions {
    pub fn add(&mut self, id: TaskId, since: Option<Instant>) {
        self.waiting.push_back(Question { id, since });
    }

    /// The task is confirmed, removed or gone on by itself.
    pub fn answered(&mut self, id: TaskId) {
        self.waiting.retain(|question| question.id != id);
        if self.asked == Some(id) {
            self.asked = None;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// The question to open now, if any.
    pub fn next(
        &mut self,
        desktop: &Desktop,
        now: Instant,
        is_open: impl Fn(TaskId) -> bool,
    ) -> Option<TaskId> {
        let fresh = |question: &Question| {
            let age = question
                .since
                .map(|since| now.saturating_duration_since(since));
            age.is_some_and(|age| age < JUST_CLICKED)
        };
        if desktop.may_ask(true)
            && let Some(at) = self.waiting.iter().position(fresh)
        {
            return self.waiting.remove(at).map(|question| question.id);
        }
        if self.asked.is_some_and(is_open) || !desktop.may_ask(false) {
            return None;
        }
        self.asked = self.waiting.pop_front().map(|question| question.id);
        self.asked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREE: Desktop = Desktop {
        state: Some(5),
        browser: false,
    };
    const GAME: Desktop = Desktop {
        state: Some(3),
        browser: false,
    };
    const FULL_SCREEN_BROWSER: Desktop = Desktop {
        state: Some(2),
        browser: true,
    };

    #[test]
    fn a_game_holds_the_questions_and_they_come_one_by_one_afterwards() {
        let mut questions = Questions::default();
        let start = Instant::now();
        questions.add(TaskId(1), Some(start));
        questions.add(TaskId(2), Some(start));
        questions.add(TaskId(3), Some(start));
        assert_eq!(questions.next(&GAME, start, |_| false), None);
        let later = start + Duration::from_secs(600);
        // In the browser again, but for a film: nobody clicked.
        assert_eq!(questions.next(&FULL_SCREEN_BROWSER, later, |_| false), None);
        assert_eq!(questions.next(&FREE, later, |_| false), Some(TaskId(1)));
        assert_eq!(questions.next(&FREE, later, |_| true), None);
        // Answered: its window stays and shows the progress.
        questions.answered(TaskId(1));
        assert_eq!(questions.next(&FREE, later, |_| true), Some(TaskId(2)));
        // Closed without an answer.
        assert_eq!(questions.next(&FREE, later, |_| false), Some(TaskId(3)));
        assert!(questions.is_empty());
    }

    #[test]
    fn a_click_is_answered_at_once() {
        let mut questions = Questions::default();
        let now = Instant::now();
        questions.add(TaskId(1), None);
        questions.add(TaskId(2), None);
        assert_eq!(questions.next(&FREE, now, |_| true), Some(TaskId(1)));
        questions.add(TaskId(3), Some(now));
        assert_eq!(questions.next(&FREE, now, |_| true), Some(TaskId(3)));
        assert_eq!(questions.next(&FREE, now, |_| true), None);
        questions.add(TaskId(4), Some(now));
        let asked = questions.next(&FULL_SCREEN_BROWSER, now, |_| true);
        assert_eq!(asked, Some(TaskId(4)));
    }

    #[test]
    fn what_was_answered_elsewhere_is_not_asked() {
        let mut questions = Questions::default();
        questions.add(TaskId(1), None);
        questions.answered(TaskId(1));
        assert_eq!(questions.next(&FREE, Instant::now(), |_| false), None);
    }
}
