//! Settings and dialogs when answers come late, in another order, or not at all.

use super::tests::{main_window, press};
use super::*;
use sluice_core::CaptureMode;

/// What was asked of the service, with the numbers its answers need.
fn asked(from: &Receiver<WorkerMsg>) -> Vec<(u64, Command)> {
    let sent = from.try_iter().filter_map(|msg| match msg {
        WorkerMsg::Request(request) => Some((request.seq, request.command)),
        WorkerMsg::StartDaemon => None,
    });
    sent.collect()
}

fn saved(from: &Receiver<WorkerMsg>) -> Vec<(u64, Settings)> {
    let sets = asked(from).into_iter().filter_map(|(seq, c)| match c {
        Command::SetSettings { settings, .. } => Some((seq, settings)),
        _ => None,
    });
    sets.collect()
}

fn settings_page() -> (egui::Context, App, Receiver<WorkerMsg>) {
    let (ctx, mut app, from) = main_window(vec![]);
    app.connected = true;
    app.open_settings();
    (ctx, app, from)
}

/// The user changes something, and the pause after it is over.
fn change(app: &mut App, edit: impl FnOnce(&mut Settings)) {
    edit(&mut app.form.draft);
    app.form.due = Some(app.now);
    app.save_settings();
}

fn took(seq: u64, settings: &Settings) -> Incoming {
    let settings = settings.clone();
    let result = Ok(Reply::Settings { settings });
    Incoming::Reply { seq, result }
}

fn refused() -> ReplyError {
    sluice_core::Error::new(ErrorKind::Io, "disk full").into()
}

#[test]
fn a_late_answer_to_an_older_save_takes_nothing_back() {
    let (ctx, mut app, from) = settings_page();
    change(&mut app, |s| s.connections = 5);
    change(&mut app, |s| s.max_active = 7);
    let sent = saved(&from);
    assert_eq!(sent.len(), 2);
    app.on_incoming(took(sent[0].0, &sent[0].1), &ctx);
    assert_eq!(
        (app.form.draft.connections, app.form.draft.max_active),
        (5, 7)
    );
    // Something else is changed before the second answer is there.
    app.form.draft.notify_done = false;
    app.form.due = Some(app.now + 1.0);
    app.on_incoming(took(sent[1].0, &sent[1].1), &ctx);
    app.save_settings();
    let last = saved(&from).pop().unwrap().1;
    assert_eq!(
        (last.connections, last.max_active, last.notify_done),
        (5, 7, false)
    );
}

#[test]
fn a_change_made_elsewhere_is_not_undone_by_typing_here() {
    let (ctx, mut app, from) = settings_page();
    app.form.draft.user_agent = "mine".into();
    app.form.due = Some(app.now + 1.0);
    let mut other = app.settings.clone();
    other.capture = CaptureMode::Direct;
    app.on_incoming(Incoming::Settings { settings: other }, &ctx);
    app.save_settings();
    let last = saved(&from).pop().unwrap().1;
    assert_eq!(last.user_agent, "mine");
    assert_eq!(last.capture, CaptureMode::Direct);
}

#[test]
fn a_refused_save_is_neither_forgotten_nor_taken_for_saved() {
    let (ctx, mut app, from) = settings_page();
    let before = app.settings.clone();
    change(&mut app, |s| s.connections = 5);
    let seq = saved(&from)[0].0;
    let result = Err(refused());
    app.on_incoming(Incoming::Reply { seq, result }, &ctx);
    assert_eq!(
        app.settings, before,
        "the rest of the window knows it is not so"
    );
    assert_eq!(
        app.form.draft.connections, 5,
        "the page keeps what was typed"
    );
    change(&mut app, |s| s.max_active = 7);
    let last = saved(&from).pop().unwrap().1;
    assert_eq!((last.connections, last.max_active), (5, 7));
}

#[test]
fn what_the_service_made_of_a_value_is_shown() {
    let (ctx, mut app, from) = settings_page();
    change(&mut app, |s| s.connections = 30);
    let (seq, mut made) = saved(&from).pop().unwrap();
    made.connections = 16;
    app.on_incoming(took(seq, &made), &ctx);
    assert_eq!(app.form.draft.connections, 16);
}

#[test]
fn a_folder_being_picked_survives_other_news_and_other_pages() {
    let (ctx, mut app, from) = settings_page();
    let (tx, rx) = std::sync::mpsc::channel();
    app.form.folder = FolderPick(Some(rx));
    let mut other = app.settings.clone();
    other.max_active = 9;
    app.on_incoming(Incoming::Settings { settings: other }, &ctx);
    app.show(Filter::All);
    app.open_settings();
    app.show(Filter::All);
    tx.send(PathBuf::from("picked")).unwrap();
    app.tick_settings(&ctx);
    app.now += 1.0;
    app.tick_settings(&ctx);
    let last = saved(&from).pop().expect("it is saved").1;
    assert_eq!(last.download_dir, PathBuf::from("picked"));
    assert_eq!(last.max_active, 9);
}

#[test]
fn an_answer_about_one_link_leaves_the_dialog_of_another_task_alone() {
    let tasks = || crate::demo::demo_tasks("temp");
    for wait in [false, true] {
        for fails in [false, true] {
            let (ctx, mut app, from) = main_window(tasks());
            app.act(&ctx, Act::Relink(TaskId(1008)));
            if wait {
                app.await_link(true);
            } else {
                app.relink.as_mut().unwrap().link = "https://a.test/new".into();
                app.submit_relink();
            }
            let (seq, _) = asked(&from).pop().unwrap();
            app.close_relink();
            app.act(&ctx, Act::Relink(TaskId(1009)));
            let r = app.relink.as_mut().unwrap();
            r.link = "https://b.test/typed".into();
            let result = if fails { Err(refused()) } else { Ok(Reply::Ok) };
            app.on_incoming(Incoming::Reply { seq, result }, &ctx);
            let r = app.relink.as_ref().expect("the other dialog stays");
            assert_eq!(r.link, "https://b.test/typed");
            assert!(r.error.is_none(), "the fault is not this task's");
        }
    }
}

#[test]
fn a_save_cut_off_by_a_lost_connection_is_made_again() {
    let (ctx, mut app, from) = settings_page();
    change(&mut app, |s| s.connections = 5);
    assert_eq!(saved(&from).len(), 1);
    let gone = crate::backend::Trouble::Lost;
    app.on_incoming(Incoming::Disconnected(gone), &ctx);
    app.form.draft.max_active = 7;
    app.form.due = Some(app.now);
    app.tick_settings(&ctx);
    app.show(Filter::All);
    assert!(saved(&from).is_empty(), "nobody is there to take it");
    // The service comes back with what it had before.
    app.on_incoming(Incoming::Connected, &ctx);
    let old = crate::demo::demo_settings(r"C:\Downloads");
    app.on_incoming(Incoming::Settings { settings: old }, &ctx);
    app.tick_settings(&ctx);
    let last = saved(&from).pop().expect("it is saved").1;
    assert_eq!((last.connections, last.max_active), (5, 7));
}

#[test]
fn a_change_before_the_service_has_answered_does_not_reset_the_rest() {
    let (ctx, mut app, from) = settings_page();
    // As in a window that has just been opened.
    app.connected = false;
    app.settings = Settings::default();
    app.form = SettingsForm::new(&app.settings);
    change(&mut app, |s| s.server_date = true);
    app.on_incoming(Incoming::Connected, &ctx);
    app.tick_settings(&ctx);
    let real = Settings {
        connections: 3,
        user_agent: "mine".into(),
        ..Default::default()
    };
    app.on_incoming(Incoming::Settings { settings: real }, &ctx);
    app.tick_settings(&ctx);
    let sent = saved(&from);
    assert_eq!(sent.len(), 1);
    let s = &sent[0].1;
    assert_eq!((s.connections, s.server_date), (3, true));
    assert_eq!(s.user_agent, "mine");
}

/// One frame of the window with these keys.
fn frame(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) {
    let size = egui::vec2(1120.0, 740.0);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        events,
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |ui| {
        app.handle_keys(ui.ctx());
        app.main_ui(ui);
    });
}

fn added(from: &Receiver<WorkerMsg>) -> Vec<NewTask> {
    adds(asked(from))
}

fn adds(sent: Vec<(u64, Command)>) -> Vec<NewTask> {
    let adds = sent.into_iter().filter_map(|(_, c)| match c {
        Command::Add { task } => Some(task),
        _ => None,
    });
    adds.collect()
}

#[test]
fn enter_right_after_typing_adds_that_link_and_nothing_of_the_last_one() {
    for plugin in [false, true] {
        let (ctx, mut app, from) = main_window(vec![]);
        app.connected = true;
        app.open_new("https://a.test/s/x");
        for _ in 0..4 {
            frame(&ctx, &mut app, vec![]);
        }
        let p = app.new_panel.as_mut().unwrap();
        if plugin {
            let url = p.links.clone();
            let found = match crate::demo::demo_answer(&Command::Resolve { url }) {
                Reply::Resolved { found } => found,
                other => panic!("{other:?}"),
            };
            p.plugin.picked = vec![true; found.as_ref().unwrap().files.len()];
            p.plugin.found = found;
        } else {
            p.probe_seq = Some(1);
            app.on_probe(1, Ok(crate::demo::demo_probe("old-name.mp4")));
            app.new_panel.as_mut().unwrap().variant = Some("v2".into());
        }
        // Everything in one frame: the slowest computer.
        let typed = vec![
            press(Key::End),
            egui::Event::Text("yz".into()),
            press(Key::Enter),
        ];
        frame(&ctx, &mut app, typed);
        let sent = asked(&from);
        let (seq, _) = *sent
            .iter()
            .find(|(_, c)| matches!(c, Command::Add { .. }))
            .unwrap();
        let tasks = adds(sent);
        assert_eq!(tasks.len(), 1, "plugin: {plugin}");
        assert_eq!(tasks[0].request.url, "https://a.test/s/xyz");
        assert_eq!((&tasks[0].file_name, &tasks[0].variant), (&None, &None));
        frame(&ctx, &mut app, vec![press(Key::Enter)]);
        assert!(added(&from).is_empty(), "once is enough");
        let result = Ok(Reply::Ok);
        app.on_incoming(Incoming::Reply { seq, result }, &ctx);
        assert!(app.new_panel.is_none());
    }
}

#[test]
fn enter_on_a_button_presses_that_button() {
    let (ctx, mut app, from) = main_window(vec![]);
    app.connected = true;
    app.open_new("https://a.test/x");
    for _ in 0..4 {
        frame(&ctx, &mut app, vec![]);
    }
    let mut left = false;
    for _ in 0..12 {
        frame(&ctx, &mut app, vec![press(Key::Tab)]);
        left |= !ctx.text_edit_focused();
        if app.new_panel.is_none() {
            break;
        }
        // The first stop that is not a field is the button for the folder; its dialog must
        // not open here, so it only counts that nothing is added.
        if left {
            break;
        }
    }
    assert!(left, "Tab reaches a button");
    let p = app.new_panel.as_mut().unwrap();
    p.folder = FolderPick(Some(std::sync::mpsc::channel().1));
    frame(&ctx, &mut app, vec![press(Key::Enter)]);
    assert!(added(&from).is_empty() && app.new_panel.is_some());
}

#[test]
fn a_value_set_back_while_its_save_is_under_way_stays_as_it_was_set_last() {
    #[derive(PartialEq, Debug)]
    enum End {
        Taken,
        Refused,
        Lost,
    }
    for end in [End::Taken, End::Refused, End::Lost] {
        let (ctx, mut app, from) = settings_page();
        let old = app.settings.clone();
        change(&mut app, |s| s.server_date = !old.server_date);
        let (seq, first) = saved(&from).pop().unwrap();
        app.form.draft.server_date = old.server_date;
        app.form.due = Some(app.now + 1.0);
        match end {
            End::Taken => app.on_incoming(took(seq, &first), &ctx),
            End::Refused => {
                let result = Err(refused());
                app.on_incoming(Incoming::Reply { seq, result }, &ctx);
            }
            End::Lost => {
                let gone = crate::backend::Trouble::Lost;
                app.on_incoming(Incoming::Disconnected(gone), &ctx);
                app.on_incoming(Incoming::Connected, &ctx);
                // It had arrived all the same.
                let settings = first.clone();
                app.on_incoming(Incoming::Settings { settings }, &ctx);
            }
        }
        assert_eq!(app.form.draft.server_date, old.server_date, "{end:?}");
        app.save_settings();
        let last = saved(&from).pop().map(|(_, s)| s.server_date);
        let needed = (end != End::Refused).then_some(old.server_date);
        assert_eq!(last, needed, "{end:?}");
        if end == End::Refused {
            assert!(!app.form.unsaved, "there is nothing left to save");
        }
    }
}

#[test]
fn of_two_saves_only_the_first_arrived_and_the_last_value_still_counts() {
    let (ctx, mut app, from) = settings_page();
    let old = app.settings.server_date;
    change(&mut app, |s| s.server_date = !old);
    let first = saved(&from).pop().unwrap().1;
    change(&mut app, |s| s.server_date = old);
    assert_eq!(saved(&from).len(), 1);
    let gone = crate::backend::Trouble::Lost;
    app.on_incoming(Incoming::Disconnected(gone), &ctx);
    app.on_incoming(Incoming::Connected, &ctx);
    app.on_incoming(Incoming::Settings { settings: first }, &ctx);
    app.tick_settings(&ctx);
    let last = saved(&from).pop().expect("it is saved again").1;
    assert_eq!(last.server_date, old);
}

#[test]
fn news_during_a_refused_save_are_not_undone_by_the_next_one() {
    let (ctx, mut app, from) = settings_page();
    change(&mut app, |s| s.connections = 5);
    let seq = saved(&from)[0].0;
    let mut other = crate::demo::demo_settings(r"C:\Downloads");
    other.max_active = 9;
    app.on_incoming(Incoming::Settings { settings: other }, &ctx);
    let result = Err(refused());
    app.on_incoming(Incoming::Reply { seq, result }, &ctx);
    app.save_settings();
    let last = saved(&from).pop().unwrap().1;
    assert_eq!((last.connections, last.max_active), (5, 9));
}

/// Runs the window for `seconds` and returns how long it wants to sleep after that.
fn sleeps(ctx: &egui::Context, app: &mut App, seconds: f64) -> f64 {
    let mut wait = 0.0;
    let (start, mut now) = (app.now, app.now);
    while now < start + seconds {
        now += 0.02;
        app.now = now;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1120.0, 740.0),
            )),
            time: Some(now),
            focused: false,
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| app.main_ui(ui));
        wait = out.viewport_output[&egui::ViewportId::ROOT]
            .repaint_delay
            .as_secs_f64();
    }
    wait
}

#[test]
fn the_pages_and_dialogs_come_to_rest() {
    type Open = fn(&egui::Context, &mut App);
    let pages: [(&str, Open); 9] = [
        ("settings", |_, a| a.open_settings()),
        ("the last section", |_, a| {
            a.open_settings();
            a.section = crate::update::SECTION;
        }),
        ("saved", |_, a| {
            a.open_settings();
            a.form.saved_at = Some(a.now);
        }),
        ("not saved", |_, a| {
            a.open_settings();
            a.form.unsaved = true;
        }),
        ("plugins", |_, a| a.open_plugins()),
        ("new", |_, a| a.open_new("nonsense")),
        ("batch", |_, a| {
            a.open_new("");
            a.new_panel.as_mut().unwrap().batch = Some(crate::batch::Dialog::open(""));
        }),
        ("delete", |_, a| a.confirm_delete = Some(vec![TaskId(1006)])),
        ("replace", |c, a| a.act(c, Act::Relink(TaskId(1008)))),
    ];
    for (name, open) in pages {
        let done = |t: &TaskView| !model::can_pause(&t.state);
        let tasks = crate::demo::demo_tasks("temp");
        let (ctx, mut app, _from) = main_window(tasks.into_iter().filter(done).collect());
        app.connected = true;
        open(&ctx, &mut app);
        let wait = sleeps(&ctx, &mut app, 6.0);
        // The cursor of a field blinks twice a second.
        let least = if ctx.text_edit_focused() { 0.3 } else { 1.0 };
        assert!(wait > least, "{name}: awake again after {wait} s");
    }
}

fn answer(app: &mut App, ctx: &egui::Context, seq: u64, ok: bool) {
    let result = if ok { Ok(Reply::Ok) } else { Err(refused()) };
    app.on_incoming(Incoming::Reply { seq, result }, ctx);
}

/// The fields a save is about.
fn named(from: &Receiver<WorkerMsg>) -> Vec<(u64, Vec<String>)> {
    let sets = asked(from).into_iter().filter_map(|(seq, c)| match c {
        Command::SetSettings { only, .. } => Some((seq, only.expect("never all of them"))),
        _ => None,
    });
    sets.collect()
}

#[test]
fn a_save_names_what_changed_and_what_is_still_on_its_way() {
    let (ctx, mut app, from) = settings_page();
    let was = app.settings.connections;
    change(&mut app, |s| s.connections = 5);
    let (first, names) = named(&from).pop().unwrap();
    assert_eq!(names, ["connections"]);
    // Set back, with something else, before the first one is answered.
    change(&mut app, |s| (s.connections, s.max_active) = (was, 7));
    let (second, names) = named(&from).pop().unwrap();
    assert_eq!(names, ["connections", "max_active"]);
    answer(&mut app, &ctx, first, true);
    answer(&mut app, &ctx, second, true);
    change(&mut app, |s| s.server_date = !s.server_date);
    assert_eq!(named(&from).pop().unwrap().1, ["server_date"]);
}

/// The service answers a save with a plain yes; what it has now comes as news, before or
/// after that.
#[test]
fn after_a_save_the_page_follows_changes_made_elsewhere() {
    for news_first in [true, false] {
        let (ctx, mut app, from) = settings_page();
        change(&mut app, |s| s.connections = 5);
        let (seq, _) = named(&from).pop().unwrap();
        let settings = app.settings.clone();
        let news = |settings| Incoming::Settings { settings };
        if news_first {
            app.on_incoming(news(settings.clone()), &ctx);
        }
        answer(&mut app, &ctx, seq, true);
        assert_eq!(app.form.draft.connections, 5);
        assert!(app.form.saved_at.is_some(), "it says that it is saved");
        if !news_first {
            app.on_incoming(news(settings.clone()), &ctx);
        }
        // Another program sets the same field.
        let mut other = settings;
        other.connections = 9;
        app.on_incoming(news(other), &ctx);
        assert_eq!(app.form.draft.connections, 9, "news first: {news_first}");
        app.form.due = Some(app.now);
        app.save_settings();
        assert!(named(&from).is_empty(), "nothing was changed here");
    }
}

fn open_links(links: &str) -> (egui::Context, App, Receiver<WorkerMsg>) {
    let (ctx, mut app, from) = main_window(vec![]);
    app.connected = true;
    app.open_new(links);
    (ctx, app, from)
}

fn seqs(from: &Receiver<WorkerMsg>) -> Vec<u64> {
    let adds = asked(from).into_iter();
    let adds = adds.filter(|(_, c)| matches!(c, Command::Add { .. }));
    adds.map(|(seq, _)| seq).collect()
}

#[test]
fn a_refused_download_stays_in_the_dialog_with_all_that_was_filled_in() {
    let (ctx, mut app, from) = open_links("https://a.test/x");
    let p = app.new_panel.as_mut().unwrap();
    (p.file_name, p.name_edited, p.user) = ("mine.zip".into(), true, "me".into());
    app.submit_new(false);
    app.submit_new(false);
    let sent = seqs(&from);
    assert_eq!(sent.len(), 1, "once, however often it is clicked");
    answer(&mut app, &ctx, sent[0], false);
    let p = app.new_panel.as_ref().expect("it stays");
    assert_eq!((&*p.links, &*p.file_name), ("https://a.test/x", "mine.zip"));
    assert_eq!(p.user, "me");
    assert!(p.failed.as_ref().unwrap().starts_with("无法添加下载："));
    assert!(app.toasts.is_empty(), "it is said in the dialog");
    app.submit_new(false);
    let sent = seqs(&from);
    answer(&mut app, &ctx, sent[0], true);
    assert!(app.new_panel.is_none());
}

#[test]
fn of_several_only_what_was_not_added_stays() {
    let links = "https://a.test/1\nhttps://a.test/2\nhttps://a.test/3";
    for batch in [false, true] {
        // Every way the three answers can turn out, forwards and backwards.
        for case in 0..16u32 {
            let (ctx, mut app, from) = open_links(links);
            if batch {
                let p = app.new_panel.as_mut().unwrap();
                p.batch = Some(crate::batch::Dialog::preview_of(links));
                app.submit_batch(false);
            } else {
                app.submit_new(false);
            }
            let mut sent: Vec<(usize, u64)> = seqs(&from).into_iter().enumerate().collect();
            assert_eq!(sent.len(), 3);
            if case & 8 != 0 {
                sent.reverse();
            }
            for (i, seq) in &sent {
                assert!(app.new_panel.is_some());
                answer(&mut app, &ctx, *seq, case & (1 << i) == 0);
            }
            let left: Vec<String> = (0..3)
                .filter(|i| case & (1 << i) != 0)
                .map(|i| format!("https://a.test/{}", i + 1))
                .collect();
            if left.is_empty() {
                assert!(app.new_panel.is_none());
                continue;
            }
            // Trying again asks for these and for nothing else.
            if batch {
                app.submit_batch(false);
            } else {
                app.submit_new(false);
            }
            let again: Vec<String> = added(&from).into_iter().map(|t| t.request.url).collect();
            assert_eq!(again, left, "batch: {batch}, case {case}");
        }
    }
}

#[test]
fn a_connection_lost_while_adding_is_said_and_keeps_the_links() {
    let (ctx, mut app, from) = open_links("https://a.test/1\nhttps://a.test/2");
    app.submit_new(false);
    let sent = seqs(&from);
    answer(&mut app, &ctx, sent[0], true);
    let gone = crate::backend::Trouble::Lost;
    app.on_incoming(Incoming::Disconnected(gone), &ctx);
    let p = app.new_panel.as_ref().unwrap();
    assert_eq!(p.links, "https://a.test/2");
    assert_eq!(p.failed.as_deref(), Some(app.lang.err_add_unsure()));
    assert!(p.adding.is_none());
}

#[test]
fn an_answer_to_a_closed_dialog_leaves_the_next_one_alone() {
    let (ctx, mut app, from) = open_links("https://a.test/1");
    app.submit_new(false);
    let sent = seqs(&from);
    app.open_new("https://b.test/2");
    answer(&mut app, &ctx, sent[0], false);
    let p = app.new_panel.as_ref().unwrap();
    assert!(p.links == "https://b.test/2" && p.failed.is_none());
    assert_eq!(app.toasts.len(), 1, "and it is not kept quiet");
}

#[test]
fn the_switch_for_starting_with_windows_shows_what_was_asked_last() {
    let (ctx, mut app, from) = settings_page();
    let found = |startup| Surroundings {
        startup,
        ..Default::default()
    };
    let answer = |seq, startup| Incoming::Reply {
        seq,
        result: Ok(Reply::Surroundings {
            found: found(startup),
        }),
    };
    let seq = |sent: &[(u64, Command)], what: &Command| {
        sent.iter().find(|(_, c)| c == what).expect("asked").0
    };
    app.request(Command::Surroundings, Intent::Surroundings);
    let first = seq(&asked(&from), &Command::Surroundings);
    app.on_incoming(answer(first, Startup::Blocked), &ctx);
    assert_eq!(app.around.as_ref().unwrap().startup, Startup::Blocked);

    // An answer that is older than the click does not turn the switch back.
    app.request(Command::Surroundings, Intent::Surroundings);
    app.set_startup(true);
    let sent = asked(&from);
    let old = seq(&sent, &Command::Surroundings);
    let new = seq(&sent, &Command::SetStartup { on: true });
    app.on_incoming(answer(old, Startup::Blocked), &ctx);
    assert_eq!(app.around.as_ref().unwrap().startup, Startup::On);
    app.on_incoming(answer(new, Startup::On), &ctx);
    assert_eq!(app.around.as_ref().unwrap().startup, Startup::On);
    assert!(app.extension_missing());

    // A late poll sent before `UnpackExtension` cannot revert the newly unpacked version.
    app.request(Command::Surroundings, Intent::Surroundings);
    app.unpack_extension(&ctx, true, false, false);
    let sent = asked(&from);
    let stale_poll = seq(&sent, &Command::Surroundings);
    let unpack_seq = seq(&sent, &Command::UnpackExtension);
    app.on_incoming(
        Incoming::Reply {
            seq: unpack_seq,
            result: Ok(Reply::Surroundings {
                found: Surroundings {
                    extension_version: Some(crate::app::APP_VERSION.into()),
                    ..Default::default()
                },
            }),
        },
        &ctx,
    );
    app.on_incoming(answer(stale_poll, Startup::On), &ctx);
    assert_eq!(
        app.around
            .as_ref()
            .and_then(|a| a.extension_version.as_deref()),
        Some(crate::app::APP_VERSION)
    );
}

struct TempJson(PathBuf);

impl TempJson {
    fn new(label: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Self(std::env::temp_dir().join(format!(
            "sluice-portable-{label}-{}-{nanos}.json",
            std::process::id()
        )))
    }
}

impl Drop for TempJson {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn export_strips_proxy_auth_and_shows_note() {
    let (ctx, mut app, _from) = settings_page();
    app.form.draft.proxy = ProxySetting::Manual { url: String::new() };
    app.form.proxy = ProxyForm {
        address: "127.0.0.1:7890".into(),
        user: "alice".into(),
        password: "s3cr3t".into(),
    };
    app.form.draft.capture_site_rules =
        Some([("cdn.test".to_string(), sluice_core::SiteCaptureRule::Direct)].into());
    let file = TempJson::new("export");
    let (tx, rx) = std::sync::mpsc::channel();
    app.form.export_pick = FilePick(Some(rx));
    tx.send(file.0.clone()).unwrap();
    app.tick_settings(&ctx);

    let json = std::fs::read_to_string(&file.0).expect("exported file");
    assert!(!json.contains("alice"));
    assert!(!json.contains("s3cr3t"));
    assert!(json.contains("cdn.test"));
    let toast = app.toasts.last().expect("export toast");
    assert_eq!(toast.text, app.lang.settings_exported_no_auth());
    assert_eq!(toast.tone, Tone::Gray);
}

#[test]
fn import_updates_form_settings_and_sends_full_set_settings() {
    let (ctx, mut app, from) = settings_page();
    app.form.due = Some(app.now + 5.0);
    let file = TempJson::new("import");
    let rules = [(
        "video.example.test".to_string(),
        sluice_core::SiteCaptureRule::Direct,
    )]
    .into();
    let incoming = Settings {
        connections: 10,
        max_active: 6,
        capture_skip_ext: vec!["iso".into(), "zip".into()],
        capture_site_rules: Some(rules),
        proxy: ProxySetting::Manual {
            url: "http://127.0.0.1:8080".into(),
        },
        language: "en".into(),
        ..Settings::default()
    };
    let (json, _) = sluice_core::portable::export_json(&incoming).unwrap();
    std::fs::write(&file.0, json).unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    app.form.import_pick = FilePick(Some(rx));
    tx.send(file.0.clone()).unwrap();
    app.show(Filter::All);
    app.tick_settings(&ctx);

    assert!(app.form.due.is_none());
    assert_eq!(app.settings.connections, 10);
    assert_eq!(app.form.draft.connections, 10);
    assert_eq!(app.form.skip, "iso, zip");
    assert_eq!(app.form.proxy.address, "127.0.0.1:8080");
    assert_eq!(app.lang, Lang::En);
    assert_eq!(app.settings.capture_site_rules, incoming.capture_site_rules);
    let sent = asked(&from);
    let set = sent.iter().find_map(|(_, c)| match c {
        Command::SetSettings { settings, only } => Some((settings, only)),
        _ => None,
    });
    let (sent_settings, only) = set.expect("SetSettings sent");
    assert!(only.is_none());
    assert_eq!(sent_settings.connections, 10);
    assert_eq!(
        app.toasts.last().unwrap().text,
        app.lang.settings_imported()
    );
}

#[test]
fn invalid_import_leaves_settings_untouched_and_shows_error_toast() {
    let (ctx, mut app, from) = settings_page();
    let before_settings = app.settings.clone();
    let before_draft = app.form.draft.clone();
    let file = TempJson::new("invalid");
    std::fs::write(&file.0, r#"{"app":"other","format":1,"settings":{}}"#).unwrap();

    app.import_settings_from(&file.0);

    assert_eq!(app.settings, before_settings);
    assert_eq!(app.form.draft, before_draft);
    assert!(saved(&from).is_empty());
    let toast = app.toasts.last().expect("error toast");
    assert_eq!(toast.tone, Tone::Red);
    assert!(toast.text.starts_with(app.lang.err_import_settings()));
    let _ = ctx;
}
