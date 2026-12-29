//! What there is to announce, and what waits until the desktop is free again: a game, a
//! film, a presentation or a locked screen holds it back. Afterwards it comes as one
//! notification.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sluice_core::TaskId;

use crate::words::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Finished,
    Failed,
    /// Could not even begin; there is no task.
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub id: Option<TaskId>,
    pub outcome: Outcome,
    pub title: &'static str,
    pub body: String,
    /// The name alone, for a list of several.
    pub name: String,
    /// The user wants the finished window for this one.
    pub window: bool,
}

/// What finally comes up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Say {
    Window(TaskId),
    Text {
        title: String,
        body: String,
        focus: Option<TaskId>,
    },
}

/// How many names a notification has room for.
const NAMES: usize = 3;

fn compose(held: Vec<Notice>) -> Option<Say> {
    if held.len() < 2 {
        let one = held.into_iter().next()?;
        return Some(match one.id {
            Some(id) if one.window => Say::Window(id),
            _ => Say::Text {
                title: one.title.into(),
                body: one.body,
                focus: one.id,
            },
        });
    }
    let finished = held.iter().filter(|n| n.outcome == Outcome::Finished);
    let (done, failed) = (finished.clone().count(), held.len() - finished.count());
    let title = match (done, failed) {
        (_, 0) => t("{done} 个下载已完成", "{done} downloads complete"),
        (0, _) => t("{failed} 个下载失败", "{failed} downloads failed"),
        _ => t(
            "{done} 个已完成，{failed} 个失败",
            "{done} complete, {failed} failed",
        ),
    };
    let title = title
        .replace("{done}", &done.to_string())
        .replace("{failed}", &failed.to_string());
    // What went wrong matters more, and the newest is what one remembers.
    let mut names: Vec<_> = held.iter().rev().filter(|n| !n.name.is_empty()).collect();
    names.sort_by_key(|n| n.outcome == Outcome::Finished);
    let mut lines: Vec<String> = names.iter().take(NAMES).map(|n| n.name.clone()).collect();
    if held.len() > lines.len() && !lines.is_empty() {
        let more = (held.len() - lines.len()).to_string();
        lines.push(t("还有 {n} 个", "and {n} more").replace("{n}", &more));
    }
    if lines.is_empty() {
        lines.push(t("打开 Sluice 查看", "Open Sluice for details").into());
    }
    let focus = names
        .first()
        .and_then(|n| n.id)
        .or_else(|| held.last().and_then(|n| n.id));
    Some(Say::Text {
        title,
        body: lines.join("\n"),
        focus,
    })
}

struct Inner {
    held: Mutex<Vec<Notice>>,
    /// Whether something may come up now. Asked on a thread that may wait.
    free: Box<dyn Fn() -> bool + Send + Sync>,
    say: Box<dyn Fn(Say) + Send + Sync>,
    look_again: Duration,
}

#[derive(Clone)]
pub struct Notices(Arc<Inner>);

impl Notices {
    pub fn new(
        look_again: Duration,
        free: impl Fn() -> bool + Send + Sync + 'static,
        say: impl Fn(Say) + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Inner {
            held: Mutex::default(),
            free: Box::new(free),
            say: Box::new(say),
            look_again,
        }))
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Notice>> {
        self.0.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn say(&self, held: Vec<Notice>) {
        if let Some(say) = compose(held) {
            (self.0.say)(say);
        }
    }

    async fn free(&self) -> bool {
        let inner = Arc::clone(&self.0);
        // Rather once too often than never.
        tokio::task::spawn_blocking(move || (inner.free)())
            .await
            .unwrap_or(true)
    }

    /// Announces it now or as soon as the desktop is free. `false`: it has to wait.
    pub async fn add(&self, notice: Notice) -> bool {
        let free = self.free().await;
        {
            let mut held = self.held();
            if free && held.is_empty() {
                drop(held);
                self.say(vec![notice]);
                return true;
            }
            // Only the last thing that happened to a download counts.
            held.retain(|n| n.id.is_none() || n.id != notice.id);
            held.push(notice);
            if held.len() > 1 {
                // Somebody looks already.
                return false;
            }
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(this.0.look_again).await;
                if this.held().is_empty() {
                    return;
                }
                if this.free().await {
                    let held = std::mem::take(&mut *this.held());
                    this.say(held);
                    return;
                }
            }
        });
        false
    }

    /// Removed, or under way again: nothing to announce any more.
    pub fn forget(&self, id: TaskId) {
        self.held().retain(|n| n.id != Some(id));
    }

    /// The user does not want to hear about finished downloads any more.
    pub fn forget_downloads(&self) {
        self.held().retain(|n| n.id.is_none());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn notice(id: u64, outcome: Outcome, name: &str) -> Notice {
        Notice {
            id: Some(TaskId(id)),
            outcome,
            title: "one",
            body: format!("body of {name}"),
            name: name.into(),
            window: false,
        }
    }

    struct Desk {
        free: Arc<AtomicBool>,
        said: Arc<Mutex<Vec<Say>>>,
        notices: Notices,
    }

    fn desk() -> Desk {
        let (free, said) = (Arc::new(AtomicBool::new(false)), Arc::default());
        let (f, s): (_, Arc<Mutex<Vec<Say>>>) = (Arc::clone(&free), Arc::clone(&said));
        let notices = Notices::new(
            Duration::from_millis(20),
            move || f.load(Ordering::SeqCst),
            move |say| s.lock().unwrap().push(say),
        );
        Desk {
            free,
            said,
            notices,
        }
    }

    impl Desk {
        async fn freed(&self) -> Vec<Say> {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(self.said.lock().unwrap().is_empty(), "said over the game");
            self.free.store(true, Ordering::SeqCst);
            for _ in 0..200 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                if !self.said.lock().unwrap().is_empty() {
                    break;
                }
            }
            // Anything said twice would come now.
            tokio::time::sleep(Duration::from_millis(100)).await;
            self.said.lock().unwrap().clone()
        }
    }

    fn text(say: &Say) -> (&str, &str, Option<TaskId>) {
        match say {
            Say::Text { title, body, focus } => (title, body, *focus),
            Say::Window(id) => panic!("window {id}"),
        }
    }

    #[tokio::test]
    async fn on_a_free_desktop_it_comes_at_once_and_as_it_is() {
        let desk = desk();
        desk.free.store(true, Ordering::SeqCst);
        for id in [1, 2] {
            assert!(desk.notices.add(notice(id, Outcome::Finished, "a")).await);
        }
        let said = desk.said.lock().unwrap().clone();
        assert_eq!(said.len(), 2);
        assert_eq!(text(&said[0]), ("one", "body of a", Some(TaskId(1))));
        assert_eq!(text(&said[1]), ("one", "body of a", Some(TaskId(2))));
    }

    #[tokio::test]
    async fn after_a_game_one_is_announced_as_ever_and_several_together() {
        let one = desk();
        assert!(!one.notices.add(notice(1, Outcome::Failed, "a")).await);
        let said = one.freed().await;
        assert_eq!(said.len(), 1);
        assert_eq!(text(&said[0]), ("one", "body of a", Some(TaskId(1))));

        let window = desk();
        let wanted = Notice {
            window: true,
            ..notice(7, Outcome::Finished, "a")
        };
        window.notices.add(wanted).await;
        assert_eq!(window.freed().await, [Say::Window(TaskId(7))]);

        let several = desk();
        for id in 1..=5 {
            let outcome = [Outcome::Finished, Outcome::Failed][usize::from(id == 2)];
            several
                .notices
                .add(notice(id, outcome, &format!("f{id}")))
                .await;
        }
        let said = several.freed().await;
        assert_eq!(said.len(), 1);
        let (title, body, focus) = text(&said[0]);
        assert_eq!(focus, Some(TaskId(2)));
        assert!(title.contains('4') && title.contains('1'), "{title}");
        let lines: Vec<_> = body.lines().collect();
        assert_eq!(lines[..3], ["f2", "f5", "f4"]);
        assert!(lines[3].contains('2'), "{body}");
    }

    #[tokio::test]
    async fn only_what_is_still_true_is_announced() {
        let desk = desk();
        desk.notices.add(notice(1, Outcome::Failed, "a")).await;
        desk.notices.add(notice(1, Outcome::Finished, "b")).await;
        desk.notices.add(notice(2, Outcome::Finished, "c")).await;
        desk.notices.forget(TaskId(2));
        let said = desk.freed().await;
        assert_eq!(said.len(), 1);
        assert_eq!(text(&said[0]), ("one", "body of b", Some(TaskId(1))));

        let off = self::desk();
        off.notices.add(notice(1, Outcome::Finished, "a")).await;
        off.notices.forget_downloads();
        assert!(off.freed().await.is_empty());
    }

    #[test]
    fn compose_carries_focus_task_id() {
        let refused = Notice {
            id: None,
            outcome: Outcome::Refused,
            title: "refused",
            body: "no".into(),
            name: String::new(),
            window: false,
        };
        assert_eq!(text(&compose(vec![refused]).unwrap()).2, None);

        let single = notice(42, Outcome::Finished, "movie.mp4");
        assert_eq!(text(&compose(vec![single]).unwrap()).2, Some(TaskId(42)));

        let unnamed = vec![
            Notice {
                name: String::new(),
                ..notice(10, Outcome::Finished, "")
            },
            Notice {
                name: String::new(),
                ..notice(20, Outcome::Finished, "")
            },
        ];
        assert_eq!(text(&compose(unnamed).unwrap()).2, Some(TaskId(20)));
    }
}
