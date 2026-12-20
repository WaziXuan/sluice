//! Main window: sidebar, task list (only the visible rows are drawn), details panel.

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontFamily, FontId, Frame, Id, Layout, Margin, Rect,
    Response, ScrollArea, Sense, Stroke, StrokeKind, Ui, vec2,
};
use sluice_core::{Category, TaskId, TaskKind, TaskState, TaskView};

use crate::app::{Act, App, SEARCH_ID, Tuning, View};
use crate::fmt;
use crate::i18n::Lang;
use crate::model::{self, Filter, Mods, Sort, Status};
use crate::motion::{self, Feel, feel, glide};
use crate::theme::*;
use crate::widgets::*;

/// Height of one list row; the virtual list depends on it being constant.
pub const ROW_H: f32 = 56.0;
const PAD: f32 = 12.0;
const GAP: f32 = 14.0;

/// Where the columns of a row are: name, progress, speed, time left, size, buttons.
struct Columns([egui::Rangef; 6]);

impl Columns {
    fn new(rect: Rect) -> Self {
        // A narrow window does without the time left.
        let eta = if rect.width() < 700.0 { 0.0 } else { 84.0 };
        let progress = if rect.width() < 700.0 { 104.0 } else { 136.0 };
        let widths = [progress, 82.0, eta, 72.0, 60.0];
        let mut columns = [egui::Rangef::NOTHING; 6];
        let mut right = rect.right() - PAD + 4.0;
        for (i, w) in widths.iter().enumerate().rev() {
            columns[i + 1] = egui::Rangef::new(right - w, right);
            if *w > 0.0 {
                right -= w + GAP;
            }
        }
        columns[0] = egui::Rangef::new(rect.left() + PAD, right);
        Columns(columns)
    }
}

impl App {
    pub fn main_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.sidebar(ui);
        // On the material the page is a sheet with one round corner; its right and bottom
        // edge lie out of sight.
        let sheet = if is_glass() {
            Frame::new()
                .corner_radius(egui::CornerRadius {
                    nw: 8,
                    ..Default::default()
                })
                .stroke(Stroke::new(1.0, border()))
                .outer_margin(Margin {
                    left: 0,
                    right: -2,
                    top: 0,
                    bottom: -2,
                })
        } else {
            Frame::new()
        };
        egui::CentralPanel::default()
            .frame(sheet.fill(bg()))
            .show(ui, |ui| {
                if self.view == View::List {
                    self.details_panel(ui);
                }
                let margin = Margin {
                    left: 28,
                    right: 28,
                    top: 22,
                    bottom: if self.view == View::List { 0 } else { 16 },
                };
                egui::CentralPanel::default()
                    .frame(Frame::new().inner_margin(margin))
                    .show(ui, |ui| match self.view {
                        View::List => self.list_ui(ui),
                        View::Settings => self.settings_ui(ui),
                    });
            });
        self.new_dialog(&ctx);
        self.relink_dialog(&ctx);
        self.delete_dialog(&ctx);
        self.toasts_ui(&ctx);
    }

    // ------------------------------------------------------------ sidebar

    fn sidebar(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let ctx = ui.ctx().clone();
        let width = if ctx.content_rect().width() < 960.0 {
            192.0
        } else {
            208.0
        };
        let count = |f: Filter| self.shown().filter(|t| f.matches(t)).count();
        let states = Filter::STATES.map(|f| (f, count(f)));
        let kinds = Category::ALL.map(|c| (Filter::Kind(c), count(Filter::Kind(c))));
        let (mut go, mut settings, mut update) = (None, false, false);
        let offer = self.update.as_ref().is_some_and(|u| u.offer.is_some());
        let frame = Frame::new().fill(sidebar()).inner_margin(Margin {
            left: 12,
            right: 12,
            top: 18,
            bottom: 12,
        });
        let panel = egui::Panel::left("nav")
            .exact_size(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(frame)
            .show(ui, |ui| {
                self.brand(ui);
                ui.add_space(18.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                let (mut bar, mut pushed) = (None, 0.0f32);
                let mut item = |ui: &mut Ui, icon, label, n: usize, tone, on, tip: &str| {
                    let (r, down) = nav_item(ui, icon, label, n, tone, on);
                    if down.abs() > pushed.abs() {
                        pushed = down;
                    }
                    if on {
                        bar = Some(r.rect);
                    }
                    let clicked = r.clicked();
                    if !tip.is_empty() {
                        r.on_hover_text(tip);
                    }
                    clicked
                };
                let on = |f| self.view == View::List && self.filter == f;
                for (i, (f, n)) in states.into_iter().enumerate() {
                    let (icon, tone) = match f {
                        Filter::Active => (I_ACTIVE, Tone::Accent),
                        Filter::Done => (I_DONE, Tone::Gray),
                        Filter::Failed => (I_FAILED, Tone::Red),
                        _ => (I_ALL, Tone::Gray),
                    };
                    let tip = format!("Ctrl+{}", i + 1);
                    if item(ui, icon, f.label(lang), n, tone, on(f), &tip) {
                        go = Some(f);
                    }
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.label(sbt(lang.kinds(), 11.0, text3()));
                });
                ui.add_space(2.0);
                for (f, n) in kinds {
                    let Filter::Kind(category) = f else { continue };
                    let (icon, ..) = category_icon(category);
                    if item(ui, icon, f.label(lang), n, Tone::Gray, on(f), "") {
                        go = Some(f);
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if self.traffic(ui) {
                        go = Some(Filter::Active);
                    }
                    ui.add_space(8.0);
                    let size = vec2(ui.available_width(), 1.0);
                    let (line, _) = ui.allocate_exact_size(size, Sense::hover());
                    ui.painter().rect_filled(line, 0, border());
                    ui.add_space(8.0);
                    let on = self.view == View::Settings;
                    settings = item(ui, I_SETTINGS, lang.settings(), 0, Tone::Gray, on, "Ctrl+5");
                    if offer {
                        let label = lang.update_ready();
                        update = item(ui, I_REFRESH, label, 0, Tone::Accent, false, "");
                    }
                });
                // One bar for the whole list: it shrinks with the item being pushed, and
                // once let go travels to the page chosen.
                if let Some(r) = bar {
                    let y = r.center().y;
                    let place = [y - 8.0, y + 8.0];
                    let [a, b] = glide(ui.ctx(), Id::new("nav-bar"), place, 0.5, true);
                    let x = r.left() + 1.5 * pushed;
                    let bar = Rect::from_min_max(
                        egui::pos2(x, a + 3.5 * pushed),
                        egui::pos2(x + 3.0, b - 3.5 * pushed),
                    );
                    ui.painter().rect_filled(bar, 2, accent());
                }
            });
        if !is_glass() {
            let r = panel.response.rect;
            ui.painter()
                .vline(r.right(), r.y_range(), Stroke::new(1.0, border()));
        }
        if settings || update {
            self.open_settings();
        }
        if update {
            self.section = crate::update::SECTION;
        }
        if let Some(f) = go {
            self.show(f);
        }
    }

    fn brand(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
            let logo = self.logo.get_or_insert_with(|| {
                let pixels = sluice_core::logo::render(90, false, false);
                let image = egui::ColorImage::from_rgba_unmultiplied([90, 90], &pixels);
                ui.ctx()
                    .load_texture("logo", image, egui::TextureOptions::LINEAR)
            });
            let whole = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(logo.id(), r, whole, Color32::WHITE);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(sbt("Sluice", 15.0, text()));
                ui.label(txt(self.lang.tagline(), 11.0, text3()));
            });
        });
    }

    /// Speed of everything together. Says whether it was clicked.
    fn traffic(&self, ui: &mut Ui) -> bool {
        let lang = self.lang;
        let running = self
            .shown()
            .filter(|t| matches!(t.state, TaskState::Running | TaskState::Merging))
            .count();
        let speed: u64 = self.shown().map(|t| t.bytes_per_sec).sum();
        let (tone, first, second) = if !self.connected {
            let first = if self.offline_reason.is_some() {
                lang.offline_title()
            } else {
                lang.connecting()
            };
            (Tone::Yellow, first.to_string(), String::new())
        } else if running == 0 {
            (Tone::Gray, lang.idle().to_string(), String::new())
        } else {
            let first = fmt::fmt_speed(speed).replace('—', "0 B/s");
            (Tone::Accent, first, lang.running(running))
        };
        let second = match self.settings.speed_limit {
            0 => second,
            limit => {
                let limit = lang.capped(&fmt::fmt_speed(limit));
                if second.is_empty() {
                    limit
                } else {
                    format!("{second} · {limit}")
                }
            }
        };
        let paint = |ui: &mut Ui| {
            let w = ui.available_width();
            let (r, resp) = ui.allocate_exact_size(vec2(w, 46.0), Sense::click());
            let p = ui.painter();
            if resp.hovered() || resp.has_focus() {
                p.rect_filled(r, 6, hover());
            }
            let y = if second.is_empty() { 23.0 } else { 15.0 };
            let icon = match tone {
                Tone::Yellow => I_WARN,
                _ => I_SPEED,
            };
            let font = FontId::new(18.0, icons());
            let at = r.left_center() + vec2(21.0, 0.0);
            p.text(at, Align2::CENTER_CENTER, icon, font, tone.solid());
            let left = r.left() + 40.0;
            let room = r.right() - left - 6.0;
            let g = cut(p, &first, FontId::new(12.0, semibold()), text2(), room);
            p.galley(egui::pos2(left, r.top() + y - g.size().y / 2.0), g, text2());
            let g = cut(p, &second, plain(11.0), text3(), room);
            p.galley(
                egui::pos2(left, r.top() + 32.0 - g.size().y / 2.0),
                g,
                text3(),
            );
            resp
        };
        feel(ui, Feel::Tile, paint)
            .0
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
    }

    // ------------------------------------------------------------ the list

    fn list_ui(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let title = self.filter.label(lang);
        let n = match self.visible.len() {
            0 => String::new(),
            n => n.to_string(),
        };
        let narrow = ui.available_width() < 640.0;
        page_header(ui, title, &n, |ui| {
            if primary_ico_button(ui, I_ADD, lang.act_new())
                .on_hover_text("Ctrl+N")
                .clicked()
            {
                self.open_new("");
            }
            self.list_menu(ui);
            let sort = self.sort;
            choice_menu(ui, sort.label(lang), lang.sort_tip(), |ui| {
                for s in Sort::ALL {
                    let tick = if s == sort { I_CHECK } else { '\0' };
                    if menu_item(ui, tick, s.label(lang)).clicked() {
                        self.sort = s;
                        self.dirty_list = true;
                    }
                }
            });
            self.search_field(ui, if narrow { 130.0 } else { 190.0 });
        });
        if !self.connected {
            self.offline_banner(ui);
        }
        if self.visible.is_empty() {
            return self.empty_state(ui);
        }
        self.rows(ui);
    }

    fn search_field(&mut self, ui: &mut Ui, width: f32) {
        let lang = self.lang;
        let edit =
            line_edit(&mut self.search, SEARCH_ID, lang.search()).desired_width(width - 24.0);
        let r = ui
            .scope(|ui| {
                let w = &mut ui.visuals_mut().widgets;
                w.inactive.bg_stroke = Stroke::new(1.0, border_strong());
                w.hovered.bg_stroke = Stroke::new(1.0, text3());
                ui.add(edit.margin(Margin {
                    left: 30,
                    right: 8,
                    top: 7,
                    bottom: 7,
                }))
            })
            .inner;
        ui.painter().text(
            r.rect.left_center() + vec2(16.0, 0.0),
            Align2::CENTER_CENTER,
            I_SEARCH,
            FontId::new(16.0, icons()),
            text3(),
        );
        if r.changed() {
            self.dirty_list = true;
        }
    }

    fn list_menu(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let ctx = ui.ctx().clone();
        let mut act = None;
        more_menu(ui, lang.more(), |ui| {
            if menu_item(ui, I_PLAY, lang.act_resume_all()).clicked() {
                act = Some(Act::Resume(self.every(model::can_resume)));
            }
            if menu_item(ui, I_PAUSE, lang.act_pause_all()).clicked() {
                act = Some(Act::Pause(self.every(model::can_pause)));
            }
            menu_line(ui);
            if menu_item(ui, I_CLOSE, lang.act_clear_done()).clicked() {
                let done = self.every(|s| matches!(s, TaskState::Done));
                if done.is_empty() {
                    self.toast(lang.nothing_to_clear(), Tone::Gray);
                } else {
                    act = Some(Act::Remove(done));
                }
            }
        });
        if let Some(act) = act {
            self.act(&ctx, act);
        }
    }

    fn rows(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        ui.spacing_mut().item_spacing.y = 0.0;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let columns = Columns::new(rect);
        let names = [
            lang.col_name(),
            lang.col_progress(),
            lang.col_speed(),
            lang.col_eta(),
            lang.col_size(),
        ];
        for (i, name) in names.into_iter().enumerate() {
            let range = columns.0[i];
            if range.span() <= 0.0 {
                continue;
            }
            let (x, align) = if i < 2 {
                (range.min, Align2::LEFT_CENTER)
            } else {
                (range.max, Align2::RIGHT_CENTER)
            };
            let at = egui::pos2(x, rect.center().y);
            ui.painter().text(at, align, name, plain(12.0), text3());
        }
        let line = Stroke::new(1.0, border());
        ui.painter()
            .hline(rect.x_range(), rect.bottom() - 0.5, line);

        let visible = std::mem::take(&mut self.visible);
        let (mut acts, mut picked) = (Vec::new(), None);
        let mut area = ScrollArea::vertical()
            .id_salt("tasks")
            .auto_shrink([false, false]);
        if let Some(i) = self
            .scroll_to
            .take()
            .and_then(|id| visible.iter().position(|x| *x == id))
        {
            // Only as far as needed to see the row.
            let id = ui.make_persistent_id(Id::new("tasks"));
            let now = egui::scroll_area::State::load(ui.ctx(), id).map_or(0.0, |s| s.offset.y);
            let (top, h) = (i as f32 * ROW_H, ui.available_height());
            if top < now {
                area = area.vertical_scroll_offset(top);
            } else if top + ROW_H > now + h {
                area = area.vertical_scroll_offset(top + ROW_H - h);
            }
        }
        area.show_rows(ui, ROW_H, visible.len(), |ui, range| {
            for &id in &visible[range] {
                let Some(task) = self.task(id) else { continue };
                let selected = self.selection.contains(id);
                let resp = row(ui, task, selected, lang, &mut acts);
                if resp.clicked() || (resp.secondary_clicked() && !selected) {
                    let mods = ui.input(|i| Mods {
                        ctrl: i.modifiers.command,
                        shift: i.modifiers.shift,
                    });
                    picked = Some((id, mods));
                }
                if resp.double_clicked() {
                    acts.push(Act::Open(id));
                }
                resp.context_menu(|ui| {
                    let ids: Vec<TaskId> = if selected {
                        self.selection.ids().collect()
                    } else {
                        vec![id]
                    };
                    task_menu(ui, task, ids, lang, &mut acts);
                });
            }
        });
        if let Some((id, mods)) = picked {
            self.selection.click(id, &visible, mods);
        }
        self.visible = visible;
        let ctx = ui.ctx().clone();
        for act in acts {
            self.act(&ctx, act);
        }
    }

    fn offline_banner(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let can_start = crate::win::daemon_beside_exe();
        let ctx = ui.ctx().clone();
        card()
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if self.updating.is_some() {
                        busy_mark(ui);
                        ui.label(txt(lang.update_restarting(), 13.0, text2()));
                        return;
                    }
                    let Some(reason) = self.offline_reason.clone() else {
                        busy_mark(ui);
                        ui.label(txt(lang.connecting(), 13.0, text2()));
                        return;
                    };
                    ui.label(ico(I_WARN, 18.0, warning()));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.set_max_width(ui.available_width() - 200.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(sbt(lang.offline_title(), 13.0, text()));
                        let body = match (can_start, reason.is_empty()) {
                            (false, _) => lang.daemon_missing(),
                            (true, true) => lang.offline_body(),
                            (true, false) => &reason,
                        };
                        wrap_label(ui, body, 12.0, text3());
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if can_start && primary_button(ui, lang.act_start()).clicked() {
                            self.start_daemon();
                        }
                        if button(ui, lang.act_reconnect()).clicked() {
                            self.reconnect(&ctx);
                        }
                    });
                });
            });
        ui.add_space(12.0);
    }

    fn empty_state(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let searching = !self.search.trim().is_empty();
        let (title, body) = match self.filter {
            _ if searching => (lang.empty_search(), lang.empty_search_body()),
            Filter::All => (lang.empty_all(), lang.empty_all_body()),
            Filter::Active => (lang.empty_active(), lang.empty_active_body()),
            Filter::Done => (lang.empty_done(), lang.empty_done_body()),
            Filter::Failed => (lang.empty_failed(), lang.empty_failed_body()),
            Filter::Kind(_) => (lang.empty_kind(), lang.empty_kind_body()),
        };
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.36 - 40.0).max(12.0));
            let icon = if searching { I_SEARCH } else { I_EMPTY };
            ui.label(ico(icon, 60.0, text3()));
            ui.add_space(8.0);
            ui.label(sbt(title, 15.0, text()));
            ui.label(txt(body, 13.0, text3()));
            if searching || self.filter != Filter::All {
                ui.add_space(8.0);
                if button(ui, lang.act_show_all()).clicked() {
                    self.search.clear();
                    self.dirty_list = true;
                    self.show(Filter::All);
                }
            } else {
                ui.add_space(12.0);
                if ico_button(ui, I_ADD, lang.act_new()).clicked() {
                    self.open_new("");
                }
            }
        });
    }

    // ------------------------------------------------------------ details

    fn details_panel(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let chosen: Vec<TaskId> = self.selection.ids().collect();
        let one = chosen.len() == 1;
        let full = motion::opening(&ctx, Id::new("details-full"), one && self.details_open);
        let shown = motion::opening(&ctx, Id::new("details"), !chosen.is_empty());
        let height = shown * egui::lerp(56.0..=236.0, full);
        self.details_height = height;
        if height <= 0.0 {
            return;
        }
        let task = self
            .selection
            .primary()
            .and_then(|id| self.task(id))
            .cloned();
        let mut acts = Vec::new();
        egui::Panel::bottom("details")
            .exact_size(height)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(surface()).inner_margin(Margin {
                left: 28,
                right: 28,
                top: 0,
                bottom: 0,
            }))
            .show(ui, |ui| {
                let r = ui.max_rect().expand2(vec2(28.0, 0.0));
                ui.set_clip_rect(r);
                ui.painter()
                    .hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0, border()));
                // While it closes there is nothing left to show.
                let Some(task) = task else { return };
                ui.add_space(12.0);
                self.details_head(ui, &task, &chosen, &mut acts);
                if one && full > 0.0 {
                    self.details_body(ui, &task, &mut acts);
                }
            });
        for act in acts {
            self.act(&ctx, act);
        }
    }

    fn details_head(&mut self, ui: &mut Ui, t: &TaskView, ids: &[TaskId], acts: &mut Vec<Act>) {
        let lang = self.lang;
        let one = ids.len() == 1;
        ui.horizontal(|ui| {
            ui.set_min_height(CONTROL_H);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if one {
                    let (icon, tip) = if self.details_open {
                        (I_CHEVRON_DOWN, lang.collapse())
                    } else {
                        (I_CHEVRON_UP, lang.expand())
                    };
                    if icon_button(ui, icon, tip).clicked() {
                        self.details_open = !self.details_open;
                    }
                }
                more_menu(ui, lang.more(), |ui| {
                    task_menu(ui, t, ids.to_vec(), lang, acts);
                });
                ui.spacing_mut().item_spacing.x = 8.0;
                let has = |fits: fn(&TaskState) -> bool| {
                    ids.iter()
                        .any(|id| self.task(*id).is_some_and(|t| fits(&t.state)))
                };
                if one && t.state == TaskState::Done {
                    if ico_button(ui, I_FOLDER, lang.act_open_folder()).clicked() {
                        acts.push(Act::OpenFolder(t.id));
                    }
                    if primary_ico_button(ui, I_OPEN, lang.act_open()).clicked() {
                        acts.push(Act::Open(t.id));
                    }
                }
                if !one && ico_button(ui, I_CLOSE, lang.act_remove()).clicked() {
                    acts.push(Act::Remove(ids.to_vec()));
                }
                if one && model::link_expired(&t.state) {
                    if primary_ico_button(ui, I_LINK, lang.act_relink()).clicked() {
                        acts.push(Act::Relink(t.id));
                    }
                } else if has(model::can_resume) {
                    let failed = one && matches!(t.state, TaskState::Failed { .. });
                    let label = if failed {
                        lang.act_retry()
                    } else {
                        lang.act_resume()
                    };
                    if primary_ico_button(ui, I_PLAY, label).clicked() {
                        acts.push(Act::Resume(ids.to_vec()));
                    }
                }
                if has(model::can_pause) && ico_button(ui, I_PAUSE, lang.act_pause()).clicked() {
                    acts.push(Act::Pause(ids.to_vec()));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let name = if one {
                        t.file_name.clone()
                    } else {
                        lang.selected(ids.len())
                    };
                    let room = ui.available_width() - 8.0;
                    let font = FontId::new(14.0, semibold());
                    let g = cut(ui.painter(), &name, font, text(), room);
                    let elided = g.elided;
                    let (r, resp) = ui.allocate_exact_size(g.size(), Sense::hover());
                    ui.painter().galley(r.min, g, text());
                    if elided {
                        resp.on_hover_text(name);
                    }
                });
            });
        });
    }

    fn details_body(&mut self, ui: &mut Ui, t: &TaskView, acts: &mut Vec<Act>) {
        let lang = self.lang;
        let done = t.state == TaskState::Done;
        ui.add_space(2.0);
        let mut facts = Vec::new();
        match &t.state {
            TaskState::Failed { error } => {
                let text = model::error_text(lang, error);
                facts.push(text.trim_end_matches('.').to_string());
            }
            state => facts.push(model::status_of(state).label(lang).to_string()),
        }
        match t.total {
            Some(total) if !done => facts.push(format!(
                "{} / {}",
                fmt::fmt_size(t.done),
                fmt::fmt_size(total)
            )),
            _ => facts.push(fmt::size_text(t)),
        }
        if let Some((n, all)) = t.pieces_done.filter(|_| !done) {
            facts.push(format!("{} {n}/{all}", lang.segments()));
        }
        if t.kind == TaskKind::Http && !done {
            facts.push(if t.resumable {
                lang.resumable().into()
            } else {
                lang.not_resumable().into()
            });
        }
        let failed = matches!(t.state, TaskState::Failed { .. });
        let color = if failed { danger() } else { text2() };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let tone = tone_of(&t.state);
            ui.label(ico(state_icon(&t.state), 15.0, tone.solid()));
            one_line(ui, &facts.join(" · "), 12.0, color);
        });
        ui.add_space(4.0);
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
        paint_pieces(ui.painter(), bar, t);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            ui.spacing_mut().item_spacing.x = 6.0;
            if done {
                ui.label(ico(I_CLOCK, 15.0, text3()));
                let at = t.finished_unix.unwrap_or(t.created_unix);
                ui.label(txt(lang.finished_at(), 12.0, text3()));
                ui.label(txt(lang.moment(at), 12.0, text2()));
                return;
            }
            let mut tune = match &self.tuning {
                Some(x) if x.id == t.id => (x.connections, x.speed_limit),
                _ => (t.connections, t.speed_limit),
            };
            ui.label(ico(I_CONNECTIONS, 15.0, text3()));
            ui.label(txt(lang.connections(), 12.0, text3()));
            let drag = egui::DragValue::new(&mut tune.0).range(1..=32).speed(0.1);
            let mut changed = number(ui, drag).changed();
            ui.add_space(12.0);
            ui.label(ico(I_LIMIT, 15.0, text3()));
            ui.label(txt(lang.speed_limit(), 12.0, text3()));
            changed |= limit_number(ui, &mut tune.1, lang.no_limit()).changed();
            if changed {
                self.tuning = Some(Tuning {
                    id: t.id,
                    connections: tune.0,
                    speed_limit: tune.1,
                    due: self.now + 0.5,
                });
                ui.ctx().request_repaint();
            }
            ui.add_space(12.0);
            ui.label(ico(I_CLOCK, 15.0, text3()));
            ui.label(txt(lang.added_at(), 12.0, text3()));
            ui.label(txt(lang.moment(t.created_unix), 12.0, text2()));
        });
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(2.0);
        let dir = t.dir.display().to_string();
        let lines = [
            (lang.link(), t.url.as_str(), I_COPY, lang.act_copy_link()),
            (lang.saved_to(), &dir, I_FOLDER, lang.act_open_folder()),
        ];
        for (i, (label, value, icon, tip)) in lines.into_iter().enumerate() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_height(28.0);
                ui.allocate_ui_with_layout(
                    vec2(60.0, 28.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_width(60.0);
                        ui.label(txt(label, 12.0, text3()));
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icon, tip).clicked() {
                        acts.push([Act::CopyLink(t.id), Act::OpenFolder(t.id)][i].clone());
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        one_line(ui, value, 12.0, text2());
                    });
                });
            });
        }
    }

    // ------------------------------------------------------------ notes

    pub fn toasts_ui(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        // Not over the buttons of the details.
        let above = match self.view {
            View::List => self.details_height,
            View::Settings => 0.0,
        };
        let (mut undo, mut close) = (None, None);
        let area = egui::Area::new(Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-24.0, -20.0 - above))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for (i, toast) in self.toasts.iter().enumerate() {
                    let frame = Frame::new()
                        .fill(popup())
                        .stroke(Stroke::new(1.0, border_strong()))
                        .corner_radius(8)
                        .inner_margin(Margin::symmetric(14, 10))
                        .shadow(shadow(6, 18, 36, 110));
                    frame.show(ui, |ui| {
                        ui.set_max_width(440.0);
                        ui.horizontal(|ui| {
                            let icon = match toast.tone {
                                Tone::Red | Tone::Yellow => I_WARN,
                                Tone::Gray => I_INFO,
                                _ => I_CHECK,
                            };
                            ui.label(ico(icon, 17.0, toast.tone.solid()));
                            ui.add(egui::Label::new(txt(&toast.text, 13.0, text())).wrap());
                            if toast.undo.is_some() && button(ui, self.lang.act_undo()).clicked() {
                                undo = Some(i);
                            }
                            if icon_button(ui, I_CLOSE, "").clicked() {
                                close = Some(i);
                            }
                        });
                    });
                    ui.add_space(8.0);
                }
            });
        self.toast_hover = area.response.contains_pointer();
        if let Some(i) = undo {
            self.undo(i);
        } else if let Some(i) = close {
            self.drop_toast(i);
        }
    }
}

/// Also says how far it is pushed down.
pub fn nav_item(
    ui: &mut Ui,
    icon: char,
    label: &str,
    n: usize,
    tone: Tone,
    on: bool,
) -> (Response, f32) {
    let paint = |ui: &mut Ui| {
        let w = ui.available_width();
        // A low window has less air between the items, but all of them.
        let h = if ui.ctx().content_rect().height() < 620.0 {
            28.0
        } else {
            32.0
        };
        let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        let (p, id) = (ui.painter(), resp.id.with("hover"));
        let over = ui
            .ctx()
            .animate_bool_with_time(id, resp.hovered(), motion::secs(0.08));
        if on {
            p.rect_filled(rect, 6, selected_bg());
        } else if over > 0.0 {
            p.rect_filled(rect, 6, hover().gamma_multiply(over));
        }
        if resp.has_focus() {
            p.rect_stroke(rect, 6, Stroke::new(1.5, accent()), StrokeKind::Inside);
        }
        p.text(
            rect.left_center() + vec2(21.0, 0.0),
            Align2::CENTER_CENTER,
            icon,
            FontId::new(18.0, icons()),
            if on { accent() } else { text2() },
        );
        let (family, color) = if on {
            (semibold(), text())
        } else {
            (FontFamily::Proportional, text2())
        };
        p.text(
            rect.left_center() + vec2(40.0, 0.0),
            Align2::LEFT_CENTER,
            label,
            FontId::new(13.0, family),
            color,
        );
        if n > 0 {
            p.text(
                rect.right_center() - vec2(10.0, 0.0),
                Align2::RIGHT_CENTER,
                n,
                FontId::new(12.0, semibold()),
                tone.solid(),
            );
        }
        resp
    };
    let (resp, down) = feel(ui, Feel::Tile, paint);
    (resp.on_hover_cursor(CursorIcon::PointingHand), down)
}

pub fn tone_of(s: &TaskState) -> Tone {
    match model::status_of(s) {
        Status::Running | Status::Probing | Status::Merging => Tone::Accent,
        Status::Done => Tone::Green,
        Status::Failed => Tone::Red,
        Status::Awaiting => Tone::Yellow,
        Status::Queued | Status::Paused => Tone::Gray,
    }
}

/// The symbol of a state: it differs by shape, so colour is never the only sign.
pub fn state_icon(s: &TaskState) -> char {
    match model::status_of(s) {
        Status::Running | Status::Probing => I_ACTIVE,
        Status::Merging => I_REFRESH,
        Status::Done => I_CHECK,
        Status::Failed => I_FAILED,
        Status::Awaiting => I_WARN,
        Status::Queued => I_QUEUE,
        Status::Paused => I_PAUSE,
    }
}

/// One task: file and state, progress, speed, time left, size and two buttons.
fn row(ui: &mut Ui, t: &TaskView, selected: bool, lang: Lang, acts: &mut Vec<Act>) -> Response {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let resp = ui
        .interact(rect, Id::new(("task", t.id.0)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let over = ui.rect_contains_pointer(rect);
    let columns = Columns::new(rect);
    let p = ui.painter();
    let fade = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), over, motion::secs(0.08));
    let back = rect.shrink2(vec2(0.0, 1.0));
    if selected {
        p.rect_filled(back, 6, selected_bg());
        let bar = Rect::from_center_size(back.left_center() + vec2(1.5, 0.0), vec2(3.0, 24.0));
        p.rect_filled(bar, 2, accent());
    } else {
        if fade > 0.0 {
            p.rect_filled(back, 6, hover().gamma_multiply(fade));
        }
        let line = Stroke::new(1.0, border().gamma_multiply(1.0 - fade));
        let from = rect.left() + PAD + 46.0;
        p.hline(from..=rect.right() - PAD, rect.bottom() - 0.5, line);
    }
    let y = rect.center().y;
    let name = columns.0[0];
    let tile = Rect::from_center_size(egui::pos2(name.min + 17.0, y), vec2(34.0, 34.0));
    file_tile(p, tile, model::category_of(t));
    let left = tile.right() + 12.0;
    let room = name.max - left;

    let title = if t.file_name.is_empty() {
        t.url.as_str()
    } else {
        &t.file_name
    };
    let g = cut(p, title, FontId::new(13.0, semibold()), text(), room);
    p.galley(egui::pos2(left, y - 10.0 - g.size().y / 2.0), g, text());

    let tone = tone_of(&t.state);
    let state = match &t.state {
        TaskState::Failed { error } => model::error_text(lang, error),
        state => model::status_of(state).label(lang).to_string(),
    };
    let color = match tone {
        Tone::Red | Tone::Yellow => tone.solid(),
        _ => text2(),
    };
    let at = egui::pos2(left + 7.0, y + 10.5);
    let font = FontId::new(15.0, icons());
    let icon = state_icon(&t.state);
    p.text(at, Align2::CENTER_CENTER, icon, font, tone.solid());
    let g = cut(p, &state, plain(12.0), color, room - 20.0);
    p.galley(
        egui::pos2(left + 20.0, y + 10.5 - g.size().y / 2.0),
        g,
        color,
    );

    let progress = columns.0[1];
    if t.state == TaskState::Done {
        let at = lang.moment(t.finished_unix.unwrap_or(t.created_unix));
        let at_left = egui::pos2(progress.min, y);
        p.text(at_left, Align2::LEFT_CENTER, at, plain(12.0), text3());
    } else {
        let fill = match model::status_of(&t.state) {
            Status::Failed => danger(),
            Status::Paused | Status::Queued => text3(),
            _ => accent(),
        };
        let bar = Rect::from_min_size(
            egui::pos2(progress.min, y - 3.0),
            vec2(progress.span() - 50.0, 6.0),
        );
        progress_bar(p, bar, fmt::progress_fraction(t), fill);
        let percent = fmt::percent_text(t);
        let end = egui::pos2(progress.max, y);
        p.text(end, Align2::RIGHT_CENTER, percent, plain(12.0), text2());
    }
    let cell = |i: usize, value: String, color: Color32| {
        if columns.0[i].span() > 0.0 {
            let end = egui::pos2(columns.0[i].max, y);
            p.text(end, Align2::RIGHT_CENTER, value, plain(12.0), color);
        }
    };
    if t.bytes_per_sec > 0 {
        cell(2, fmt::fmt_speed(t.bytes_per_sec), text2());
    }
    if t.eta_secs.is_some() {
        cell(3, fmt::fmt_eta(lang, t.eta_secs), text2());
    }
    cell(4, fmt::size_text(t), text2());

    // The popup owns the pointer once it opens. Keep its anchor alive even on an unselected row.
    let anchor = Id::new("task-menu-anchor");
    let menu_open = ui
        .data(|d| d.get_temp::<(TaskId, Id)>(anchor))
        .is_some_and(|(task, popup)| task == t.id && egui::Popup::is_id_open(ui.ctx(), popup));
    if over || selected || menu_open {
        let place = Rect::from_x_y_ranges(columns.0[5], rect.y_range());
        let builder = egui::UiBuilder::new()
            .id_salt(("buttons", t.id.0))
            .max_rect(place)
            .layout(Layout::right_to_left(Align::Center));
        ui.scope_builder(builder, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let more = more_menu(ui, lang.more(), |ui| {
                task_menu(ui, t, vec![t.id], lang, acts);
            });
            if more.clicked() {
                let popup = egui::Popup::default_response_id(&more);
                ui.data_mut(|d| d.insert_temp(anchor, (t.id, popup)));
            }
            let quick = if model::can_pause(&t.state) {
                Some((I_PAUSE, lang.act_pause(), Act::Pause(vec![t.id])))
            } else if model::link_expired(&t.state) {
                Some((I_LINK, lang.act_relink(), Act::Relink(t.id)))
            } else if model::can_resume(&t.state) {
                Some((I_PLAY, lang.act_resume(), Act::Resume(vec![t.id])))
            } else if t.state == TaskState::Done {
                Some((I_FOLDER, lang.act_open_folder(), Act::OpenFolder(t.id)))
            } else {
                None
            };
            if let Some((icon, tip, act)) = quick
                && icon_button(ui, icon, tip).clicked()
            {
                acts.push(act);
            }
        });
    }
    resp
}

/// Everything that can be done with a task, or with all the chosen ones.
fn task_menu(ui: &mut Ui, t: &TaskView, ids: Vec<TaskId>, lang: Lang, acts: &mut Vec<Act>) {
    menu_space(ui);
    let one = ids.len() == 1;
    let done = t.state == TaskState::Done;
    let stopped = model::can_resume(&t.state);
    let mut item = |ui: &mut Ui, icon, label, act: Act| {
        if menu_item(ui, icon, label).clicked() {
            acts.push(act);
            ui.close();
        }
    };
    if one && done {
        item(ui, I_OPEN, lang.act_open(), Act::Open(t.id));
    }
    if !one || model::can_pause(&t.state) {
        item(ui, I_PAUSE, lang.act_pause(), Act::Pause(ids.clone()));
    }
    if !one || stopped {
        item(ui, I_PLAY, lang.act_resume(), Act::Resume(ids.clone()));
    }
    if one {
        item(ui, I_FOLDER, lang.act_open_folder(), Act::OpenFolder(t.id));
        item(ui, I_COPY, lang.act_copy_link(), Act::CopyLink(t.id));
        if stopped {
            item(ui, I_LINK, lang.act_relink(), Act::Relink(t.id));
        }
    }
    if t.state.is_finished() || !one {
        item(ui, I_REFRESH, lang.act_again(), Act::Again(ids.clone()));
    }
    menu_line(ui);
    item(ui, I_CLOSE, lang.act_remove(), Act::Remove(ids.clone()));
    item(ui, I_DELETE, lang.act_remove_file(), Act::RemoveFiles(ids));
}

/// How far each part of the file is.
pub fn paint_pieces(p: &egui::Painter, rect: Rect, t: &TaskView) {
    let fill = match model::status_of(&t.state) {
        Status::Done => success(),
        Status::Failed => danger(),
        Status::Paused | Status::Queued => text3(),
        _ => accent(),
    };
    if t.pieces.is_empty() || t.state == TaskState::Done {
        return progress_bar(p, rect, fmt::progress_fraction(t), fill);
    }
    let end = t.pieces.iter().map(|x| x.end).max().unwrap_or(0);
    let span = end.max(t.total.unwrap_or(0)).max(1) as f32;
    let x = |at: u64| rect.left() + at as f32 / span * rect.width();
    let gap = if rect.width() / t.pieces.len() as f32 > 8.0 {
        2.0
    } else {
        0.0
    };
    for piece in &t.pieces {
        let (a, b) = (x(piece.start), x(piece.end));
        let block = Rect::from_min_max(
            egui::pos2(a, rect.top()),
            egui::pos2((b - gap).max(a + 1.0), rect.bottom()),
        );
        let r = if block.width() > 6.0 { 3 } else { 0 };
        p.rect_filled(block, r, track());
        let part = piece.done as f32 / piece.end.saturating_sub(piece.start).max(1) as f32;
        if part > 0.0 {
            let mut filled = block;
            filled.set_width(block.width() * part.min(1.0));
            let color = if piece.active || part >= 1.0 {
                fill
            } else {
                fill.gamma_multiply(0.6)
            };
            p.rect_filled(filled, r, color);
            // The open gate: where data is coming in right now.
            if piece.active && part < 1.0 && fill == accent() && filled.width() > 4.0 {
                filled.min.x = filled.max.x - 2.0;
                p.rect_filled(filled, 0, crest());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_matches_state() {
        assert_eq!(tone_of(&TaskState::Running), Tone::Accent);
        assert_eq!(tone_of(&TaskState::Done), Tone::Green);
        assert_eq!(tone_of(&TaskState::Paused), Tone::Gray);
        assert_eq!(tone_of(&TaskState::AwaitingConfirm), Tone::Yellow);
    }

    #[test]
    fn columns_do_not_overlap_in_a_small_window() {
        for width in [560.0, 700.0, 1400.0] {
            let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, ROW_H));
            let columns = Columns::new(rect).0;
            assert!(columns[0].span() > 120.0, "{width}");
            for pair in columns.windows(2) {
                assert!(pair[0].max <= pair[1].min + 0.1 || pair[0].span() == 0.0);
            }
        }
    }
    #[test]
    fn mouse_can_reach_completed_row_menu() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply_style(&ctx, Some(false));
        let task = crate::demo::demo_done_task(TaskId(7), "temp");
        let mut acts = vec![];
        let mut frame = |pos, pressed: Option<bool>| {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900., 500.))),
                ..Default::default()
            };
            input.events.push(egui::Event::PointerMoved(pos));
            if let Some(pressed) = pressed {
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
            }
            let out = ctx.run_ui(input, |ui| {
                row(ui, &task, false, Lang::En, &mut acts);
            });
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == Lang::En.act_copy_link() => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        let button = egui::pos2(878., 30.);
        for p in [None, None, Some(true), Some(false), None, None] {
            frame(button, p);
        }
        let item = frame(button, None).expect("menu should open");
        assert!(
            frame(item, None).is_some(),
            "menu vanished when pointer entered it"
        );
        frame(item, Some(true));
        frame(item, Some(false));
        assert!(matches!(acts.as_slice(), [Act::CopyLink(TaskId(7))]));
    }
}
