//! The small windows: `--confirm <id>` asks about a download from the browser,
//! `--progress <id>` follows one, `--done <id>` says that one is complete.

use eframe::egui::{
    self, Align, FontId, Frame, Key, Layout, Margin, Modifiers, Panel, Sense, Ui, vec2,
};
use sluice_core::protocol::Command;
use sluice_core::{CaptureMode, TaskKind, TaskState, TaskView};

use crate::app::{App, Intent, Mode};
use crate::dialogs::{buttons, variant_menu};
use crate::fmt;
use crate::model::{self, Status};
use crate::theme::*;
use crate::widgets::*;

const SPACE: Margin = Margin {
    left: 24,
    right: 24,
    top: 20,
    bottom: 18,
};

pub const PROGRESS_SIZE: [f32; 2] = [460.0, 226.0];

/// The file as a tile, its name and a line about it.
fn file_head(ui: &mut Ui, task: Option<&TaskView>, name: &str, note: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
        let kind = task.map_or(TaskKind::Http, |t| t.kind);
        file_tile(ui.painter(), r, sluice_core::Category::of(name, kind));
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.add_space(1.0);
            let font = FontId::new(15.0, semibold());
            let g = cut(ui.painter(), name, font, text(), ui.available_width());
            let elided = g.elided;
            let (r, resp) = ui.allocate_exact_size(g.size(), Sense::hover());
            ui.painter().galley(r.min, g, text());
            if elided {
                resp.on_hover_text(name);
            }
            one_line(ui, note, 12.0, text3());
        });
    });
}

impl App {
    /// Returns the height that all of it needs.
    fn small_frame(
        &self,
        ui: &mut Ui,
        foot: impl FnOnce(&mut Ui),
        body: impl FnOnce(&mut Ui),
    ) -> f32 {
        let frame = Frame::new().fill(bg());
        let foot = Panel::bottom("buttons")
            .resizable(false)
            .show_separator_line(false)
            .frame(frame.inner_margin(SPACE))
            .show(ui, foot);
        let body = egui::CentralPanel::default()
            .frame(frame.inner_margin(SPACE))
            .show(ui, |ui| {
                body(ui);
                ui.cursor().top() - ui.max_rect().top()
            });
        foot.response.rect.height() + body.inner + f32::from(SPACE.top)
    }

    /// What the window shows when there is nothing to ask or tell any more.
    fn small_notice(&mut self, ui: &mut Ui) -> bool {
        let lang = self.lang;
        let Some(s) = &self.small else { return true };
        if s.task.is_some() && !s.gone {
            return false;
        }
        let (gone, error) = (s.gone, s.error.clone());
        let offline = self.offline_reason.is_some() && !self.connected;
        let (mut close, mut start) = (false, false);
        self.small_frame(
            ui,
            |ui| {
                buttons(ui, |ui| {
                    if offline {
                        start = primary_button(ui, lang.act_start()).clicked();
                    }
                    close = button(ui, lang.act_close()).clicked();
                });
            },
            |ui| {
                if gone {
                    ui.label(txt(lang.gone(), 13.0, text2()));
                } else if let Some(e) = error {
                    wrap_label(ui, &e, 13.0, danger());
                } else if offline {
                    ui.label(sbt(lang.offline_title(), 15.0, text()));
                    wrap_label(ui, lang.offline_body(), 13.0, text2());
                } else {
                    ui.horizontal(|ui| {
                        busy_mark(ui);
                        ui.label(txt(lang.connecting(), 13.0, text2()));
                    });
                }
            },
        );
        if start {
            self.start_daemon();
        }
        if close || ui.input(|i| i.key_pressed(Key::Escape)) {
            self.close_small();
        }
        true
    }

    fn close_small(&mut self) {
        if let Some(s) = &mut self.small {
            s.closing = true;
        }
    }

    pub fn confirm_ui(&mut self, ui: &mut Ui) {
        if self.small_notice(ui) {
            return;
        }
        let ctx = ui.ctx().clone();
        let lang = self.lang;
        let Some(mut s) = self.small.take() else {
            return;
        };
        if let Some(folder) = s.folder.poll() {
            s.dir = Some(folder);
        }
        let task = s.task.clone().expect("checked by small_notice");
        let busy = s.waiting > 0 || s.closing;
        let hit = |k| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        let (mut go, mut later, mut cancel) = (hit(Key::Enter), false, hit(Key::Escape));
        if !keys_count(&mut s, &ctx) {
            (go, cancel) = (false, false);
        }
        let height = self.small_frame(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    if check(ui, lang.always_start(), s.always).clicked() {
                        s.always = !s.always;
                    }
                    buttons(ui, |ui| {
                        if busy {
                            ui.disable();
                        }
                        go |= primary_button(ui, lang.act_download()).clicked();
                        later = button(ui, lang.act_later()).clicked();
                        cancel |= button(ui, lang.act_cancel()).clicked();
                    });
                });
            },
            |ui| {
                let mut facts = vec![match task.total {
                    Some(total) => fmt::fmt_size(total),
                    None => lang.size_unknown().to_string(),
                }];
                if task.kind == TaskKind::Hls {
                    facts.insert(0, lang.hls_video().into());
                }
                facts.extend(host(&task.url).map(str::to_string));
                let name = s.file_name.trim();
                let name = if name.is_empty() { &task.url } else { name };
                file_head(ui, Some(&task), name, &facts.join(" · "));
                ui.add_space(16.0);
                form_row(ui, lang.file_name(), |ui| {
                    let edit = line_edit(&mut s.file_name, "confirm-name", lang.auto_name());
                    if field(ui, edit).changed() {
                        s.name_edited = !s.file_name.trim().is_empty();
                    }
                });
                form_row(ui, lang.save_to(), |ui| {
                    let dir = s.dir.clone().unwrap_or_else(|| task.dir.clone());
                    buttons(ui, |ui| {
                        if button(ui, lang.act_choose()).clicked() {
                            s.folder.open(&ctx, dir.clone(), lang.save_to());
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            one_line(ui, &dir.display().to_string(), 13.0, text());
                        });
                    });
                });
                if task.variants.len() > 1 {
                    form_row(ui, lang.quality(), |ui| {
                        variant_menu(ui, lang, &task.variants, &mut s.variant);
                    });
                }
                if let Some(e) = &s.error {
                    ui.add_space(4.0);
                    wrap_label(ui, e, 12.0, danger());
                }
            },
        );
        let always = s.always;
        let id = s.id;
        // Another file, a choice of qualities or an error takes more or less room.
        let fitted = std::mem::replace(&mut s.fitted, height.ceil());
        let confirm = Command::Confirm {
            id,
            dir: s.dir.clone(),
            file_name: s.name_edited.then(|| s.file_name.trim().to_string()),
            connections: None,
            variant: s.variant.clone(),
        };
        self.small = Some(s);
        let window = ctx.content_rect().size();
        if fitted != height.ceil() && (window.y - height).abs() > 1.0 {
            self.resize_small(&ctx, [window.x, height.ceil()]);
        }
        if busy {
            return;
        }
        if cancel {
            let delete_file = false;
            self.small_requests(vec![Command::Remove { id, delete_file }]);
        } else if go || later {
            let follow = go && !later && self.settings.progress_window && !self.demo;
            if let Some(s) = &mut self.small {
                s.follow = follow;
            }
            let mut commands = vec![confirm];
            if later {
                commands.push(Command::Pause { id });
            }
            if always {
                let mut settings = self.settings.clone();
                settings.capture = CaptureMode::Direct;
                commands.push(Command::SetSettings { settings });
            }
            self.small_requests(commands);
        }
    }

    /// Sends these in order; the window closes when all have been answered.
    fn small_requests(&mut self, commands: Vec<Command>) {
        if let Some(s) = &mut self.small {
            s.waiting = if self.demo { 0 } else { commands.len() };
            s.closing = self.demo;
            s.error = None;
        }
        for command in commands {
            self.request(command, Intent::Small);
        }
    }

    /// The answered confirm window becomes the progress window.
    pub fn follow_progress(&mut self, id: sluice_core::TaskId, ctx: &egui::Context) {
        self.mode = Mode::Progress(id);
        if let Some(s) = &mut self.small {
            s.always = false;
        }
        self.resize_small(ctx, PROGRESS_SIZE);
    }

    fn resize_small(&mut self, ctx: &egui::Context, [w, h]: [f32; 2]) {
        if let Some(s) = &mut self.small {
            s.resized = crate::win::area();
        }
        let min = egui::ViewportCommand::MinInnerSize(vec2(400.0, 190.0));
        ctx.send_viewport_cmd(min);
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(w, h)));
    }

    /// Windows lets a background program open its window only behind the browser, so
    /// small windows start on top and become ordinary ones right after. Also keeps the
    /// progress readable on the taskbar.
    pub fn settle_small(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.small else { return };
        if self.demo {
            return;
        }
        if let (Some(before), Some(now)) = (s.resized, crate::win::area())
            && before != now
        {
            s.resized = None;
            crate::win::keep_corner(before);
        }
        if s.title.is_empty() && ctx.cumulative_frame_nr() > 2 {
            s.title = " ".into();
            let normal = egui::WindowLevel::Normal;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(normal));
        }
        if !matches!(self.mode, Mode::Progress(_)) || s.title.is_empty() {
            return;
        }
        let Some(t) = &s.task else { return };
        let title = match t.state {
            TaskState::Done => format!("{} - {}", self.lang.done_title(), t.file_name),
            _ => format!("{} {}", fmt::percent_text(t), t.file_name),
        };
        if s.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            s.title = title;
        }
        let in_use = ctx.input(|i| i.pointer.has_pointer() || !i.events.is_empty());
        match done_time_left(s, self.now, in_use) {
            Some(left) if left <= 0.0 => s.closing = true,
            Some(left) => crate::app::wake(ctx, left),
            None => {}
        }
    }

    pub fn progress_ui(&mut self, ui: &mut Ui) {
        if self.small_notice(ui) {
            return;
        }
        let lang = self.lang;
        let Some(mut s) = self.small.take() else {
            return;
        };
        let task = s.task.clone().expect("checked by small_notice");
        if task.state == TaskState::Done {
            self.small = Some(s);
            return self.done_ui(ui);
        }
        let id = s.id;
        let failed = matches!(task.state, TaskState::Failed { .. });
        let expired = model::needs_relink(&task.state);
        let mut hide = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let (mut main, mut cancel, mut send) = (false, false, None);
        self.small_frame(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    buttons(ui, |ui| {
                        if expired {
                            main = primary_button(ui, lang.act_show_main()).clicked();
                        } else if model::can_pause(&task.state) {
                            if task.retry.is_some()
                                && primary_ico_button(ui, I_PLAY, lang.act_retry_now()).clicked()
                            {
                                send = Some(Command::Resume { id });
                            }
                            if ico_button(ui, I_PAUSE, lang.act_pause()).clicked() {
                                send = Some(Command::Pause { id });
                            }
                        } else if model::can_resume(&task.state) {
                            let label = if failed {
                                lang.act_retry()
                            } else {
                                lang.act_resume()
                            };
                            if primary_ico_button(ui, I_PLAY, label).clicked() {
                                send = Some(Command::Resume { id });
                            }
                        }
                        hide |= button(ui, lang.act_hide()).clicked();
                        if s.cancelling {
                            cancel = danger_button(ui, lang.act_cancel_sure()).clicked();
                        } else if button(ui, lang.act_cancel_download()).clicked() {
                            s.cancelling = true;
                        }
                    });
                });
            },
            |ui| {
                let size = match task.total {
                    Some(total) => {
                        format!("{} / {}", fmt::fmt_size(task.done), fmt::fmt_size(total))
                    }
                    None if task.done > 0 => fmt::fmt_size(task.done),
                    None => lang.size_unknown().to_string(),
                };
                let mut facts = vec![size];
                if let Some((n, all)) = task.pieces_done {
                    facts.push(format!("{} {n}/{all}", lang.segments()));
                }
                facts.extend(host(&task.url).map(str::to_string));
                let name = match task.file_name.as_str() {
                    "" => &task.url,
                    name => name,
                };
                file_head(ui, Some(&task), name, &facts.join(" · "));
                ui.add_space(14.0);
                let bar = vec2(ui.available_width(), 14.0);
                let (bar, _) = ui.allocate_exact_size(bar, Sense::hover());
                crate::views::paint_pieces(ui.painter(), bar, &task);
                ui.add_space(6.0);
                if let TaskState::Failed { error } = &task.state {
                    one_line(ui, &model::failure_text(lang, error), 12.0, danger());
                } else if let Some(text) = crate::views::waiting_retry(ui.ctx(), lang, &task) {
                    one_line(ui, &text, 12.0, text2());
                } else if let Some(e) = &s.error {
                    one_line(ui, e, 12.0, danger());
                } else {
                    ui.horizontal(|ui| {
                        let status = model::status_of(&task.state);
                        let left = if status == Status::Running && task.bytes_per_sec > 0 {
                            fmt::fmt_speed(task.bytes_per_sec)
                        } else {
                            status.label(lang).to_string()
                        };
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let tone = crate::views::tone_of(&task.state);
                        let icon = crate::views::state_icon(&task.state);
                        ui.label(ico(icon, 16.0, tone.solid()));
                        ui.label(sbt(fmt::percent_text(&task), 13.0, text()));
                        ui.label(txt(left, 12.0, text2()));
                        if task.eta_secs.is_some() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let eta = fmt::fmt_eta(lang, task.eta_secs);
                                ui.label(txt(eta, 12.0, text2()));
                                ui.label(txt(lang.col_eta(), 12.0, text3()));
                                ui.label(ico(I_CLOCK, 15.0, text3()));
                            });
                        }
                    });
                }
            },
        );
        self.small = Some(s);
        if cancel {
            let delete_file = false;
            self.small_requests(vec![Command::Remove { id, delete_file }]);
        } else if main {
            self.small_requests(vec![Command::ShowWindow]);
        } else if hide {
            self.close_small();
        } else if let Some(command) = send {
            self.request(command, Intent::Other);
        }
    }

    pub fn done_ui(&mut self, ui: &mut Ui) {
        if self.small_notice(ui) {
            return;
        }
        let lang = self.lang;
        let Some(mut s) = self.small.take() else {
            return;
        };
        let task = s.task.clone().expect("checked by small_notice");
        let hit = |k| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        let (mut open, mut folder, mut close) = (hit(Key::Enter), false, hit(Key::Escape));
        self.small_frame(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    buttons(ui, |ui| {
                        open |= primary_ico_button(ui, I_OPEN, lang.act_open()).clicked();
                        folder = ico_button(ui, I_FOLDER, lang.act_open_folder()).clicked();
                        close |= button(ui, lang.act_close()).clicked();
                    });
                });
            },
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(ico(I_CHECK, 18.0, success()));
                    ui.label(sbt(lang.done_title(), 14.0, success()));
                });
                ui.add_space(8.0);
                let dir = task.dir.display();
                let note = format!("{} · {dir}", fmt::size_text(&task));
                file_head(ui, Some(&task), &task.file_name, &note);
                if let Some(e) = &s.error {
                    ui.add_space(6.0);
                    wrap_label(ui, e, 12.0, danger());
                }
            },
        );
        let file = task.dir.join(&task.file_name);
        if open && !(file.exists() && crate::win::shell_open(&file)) {
            s.error = Some(lang.err_open().to_string());
        } else if folder {
            if file.exists() {
                crate::win::show_in_folder(&file);
            } else {
                crate::win::shell_open(&task.dir);
            }
        }
        let leave = close || folder || (open && s.error.is_none());
        self.small = Some(s);
        if leave {
            self.close_small();
        }
    }
}

/// The question comes up while the user may be typing elsewhere: a key meant for that
/// must not answer it. So Enter and Esc count only after a moment, once both are up.
fn keys_count(s: &mut crate::app::Small, ctx: &egui::Context) -> bool {
    const MOMENT: f64 = 0.5;
    if s.keys_count {
        return true;
    }
    let (focused, now, held) = ctx.input(|i| {
        let held = i.key_down(Key::Enter) || i.key_down(Key::Escape);
        (i.focused, i.time, held)
    });
    if focused {
        let left = MOMENT - (now - *s.asked_since.get_or_insert(now));
        if left > 0.0 {
            // So that this has been looked at before the first key that counts.
            crate::app::wake(ctx, left);
        } else {
            s.keys_count = !held;
        }
    }
    false
}

/// Seconds a finished progress window is shown once nobody is using it.
const DONE_STAYS: f64 = 8.0;

/// How long a progress window still stays, or `None` if it does not close by itself.
fn done_time_left(s: &mut crate::app::Small, now: f64, in_use: bool) -> Option<f64> {
    let done = s.task.as_ref().is_some_and(|t| t.state == TaskState::Done);
    if !done || s.error.is_some() || s.gone {
        s.idle_since = None;
        return None;
    }
    if in_use {
        s.idle_since = Some(now);
    }
    Some(s.idle_since.get_or_insert(now).max(0.0) + DONE_STAYS - now)
}

fn host(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    host.rsplit('@').next().filter(|h| !h.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_is_shown_without_sign_in() {
        assert_eq!(host("https://me:x@a.test:81/b@c?d"), Some("a.test:81"));
        assert_eq!(host("nonsense"), None);
    }
    #[test]
    fn a_key_meant_for_another_window_does_not_answer_the_question() {
        use crate::app::Options;
        let up = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let down = crate::app::tests::press;
        for key in [Key::Enter, Key::Escape] {
            let ctx = egui::Context::default();
            let options = Options {
                mode: Mode::Confirm(sluice_core::TaskId(1)),
                shot: Some(".".into()),
                ..Default::default()
            };
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = App::new(&cc, options);
            let mut answered = |now: f64, events| {
                let input = egui::RawInput {
                    time: Some(now),
                    events,
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| app.confirm_ui(ui));
                app.small.as_ref().unwrap().closing
            };
            assert!(!answered(10.0, vec![]));
            assert!(!answered(10.2, vec![down(key), up(key)]), "too early");
            assert!(!answered(10.4, vec![down(key)]));
            assert!(!answered(10.9, vec![down(key)]), "still held");
            assert!(!answered(11.0, vec![up(key)]));
            assert!(answered(11.1, vec![down(key)]), "{key:?}");
        }
    }

    #[test]
    fn a_finished_progress_window_closes_once_it_is_left_alone() {
        use crate::app::{Options, Small};
        use sluice_core::TaskId;
        let id = TaskId(1);
        let window = |mode| {
            let ctx = egui::Context::default();
            let mut app = App::new(
                &eframe::CreationContext::_new_kittest(ctx.clone()),
                Options {
                    mode,
                    lang: Some("zh-CN".into()),
                    shot: Some(".".into()),
                    ..Default::default()
                },
            );
            app.demo = false;
            let mut s = Small::new(id);
            let mut task = crate::demo::demo_progress_task(id, ".");
            task.state = TaskState::Done;
            s.apply(&task);
            app.small = Some(s);
            (ctx, app)
        };
        let frame = |ctx: &egui::Context, app: &mut App, now: f64, events| {
            let input = egui::RawInput {
                time: Some(now),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                app.now = now;
                app.settle_small(ui.ctx());
            });
            app.small.as_ref().unwrap().closing
        };
        let over = || vec![egui::Event::PointerMoved(egui::pos2(5.0, 5.0))];
        let left = || vec![egui::Event::PointerGone];

        let (ctx, mut app) = window(Mode::Progress(id));
        for n in 0..5 {
            assert!(!frame(&ctx, &mut app, 1.0 + f64::from(n) * 0.01, vec![]));
        }
        assert!(!frame(&ctx, &mut app, 5.0, over()));
        // The mouse rests on the window for as long as it likes.
        assert!(!frame(&ctx, &mut app, 60.0, vec![]));
        assert!(!frame(&ctx, &mut app, 61.0, left()));
        assert!(!frame(&ctx, &mut app, 68.0, vec![]));
        assert!(frame(&ctx, &mut app, 69.1, vec![]));

        // One that is not finished, or has something to say, stays.
        for (state, error) in [
            (TaskState::Paused, None),
            (TaskState::Done, Some("x".to_string())),
        ] {
            let (ctx, mut app) = window(Mode::Progress(id));
            let s = app.small.as_mut().unwrap();
            s.task.as_mut().unwrap().state = state;
            s.error = error;
            for n in 0..6 {
                assert!(!frame(&ctx, &mut app, 1.0 + f64::from(n) * 100.0, vec![]));
            }
        }
        // So does the window the user asked for in the settings.
        let (ctx, mut app) = window(Mode::Done(id));
        for n in 0..6 {
            assert!(!frame(&ctx, &mut app, 1.0 + f64::from(n) * 100.0, vec![]));
        }
    }

    #[test]
    fn mouse_dialogs_have_no_permanent_hide_option() {
        use crate::app::Options;
        use sluice_core::TaskId;
        for mode in [Mode::Progress(TaskId(1)), Mode::Done(TaskId(1))] {
            let ctx = egui::Context::default();
            let mut app = App::new(
                &eframe::CreationContext::_new_kittest(ctx.clone()),
                Options {
                    mode,
                    lang: Some("zh-CN".into()),
                    shot: Some(".".into()),
                    ..Default::default()
                },
            );
            let out = ctx.run_ui(egui::RawInput::default(), |ui| match mode {
                Mode::Progress(_) => app.progress_ui(ui),
                _ => app.done_ui(ui),
            });
            let labels: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect();
            assert!(!labels.is_empty());
            assert!(!labels.contains(&"以后不再显示"));
        }
    }
}
