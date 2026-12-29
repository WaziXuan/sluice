//! The small windows: `--confirm <id>` asks about a download from the browser,
//! `--progress <id>` follows one, `--done <id>` says that one is complete.

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Panel,
    Response, Sense, Ui, vec2,
};
use sluice_core::protocol::{AfterAction, Command};
use sluice_core::{CaptureMode, TaskKind, TaskState, TaskView};

use crate::app::{App, Intent, Mode, Small};
use crate::dialogs::{buttons, cached_free_disk, low_disk_note, variant_menu};
use crate::fmt;
use crate::i18n::Lang;
use crate::model::{self, RecoveryStep, Status};
use crate::theme::*;
use crate::widgets::*;

/// Round the content, and round the buttons below it.
const BODY: Margin = Margin {
    left: 24,
    right: 24,
    top: 20,
    bottom: 0,
};
const FOOT: Margin = Margin {
    left: 24,
    right: 24,
    top: 16,
    bottom: 20,
};

/// The sizes the windows open with: what their usual content needs, so that they need not
/// change right away. The question grows with a choice of qualities.
pub const CONFIRM_SIZE: [f32; 2] = [520.0, 224.0];
pub const PROGRESS_SIZE: [f32; 2] = [460.0, 184.0];
pub const DONE_SIZE: [f32; 2] = [460.0, 128.0];
pub const AFTER_ALL_SIZE: [f32; 2] = [460.0, 145.0];
/// All buttons fit into this width in both languages.
pub const MIN_SIZE: [f32; 2] = [440.0, 120.0];

/// Where the controls of the question begin, right of their labels; see `form_row`.
const LABEL: f32 = 78.0;
/// A line that says how it stands is as high when all is well as when something is wrong.
const LINE: f32 = 20.0;
/// Text without a frame lines up with the text in the fields.
const INSET: f32 = 10.0;
const NAME_ID: &str = "confirm-name";

/// A line that is too long loses its middle: both the start of a name and its ending, both
/// the drive and the last folder say something. `tail` is where the ending begins.
fn cut_middle(ui: &mut Ui, whole: &str, tail: usize, font: FontId, color: Color32) -> Response {
    let room = ui.available_width();
    let p = ui.painter().clone();
    let all = p.layout_no_wrap(whole.to_owned(), font.clone(), color);
    if all.size().x <= room {
        let (r, resp) = ui.allocate_exact_size(all.size(), Sense::hover());
        p.galley(r.min, all, color);
        return resp;
    }
    // A long last folder must leave room for the drive.
    let end = cut(&p, &whole[tail..], font.clone(), color, room * 0.7);
    let start = cut(&p, &whole[..tail], font, color, room - end.size().x);
    let size = vec2(start.size().x + end.size().x, all.size().y);
    let (r, resp) = ui.allocate_exact_size(size, Sense::hover());
    p.galley(r.min + vec2(start.size().x, 0.0), end, color);
    p.galley(r.min, start, color);
    resp.on_hover_text(whole)
}

/// Where the ending of a file name begins: its type and a few letters before that.
fn name_tail(name: &str) -> usize {
    name.char_indices().rev().nth(9).map_or(0, |(at, _)| at)
}

/// Where the last folder of a path begins.
fn folder_tail(dir: &str) -> usize {
    dir.trim_end_matches('\\').rfind('\\').unwrap_or(0)
}

/// Until the server has said a name, the address stands for it.
fn name_of(task: &TaskView) -> &str {
    match task.file_name.as_str() {
        "" => &task.url,
        name => name,
    }
}

/// Whether `percent_text` has something to say.
fn share_known(task: &TaskView) -> bool {
    task.total.is_some_and(|t| t > 0) || task.pieces_done.is_some_and(|(_, all)| all > 0)
}

/// The symbol of the file, its name, and a line about it. When `draggable` is set, returns
/// whether a primary drag started on the file icon or file name.
fn file_head(
    ui: &mut Ui,
    task: &TaskView,
    lang: Lang,
    draggable: bool,
    line: impl FnOnce(&mut Ui),
) -> bool {
    let mut dragged = false;
    let drag_sense = Sense::CLICK | Sense::DRAG;
    let drag_tip = lang.t("拖出文件", "Drag file");
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        let name = name_of(task);
        let icon_rect = kind(ui, name, task.kind);
        if draggable {
            let resp = ui
                .interact(
                    icon_rect,
                    Id::new(("small-drag-icon", task.id.0)),
                    drag_sense,
                )
                .on_hover_cursor(egui::CursorIcon::Grab)
                .on_hover_text(drag_tip);
            dragged |= resp.drag_started_by(egui::PointerButton::Primary);
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            // Lines of text, not of buttons.
            ui.spacing_mut().interact_size.y = 0.0;
            let font = FontId::new(15.0, semibold());
            let name_resp = cut_middle(ui, name, name_tail(name), font, text());
            if draggable {
                let resp = ui
                    .interact(
                        name_resp.rect.expand2(vec2(2.0, 2.0)),
                        Id::new(("small-drag-name", task.id.0)),
                        drag_sense,
                    )
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(drag_tip);
                dragged |= resp.drag_started_by(egui::PointerButton::Primary);
            }
            line(ui);
        });
    });
    dragged
}

fn kind(ui: &mut Ui, name: &str, kind: TaskKind) -> egui::Rect {
    let (r, _) = ui.allocate_exact_size(vec2(32.0, 40.0), Sense::hover());
    // The symbol itself, not the empty room round it, begins at the edge.
    let r = egui::Rect::from_min_size(r.min - vec2(8.0, 0.0), vec2(40.0, 40.0));
    file_tile(ui.painter(), r, sluice_core::Category::of(name, kind));
    r
}

/// Something is wrong: the symbol has the colour, the sentence is for reading.
fn trouble(ui: &mut Ui, icon: char, tone: Tone, what: &str) {
    ui.add_space(2.0);
    ui.horizontal_top(|ui| {
        ui.set_min_height(LINE - 2.0);
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(ico(icon, 16.0, tone.solid()));
        wrap_label(ui, what, 12.0, text());
    });
}

/// What was asked is taking a moment. A quick answer shows nothing.
fn slow(ctx: &egui::Context, s: &Small, now: f64) -> bool {
    const MOMENT: f64 = 0.4;
    if s.waiting == 0 {
        return false;
    }
    let left = MOMENT - (now - s.sent_at);
    if left > 0.0 {
        crate::app::wake(ctx, left);
    }
    left <= 0.0
}

/// Returns the height that all of it needs.
fn small_frame(ui: &mut Ui, foot: impl FnOnce(&mut Ui), body: impl FnOnce(&mut Ui)) -> f32 {
    let frame = Frame::new().fill(bg());
    let foot = Panel::bottom("buttons")
        .resizable(false)
        .show_separator_line(false)
        .frame(frame.inner_margin(FOOT))
        .show(ui, foot);
    let body = egui::CentralPanel::default()
        .frame(frame.inner_margin(BODY))
        .show(ui, |ui| {
            let top = ui.max_rect().top();
            ui.vertical(body).response.rect.bottom() - top
        });
    (foot.response.rect.height() + body.inner + f32::from(BODY.top)).ceil()
}

/// Enter starts or opens, except where the keyboard is at a button: there it presses that.
fn enter(ui: &mut Ui) -> bool {
    let at = ui.memory(|m| m.focused());
    at.is_none_or(|id| id == Id::new(NAME_ID))
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
}

/// Ctrl+Enter opens the containing folder, except where a non-default button holds focus.
fn ctrl_enter(ui: &mut Ui) -> bool {
    let at = ui.memory(|m| m.focused());
    at.is_none_or(|id| id == Id::new(NAME_ID))
        && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter))
}

fn esc(ui: &mut Ui) -> bool {
    // A menu that is open closes with it, and nothing else.
    !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
}

impl App {
    /// What the window shows when there is nothing to ask or tell any more.
    fn small_notice(&mut self, ui: &mut Ui) -> bool {
        let lang = self.lang;
        let Some(s) = &self.small else { return true };
        if s.task.is_some() && !s.gone {
            return false;
        }
        let (gone, error) = (s.gone, s.error.clone());
        let offline = self.offline();
        let (mut close, mut start) = (false, false);
        small_frame(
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
                    ui.label(txt(lang.gone(), 13.0, text()));
                } else if let Some(e) = error {
                    trouble(ui, I_FAILED, Tone::Red, &e);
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
        if close || esc(ui) {
            self.close_small();
        }
        true
    }

    fn offline(&self) -> bool {
        self.offline_reason.is_some() && !self.connected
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
        let demo = self.demo;
        let now = ui.input(|i| i.time);
        let Some(mut s) = self.small.take() else {
            return;
        };
        if let Some(folder) = s.folder.poll() {
            s.dir = Some(folder);
        }
        let task = s.task.clone().expect("checked by small_notice");
        let busy = s.waiting > 0 || s.closing;
        // Not while the folder is chosen: its window has the keys then.
        let keys = keys_count(&mut s, &ctx) && !s.folder.is_open();
        // Esc puts the question away unanswered; the list keeps it.
        let (go_key, leave) = (enter(ui) && keys, esc(ui) && keys);
        let (mut go, mut later, mut cancel) = (go_key, false, false);
        let slow = slow(ui.ctx(), &s, now);
        let height = small_frame(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    if slow {
                        busy_mark(ui);
                    }
                    buttons(ui, |ui| {
                        if slow {
                            ui.disable();
                        }
                        go |= primary_button(ui, lang.act_download()).clicked();
                        later = button(ui, lang.act_later()).clicked();
                        cancel = button(ui, lang.act_cancel()).clicked();
                    });
                });
            },
            |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.horizontal_top(|ui| {
                    ui.allocate_ui(vec2(LABEL, 40.0), |ui| {
                        ui.set_min_width(LABEL);
                        let name = s.file_name.trim();
                        let name = if name.is_empty() { &task.url } else { name };
                        kind(ui, name, task.kind);
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let font = FontId::new(14.0, semibold());
                        let edit = line_edit(&mut s.file_name, NAME_ID, lang.auto_name());
                        let field = field(ui, edit.font(font));
                        if field.changed() {
                            s.name_edited = !s.file_name.trim().is_empty();
                        }
                        if s.file_name.chars().count() > 40 && !field.has_focus() {
                            field.on_hover_text(&s.file_name);
                        }
                        about_link(ui, lang, &task);
                    });
                });
                ui.add_space(4.0);
                form_row(ui, lang.save_to(), |ui| {
                    let dir = s.dir.clone().unwrap_or_else(|| task.dir.clone());
                    buttons(ui, |ui| {
                        if button(ui, lang.act_choose()).clicked() {
                            s.folder.open(&ctx, dir.clone(), lang.save_to());
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add_space(INSET);
                            let dir = dir.display().to_string();
                            cut_middle(ui, &dir, folder_tail(&dir), plain(13.0), text());
                        });
                    });
                });
                if task.variants.len() > 1 {
                    form_row(ui, lang.quality(), |ui| {
                        variant_menu(ui, lang, &task.variants, &mut s.variant);
                    });
                }
                form_row(ui, "", |ui| {
                    if check(ui, lang.always_start(), s.always).clicked() {
                        s.always = !s.always;
                    }
                });
                if !demo {
                    let target_dir = s.dir.as_deref().unwrap_or(&task.dir);
                    if let Some(warn) = task.total.filter(|t| *t > 0).and_then(|total| {
                        low_disk_note(lang, Some(total), cached_free_disk(&ctx, target_dir, now))
                    }) {
                        trouble(ui, I_WARN, Tone::Yellow, &warn);
                    }
                }
                if let Some(e) = &s.error {
                    trouble(ui, I_FAILED, Tone::Red, e);
                }
            },
        );
        let always = s.always;
        let id = s.id;
        let confirm = Command::Confirm {
            id,
            dir: s.dir.clone(),
            file_name: s.name_edited.then(|| s.file_name.trim().to_string()),
            connections: None,
            variant: s.variant.clone(),
        };
        self.small = Some(s);
        self.fit(&ctx, height);
        if busy {
            return;
        }
        if leave {
            self.close_small();
        } else if cancel {
            let delete_file = false;
            let command = Command::Remove { id, delete_file };
            self.small_requests(vec![command], lang.err_cancel());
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
                commands.push(Command::SetSettings {
                    settings,
                    only: Some(vec!["capture".into()]),
                });
            }
            self.small_requests(commands, lang.err_confirm());
        }
    }

    /// Sends these in order; the window closes when all have been answered.
    fn small_requests(&mut self, commands: Vec<Command>, failing: &'static str) {
        self.sending(commands.len(), failing);
        if let Some(s) = &mut self.small {
            s.closing = self.demo;
        }
        for command in commands {
            self.request(command, Intent::Small);
        }
    }

    /// Sends one after which the window stays.
    fn small_step(&mut self, command: Command, failing: &'static str) {
        self.sending(1, failing);
        self.request(command, Intent::SmallStep);
    }

    fn sending(&mut self, answers: usize, failing: &'static str) {
        if let Some(s) = &mut self.small {
            s.waiting = if self.demo { 0 } else { answers };
            (s.failing, s.sent_at, s.error) = (failing, self.now, None);
        }
    }

    /// The answered confirm window becomes the progress window.
    pub fn follow_progress(&mut self, id: sluice_core::TaskId, ctx: &egui::Context) {
        self.mode = Mode::Progress(id);
        if let Some(s) = &mut self.small {
            (s.always, s.fitted) = (false, PROGRESS_SIZE[1]);
        }
        self.resize_small(ctx, PROGRESS_SIZE);
    }

    /// Another file, a choice of qualities or an error takes more or less room.
    fn fit(&mut self, ctx: &egui::Context, height: f32) {
        let Some(s) = &mut self.small else { return };
        // Ctrl and + makes all of it larger, the window too.
        let zoom = ctx.zoom_factor();
        let before = std::mem::replace(&mut s.fitted, height * zoom);
        let window = ctx.content_rect().size();
        if before != height * zoom && (window.y - height).abs() > 1.0 {
            self.resize_small(ctx, [window.x.max(MIN_SIZE[0]), height]);
        }
    }

    fn resize_small(&mut self, ctx: &egui::Context, [w, h]: [f32; 2]) {
        if let Some(s) = &mut self.small {
            s.resized = crate::win::area().map(|area| (area, self.now));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(w, h)));
    }

    /// Windows lets a background program open its window only behind the browser, so
    /// small windows start on top and become ordinary ones right after. Also keeps the
    /// progress readable on the taskbar.
    pub fn settle_small(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.small else { return };
        if self.demo {
            if matches!(self.mode, Mode::Progress(_)) {
                s.closes_in = Some(DONE_STAYS);
            }
            return;
        }
        let opened = *s.opened.get_or_insert(self.now);
        if let (Some((before, since)), Some(now)) = (s.resized, crate::win::area()) {
            if before != now {
                s.resized = None;
                // Only right after it opened is nobody using it yet.
                crate::win::keep_corner(before, self.now - opened < 1.5);
            } else if self.now - since > 0.5 {
                s.resized = None;
            }
        }
        if s.title.is_empty() && ctx.cumulative_frame_nr() > 2 {
            s.title = " ".into();
            if self.mode != Mode::AfterAll {
                let normal = egui::WindowLevel::Normal;
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(normal));
            }
        }
        if !matches!(self.mode, Mode::Progress(_)) || s.title.is_empty() {
            return;
        }
        let Some(t) = &s.task else { return };
        let title = match t.state {
            TaskState::Done => format!("{} - {}", self.lang.done_title(), t.file_name),
            // Without a name or a size yet, what it is doing says more than a dash.
            _ if t.file_name.is_empty() || !share_known(t) => {
                let doing = model::status_of(&t.state).label(self.lang);
                format!("{doing} {}", name_of(t))
            }
            _ => format!("{} {}", fmt::percent_text(t), t.file_name),
        };
        if s.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            s.title = title;
        }
        let (over, in_use) = ctx.input(|i| {
            let over = i.pointer.has_pointer();
            (over, over || !i.events.is_empty())
        });
        let left = done_time_left(s, self.now, in_use);
        s.closes_in = left.map(|left| if over { f64::INFINITY } else { left });
        match left {
            Some(left) if left <= 0.0 => s.closing = true,
            // Once for each number shown; the mouse that leaves wakes it by itself.
            Some(left) if !over => crate::app::wake(ctx, left - (left.ceil() - 1.0)),
            _ => {}
        }
    }

    pub fn progress_ui(&mut self, ui: &mut Ui) {
        if self.small_notice(ui) {
            return;
        }
        let lang = self.lang;
        let offline = self.offline();
        let now = ui.input(|i| i.time);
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
        // Only the main window can help with these.
        let expired = model::needs_relink(&task.state);
        let hopeless = model::next_step(&task.state) == Some(RecoveryStep::ExplainLimits);
        let pauses = model::can_pause(&task.state);
        let resumes = model::can_resume(&task.state) && !hopeless;
        s.cancel_since = s.cancel_since.filter(|since| now - since < CANCEL_ASKS);
        let mut hide = false;
        if esc(ui) {
            // First the question, then the window.
            hide = s.cancel_since.take().is_none();
        }
        if let Some(since) = s.cancel_since {
            crate::app::wake(ui.ctx(), since + CANCEL_ASKS - now);
        }
        let mut since = s.cancel_since;
        let asks = since.is_some();
        let shown = [offline, expired, pauses, resumes, failed, asks];
        let ripe = buttons_ripe(&mut s, now, bits(&shown));
        let (mut main, mut start, mut cancel, mut send) = (false, false, false, None);
        let slow = slow(ui.ctx(), &s, now);
        let height = small_frame(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    if slow {
                        busy_mark(ui);
                    }
                    if slow || offline {
                        // Nothing to cancel with.
                    } else if asks {
                        // Where the pointer is, so that a double click cancels nothing.
                        if button(ui, lang.act_keep()).clicked() {
                            since = None;
                        }
                        cancel = danger_button(ui, lang.act_cancel_sure()).clicked();
                    } else {
                        // Its text, not its unseen frame, begins at the edge.
                        ui.add_space(-ui.spacing().button_padding.x);
                        if quiet_button(ui, lang.act_cancel_download()).clicked() {
                            since = Some(now);
                            ui.ctx().request_repaint();
                        }
                    }
                    buttons(ui, |ui| {
                        if slow {
                            ui.disable();
                        }
                        if offline {
                            start = primary_button(ui, lang.act_start()).clicked();
                        } else if expired {
                            main = primary_button(ui, lang.act_show_main()).clicked();
                        } else if pauses {
                            if task.retry.is_some()
                                && primary_ico_button(ui, I_PLAY, lang.act_retry_now()).clicked()
                            {
                                send = Some((Command::Resume { id }, lang.err_resume()));
                            }
                            if ico_button(ui, I_PAUSE, lang.act_pause()).clicked() {
                                send = Some((Command::Pause { id }, lang.err_pause()));
                            }
                        } else if resumes {
                            let label = if failed {
                                lang.act_retry()
                            } else {
                                lang.act_resume()
                            };
                            if primary_ico_button(ui, I_PLAY, label).clicked() {
                                send = Some((Command::Resume { id }, lang.err_resume()));
                            }
                        }
                        hide |= button(ui, lang.act_hide()).clicked();
                    });
                });
            },
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                file_head(ui, &task, lang, false, |ui| {
                    about_progress(ui, lang, &task);
                });
                ui.add_space(16.0);
                let bar = vec2(ui.available_width(), 12.0);
                let (bar, _) = ui.allocate_exact_size(bar, Sense::hover());
                crate::views::paint_pieces(ui.painter(), bar, &task);
                ui.add_space(8.0);
                if offline {
                    trouble(ui, I_WARN, Tone::Yellow, lang.offline_title());
                } else if let Some(e) = &s.error {
                    trouble(ui, I_FAILED, Tone::Red, e);
                } else if let TaskState::Failed { error } = &task.state {
                    trouble(ui, I_FAILED, Tone::Red, &model::failure_text(lang, error));
                } else if let Some(why) = crate::views::waiting_retry(ui.ctx(), lang, &task) {
                    trouble(ui, I_WARN, Tone::Yellow, &why);
                } else {
                    status_line(ui, lang, &task);
                }
            },
        );
        s.cancel_since = since;
        self.small = Some(s);
        self.fit(ui.ctx(), height);
        if hide {
            self.close_small();
        } else if !ripe || self.small.as_ref().is_some_and(|s| s.waiting > 0) {
            // These buttons came up under a click that was meant for others.
        } else if cancel {
            let delete_file = false;
            let command = Command::Remove { id, delete_file };
            self.small_requests(vec![command], lang.err_cancel());
        } else if main {
            self.small_requests(vec![Command::ShowWindow], lang.err_show());
        } else if start {
            self.start_daemon();
        } else if let Some((command, failing)) = send {
            self.small_step(command, failing);
        }
    }

    pub fn done_ui(&mut self, ui: &mut Ui) {
        if self.small_notice(ui) {
            return;
        }
        let lang = self.lang;
        let now = ui.input(|i| i.time);
        let Some(mut s) = self.small.take() else {
            return;
        };
        let task = s.task.clone().expect("checked by small_notice");
        let ripe = buttons_ripe(&mut s, now, u8::MAX);
        let (mut open, mut folder, mut close, mut drag) =
            (enter(ui), ctrl_enter(ui), esc(ui), false);
        let height = small_frame(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    if let Some(left) = s.closes_in {
                        let text = if left.is_finite() {
                            lang.closes_in(left.ceil().max(1.0) as u32)
                        } else {
                            lang.stays_open().into()
                        };
                        let at = ui.max_rect().left_center();
                        let left = Align2::LEFT_CENTER;
                        paint_tabular(ui.painter(), at, left, &text, plain(12.0), text3());
                    }
                    buttons(ui, |ui| {
                        open |= primary_ico_button(ui, I_OPEN, lang.act_open())
                            .on_hover_text("Enter")
                            .clicked();
                        folder |= ico_button(ui, I_FOLDER, lang.act_open_folder())
                            .on_hover_text("Ctrl+Enter")
                            .clicked();
                        close |= button(ui, lang.act_close()).clicked();
                    });
                });
            },
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                drag = file_head(ui, &task, lang, true, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(ico(I_CHECK, 16.0, success()));
                        let size = fmt::size_text(&task);
                        let what = format!("{} · {size} · ", lang.done_title());
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(txt(what, 12.0, text2()));
                        let dir = task.dir.display().to_string();
                        cut_middle(ui, &dir, folder_tail(&dir), plain(12.0), text2());
                    });
                });
                if let Some(e) = &s.error {
                    ui.add_space(12.0);
                    trouble(ui, I_FAILED, Tone::Red, e);
                }
            },
        );
        (open, folder) = (open && ripe, folder && ripe);
        let file = task.dir.join(&task.file_name);
        if drag {
            self.pending_drag = vec![file.clone()];
        } else if open && !(file.exists() && crate::win::shell_open(&file)) {
            s.error = Some(lang.err_open().to_string());
        } else if folder {
            #[cfg(not(test))]
            if file.exists() {
                crate::win::show_in_folder(&file);
            } else {
                crate::win::shell_open(&task.dir);
            }
        }
        let leave = close || folder || (open && s.error.is_none());
        self.small = Some(s);
        self.fit(ui.ctx(), height);
        if leave {
            self.close_small();
        }
    }

    pub fn after_all_ui(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let now = ui.input(|i| i.time);
        let Some(mut s) = self.small.take() else {
            return;
        };
        let after = self.around.as_ref().map(|a| a.after).unwrap_or_default();
        let error = s.error.clone();
        // Guard `run_now` against stray clicks/keys on popup or mode transitions.
        let opened = *s.opened.get_or_insert(now);
        if !ui.input(|i| i.key_down(Key::Enter)) {
            s.keys_count = true;
        }
        let ripe = buttons_ripe(&mut s, now, u8::from(after.action != AfterAction::None));
        if let Some((_, since)) = s.buttons {
            let left = BUTTONS_RIPE - (now - since);
            if left > 0.0 {
                crate::app::wake(ui.ctx(), left);
            }
        }
        let open_left = BUTTONS_RIPE - (now - opened);
        if open_left > 0.0 {
            crate::app::wake(ui.ctx(), open_left);
        }
        let settled = open_left <= 0.0 && s.keys_count;
        let busy = s.waiting > 0 || s.closing;
        let slow = slow(ui.ctx(), &s, now);
        let run_allowed = ripe && settled && !busy;
        let (mut run_now, mut cancel) = (false, false);
        let (icon, tone) = match after.action {
            AfterAction::Shutdown => (I_WARN, Tone::Red),
            _ => (I_CLOCK, Tone::Accent),
        };
        let height = small_frame(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    if slow {
                        busy_mark(ui);
                    }
                    buttons(ui, |ui| {
                        let act_label = match after.action {
                            AfterAction::Shutdown => lang.act_shutdown_now(),
                            _ => lang.act_sleep_now(),
                        };
                        if after.action != AfterAction::None {
                            ui.add_enabled_ui(!slow, |ui| {
                                run_now = match after.action {
                                    AfterAction::Shutdown => danger_button(ui, act_label).clicked(),
                                    _ => primary_button(ui, act_label).clicked(),
                                };
                            });
                        }
                        cancel = button(ui, lang.act_cancel()).clicked();
                    });
                });
            },
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.label(ico(icon, 24.0, tone.solid()));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let title = match after.action {
                            AfterAction::Shutdown => lang.after_shutdown_title(),
                            AfterAction::Sleep => lang.after_sleep_title(),
                            AfterAction::None => lang.set_after_all(),
                        };
                        ui.label(sbt(title, 15.0, text()));
                        if let Some(secs) = after.countdown_secs {
                            wrap_label(
                                ui,
                                &lang.after_countdown_body(after.action, secs),
                                13.0,
                                text2(),
                            );
                        } else if after.action != AfterAction::None {
                            wrap_label(ui, lang.set_after_all_note(), 13.0, text2());
                        } else {
                            wrap_label(ui, lang.connecting(), 13.0, text2());
                        }
                    });
                });
                if let Some(secs) = after.countdown_secs
                    && after.action != AfterAction::None
                {
                    ui.add_space(12.0);
                    let bar = vec2(ui.available_width(), 6.0);
                    let (bar_rect, _) = ui.allocate_exact_size(bar, Sense::hover());
                    let fraction = (f32::from(secs) / 60.0).clamp(0.0, 1.0);
                    progress_bar(ui.painter(), bar_rect, fraction, tone.solid());
                }
                if let Some(e) = &error {
                    ui.add_space(8.0);
                    trouble(ui, I_FAILED, Tone::Red, e);
                }
            },
        );
        let closing = s.closing;
        self.small = Some(s);
        self.fit(ui.ctx(), height);
        // Cancelling sleep/shutdown is never gated on `ripe`/`settled` and always overrides `run_now`.
        if esc(ui) {
            cancel = true;
        }
        if cancel && !closing {
            if let Some(around) = &mut self.around {
                around.after = sluice_core::protocol::AfterStatus {
                    action: AfterAction::None,
                    countdown_secs: None,
                };
            }
            self.small_requests(
                vec![Command::SetAfterAction {
                    action: AfterAction::None,
                }],
                lang.err_after(),
            );
        } else if run_now && run_allowed {
            self.small_requests(vec![Command::RunAfterActionNow], lang.err_after());
        }
    }
}

/// What is known about a file before it is downloaded, and where it comes from.
fn about_link(ui: &mut Ui, lang: Lang, task: &TaskView) {
    let mut facts = vec![match task.total {
        Some(total) => fmt::fmt_size(total),
        None => lang.size_unknown().to_string(),
    }];
    if task.kind == TaskKind::Hls {
        facts.insert(0, lang.hls_video().into());
    }
    facts.extend(host(&task.url).map(str::to_string));
    ui.spacing_mut().interact_size.y = 0.0;
    ui.horizontal(|ui| {
        ui.add_space(INSET);
        one_line(ui, &facts.join(" · "), 12.0, text3());
    });
}

/// How much is here, of how much, and from where.
fn about_progress(ui: &mut Ui, lang: Lang, task: &TaskView) {
    let count = match task.total {
        None if task.done == 0 => lang.size_unknown().to_string(),
        _ => fmt::fmt_size(task.done),
    };
    let mut rest = Vec::new();
    if let Some(total) = task.total {
        rest.push(format!(" / {}", fmt::fmt_size(total)));
    }
    if let Some((n, all)) = task.pieces_done {
        rest.push(format!(" · {} {n}/{all}", lang.segments()));
    }
    rest.extend(host(&task.url).map(|host| format!(" · {host}")));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let room = ui.available_width();
        ui.label(cut(ui.painter(), &count, plain(12.0), text3(), room));
        one_line(ui, &rest.concat(), 12.0, text3());
    });
}

/// How far, how fast and how long still. None of the numbers moves another.
fn status_line(ui: &mut Ui, lang: Lang, task: &TaskView) {
    ui.spacing_mut().interact_size.y = LINE;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let status = model::status_of(&task.state);
        let tone = crate::views::tone_of(&task.state);
        ui.label(ico(
            crate::views::state_icon(&task.state),
            16.0,
            tone.solid(),
        ));
        let count = |ui: &mut Ui, what: &str, font: FontId, color: Color32| {
            let job = tabular(ui.painter(), what, font, color);
            ui.label(job);
        };
        if share_known(task) {
            let percent = fmt::percent_text(task);
            count(ui, &percent, FontId::new(13.0, semibold()), text());
        }
        if status == Status::Running && task.bytes_per_sec > 0 {
            let speed = fmt::fmt_speed(task.bytes_per_sec);
            count(ui, &speed, plain(12.0), text2());
        } else {
            ui.label(txt(status.label(lang), 12.0, text2()));
        }
        if task.eta_secs.is_some() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let left = fmt::fmt_eta(lang, task.eta_secs);
                count(ui, &left, plain(12.0), text2());
                ui.label(txt(lang.col_eta(), 12.0, text3()));
            });
        }
    });
}

/// Seconds that "Cancel download" waits for the second click.
const CANCEL_ASKS: f64 = 5.0;

fn bits(all: &[bool]) -> u8 {
    all.iter().fold(0, |bits, on| bits << 1 | u8::from(*on))
}

/// Seconds that newly appeared or changed buttons ignore stray clicks.
const BUTTONS_RIPE: f64 = 0.4;

/// Whether the buttons have been there long enough to be meant by a click. They change by
/// themselves when a download ends or fails, maybe just under a finger that wants another.
fn buttons_ripe(s: &mut Small, now: f64, set: u8) -> bool {
    match s.buttons {
        Some((old, since)) if old == set => now - since >= BUTTONS_RIPE,
        Some(_) => {
            s.buttons = Some((set, now));
            false
        }
        None => {
            s.buttons = Some((set, f64::NEG_INFINITY));
            true
        }
    }
}

/// The question comes up while the user may be typing elsewhere: a key meant for that
/// must not answer it. So Enter and Esc count only after a moment, once both are up.
fn keys_count(s: &mut Small, ctx: &egui::Context) -> bool {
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
fn done_time_left(s: &mut Small, now: f64, in_use: bool) -> Option<f64> {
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
