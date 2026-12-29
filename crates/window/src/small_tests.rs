//! The small windows with a service that answers what the test says.

use std::sync::mpsc::Receiver;

use eframe::egui::{self, Event, Key, Modifiers, pos2, vec2};
use sluice_core::protocol::Command;
use sluice_core::{Error, ErrorKind, TaskId, TaskState, TaskView};

use crate::app::tests::{commands, press};
use crate::app::{App, Mode, Options};
use crate::backend::{Incoming, WorkerMsg};

struct Window {
    ctx: egui::Context,
    app: App,
    asked: Receiver<WorkerMsg>,
    now: f64,
    size: egui::Vec2,
}

const ID: TaskId = TaskId(1);
const DIR: &str = r"C:\Downloads";

impl Window {
    fn new(mode: Mode, lang: &str, task: TaskView) -> Self {
        let ctx = egui::Context::default();
        let options = Options {
            mode,
            play: Some(String::new()),
            lang: Some(lang.into()),
            ..Default::default()
        };
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), options);
        let (backend, asked) = crate::backend::silent();
        (app.backend, app.demo, app.connected) = (Some(backend), false, true);
        let mut small = crate::app::Small::new(ID);
        small.apply(&task);
        app.small = Some(small);
        let size = vec2(460.0, 260.0);
        let mut w = Window {
            ctx,
            app,
            asked,
            now: 1.0,
            size,
        };
        for _ in 0..3 {
            w.frame(vec![]);
        }
        w.now += 1.0;
        w.frame(vec![]);
        w
    }

    fn confirm(lang: &str) -> Self {
        let task = crate::demo::demo_confirm_task(ID, DIR);
        Self::new(Mode::Confirm(ID), lang, task)
    }

    fn progress(lang: &str) -> Self {
        let task = crate::demo::demo_progress_task(ID, DIR);
        Self::new(Mode::Progress(ID), lang, task)
    }

    fn frame(&mut self, events: Vec<Event>) -> Vec<(String, egui::Rect)> {
        let input = egui::RawInput {
            time: Some(self.now),
            screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), self.size)),
            events,
            ..Default::default()
        };
        self.now += 0.01;
        let (app, now) = (&mut self.app, self.now);
        let out = self.ctx.run_ui(input, |ui| {
            app.now = now;
            match app.mode {
                Mode::Confirm(_) => app.confirm_ui(ui),
                Mode::Progress(_) => app.progress_ui(ui),
                Mode::AfterAll => app.after_all_ui(ui),
                _ => app.done_ui(ui),
            }
        });
        let mut texts = Vec::new();
        for shape in &out.shapes {
            if let egui::Shape::Text(t) = &shape.shape {
                let r = t.galley.rect.translate(t.pos.to_vec2());
                texts.push((t.galley.text().to_owned(), r));
            }
        }
        texts
    }

    /// The task as the service now has it.
    fn told(&mut self, task: TaskView) {
        let event = Incoming::Task {
            task: Box::new(task),
        };
        self.app.on_incoming(event, &self.ctx);
    }

    /// The answer to everything that was asked: yes.
    fn accept(&mut self) {
        let mut open: Vec<u64> = self.app.pending.keys().copied().collect();
        open.sort_unstable();
        for seq in open {
            let result = Ok(sluice_core::protocol::Reply::Ok);
            self.app
                .on_incoming(Incoming::Reply { seq, result }, &self.ctx);
        }
    }

    /// The answer to everything that was asked: no.
    fn refuse(&mut self) {
        let mut open: Vec<u64> = self.app.pending.keys().copied().collect();
        open.sort_unstable();
        for seq in open {
            let error = Error::new(ErrorKind::DiskFull, "").into();
            let result = Err(error);
            self.app
                .on_incoming(Incoming::Reply { seq, result }, &self.ctx);
        }
    }

    fn click(&mut self, label: &str) {
        let shown = self.frame(vec![]);
        let at = shown.iter().find(|(text, _)| text.ends_with(label));
        let pos = at.unwrap_or_else(|| panic!("{label} in {shown:?}")).1;
        self.click_at(pos.center());
    }

    fn click_at(&mut self, pos: egui::Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn says(&mut self, part: &str) -> bool {
        self.frame(vec![]).iter().any(|(t, _)| t.contains(part))
    }

    fn closing(&self) -> bool {
        self.app.small.as_ref().unwrap().closing
    }
}

#[test]
fn esc_closes_the_question_and_keeps_the_download() {
    let mut w = Window::confirm("zh-CN");
    w.frame(vec![press(Key::Escape)]);
    assert_eq!(commands(&w.asked), []);
    assert!(w.closing());
}

#[test]
fn a_refused_pause_resume_or_cancel_is_said() {
    for (state, label) in [(None, "暂停"), (Some(TaskState::Paused), "继续")] {
        let mut w = Window::progress("zh-CN");
        if let Some(state) = state {
            let mut task = crate::demo::demo_progress_task(ID, DIR);
            task.state = state;
            w.told(task);
            w.frame(vec![]);
            w.now += 1.0;
        }
        w.click(label);
        assert_eq!(commands(&w.asked).len(), 1, "{label}");
        w.refuse();
        assert!(w.says("磁盘"), "{label}");
        assert!(!w.closing());
    }
    let mut w = Window::progress("zh-CN");
    w.click("取消下载");
    w.frame(vec![]);
    w.now += 1.0;
    w.click("确认取消");
    assert!(matches!(
        commands(&w.asked)[..],
        [Command::Remove { id: ID, .. }]
    ));
    w.refuse();
    assert!(w.says("磁盘"));
    assert!(!w.says("无法开始下载"), "nobody wanted to start it");
}

/// Every text on a button or beside it, in every state and language, at the smallest width:
/// inside the window and never on top of another.
#[test]
fn nothing_is_cut_off_or_covered_in_any_state() {
    let look = |w: &mut Window, what: &str| {
        w.size = vec2(
            crate::small::MIN_SIZE[0],
            w.app.small.as_ref().unwrap().fitted,
        );
        w.frame(vec![]);
        w.size.y = w.app.small.as_ref().unwrap().fitted;
        let shown = w.frame(vec![]);
        let window = egui::Rect::from_min_size(pos2(0.0, 0.0), w.size);
        // The field for the name scrolls.
        let name = w.app.small.as_ref().unwrap().file_name.clone();
        let asks = matches!(w.app.mode, Mode::Confirm(_));
        for (i, (text, r)) in shown.iter().enumerate() {
            if asks && *text == name {
                continue;
            }
            assert!(window.contains_rect(*r), "{what}: {text} in {shown:?}");
            for (other, o) in &shown[i + 1..] {
                let both = r.shrink(0.5).intersect(o.shrink(0.5));
                assert!(!both.is_positive(), "{what}: {text} on {other}");
            }
        }
    };
    for lang in ["zh-CN", "en"] {
        for id in 1..=9 {
            let task = crate::demo::demo_progress_task(TaskId(id), DIR);
            let mut w = Window::new(Mode::Progress(ID), lang, task);
            let what = format!("progress {id} {lang}");
            if id == 7 {
                for left in [8.0, f64::INFINITY] {
                    w.app.small.as_mut().unwrap().closes_in = Some(left);
                    look(&mut w, &what);
                }
                continue;
            }
            look(&mut w, &what);
            w.app.small.as_mut().unwrap().cancel_since = Some(w.now);
            look(&mut w, &format!("{what}, cancel"));
            w.app.small.as_mut().unwrap().cancel_since = None;
            w.app.connected = false;
            w.app.offline_reason = Some(String::new());
            look(&mut w, &format!("{what}, offline"));
        }
        for id in 1..=3 {
            let task = crate::demo::demo_confirm_task(TaskId(id), DIR);
            let mut w = Window::new(Mode::Confirm(ID), lang, task);
            crate::dialogs::seed_free_disk(
                &w.ctx,
                std::path::Path::new(DIR),
                w.now,
                Some(u64::MAX),
            );
            look(&mut w, &format!("confirm {id} {lang}"));
            let s = w.app.small.as_mut().unwrap();
            s.error = Some("Couldn't start the download: ".repeat(4));
            look(&mut w, &format!("confirm {id} {lang}, refused"));
        }
        for id in 1..=2 {
            let task = crate::demo::demo_done_task(TaskId(id), DIR);
            let mut w = Window::new(Mode::Done(ID), lang, task);
            look(&mut w, &format!("done {id} {lang}"));
        }
        for action in [
            sluice_core::protocol::AfterAction::Sleep,
            sluice_core::protocol::AfterAction::Shutdown,
        ] {
            let mut w = fresh_after_all(lang, action);
            w.frame(vec![]);
            look(&mut w, &format!("after_all {action:?} {lang}"));
        }
    }
}

/// A window that opens with its final size does not move.
#[test]
fn the_windows_open_with_the_size_they_need() {
    use crate::small::{AFTER_ALL_SIZE, CONFIRM_SIZE, DONE_SIZE, PROGRESS_SIZE};
    let needs = |mode, task: TaskView, lang: &str, width| {
        let mut w = Window::new(mode, lang, task);
        crate::dialogs::seed_free_disk(&w.ctx, std::path::Path::new(DIR), w.now, Some(u64::MAX));
        w.size.x = width;
        w.frame(vec![]);
        w.frame(vec![]);
        w.app.small.as_ref().unwrap().fitted
    };
    for lang in ["zh-CN", "en"] {
        for id in 1..=9 {
            let task = crate::demo::demo_progress_task(TaskId(id), DIR);
            let height = needs(Mode::Progress(ID), task, lang, PROGRESS_SIZE[0]);
            let usual = if id == 7 { DONE_SIZE } else { PROGRESS_SIZE };
            assert!(
                (height - usual[1]).abs() <= 1.0,
                "progress {id} {lang} needs {height}"
            );
        }
        let task = crate::demo::demo_done_task(ID, DIR);
        let height = needs(Mode::Done(ID), task, lang, DONE_SIZE[0]);
        assert!(
            (height - DONE_SIZE[1]).abs() <= 1.0,
            "done {lang} needs {height}"
        );
        let task = crate::demo::demo_confirm_task(TaskId(3), DIR);
        let height = needs(Mode::Confirm(ID), task, lang, CONFIRM_SIZE[0]);
        assert!(
            (height - CONFIRM_SIZE[1]).abs() <= 1.0,
            "confirm {lang} needs {height}"
        );
        for action in [
            sluice_core::protocol::AfterAction::Sleep,
            sluice_core::protocol::AfterAction::Shutdown,
        ] {
            let mut w = fresh_after_all(lang, action);
            w.size.x = AFTER_ALL_SIZE[0];
            w.frame(vec![]);
            w.frame(vec![]);
            let height = w.app.small.as_ref().unwrap().fitted;
            assert!(
                (height - AFTER_ALL_SIZE[1]).abs() <= 1.0,
                "after_all {action:?} {lang} needs {height}"
            );
        }
    }
}

#[test]
fn a_double_click_on_cancel_keeps_the_download_and_the_question_goes_away() {
    let mut w = Window::progress("en");
    let shown = w.frame(vec![]);
    let at = shown.iter().find(|(t, _)| t == "Cancel download").unwrap();
    // Anywhere on the button, both clicks.
    for x in [at.1.left() + 2.0, at.1.center().x, at.1.right() - 2.0] {
        let mut w = Window::progress("en");
        w.click_at(pos2(x, at.1.center().y));
        w.click_at(pos2(x, at.1.center().y));
        assert_eq!(commands(&w.asked), []);
    }
    w.click("Cancel download");
    assert!(w.says("Yes, cancel"));
    w.frame(vec![press(Key::Escape)]);
    assert!(!w.says("Yes, cancel") && !w.closing());
    w.click("Cancel download");
    assert!(w.says("Yes, cancel"));
    w.now += 5.0;
    assert!(!w.says("Yes, cancel"));
    w.frame(vec![press(Key::Escape)]);
    assert!(w.closing());
    assert_eq!(commands(&w.asked), []);
}

#[test]
fn a_click_on_pause_does_not_open_a_file_that_has_just_arrived() {
    let mut w = Window::progress("en");
    w.told(crate::demo::demo_done_task(ID, DIR));
    w.click("Open");
    let error = |w: &Window| w.app.small.as_ref().unwrap().error.clone();
    assert_eq!(error(&w), None);
    w.now += 1.0;
    // There is no such file, so an attempt to open it says so.
    w.click("Open");
    assert!(error(&w).is_some());
}

#[test]
fn enter_presses_the_button_the_keyboard_is_at() {
    let enter = |tabs: usize| {
        let mut w = Window::confirm("en");
        for _ in 0..tabs {
            w.frame(vec![press(Key::Tab)]);
            w.frame(vec![]);
        }
        w.frame(vec![press(Key::Enter)]);
        w.frame(vec![]);
        commands(&w.asked)
    };
    assert!(matches!(enter(0)[..], [Command::Confirm { .. }]));
    let mut seen = Vec::new();
    for tabs in 1..=8 {
        seen.extend(enter(tabs).iter().map(|c| format!("{c:?}")));
    }
    assert!(seen.iter().any(|c| c.starts_with("Remove")), "{seen:?}");
}

fn fresh_after_all(lang: &str, action: sluice_core::protocol::AfterAction) -> Window {
    use sluice_core::protocol::{AfterStatus, Startup, Surroundings};
    let ctx = egui::Context::default();
    let options = Options {
        mode: Mode::AfterAll,
        play: Some(String::new()),
        lang: Some(lang.into()),
        ..Default::default()
    };
    let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), options);
    let (backend, asked) = crate::backend::silent();
    (app.backend, app.demo, app.connected) = (Some(backend), false, true);
    app.around = Some(Surroundings {
        startup: Startup::On,
        ffmpeg: true,
        extension: true,
        after: AfterStatus {
            action,
            countdown_secs: Some(45),
        },
        ..Default::default()
    });
    app.small = Some(crate::app::Small::new(TaskId(0)));
    Window {
        ctx,
        app,
        asked,
        now: 1.0,
        size: vec2(crate::small::AFTER_ALL_SIZE[0], 220.0),
    }
}

#[test]
fn after_all_suppresses_early_run_now_but_allows_immediate_cancel_and_esc() {
    use sluice_core::protocol::AfterAction;

    // Frame-1 click on run_now is suppressed for Shutdown.
    let mut w = fresh_after_all("zh-CN", AfterAction::Shutdown);
    w.click("立即关机");
    assert_eq!(commands(&w.asked), []);
    assert!(!w.closing());

    // Frame-1 click on Cancel immediately disarms and waits for IPC ack before closing.
    let mut w = fresh_after_all("zh-CN", AfterAction::Shutdown);
    w.click("取消");
    assert!(matches!(
        commands(&w.asked)[..],
        [Command::SetAfterAction {
            action: AfterAction::None
        }]
    ));
    assert!(!w.closing(), "must flush IPC reply before closing process");
    w.accept();
    assert!(w.closing());

    // If daemon refuses Cancel, window stays open and surfaces the error instead of vanishing.
    let mut w = fresh_after_all("en", AfterAction::Sleep);
    w.frame(vec![press(Key::Escape)]);
    assert!(matches!(
        commands(&w.asked)[..],
        [Command::SetAfterAction {
            action: AfterAction::None
        }]
    ));
    w.refuse();
    assert!(!w.closing());
    assert!(w.app.small.as_ref().unwrap().error.is_some());

    // Frame-1 Esc immediately disarms and closes once acknowledged.
    let mut w = fresh_after_all("en", AfterAction::Sleep);
    w.frame(vec![press(Key::Escape)]);
    assert!(matches!(
        commands(&w.asked)[..],
        [Command::SetAfterAction {
            action: AfterAction::None
        }]
    ));
    w.accept();
    assert!(w.closing());

    // Once settled (>= 0.4s), run_now is allowed even if the window remained unfocused
    // until the user's click (matching Win32 `with_active(false)` for Mode::AfterAll).
    let mut w = fresh_after_all("zh-CN", AfterAction::Shutdown);
    let unfocused = egui::RawInput {
        time: Some(w.now),
        screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), w.size)),
        focused: false,
        ..Default::default()
    };
    let _ = w.ctx.run_ui(unfocused, |ui| {
        w.app.now = w.now;
        w.app.after_all_ui(ui);
    });
    w.now += 0.5;
    w.click("立即关机");
    assert!(matches!(
        commands(&w.asked)[..],
        [Command::RunAfterActionNow]
    ));
    assert!(!w.closing());
    w.accept();
    assert!(w.closing());

    // Cancel strictly overrides run_now when both arrive in the same frame.
    let mut w = fresh_after_all("zh-CN", AfterAction::Shutdown);
    w.frame(vec![]);
    w.now += 0.6;
    w.frame(vec![]);
    let shown = w.frame(vec![]);
    let pos = shown
        .iter()
        .find(|(text, _)| text.ends_with("立即关机"))
        .unwrap()
        .1
        .center();
    w.frame(vec![Event::PointerMoved(pos)]);
    w.frame(vec![Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    }]);
    w.frame(vec![
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
        press(Key::Escape),
    ]);
    assert!(matches!(
        commands(&w.asked)[..],
        [Command::SetAfterAction {
            action: AfterAction::None
        }]
    ));
    w.accept();
    assert!(w.closing());

    // Transition from None -> Shutdown resets buttons_ripe and blocks immediate run_now.
    let mut w = fresh_after_all("en", AfterAction::None);
    w.frame(vec![]);
    w.now += 0.6;
    w.frame(vec![]);
    if let Some(around) = &mut w.app.around {
        around.after.action = AfterAction::Shutdown;
        around.after.countdown_secs = Some(60);
    }
    w.click("Shut down now");
    assert_eq!(commands(&w.asked), []);
    assert!(!w.closing());
    w.now += 0.5;
    w.click("Shut down now");
    assert!(matches!(
        commands(&w.asked)[..],
        [Command::RunAfterActionNow]
    ));
    w.accept();
    assert!(w.closing());
}

#[test]
fn confirm_shows_low_disk_advisory_only_when_free_is_below_total() {
    let task = crate::demo::demo_confirm_task(TaskId(3), DIR);
    let total = task.total.unwrap();
    let mut w = Window::new(Mode::Confirm(ID), "en", task);
    let dir = std::path::Path::new(DIR);

    crate::dialogs::seed_free_disk(&w.ctx, dir, w.now, Some(total));
    assert!(!w.says("Not enough disk space"));
    let normal_h = w.app.small.as_ref().unwrap().fitted;

    crate::dialogs::seed_free_disk(&w.ctx, dir, w.now, Some(total / 4));
    assert!(w.says("Not enough disk space"));
    let warn_h = w.app.small.as_ref().unwrap().fitted;
    assert!(warn_h > normal_h, "{warn_h} vs {normal_h}");
}

#[test]
fn done_ctrl_enter_opens_folder_only_when_ripe() {
    let ctrl_enter_event = Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    };

    // Progress -> Done transition: early Ctrl+Enter is ignored while not ripe.
    let mut w = Window::progress("en");
    w.told(crate::demo::demo_done_task(ID, DIR));
    w.frame(vec![ctrl_enter_event.clone()]);
    assert!(!w.closing());
    assert_eq!(w.app.small.as_ref().unwrap().error, None);

    // Once ripe, Ctrl+Enter opens the folder and closes cleanly without an open error.
    w.now += 1.0;
    w.frame(vec![ctrl_enter_event]);
    assert!(w.closing());
    assert_eq!(w.app.small.as_ref().unwrap().error, None);

    // Plain Enter still triggers open (reports missing file instead of closing).
    let mut w = Window::new(Mode::Done(ID), "en", crate::demo::demo_done_task(ID, DIR));
    w.frame(vec![press(Key::Enter)]);
    assert!(!w.closing());
    assert!(w.app.small.as_ref().unwrap().error.is_some());
}
