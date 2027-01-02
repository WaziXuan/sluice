//! The main window as a hand and a keyboard use it: whole frames with made-up tasks.

use eframe::App as _;
use eframe::egui::{Event, Pos2, Rect, pos2, vec2};

use super::tests::{commands, main_window, press};
use super::*;
use crate::views::{DETAILS_BAR_H, DETAILS_H};

struct Desk {
    ctx: egui::Context,
    app: App,
    asked: Receiver<WorkerMsg>,
    time: f64,
    size: egui::Vec2,
    mods: Modifiers,
    /// What was written where in the last frame.
    said: Vec<(String, Rect)>,
}

const CTRL: Modifiers = Modifiers {
    ctrl: true,
    command: true,
    ..Modifiers::NONE
};

impl Desk {
    fn new(tasks: usize) -> Self {
        let mut many = crate::demo::demo_many("temp");
        many.truncate(tasks);
        Self::with(many)
    }

    fn with(tasks: Vec<TaskView>) -> Self {
        let (ctx, mut app, asked) = main_window(tasks);
        crate::theme::install_fonts(&ctx);
        crate::theme::apply_style(&ctx, Some(false));
        (app.play, app.shots) = (None, None);
        app.title_dark = Some(false);
        app.connected = true;
        app.lang = Lang::En;
        let mut desk = Desk {
            ctx,
            app,
            asked,
            time: 0.0,
            size: vec2(1000.0, 700.0),
            mods: Modifiers::NONE,
            said: vec![],
        };
        desk.rest(3);
        desk
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 0.04;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            modifiers: self.mods,
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut frame = eframe::Frame::_new_kittest();
        let out = self.ctx.run_ui(input, |ui| {
            app.logic(&ui.ctx().clone(), &mut frame);
            app.ui(ui, &mut frame);
        });
        self.said = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => {
                    let seen = t.visual_bounding_rect().intersect(s.clip_rect);
                    let text = t.galley.text().to_string();
                    seen.is_positive().then_some((text, seen))
                }
                _ => None,
            })
            .collect();
    }

    fn rest(&mut self, frames: usize) {
        (0..frames).for_each(|_| self.frame(vec![]));
    }

    fn key(&mut self, key: Key, mods: Modifiers) {
        self.hold(key, mods, 1);
    }

    /// Pressed, repeated by Windows while it is down, and let go.
    fn hold(&mut self, key: Key, modifiers: Modifiers, times: usize) {
        self.mods = modifiers;
        for _ in 0..times {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }]);
        }
        self.mods = Modifiers::NONE;
        self.frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
    }

    fn go(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at)]);
    }

    fn button(&mut self, at: Pos2, button: egui::PointerButton, pressed: bool) {
        self.frame(vec![Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers: self.mods,
        }]);
    }

    fn down(&mut self, at: Pos2) {
        self.go(at);
        self.button(at, egui::PointerButton::Primary, true);
    }

    fn up(&mut self, at: Pos2) {
        self.button(at, egui::PointerButton::Primary, false);
    }

    fn click(&mut self, at: Pos2) {
        self.down(at);
        self.up(at);
    }

    fn row(&self, i: usize) -> Option<Rect> {
        let id = crate::views::row_id(self.app.visible[i]);
        self.ctx.read_response(id).map(|r| r.rect)
    }

    /// Whether the row is to be seen in full: in the list and not under the details.
    fn in_sight(&self, i: usize) -> bool {
        let bottom = self.size.y - self.app.details_height;
        self.row(i)
            .is_some_and(|r| r.top() > 90.0 && r.bottom() <= bottom + 1.0)
    }

    fn at(&self, text: &str) -> Pos2 {
        let found = self.said.iter().find(|(t, _)| t == text);
        found
            .unwrap_or_else(|| panic!("{text} is not there: {:?}", self.said))
            .1
            .center()
    }

    fn chosen(&self) -> Vec<usize> {
        let ids: Vec<TaskId> = self.app.selection.ids().collect();
        let place = |id: &TaskId| self.app.visible.iter().position(|x| x == id);
        let mut at: Vec<usize> = ids.iter().map(|id| place(id).expect("a ghost")).collect();
        at.sort();
        at
    }
}

#[test]
fn undo_sets_a_task_going_again_before_the_pause_was_heard_of() {
    let mut desk = Desk::new(6);
    let id = desk.app.visible[0];
    let mut task = desk.app.task(id).unwrap().clone();
    task.state = TaskState::Running;
    desk.app.upsert(task);
    commands(&desk.asked);
    desk.app.remove(vec![id]);
    desk.app.undo(0);
    let sent = commands(&desk.asked);
    assert!(
        matches!(sent.as_slice(), [Command::Pause { id: a }, Command::Resume { id: b }] if (*a, *b) == (id, id)),
        "{sent:?}"
    );
}

#[test]
fn notes_do_not_push_out_the_chance_to_undo() {
    let mut desk = Desk::new(6);
    let id = desk.app.visible[2];
    desk.app.remove(vec![id]);
    commands(&desk.asked);
    for n in 0..9 {
        desk.app.toast(format!("note {n}"), Tone::Red);
        desk.rest(1);
    }
    assert!(commands(&desk.asked).is_empty(), "it was removed for good");
    assert!(desk.said.iter().any(|(t, _)| t == "Undo"));
    desk.key(Key::Z, CTRL);
    assert!(desk.app.visible.contains(&id));
}

#[test]
fn ctrl_z_takes_back_the_newest_removal_first() {
    let mut desk = Desk::new(12);
    let ids = desk.app.visible.clone();
    for id in &ids[..7] {
        desk.app.remove(vec![*id]);
    }
    desk.rest(2);
    assert_eq!(desk.app.visible.len(), 5);
    for id in ids[..7].iter().rev() {
        desk.key(Key::Z, CTRL);
        assert!(desk.app.visible.contains(id));
        assert_eq!(desk.app.selection.focus(), Some(*id), "and shows it");
    }
    assert_eq!(desk.app.visible, ids);
    let sent = commands(&desk.asked);
    assert!(!sent.iter().any(|c| matches!(c, Command::Remove { .. })));
}

#[test]
fn after_a_removal_the_keys_go_on_from_the_same_place() {
    let mut desk = Desk::new(12);
    let ids = desk.app.visible.clone();
    desk.click(desk.row(3).unwrap().center());
    desk.key(Key::Delete, Modifiers::NONE);
    assert_eq!(desk.app.selection.ids().collect::<Vec<_>>(), [ids[4]]);
    // Held down it does not eat its way through the list.
    desk.hold(Key::Delete, Modifiers::NONE, 6);
    assert_eq!(desk.app.visible.len(), 10);
    desk.key(Key::End, Modifiers::NONE);
    desk.key(Key::Delete, Modifiers::NONE);
    assert_eq!(desk.chosen(), [8], "the last one gone, the one before it");
}

#[test]
fn a_task_that_goes_by_itself_leaves_nothing_chosen_but_the_place() {
    let mut desk = Desk::new(12);
    let ids = desk.app.visible.clone();
    desk.click(desk.row(3).unwrap().center());
    desk.app
        .on_incoming(Incoming::Removed { id: ids[3] }, &desk.ctx.clone());
    desk.rest(2);
    assert!(desk.app.selection.is_empty(), "nobody chose the next one");
    desk.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(desk.app.selection.focus(), Some(ids[4]));
}

#[test]
fn esc_after_a_box_brings_back_only_what_is_still_there() {
    let mut desk = Desk::new(12);
    let gone = desk.app.visible[1];
    desk.click(desk.row(1).unwrap().center());
    desk.rest(12);
    let (a, b) = (desk.row(3).unwrap().center(), desk.row(4).unwrap().center());
    desk.down(a);
    desk.go(b);
    desk.go(b);
    assert!(desk.app.pull.is_some());
    desk.app
        .on_incoming(Incoming::Removed { id: gone }, &desk.ctx.clone());
    desk.rest(1);
    desk.key(Key::Escape, Modifiers::NONE);
    assert!(!desk.app.selection.contains(gone));
    desk.up(b);
}

#[test]
fn deleting_while_a_box_is_pulled_takes_only_what_was_in_it() {
    let mut desk = Desk::new(12);
    let ids = desk.app.visible.clone();
    let (a, b) = (desk.row(2).unwrap().center(), desk.row(3).unwrap().center());
    desk.down(a);
    desk.go(b);
    desk.go(b);
    assert_eq!(desk.chosen(), [2, 3]);
    desk.key(Key::Delete, Modifiers::NONE);
    desk.go(b + vec2(3.0, 0.0));
    assert_eq!(desk.app.selection.ids().collect::<Vec<_>>(), [ids[4]]);
    desk.up(b);
}

#[test]
fn a_double_click_low_in_the_list_means_the_row_under_the_pointer() {
    {
        let mut desk = Desk::new(40);
        for id in desk.app.visible.clone() {
            let mut task = desk.app.task(id).unwrap().clone();
            task.state = TaskState::Paused;
            desk.app.upsert(task);
        }
        desk.rest(2);
        let low = (0..40).rfind(|i| desk.in_sight(*i)).unwrap();
        let (id, at) = (desk.app.visible[low], desk.row(low).unwrap().center());
        commands(&desk.asked);
        desk.click(at);
        assert_eq!(desk.chosen(), [low], "it answers at once");
        desk.rest(3);
        desk.click(at);
        let sent = commands(&desk.asked);
        assert!(
            matches!(sent.as_slice(), [Command::Resume { id: x }] if *x == id),
            "{sent:?}"
        );
        desk.rest(20);
        assert!(desk.app.details_height > DETAILS_H - 1.0);
        assert!(desk.in_sight(low), "the details must not cover it");
    }
}

#[test]
fn the_name_in_the_details_leads_back_to_its_row() {
    let mut desk = Desk::new(60);
    desk.click(desk.row(1).unwrap().center());
    desk.rest(20);
    let name = desk
        .app
        .task(desk.app.visible[1])
        .unwrap()
        .file_name
        .clone();
    desk.go(desk.row(2).unwrap().center());
    for _ in 0..10 {
        desk.frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -300.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        }]);
    }
    desk.rest(20);
    assert!(!desk.in_sight(1), "scrolled away");
    let at = desk.at(&name);
    desk.click(at);
    desk.rest(3);
    assert!(desk.in_sight(1));
    assert_eq!(desk.chosen(), [1]);
}

#[test]
fn opening_the_details_keeps_the_chosen_row_in_sight() {
    let mut desk = Desk::new(40);
    desk.app.details_open = false;
    let low = (0..40).rfind(|i| desk.in_sight(*i)).unwrap() - 1;
    desk.click(desk.row(low).unwrap().center());
    desk.rest(20);
    assert!(desk.in_sight(low));
    // The sidebar has the same arrow; the one of the details is the last.
    let arrow = crate::theme::I_CHEVRON_UP.to_string();
    let at = desk.said.iter().rfind(|(t, _)| *t == arrow).unwrap().1;
    desk.click(at.center());
    assert!(desk.app.details_open);
    desk.rest(20);
    assert!(desk.in_sight(low));
}

#[test]
fn the_list_never_shows_through_the_details_while_they_move() {
    let mut desk = Desk::new(40);
    let check = |desk: &Desk, others: &[String]| {
        let top = desk.size.y - desk.app.details_height;
        for (text, r) in &desk.said {
            let below = r.bottom() > top + 1.0 && others.contains(text);
            assert!(!below, "{text} at {r:?}, the details begin at {top}");
        }
    };
    let name = |id: &TaskId| desk.app.task(*id).unwrap().file_name.clone();
    let mut names: Vec<String> = desk.app.visible.iter().map(name).collect();
    let chosen = names.remove(1);
    desk.click(desk.row(1).unwrap().center());
    let mut moved = 0;
    for _ in 0..12 {
        check(&desk, &names);
        moved += usize::from((1.0..DETAILS_H - 6.0).contains(&desk.app.details_height));
        desk.rest(1);
    }
    desk.frame(vec![press(Key::Escape)]);
    for _ in 0..12 {
        check(&desk, &names);
        let height = desk.app.details_height;
        if (DETAILS_BAR_H + 4.0..DETAILS_H - 6.0).contains(&height) {
            moved += 1;
            let top = desk.size.y - height;
            let still = desk.said.iter().any(|(t, r)| *t == chosen && r.top() > top);
            assert!(still, "it goes with what it showed");
        }
        desk.rest(1);
    }
    // With Windows' animations off it is simply there.
    assert!(moved >= 4 || !crate::motion::on(), "{moved}");
}

#[test]
fn the_right_button_on_another_row_chooses_just_that_one() {
    let mut desk = Desk::new(12);
    desk.click(desk.row(1).unwrap().center());
    desk.rest(12);
    let at = desk.row(3).unwrap().center();
    desk.mods = CTRL;
    desk.go(at);
    desk.button(at, egui::PointerButton::Secondary, true);
    desk.button(at, egui::PointerButton::Secondary, false);
    desk.mods = Modifiers::NONE;
    assert_eq!(desk.chosen(), [3]);
}

#[test]
fn esc_leaves_the_search_field_and_down_goes_to_what_it_found() {
    let mut desk = Desk::new(12);
    desk.key(Key::F, CTRL);
    let part = desk
        .app
        .task(desk.app.visible[2])
        .unwrap()
        .file_name
        .clone();
    desk.frame(vec![Event::Text(part.clone())]);
    desk.rest(2);
    assert_eq!(desk.app.search, part);
    desk.key(Key::Escape, Modifiers::NONE);
    assert_eq!(desk.app.search, part, "what was typed stays");
    desk.key(Key::Escape, Modifiers::NONE);
    assert_eq!(desk.app.search, "", "until it is asked for again");
    desk.key(Key::F, CTRL);
    desk.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(desk.chosen(), [0]);
    desk.key(Key::ArrowDown, Modifiers::NONE);
    assert_eq!(desk.chosen(), [1], "the keys are the list's now");
}

#[test]
fn a_button_with_the_focus_leaves_the_list_its_keys() {
    let mut desk = Desk::new(12);
    desk.key(Key::Tab, Modifiers::NONE);
    let focused = desk.ctx.memory(|m| m.focused());
    assert!(focused.is_some() && focused != desk.app.row_focus);
    desk.key(Key::A, CTRL);
    assert_eq!(desk.chosen().len(), 12);
    desk.key(Key::Delete, Modifiers::NONE);
    assert_eq!(desk.app.visible.len(), 0);
}

#[test]
fn shift_f10_opens_the_menu_of_the_chosen_row_for_the_keyboard() {
    let mut desk = Desk::new(40);
    desk.key(Key::End, Modifiers::NONE);
    let id = *desk.app.visible.last().unwrap();
    desk.key(Key::F10, Modifiers::SHIFT);
    desk.rest(3);
    assert!(egui::Popup::is_any_open(&desk.ctx));
    let near = desk.row(39).unwrap();
    let item = desk.at("Remove");
    assert!((item.y - near.center().y).abs() < 400.0 && near.x_range().contains(item.x));
    // The first line has the focus, so Enter is enough.
    assert!(desk.ctx.memory(|m| m.focused()).is_some());
    desk.key(Key::Escape, Modifiers::NONE);
    desk.rest(2);
    assert!(!egui::Popup::is_any_open(&desk.ctx));
    let row = Some(crate::views::row_id(id));
    assert_eq!(desk.ctx.memory(|m| m.focused()), row, "back where it was");
    assert_eq!(desk.app.selection.focus(), Some(id));
}

#[test]
fn enter_on_a_dead_link_asks_for_a_new_one() {
    let mut desk = Desk::with(crate::demo::demo_tasks("temp"));
    let dead = |t: &&TaskView| {
        let step = model::next_step(&t.state);
        step == Some(model::RecoveryStep::FetchNewLink)
    };
    let id = desk.app.tasks.iter().find(dead).unwrap().id;
    commands(&desk.asked);
    desk.app.selection.select_only(id);
    desk.key(Key::Enter, Modifiers::NONE);
    assert!(desk.app.relink.as_ref().is_some_and(|r| r.id == id));
    assert!(commands(&desk.asked).is_empty());
}

#[test]
fn the_scroll_bar_scrolls_and_pulls_no_box() {
    let mut desk = Desk::new(200);
    let row = desk.row(1).unwrap();
    let mut moved = false;
    // The bar stands in its own strip right of the rows.
    for x in [row.right() + 5.0, row.right() + 9.0] {
        desk.down(pos2(x, 200.0));
        desk.go(pos2(x, 260.0));
        desk.go(pos2(x, 300.0));
        assert!(desk.app.pull.is_none(), "{x}");
        moved |= !desk.in_sight(1);
        desk.up(pos2(x, 300.0));
        desk.app.selection.clear();
        desk.rest(12);
    }
    assert!(moved, "the bar scrolls the list");
}

#[test]
fn a_box_moves_the_list_along_at_the_edge_of_the_screen() {
    let mut desk = Desk::new(200);
    let at = desk.row(3).unwrap().center();
    desk.down(at);
    // Maximized there is nothing below the window to pull to.
    let edge = pos2(at.x, desk.size.y - 2.0);
    desk.go(edge);
    desk.rest(80);
    assert!(desk.chosen().len() > 14, "{}", desk.chosen().len());
    assert_eq!(desk.chosen()[0], 3);
    desk.up(edge);
}

/// Everything a person can do, in made-up orders of 60 steps each.
#[test]
fn any_order_of_steps_keeps_the_selection_whole_and_loses_no_task() {
    for seed in 1..=12u64 {
        let mut desk = Desk::new(24);
        let all: BTreeSet<TaskId> = desk.app.visible.iter().copied().collect();
        let mut dead = BTreeSet::new();
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut dice = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 20) as usize % n
        };
        let mut held = false;
        for step in 0..60 {
            let at = pos2(500.0 + dice(200) as f32, 130.0 + dice(560) as f32);
            match dice(13) {
                0 if !held => {
                    desk.down(at);
                    held = true;
                }
                1 if held => {
                    desk.up(at);
                    held = false;
                }
                2 | 3 => desk.go(at),
                4 => desk.key(Key::Escape, Modifiers::NONE),
                5 => desk.key(Key::Delete, Modifiers::NONE),
                6 | 7 => desk.key(Key::Z, CTRL),
                8 => desk.key(Key::ArrowDown, Modifiers::SHIFT),
                9 => desk.key(Key::A, CTRL),
                10 => {
                    // The service removes one, as another window might.
                    let id = TaskId(all.iter().nth(dice(24)).unwrap().0);
                    dead.insert(id);
                    desk.app
                        .on_incoming(Incoming::Removed { id }, &desk.ctx.clone());
                }
                11 => {
                    let tasks = desk.app.tasks.clone();
                    desk.app
                        .on_incoming(Incoming::Tasks { tasks }, &desk.ctx.clone());
                }
                _ => desk.app.toast(format!("note {step}"), Tone::Gray),
            }
            desk.rest(1);
            desk.chosen();
            let app = &desk.app;
            let chosen = !app.selection.is_empty();
            assert_eq!(app.selection.primary().is_some(), chosen);
            for id in app.selection.focus().iter().chain(&app.selection.primary()) {
                assert!(app.visible.contains(id), "seed {seed} step {step}");
            }
            for c in commands(&desk.asked) {
                if let Command::Remove { id, .. } = c {
                    dead.insert(id);
                }
            }
            let offered = app.toasts.iter().filter_map(|t| t.undo.as_ref());
            let offered: BTreeSet<TaskId> = offered.flat_map(|u| u.ids.clone()).collect();
            for id in all.difference(&dead) {
                let seen = app.visible.contains(id);
                assert!(
                    seen != offered.contains(id),
                    "seed {seed} step {step}: {id:?} is lost"
                );
            }
        }
    }
}

#[test]
fn dragging_done_row_icon_queues_file_and_skips_marquee() {
    let mut desk = Desk::new(6);
    let id = desk.app.visible[0];
    let task = desk.app.task(id).unwrap().clone();
    assert_eq!(task.state, TaskState::Done);
    let expected = task.dir.join(&task.file_name);
    let r = desk.row(0).unwrap();
    let icon = pos2(r.left() + 24.0, r.center().y);
    desk.down(icon);
    desk.go(icon + vec2(40.0, 8.0));
    assert!(desk.app.pull.is_none(), "icon drag must not start marquee");
    assert_eq!(desk.app.dragged_files, vec![vec![expected]]);
    assert_eq!(desk.chosen(), [0]);
    desk.up(icon + vec2(40.0, 8.0));
}

#[test]
fn dragging_selected_done_row_name_queues_selected_done_files() {
    let mut desk = Desk::new(6);
    let ids = [desk.app.visible[0], desk.app.visible[2]];
    let mut expected: Vec<PathBuf> = ids
        .iter()
        .map(|id| {
            let t = desk.app.task(*id).unwrap();
            assert_eq!(t.state, TaskState::Done);
            t.dir.join(&t.file_name)
        })
        .collect();
    expected.sort();
    let first_name = desk.app.task(ids[0]).unwrap().file_name.clone();
    desk.click(desk.row(0).unwrap().center());
    desk.mods = CTRL;
    desk.click(desk.row(2).unwrap().center());
    desk.mods = Modifiers::NONE;
    desk.rest(2);
    assert_eq!(desk.chosen(), [0, 2]);
    let name_pos = desk.at(&first_name);
    desk.down(name_pos);
    desk.go(name_pos + vec2(40.0, 10.0));
    assert!(desk.app.pull.is_none(), "name drag must not start marquee");
    assert_eq!(desk.app.dragged_files, vec![expected]);
    desk.up(name_pos + vec2(40.0, 10.0));
}

#[test]
fn dragging_middle_of_unselected_done_row_starts_marquee() {
    let mut desk = Desk::new(6);
    let id = desk.app.visible[1];
    assert_eq!(desk.app.task(id).unwrap().state, TaskState::Done);
    let a = desk.row(1).unwrap().center();
    let b = desk.row(2).unwrap().center();
    desk.down(a);
    desk.go(b);
    desk.go(b);
    assert!(
        desk.app.pull.is_some(),
        "dragging middle of unselected Done row must start marquee"
    );
    assert!(desk.app.dragged_files.is_empty());
    assert_eq!(desk.chosen(), [1, 2]);
    desk.up(b);
}

#[test]
fn ctrl_enter_dispatches_open_folder_and_menu_shows_shortcut_hint() {
    let mut desk = Desk::new(6);
    let id = desk.app.visible[1];
    desk.click(desk.row(1).unwrap().center());
    desk.key(Key::Enter, CTRL);
    assert_eq!(desk.app.opened_folders, vec![id]);

    desk.key(Key::F10, Modifiers::SHIFT);
    desk.rest(3);
    assert!(desk.said.iter().any(|(t, _)| t == "Ctrl+Enter"));
    desk.key(Key::Escape, Modifiers::NONE);
}

#[test]
fn traffic_card_context_menu_toggles_speed_limit() {
    let mut desk = Desk::new(6);
    let traffic_at = desk.at("Nothing downloading");
    commands(&desk.asked);

    desk.go(traffic_at);
    desk.button(traffic_at, egui::PointerButton::Secondary, true);
    desk.button(traffic_at, egui::PointerButton::Secondary, false);
    desk.rest(2);

    assert!(egui::Popup::is_any_open(&desk.ctx));
    let item = desk.at("Speed limit (1.0 MB/s)");
    desk.click(item);
    desk.rest(2);

    assert_eq!(desk.app.settings.speed_limit, 1024 * 1024);
    let sent = commands(&desk.asked);
    assert!(matches!(
        sent.as_slice(),
        [Command::SetSettings { settings, only: Some(only) }]
            if settings.speed_limit == 1024 * 1024 && only == &["speed_limit"]
    ));
}

#[test]
fn hover_and_drop_files_into_main_window_frame() {
    use std::sync::Arc;

    let mut desk = Desk::new(4);
    // Hovering a .url file paints the drop-in pill without reading disk.
    desk.time += 0.04;
    let hover_input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, desk.size)),
        time: Some(desk.time),
        hovered_files: vec![egui::HoveredFile {
            path: Some(PathBuf::from("nonexistent-shortcut.url")),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut frame = eframe::Frame::_new_kittest();
    let hover_out = desk.ctx.run_ui(hover_input, |ui| {
        desk.app.logic(&ui.ctx().clone(), &mut frame);
        desk.app.ui(ui, &mut frame);
    });
    let hover_texts: Vec<String> = hover_out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_string()),
            _ => None,
        })
        .collect();
    assert!(hover_texts.iter().any(|t| t == "Drop to add links"));

    // Dropping the .url shortcut opens NewPanel with the extracted URL.
    desk.time += 0.04;
    let drop_input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, desk.size)),
        time: Some(desk.time),
        dropped_files: vec![egui::DroppedFile {
            name: "release.url".into(),
            bytes: Some(Arc::from(
                b"[InternetShortcut]\r\nURL=https://example.test/sluice.zip\r\n".as_slice(),
            )),
            ..Default::default()
        }],
        ..Default::default()
    };
    let _ = desk.ctx.run_ui(drop_input, |ui| {
        desk.app.logic(&ui.ctx().clone(), &mut frame);
        desk.app.ui(ui, &mut frame);
    });
    assert_eq!(
        desk.app.new_panel.as_ref().map(|p| p.links.as_str()),
        Some("https://example.test/sluice.zip")
    );
}

#[test]
fn undo_toast_countdown_holds_steady_while_hovered() {
    let mut desk = Desk::new(6);
    let id = desk.app.visible[0];
    desk.app.remove(vec![id]);
    desk.rest(3);
    let undo_pos = desk.at("Undo");
    desk.go(undo_pos);
    desk.rest(1);
    let remaining_before = desk.app.toasts[0].until - desk.app.now;
    assert!(remaining_before > 5.0 && remaining_before <= 10.0);
    for _ in 0..25 {
        desk.go(undo_pos);
    }
    let remaining_after = desk.app.toasts[0].until - desk.app.now;
    assert!(
        (remaining_after - remaining_before).abs() < 0.05,
        "Undo window should hold steady while hovered: before={remaining_before}, after={remaining_after}"
    );
}

#[test]
fn browser_settings_one_click_unpack_and_update_flow_and_no_overlap() {
    assert!(crate::app::version_older("0.3.7", "0.3.8"));
    assert!(crate::app::version_older("0.3.9", "0.3.10"));
    assert!(!crate::app::version_older("0.3.8", "0.3.8"));
    assert!(!crate::app::version_older("0.4.0", "0.3.8"));
    assert!(crate::app::version_older("corrupt", "0.3.8"));

    let mut desk = Desk::new(0);
    desk.size = vec2(820.0, 640.0);
    desk.app.open_settings();
    desk.app.section = crate::settings::BROWSER;
    let ext_path = PathBuf::from(r"C:\Users\Test\AppData\Local\Programs\Sluice\extension");

    // 1. Not unpacked yet -> click "Unpack" -> sends UnpackExtension, copies path & flashes "Copied".
    desk.app.around = Some(Surroundings {
        startup: Startup::On,
        ffmpeg: true,
        extension: false,
        extension_dir: Some(ext_path.clone()),
        extension_version: None,
        ..Default::default()
    });
    // Let the smooth scroll to the Browser section come to rest before clicking.
    desk.rest(18);
    commands(&desk.asked);
    let unpack_pos = desk.at("Unpack");
    desk.click(unpack_pos);
    let (&seq, &intent) = desk
        .app
        .pending
        .iter()
        .find(|(_, i)| matches!(i, Intent::UnpackExtension { .. }))
        .expect("UnpackExtension pending");
    assert_eq!(
        intent,
        Intent::UnpackExtension {
            copy_path: true,
            reveal_folder: true,
            is_update: false,
        }
    );
    assert!(
        commands(&desk.asked)
            .iter()
            .any(|c| matches!(c, Command::UnpackExtension))
    );

    desk.app.on_incoming(
        Incoming::Reply {
            seq,
            result: Ok(Reply::Surroundings {
                found: Surroundings {
                    startup: Startup::On,
                    ffmpeg: true,
                    extension: false,
                    extension_dir: Some(ext_path.clone()),
                    extension_version: Some(crate::app::APP_VERSION.into()),
                    ..Default::default()
                },
            }),
        },
        &desk.ctx.clone(),
    );
    desk.rest(2);
    assert!(
        desk.said.iter().any(|(t, _)| t.contains("Copied")),
        "copy_button should flash Copied right after unpack: {:?}",
        desk.said
    );
    assert_eq!(
        desk.app.opened_paths,
        vec![ext_path.clone()],
        "initial unpack must reveal the extension folder in Explorer"
    );
    assert_eq!(desk.app.toasts.last().unwrap().tone, Tone::Green);

    // 2. Outdated unpacked folder -> shows "Update" primary button -> updates quietly without opening Explorer.
    desk.app.toasts.clear();
    desk.app.opened_paths.clear();
    desk.app.around = Some(Surroundings {
        startup: Startup::On,
        ffmpeg: true,
        extension: true,
        extension_dir: Some(ext_path.clone()),
        extension_version: Some("0.1.0".into()),
        ..Default::default()
    });
    desk.rest(3);
    commands(&desk.asked);
    let update_pos = desk.at("Update");
    desk.click(update_pos);
    let (&seq2, &intent2) = desk
        .app
        .pending
        .iter()
        .find(|(_, i)| matches!(i, Intent::UnpackExtension { .. }))
        .expect("Update UnpackExtension pending");
    assert_eq!(
        intent2,
        Intent::UnpackExtension {
            copy_path: false,
            reveal_folder: false,
            is_update: true,
        }
    );
    desk.app.on_incoming(
        Incoming::Reply {
            seq: seq2,
            result: Ok(Reply::Surroundings {
                found: Surroundings {
                    startup: Startup::On,
                    ffmpeg: true,
                    extension: true,
                    extension_dir: Some(ext_path.clone()),
                    extension_version: Some(crate::app::APP_VERSION.into()),
                    ..Default::default()
                },
            }),
        },
        &desk.ctx.clone(),
    );
    desk.rest(4);
    assert!(
        desk.app.opened_paths.is_empty(),
        "update must not pop Explorer"
    );
    assert!(
        desk.app
            .toasts
            .last()
            .unwrap()
            .text
            .contains(crate::app::APP_VERSION)
    );

    // 3. Layout collision check at minimum 820x640 across Zh & En for all 3 extension states.
    for lang in [Lang::En, Lang::Zh] {
        desk.app.lang = lang;
        desk.app.toasts.clear();
        for ver in [
            None,
            Some("0.1.0".into()),
            Some(crate::app::APP_VERSION.into()),
        ] {
            desk.app.around = Some(Surroundings {
                startup: Startup::On,
                ffmpeg: true,
                extension: false,
                extension_dir: Some(ext_path.clone()),
                extension_version: ver.clone(),
                ..Default::default()
            });
            desk.rest(3);
            for (i, (a_txt, a_r)) in desk.said.iter().enumerate() {
                let a_shrunk = a_r.shrink(0.75);
                if !a_shrunk.is_positive() || a_txt.trim().is_empty() {
                    continue;
                }
                for (b_txt, b_r) in &desk.said[i + 1..] {
                    let b_shrunk = b_r.shrink(0.75);
                    if !b_shrunk.is_positive() || b_txt.trim().is_empty() {
                        continue;
                    }
                    assert!(
                        !a_shrunk.intersects(b_shrunk),
                        "text overlap in {lang:?} ver={ver:?}: {a_txt:?} {a_r:?} vs {b_txt:?} {b_r:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn settings_and_plugins_tabs_icons_fit_without_overlap_at_min_size_and_scales() {
    for (scale, lang) in [1.0, 1.25, 1.5, 1.75, 2.0]
        .into_iter()
        .flat_map(|s| [(s, Lang::En), (s, Lang::Zh)])
    {
        for view in [View::Settings, View::Plugins] {
            let mut desk = Desk::new(0);
            desk.size = vec2(820.0, 640.0);
            desk.ctx.set_pixels_per_point(scale);
            desk.app.lang = lang;
            match view {
                View::Settings => desk.app.open_settings(),
                View::Plugins => desk.app.open_plugins(),
                View::List => unreachable!(),
            }
            desk.rest(4);
            // Collect shapes in the top tab strip region (y < 140) and verify bounds + non-overlap.
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, desk.size)),
                time: Some(desk.time + 0.04),
                ..Default::default()
            };
            let app = &mut desk.app;
            let mut frame = eframe::Frame::_new_kittest();
            let out = desk.ctx.run_ui(input, |ui| {
                app.logic(&ui.ctx().clone(), &mut frame);
                app.ui(ui, &mut frame);
            });
            let screen_right = desk.size.x;
            let shapes: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => {
                        let r = t.visual_bounding_rect();
                        let seen = r.intersect(s.clip_rect).shrink(0.5);
                        let what = t.galley.text().to_owned();
                        (seen.is_positive() && !what.trim().is_empty() && r.top() < 140.0)
                            .then_some((what, r, seen))
                    }
                    _ => None,
                })
                .collect();
            for (i, (a, whole, at)) in shapes.iter().enumerate() {
                assert!(
                    whole.right() <= screen_right + 0.5,
                    "{view:?} {lang:?} x{scale}: {a:?} overflows right edge: {whole:?}"
                );
                for (b, _, other) in &shapes[i + 1..] {
                    assert!(
                        !at.intersects(*other),
                        "{view:?} {lang:?} x{scale}: {a:?} {at:?} overlaps {b:?} {other:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn icon_hover_motion_on_buttons_tabs_and_setting_rows() {
    use crate::theme::{I_EXTENSION, I_LINK, I_REFRESH, I_SET_DOWNLOADS, I_SETTINGS};
    use crate::widgets::{ico_button, setting_row, tabs_icons};

    let find_shapes = |out: &egui::FullOutput| -> Vec<(String, Pos2, f32, Rect)> {
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    t.pos,
                    t.angle,
                    t.visual_bounding_rect(),
                )),
                _ => None,
            })
            .collect()
    };
    let repainting = |out: &egui::FullOutput| {
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay == std::time::Duration::ZERO
    };

    // 1. Enabled motion: ico_button, tabs_icons, and setting_row animate icon while labels stay still.
    crate::motion::with_motion(true, || {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply_style(&ctx, Some(false));
        let mut time = 0.0;
        let mut run = |dt: f64, pos: Option<Pos2>| {
            time += dt;
            let events = pos.into_iter().map(Event::PointerMoved).collect();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 400.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = ico_button(ui, I_REFRESH, "Reload");
                    ui.add_space(12.0);
                    let _ = tabs_icons(
                        ui,
                        "feel-tabs",
                        &[(I_SET_DOWNLOADS, "Downloads"), (I_EXTENSION, "Browser")],
                        0,
                    );
                    ui.add_space(12.0);
                    setting_row(
                        ui,
                        I_SETTINGS,
                        "Preferences",
                        "Check icon hover on card row",
                        Tone::Gray,
                        |ui| {
                            let _ = ico_button(ui, I_LINK, "Copy");
                        },
                    );
                },
            )
        };

        let _ = run(0.02, Some(pos2(680.0, 380.0)));
        let base_out = run(0.02, None);
        let base = find_shapes(&base_out);
        let find = |list: &[(String, Pos2, f32, Rect)], s: &str| {
            list.iter()
                .find(|(t, ..)| t == s)
                .unwrap_or_else(|| panic!("missing {s:?} in {list:?}"))
                .clone()
        };

        let btn_ico0 = find(&base, &I_REFRESH.to_string());
        let btn_lbl0 = find(&base, "Reload");
        let tab_ico0 = find(&base, &I_EXTENSION.to_string());
        let tab_lbl0 = find(&base, "Browser");
        let row_ico0 = find(&base, &I_SETTINGS.to_string());
        let row_lbl0 = find(&base, "Preferences");

        // Hover ico_button -> icon turns, label stays rock-still, settles cleanly.
        let _ = run(0.02, Some(btn_lbl0.3.center()));
        let mid_btn_out = run(0.08, None);
        assert!(repainting(&mid_btn_out));
        let mid_btn = find_shapes(&mid_btn_out);
        let btn_ico_mid = find(&mid_btn, &I_REFRESH.to_string());
        let btn_lbl_mid = find(&mid_btn, "Reload");
        assert!(
            btn_ico_mid.2 > 0.25,
            "ico_button icon should rotate: {btn_ico_mid:?}"
        );
        assert_eq!(btn_lbl_mid.1, btn_lbl0.1);
        assert_eq!(btn_lbl_mid.2, 0.0);
        let done_btn_out = run(0.25, None);
        let btn_ico_done = find(&find_shapes(&done_btn_out), &I_REFRESH.to_string());
        assert_eq!(btn_ico_done.1, btn_ico0.1);
        assert_eq!(btn_ico_done.2, 0.0);
        // Next frame while still hovered: egui's trailing outstanding repaint is drained, 0% idle.
        let rest_btn_out = run(0.04, None);
        assert!(
            !repainting(&rest_btn_out),
            "delay={:?} causes={:?}",
            rest_btn_out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            ctx.repaint_causes()
        );

        // Hover Browser tab -> icon pops, "Browser" label stays still, settles cleanly.
        let _ = run(0.02, Some(tab_lbl0.3.center()));
        let mid_tab_out = run(0.06, None);
        assert!(repainting(&mid_tab_out));
        let mid_tab = find_shapes(&mid_tab_out);
        let tab_ico_mid = find(&mid_tab, &I_EXTENSION.to_string());
        let tab_lbl_mid = find(&mid_tab, "Browser");
        assert!(
            tab_ico_mid.3.height() > tab_ico0.3.height() + 0.3,
            "tab icon should pop: before={:?} mid={:?}",
            tab_ico0.3,
            tab_ico_mid.3
        );
        assert_eq!(tab_lbl_mid.1, tab_lbl0.1);
        assert_eq!(tab_lbl_mid.2, 0.0);
        let done_tab_out = run(0.25, None);
        let tab_ico_done = find(&find_shapes(&done_tab_out), &I_EXTENSION.to_string());
        assert_eq!(tab_ico_done.1, tab_ico0.1);
        assert_eq!(tab_ico_done.2, 0.0);
        let rest_tab_out = run(0.04, None);
        assert!(!repainting(&rest_tab_out));

        // Hover setting_row card -> leading icon turns, title stays still, settles cleanly.
        let _ = run(0.02, Some(row_lbl0.3.center()));
        let mid_row_out = run(0.08, None);
        assert!(repainting(&mid_row_out));
        let mid_row = find_shapes(&mid_row_out);
        let row_ico_mid = find(&mid_row, &I_SETTINGS.to_string());
        let row_lbl_mid = find(&mid_row, "Preferences");
        assert!(
            row_ico_mid.2 > 0.25,
            "setting_row icon should rotate: {row_ico_mid:?}"
        );
        assert_eq!(row_lbl_mid.1, row_lbl0.1);
        assert_eq!(row_lbl_mid.2, 0.0);
        let done_row_out = run(0.25, None);
        let row_ico_done = find(&find_shapes(&done_row_out), &I_SETTINGS.to_string());
        assert_eq!(row_ico_done.1, row_ico0.1);
        assert_eq!(row_ico_done.2, 0.0);
        let rest_row_out = run(0.04, None);
        assert!(!repainting(&rest_row_out));

        // Hover the inner ico_button inside setting_row -> neither icon double-transforms.
        let inner_lbl0 = find(&base, "Copy");
        let _ = run(0.02, Some(inner_lbl0.3.center()));
        let inner_mid = find_shapes(&run(0.06, None));
        let inner_ico_mid = find(&inner_mid, &I_LINK.to_string());
        let inner_ico0 = find(&base, &I_LINK.to_string());
        let dx = inner_ico_mid.3.center().x - inner_ico0.3.center().x;
        // Single I_LINK nudge is <= 1.4px (double-transform would push > 2.0px).
        assert!(
            dx > 0.3 && dx <= 1.5,
            "single I_LINK nudge expected, dx={dx}"
        );
    });

    // 2. Reduced motion: zero transforms and zero animation repaints on ico_button.
    crate::motion::with_motion(false, || {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply_style(&ctx, Some(false));
        let mut time = 0.0;
        let mut run = |dt: f64, pos: Option<Pos2>| {
            time += dt;
            let events = pos.into_iter().map(Event::PointerMoved).collect();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = ico_button(ui, I_REFRESH, "Reload");
                },
            )
        };
        let _ = run(0.02, Some(pos2(380.0, 180.0)));
        let base = find_shapes(&run(0.02, None));
        let btn_lbl = base
            .iter()
            .find(|(t, ..)| t == "Reload")
            .unwrap()
            .3
            .center();
        let btn_ico0 = base
            .iter()
            .find(|(t, ..)| t == &I_REFRESH.to_string())
            .unwrap()
            .clone();
        let _ = run(0.02, Some(btn_lbl));
        let _ = run(0.04, None);
        let mid_out = run(0.06, None);
        assert!(
            !repainting(&mid_out),
            "delay={:?} causes={:?}",
            mid_out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            ctx.repaint_causes()
        );
        let mid = find_shapes(&mid_out);
        let btn_ico_mid = mid
            .iter()
            .find(|(t, ..)| t == &I_REFRESH.to_string())
            .unwrap();
        assert_eq!(btn_ico_mid.1, btn_ico0.1);
        assert_eq!(btn_ico_mid.2, 0.0);
    });
}
