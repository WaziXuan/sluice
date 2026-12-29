//! Main window: sidebar, task list (only the visible rows are drawn), details panel.

use std::collections::BTreeSet;

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontFamily, FontId, Frame, Id, Layout, Margin, Rect,
    Response, ScrollArea, Sense, Stroke, StrokeKind, Ui, vec2,
};
use sluice_core::{Category, TaskId, TaskKind, TaskState, TaskView};

use crate::app::{Act, App, Pull, SEARCH_ID, Tuning, View};
use crate::fmt;
use crate::i18n::Lang;
use crate::model::{self, Filter, Mods, Sort, Status};
use crate::motion::{self, Feel, feel, glide_to};
use crate::theme::*;
use crate::widgets::*;

/// Height of one list row; the virtual list depends on it being constant.
pub const ROW_H: f32 = 56.0;
const HEAD_H: f32 = 28.0;
const PAD: f32 = 12.0;
const GAP: f32 = 16.0;
/// From the start of a row to its text: the symbol of the file stands in between.
const TEXT_AT: f32 = 36.0;
/// The details: with everything, and only their first line.
pub const DETAILS_H: f32 = 180.0;
pub const DETAILS_BAR_H: f32 = 56.0;
/// One line of facts in them.
const FACT_H: f32 = 28.0;
/// What the percentage takes of the progress column.
const PERCENT_W: f32 = 44.0;
/// Two buttons with a gap.
const BUTTONS_W: f32 = 2.0 * ICON_BUTTON.x + 4.0;
/// Room right of the rows for the scroll bar.
const SCROLL_W: f32 = 14.0;
/// The two lines of a row, from its middle.
const LINE: f32 = 10.0;
/// So far inside the edge of the list a box begins to move it along.
const EDGE: f32 = 20.0;

/// Where the columns of a row are: name, progress, size, buttons. Speed and time left stand
/// under the bar: as columns they were empty for every task that does not run.
struct Columns([egui::Rangef; 4]);

impl Columns {
    fn new(rect: Rect) -> Self {
        let progress = (rect.width() * 0.06).floor() * 4.0;
        let widths = [progress.clamp(152.0, 264.0), 72.0, BUTTONS_W];
        let mut columns = [egui::Rangef::NOTHING; 4];
        let mut right = rect.right() - PAD + 4.0;
        for (i, w) in widths.iter().enumerate().rev() {
            columns[i + 1] = egui::Rangef::new(right - w, right);
            right -= w + GAP;
        }
        columns[0] = egui::Rangef::new(rect.left() + PAD, right);
        Columns(columns)
    }
}

fn categories_open(choice: Option<bool>, height: f32) -> bool {
    choice.unwrap_or(height >= 700.)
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
        let central = egui::CentralPanel::default()
            .frame(sheet.fill(bg()))
            .show(ui, |ui| {
                if self.view == View::List {
                    self.details_panel(ui);
                }
                let margin = Margin {
                    left: 28,
                    right: 28,
                    top: 20,
                    bottom: if self.view == View::List { 0 } else { 16 },
                };
                egui::CentralPanel::default()
                    .frame(Frame::new().inner_margin(margin))
                    .show(ui, |ui| match self.view {
                        View::List => self.list_ui(ui),
                        View::Settings => self.settings_ui(ui),
                        View::Plugins => self.plugins.ui(ui, self.lang),
                    });
            });
        self.new_dialog(&ctx);
        self.relink_dialog(&ctx);
        self.delete_dialog(&ctx);
        self.toasts_ui(&ctx);
        let adding_busy = self.new_panel.as_ref().is_some_and(|p| p.adding.is_some());
        if self.confirm_delete.is_none() && self.relink.is_none() && !adding_busy {
            let hovered = ctx.input(|i| i.raw.hovered_files.clone());
            if !hovered.is_empty() {
                crate::drop_in::paint_hover_overlay(
                    &ctx,
                    central.response.rect,
                    self.lang,
                    &hovered,
                );
            }
        }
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
        let active = active_tone(self.shown().map(|t| &t.state));
        let kinds = Category::ALL.map(|c| (Filter::Kind(c), count(Filter::Kind(c))));
        let (mut go, mut settings, mut update) = (None, false, false);
        let mut plugins = false;
        let offer = self.update.as_ref().is_some_and(|u| u.offer.is_some());
        let frame = Frame::new().fill(sidebar()).inner_margin(Margin {
            left: 12,
            right: 12,
            top: 20,
            bottom: 12,
        });
        let panel = egui::Panel::left("nav")
            .exact_size(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(frame)
            .show(ui, |ui| {
                self.brand(ui);
                ui.add_space(16.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                let height = ctx.content_rect().height();
                let open = categories_open(self.categories, height);
                if open && height < 700.0 {
                    // A low window has less air between the items, but all of them.
                    ui.spacing_mut().interact_size.y = 28.0;
                }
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
                        Filter::Active => (I_ACTIVE, active),
                        Filter::Done => (I_DONE, Tone::Gray),
                        Filter::Failed if n > 0 => (I_FAILED, Tone::Red),
                        Filter::Failed => (I_FAILED, Tone::Gray),
                        _ => (I_ALL, Tone::Gray),
                    };
                    let tip = format!("Ctrl+{}", i + 1);
                    if item(ui, icon, f.label(lang), n, tone, on(f), &tip) {
                        go = Some(f);
                    }
                }
                ui.add_space(12.0);

                if kinds_head(ui, lang.kinds(), open)
                    .on_hover_text(lang.t("展开或收起文件分类", "Expand or collapse file types"))
                    .clicked()
                {
                    self.categories = Some(!open);
                }
                for (f, n) in kinds {
                    let Filter::Kind(category) = f else { continue };
                    // Closed, it still shows the kind that is on the page.
                    if (open || on(f))
                        && item(
                            ui,
                            category_icon(category),
                            f.label(lang),
                            n,
                            Tone::Gray,
                            on(f),
                            "",
                        )
                    {
                        go = Some(f);
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if self.traffic(ui) {
                        go = Some(Filter::Active);
                    }
                    ui.add_space(12.0);
                    let on = self.view == View::Settings;
                    settings = item(ui, I_SETTINGS, lang.settings(), 0, Tone::Gray, on, "Ctrl+5");
                    plugins = item(
                        ui,
                        I_EXTENSION,
                        lang.t("插件", "Plugins"),
                        0,
                        Tone::Gray,
                        self.view == View::Plugins,
                        "Ctrl+6",
                    );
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
                    let page = Id::new((self.view == View::List, self.view == View::Plugins));
                    let what = page.with((self.filter.label(lang), open));
                    let bar_id = Id::new("nav-bar");
                    let [a, b] = glide_to(ui.ctx(), bar_id, what, place, 0.5, true);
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
        if plugins {
            self.open_plugins();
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
    fn traffic(&mut self, ui: &mut Ui) -> bool {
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
            (Tone::Accent, fmt::total_speed(speed), lang.running(running))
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
        let second = match self.around.as_ref().map(|a| a.after) {
            Some(after) if after.action != sluice_core::protocol::AfterAction::None => {
                let note = match (after.action, after.countdown_secs) {
                    (action, Some(secs)) => lang.after_countdown_short(action, secs),
                    (sluice_core::protocol::AfterAction::Sleep, None) => {
                        lang.after_sleep_short().to_string()
                    }
                    (sluice_core::protocol::AfterAction::Shutdown, None) => {
                        lang.after_shutdown_short().to_string()
                    }
                    _ => String::new(),
                };
                if note.is_empty() {
                    second
                } else if second.is_empty() {
                    note
                } else {
                    format!("{second} · {note}")
                }
            }
            _ => second,
        };
        let paint = |ui: &mut Ui| {
            let w = ui.available_width();
            let (r, resp) = ui.allocate_exact_size(vec2(w, 46.0), Sense::click());
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(r, 6, hover());
            }
            if resp.has_focus() {
                focus_ring(p, r.shrink(1.0), 6);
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
            let (font, color) = match tone {
                Tone::Accent => (FontId::new(13.0, semibold()), text()),
                _ => (plain(12.0), text2()),
            };
            let g = cut(p, &first, font, color, room);
            p.galley(egui::pos2(left, r.top() + y - g.size().y / 2.0), g, color);
            let g = cut(p, &second, plain(11.0), text3(), room);
            p.galley(
                egui::pos2(left, r.top() + 32.0 - g.size().y / 2.0),
                g,
                text3(),
            );
            resp
        };
        let resp = feel(ui, Feel::Tile, paint)
            .0
            .on_hover_cursor(CursorIcon::PointingHand);
        let ctx = ui.ctx().clone();
        let (limit_on, limit_bytes) = self.speed_limit_toggle_state();
        let current_after = self
            .around
            .as_ref()
            .map(|a| a.after.action)
            .unwrap_or_default();
        let (mut toggle_limit, mut menu_act, mut new_after) = (false, None, None);
        egui::Popup::context_menu(&resp).show(|ui| {
            menu_space(ui);
            ui.set_max_width(220.0);
            let tick = |on: bool| if on { I_CHECK } else { '\0' };
            let limit_label = format!("{} ({})", lang.speed_limit(), fmt::fmt_speed(limit_bytes));
            if menu_item(ui, tick(limit_on), &limit_label).clicked() {
                toggle_limit = true;
                ui.close();
            }
            menu_line(ui);
            if menu_item(ui, I_PLAY, lang.act_resume_all()).clicked() {
                menu_act = Some(Act::Resume(self.every(model::can_resume)));
                ui.close();
            }
            if menu_item(ui, I_PAUSE, lang.act_pause_all()).clicked() {
                menu_act = Some(Act::Pause(self.every(model::can_pause)));
                ui.close();
            }
            menu_line(ui);
            for (action, label) in [
                (
                    sluice_core::protocol::AfterAction::None,
                    lang.t("完成后无动作", "Do nothing when done"),
                ),
                (
                    sluice_core::protocol::AfterAction::Sleep,
                    lang.after_sleep_short(),
                ),
                (
                    sluice_core::protocol::AfterAction::Shutdown,
                    lang.after_shutdown_short(),
                ),
            ] {
                if menu_item(ui, tick(current_after == action), label).clicked() {
                    new_after = Some(action);
                    ui.close();
                }
            }
        });
        if toggle_limit {
            self.toggle_speed_limit();
        }
        if let Some(act) = menu_act {
            self.act(&ctx, act);
        }
        if let Some(action) = new_after {
            self.set_after_action(action);
        }
        let resp = if egui::Popup::is_any_open(&ctx) {
            resp
        } else {
            resp.on_hover_text(lang.t("查看未完成的任务", "Show unfinished downloads"))
        };
        resp.clicked()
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
        // Without a single task there is nothing to search or sort, and the button to begin
        // with stands in the middle.
        let nothing = self.tasks.is_empty() && self.search.is_empty();
        page_header(ui, title, &n, |ui| {
            if nothing && self.filter == Filter::All {
                return;
            }
            if primary_ico_button(ui, I_ADD, lang.act_new())
                .on_hover_text("Ctrl+N")
                .clicked()
            {
                self.open_new("");
            }
            if nothing {
                return;
            }
            self.list_menu(ui);
            let (sort, reverse) = (self.sort, self.reverse);
            let tick = |on| if on { I_CHECK } else { '\0' };
            choice_menu(ui, sort.label(lang), lang.sort_tip(), |ui| {
                for s in Sort::ALL {
                    if menu_item(ui, tick(s == sort), s.label(lang)).clicked() {
                        self.sort_by(s, false);
                    }
                }
                menu_line(ui);
                if menu_item(ui, tick(reverse), lang.sort_reverse()).clicked() {
                    self.sort_by(sort, !reverse);
                }
            });
            self.search_field(ui, if narrow { 140.0 } else { 200.0 });
        });
        if !self.connected {
            self.offline_banner(ui);
        }
        if self.visible.is_empty() {
            self.pull = None;
            return self.empty_state(ui);
        }
        self.rows(ui);
    }

    fn sort_by(&mut self, sort: Sort, reverse: bool) {
        (self.sort, self.reverse) = (sort, reverse);
        self.dirty_list = true;
    }

    /// A heading to sort by: again, the other way round. Its arrow points up when the
    /// small ones come first.
    fn heading(&mut self, ui: &mut Ui, at: egui::Pos2, align: Align2, name: &str, sort: Sort) {
        let on = self.sort == sort;
        let galley = |color| {
            let font = plain(12.0);
            ui.painter().layout_no_wrap(name.into(), font, color)
        };
        let r = align.anchor_size(at, galley(text3()).size());
        let id = Id::new(("heading", sort.label(Lang::En)));
        let resp = ui
            .interact(r.expand2(vec2(6.0, 6.0)), id, Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let color = if on || resp.hovered() || resp.has_focus() {
            text()
        } else {
            text3()
        };
        ui.painter().galley(r.min, galley(color), color);
        if resp.has_focus() {
            focus_ring(ui.painter(), resp.rect, 4);
        }
        if on {
            let up = (sort == Sort::Size) == self.reverse;
            let icon = if up { I_CHEVRON_UP } else { I_CHEVRON_DOWN };
            // Beside the word, on the side where there is room.
            let x = match align.x() {
                Align::Min => r.right() + 11.0,
                _ => r.left() - 9.0,
            };
            let font = FontId::new(12.0, icons());
            let at = egui::pos2(x, r.center().y);
            ui.painter()
                .text(at, Align2::CENTER_CENTER, icon, font, color);
        }
        if resp.clicked() {
            self.sort_by(sort, on && !self.reverse);
        }
    }

    fn search_field(&mut self, ui: &mut Ui, width: f32) {
        let lang = self.lang;
        let edit = line_edit(&mut self.search, SEARCH_ID, lang.search()).desired_width(width);
        let r = ui
            .scope(|ui| {
                let w = &mut ui.visuals_mut().widgets;
                w.inactive.bg_stroke = Stroke::new(1.0, border_strong());
                w.hovered.bg_stroke = Stroke::new(1.0, text3());
                let margin = Margin {
                    left: 30,
                    right: 30,
                    top: 7,
                    bottom: 7,
                };
                let height = vec2(0.0, CONTROL_H);
                ui.add(
                    edit.margin(margin)
                        .min_size(height)
                        .vertical_align(Align::Center),
                )
            })
            .inner;
        if !self.search.is_empty() {
            let place = r.rect.right_center() - vec2(18.0, 0.0);
            let place = Rect::from_center_size(place, ICON_BUTTON);
            let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(place));
            let tip = lang.t("清除搜索", "Clear search");
            if icon_button(&mut inside, I_CLOSE, tip).clicked() {
                self.search.clear();
                self.dirty_list = true;
                r.request_focus();
            }
        }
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
            if self.extension_missing() {
                menu_line(ui);
                if menu_item(ui, I_EXTENSION, lang.act_get_extension()).clicked() {
                    self.open_browser_settings();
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
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEAD_H), Sense::hover());
        let columns = Columns::new(rect);
        let names = [lang.col_name(), lang.col_progress(), lang.col_size()];
        for (i, name) in names.into_iter().enumerate() {
            let range = columns.0[i];
            let (x, align) = if i < 2 {
                (range.min, Align2::LEFT_CENTER)
            } else {
                (range.max, Align2::RIGHT_CENTER)
            };
            let at = egui::pos2(x, rect.center().y);
            match i {
                0 => self.heading(ui, at, align, name, Sort::Name),
                2 => self.heading(ui, at, align, name, Sort::Size),
                _ => {
                    ui.painter().text(at, align, name, plain(12.0), text3());
                }
            }
        }
        let line = Stroke::new(1.0, border());
        ui.painter()
            .hline(rect.x_range(), rect.bottom() - 0.5, line);

        let visible = std::mem::take(&mut self.visible);
        let (mut acts, mut picked) = (Vec::new(), None);
        // Under the rows: they get the clicks, this gets the pulling, also beside them.
        let list = ui.available_rect_before_wrap();
        self.page = (list.height() / ROW_H) as usize;
        let zone = list.expand2(vec2(24.0, 0.0));
        let ground = ui.interact(zone, Id::new("list-ground"), Sense::click_and_drag());
        // The scroll bar stands in the margin, not on the rows.
        let mut wide = ui.new_child(egui::UiBuilder::new().max_rect(Rect {
            max: list.max + vec2(SCROLL_W, 0.0),
            ..list
        }));
        wide.set_clip_rect(wide.max_rect());
        let scroll_id = wide.make_persistent_id(egui::IdSalt::new("tasks"));
        let offset = |ctx: &egui::Context| {
            egui::scroll_area::State::load(ctx, scroll_id).map_or(0.0, |s| s.offset.y)
        };
        let most = (visible.len() as f32 * ROW_H - list.height()).max(0.0);
        let pulled_to = self.pull_box(ui, &ground, list, offset(ui.ctx()).min(most), most);
        let mut area = ScrollArea::vertical()
            .id_salt("tasks")
            .auto_shrink([false, false]);
        let menu_at = self.menu_at;
        if let Some(i) = self
            .scroll_to
            .take()
            .and_then(|id| visible.iter().position(|x| *x == id))
        {
            // Only as far as needed to see the row.
            let now = offset(ui.ctx());
            let (top, h) = (i as f32 * ROW_H, ui.available_height());
            if top < now {
                area = area.vertical_scroll_offset(top);
            } else if top + ROW_H > now + h {
                area = area.vertical_scroll_offset(top + ROW_H - h);
            }
        }
        if let Some(to) = pulled_to {
            area = area.vertical_scroll_offset(to);
        }
        if let Some(pull) = &self.pull {
            let end = pull.to.y - list.top() + pulled_to.unwrap_or_else(|| offset(ui.ctx()));
            let touched = model::rows_between(pull.from.y, end, ROW_H, visible.len());
            let down = end >= pull.from.y;
            self.selection
                .pull(&pull.before, &visible[touched], &visible, down, pull.mods);
        }
        let sole = self.selection.ids().nth(1).is_none();
        let at = self.selection.focus().or(self.selection.primary());
        let focus = self.selection.focus().filter(|_| !sole);
        let (mut focused, mut clicked_at, mut menu_open, mut drag_row) = (None, None, false, None);
        let out = area.show_rows(&mut wide, ROW_H, visible.len(), |ui, range| {
            ui.set_max_width(list.width());
            // Tab stops at the list once, at the row the keys go on from.
            let first = visible.get(range.start).copied();
            let stop = at
                .filter(|id| visible[range.clone()].contains(id))
                .or(first);
            for i in range {
                let id = visible[i];
                let Some(task) = self.task(id) else { continue };
                let selected = self.selection.contains(id);
                let look = Look {
                    selected,
                    sole,
                    focus: focus == Some(id),
                    stop: stop == Some(id),
                    priority: self.priority_tier(id),
                };
                let row_out = row(ui, task, look, lang, &mut acts);
                let resp = row_out.resp;
                if resp.has_focus() {
                    focused = Some(resp.id);
                }
                if row_out.drag_started {
                    drag_row = Some(id);
                }
                if row_out.clicked {
                    let mods = ui.input(|i| Mods {
                        ctrl: i.modifiers.command,
                        shift: i.modifiers.shift,
                    });
                    picked = Some((id, mods));
                    clicked_at = Some((resp.rect, row_out.double_clicked));
                } else if row_out.secondary_clicked && !selected {
                    // The menu is for this row, whatever keys are held.
                    picked = Some((id, Mods::default()));
                }
                if row_out.double_clicked {
                    acts.push(Act::Open(id));
                }
                let mut menu = egui::Popup::context_menu(&resp);
                let mut fresh = false;
                if let Some(pos) = row_out.menu_pos {
                    let popup = egui::Popup::default_response_id(&resp);
                    egui::Popup::open_id(ui.ctx(), popup);
                    menu = menu.at_position(pos);
                }
                if let Some((_, frames)) = menu_at.filter(|(at, _)| *at == id) {
                    let popup = egui::Popup::default_response_id(&resp);
                    if frames == 0 {
                        egui::Popup::open_id(ui.ctx(), popup);
                    }
                    // In its first frame a menu is only measured and holds no focus.
                    fresh = frames < 3;
                    menu_open = egui::Popup::is_id_open(ui.ctx(), popup);
                    menu = menu.at_position(resp.rect.left_center() + vec2(52.0, 0.0));
                }
                menu.show(|ui| {
                    if fresh {
                        // The keyboard goes on in the menu, from its first line.
                        let first = ui.next_auto_id();
                        ui.memory_mut(|m| m.request_focus(first));
                    }
                    let ids: Vec<TaskId> = if selected {
                        self.selection.ids().collect()
                    } else {
                        vec![id]
                    };
                    let tiers = ids.iter().filter_map(|id| self.priority_tier(*id));
                    let fits = self.fitting(&ids);
                    task_menu(ui, task, ids.clone(), fits, lang, &mut acts, tiers);
                });
            }
        });
        self.row_focus = focused;
        if let Some((id, frames)) = menu_at {
            self.menu_at = menu_open.then_some((id, frames.saturating_add(1)));
            if !menu_open && acts.is_empty() {
                ui.memory_mut(|m| m.request_focus(row_id(id)));
            }
        }
        let primary = self.selection.focus().or(self.selection.primary());
        self.in_sight = primary
            .and_then(|id| visible.iter().position(|x| *x == id))
            .is_some_and(|i| {
                let top = i as f32 * ROW_H - out.state.offset.y;
                top > -1.0 && top + ROW_H < list.height() + 1.0
            });
        if let Some(id) = drag_row {
            self.pull = None;
            let drag_ids: Vec<TaskId> = if self.selection.contains(id) {
                self.selection.ids().collect()
            } else {
                self.selection.select_only(id);
                vec![id]
            };
            self.queue_drag(drag_ids);
        } else if let Some((id, mods)) = picked {
            self.selection.click(id, &visible, mods);
            if let Some((row, double)) = clicked_at {
                self.make_way(ui, row, double, list);
            }
        } else if ground.clicked() && ui.input(|i| i.modifiers.is_none()) {
            self.selection.clear();
        }
        let shape = self.pull.as_ref().map(|pull| {
            let from = pull.from.y + list.top() - out.state.offset.y;
            Rect::from_two_pos(egui::pos2(pull.from.x, from), pull.to)
        });
        if let Some((shape, shown)) = motion::fading(ui.ctx(), Id::new("list-pull"), shape) {
            ui.painter().with_clip_rect(zone).rect(
                shape,
                4,
                accent().gamma_multiply(0.07 * shown),
                Stroke::new(1.0, accent().gamma_multiply(0.7 * shown)),
                StrokeKind::Inside,
            );
        }
        if let Some(pull) = &self.pull
            && !self.selection.is_empty()
        {
            self.pull_note(ui, pull.to, list);
        }
        self.visible = visible;
        let ctx = ui.ctx().clone();
        for act in acts {
            self.act(&ctx, act);
        }
    }

    /// The details that open after a click must not cover the row. But neither may the row
    /// move away from under a double click, so low in the list they wait that long.
    fn make_way(&mut self, ui: &Ui, row: Rect, double: bool, list: Rect) {
        if double {
            self.details_wait = None;
            return;
        }
        let height = match self.selection.ids().take(2).count() {
            0 => 0.0,
            1 if self.details_open => DETAILS_H,
            _ => DETAILS_BAR_H,
        };
        if row.bottom() > list.bottom() - (height - self.details_height) {
            let second = ui.options(|o| o.input_options.max_double_click_delay);
            self.details_wait = Some(self.now + second + 0.02);
            self.keep_shown = true;
        }
    }

    /// How many of these can be paused, and how many started.
    fn fitting(&self, ids: &[TaskId]) -> (usize, usize) {
        let count = |fits: fn(&TaskState) -> bool| {
            let tasks = ids.iter().filter_map(|id| self.task(*id));
            tasks.filter(|t| fits(&t.state)).count()
        };
        (count(model::can_pause), count(model::can_start))
    }

    /// How many tasks the box has, and how large they are, next to the pointer.
    fn pull_note(&self, ui: &Ui, at: egui::Pos2, list: Rect) {
        let ids: Vec<TaskId> = self.selection.ids().collect();
        let note = self.sum_of(self.lang.items(ids.len()), &ids);
        let font = FontId::new(12.0, semibold());
        let p = ui.painter().with_clip_rect(list);
        let g = p.layout_no_wrap(note, font, text());
        let size = g.size() + vec2(16.0, 8.0);
        let room = Rect::from_min_max(list.min, (list.max - size).max(list.min));
        let r = Rect::from_min_size(room.clamp(at + vec2(14.0, 16.0)), size);
        let line = Stroke::new(1.0, border_strong());
        p.rect(r, 6, popup(), line, StrokeKind::Inside);
        p.galley(r.min + vec2(8.0, 4.0), g, text());
    }

    /// "3 个任务 · 714 MB"; without the size while it is unknown.
    fn sum_of(&self, count: String, ids: &[TaskId]) -> String {
        let tasks = ids.iter().filter_map(|id| self.task(*id));
        match tasks.map(|t| t.total.unwrap_or(t.done)).sum() {
            0 => count,
            size => format!("{count} · {}", fmt::fmt_size(size)),
        }
    }

    /// Starts, follows and ends the selection box. Past the top or bottom edge the list
    /// moves along, faster the further out the pointer is; returns where it moved to.
    fn pull_box(
        &mut self,
        ui: &Ui,
        ground: &Response,
        list: Rect,
        offset: f32,
        most: f32,
    ) -> Option<f32> {
        if ground.drag_started_by(egui::PointerButton::Primary)
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
        {
            let mods = ui.input(|i| Mods {
                ctrl: i.modifiers.command,
                shift: i.modifiers.shift,
            });
            self.pull = Some(Pull {
                from: egui::pos2(at.x, at.y - list.top() + offset),
                to: at,
                mods,
                before: self.selection.clone(),
            });
            // Delete and Space are for the list now, not for the search field.
            ui.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        if !ground.dragged() {
            self.pull = None;
        }
        let pull = self.pull.as_mut()?;
        if let Some(at) = ui.input(|i| i.pointer.latest_pos()) {
            pull.to = at;
        }
        let y = pull.to.y;
        // Inside the edge it goes slowly: a maximized window has nothing beyond it. Not
        // where the box began, only when pulled towards the edge.
        let start = pull.from.y - offset + list.top();
        let near = |depth: f32, moved: f32| match moved > EDGE {
            true => (EDGE + depth).max(0.0),
            false => depth.max(0.0),
        };
        let out = near(y - list.bottom(), y - start) - near(list.top() - y, start - y);
        let to = (offset + out.clamp(-120.0, 120.0) * 10.0 * ui.input(|i| i.stable_dt.min(0.05)))
            .clamp(0.0, most);
        if out == 0.0 || to == offset {
            return None;
        }
        ui.ctx().request_repaint();
        Some(to)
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
            ui.label(ico(icon, 40.0, text3()));
            ui.add_space(12.0);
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
                ui.add_space(16.0);
                if primary_ico_button(ui, I_ADD, lang.act_new())
                    .on_hover_text("Ctrl+N")
                    .clicked()
                {
                    self.open_new("");
                }
                if self.extension_missing() {
                    ui.add_space(28.0);
                    ui.label(txt(lang.hint_extension(), 12.0, text3()));
                    ui.add_space(8.0);
                    if button(ui, lang.act_get_extension()).clicked() {
                        self.open_browser_settings();
                    }
                }
            }
        });
    }

    fn open_browser_settings(&mut self) {
        self.open_settings();
        self.section = crate::settings::BROWSER;
    }

    // ------------------------------------------------------------ details

    fn details_panel(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut chosen: Vec<TaskId> = self.selection.ids().collect();
        // It keeps its size while a box is pulled, so the list stays still under the pointer.
        let (open, large) = match &self.pull {
            Some(pull) => (!pull.before.is_empty(), pull.before.ids().count() == 1),
            None => (!chosen.is_empty(), chosen.len() == 1),
        };
        let waits = self.details_wait.filter(|until| *until > self.now);
        self.details_wait = waits;
        let (open, large) = match waits {
            Some(until) => {
                crate::app::wake(&ctx, until - self.now);
                self.details_was
            }
            None => (open, large),
        };
        self.details_was = (open, large);
        let full = motion::opening(&ctx, Id::new("details-full"), large && self.details_open);
        let shown = motion::opening(&ctx, Id::new("details"), open);
        let height = shown * egui::lerp(DETAILS_BAR_H..=DETAILS_H, full);
        self.details_height = height;
        if self.keep_shown && waits.is_none() {
            // The panel that opens must not cover the row that was chosen.
            self.keep_shown = open && (shown < 1.0 || (large && self.details_open && full < 1.0));
            self.scroll_to = self.selection.focus().or(self.scroll_to);
        }
        if height <= 0.0 {
            return;
        }
        // While it closes it still shows what it did, but takes no more clicks.
        let closing = chosen.is_empty() && !open;
        if closing {
            chosen = std::mem::take(&mut self.details_last);
        }
        let one = chosen.len() == 1;
        let first = self.selection.primary().or(chosen.first().copied());
        let task = first.and_then(|id| self.task(id)).cloned();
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
                let Some(task) = task else { return };
                // Laid out at its own height and cut off by the panel: were it to push the
                // panel larger, the list would run on below it.
                let place =
                    Rect::from_min_size(ui.max_rect().min, vec2(ui.max_rect().width(), DETAILS_H));
                let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(place));
                if closing {
                    ui.visuals_mut().disabled_alpha = 1.0;
                    ui.disable();
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(12.0);
                self.details_head(ui, &task, &chosen, &mut acts);
                if one && full > 0.0 {
                    self.details_body(ui, &task, &mut acts);
                }
            });
        self.details_last = chosen;
        for act in acts {
            self.act(&ctx, act);
        }
    }

    fn details_head(&mut self, ui: &mut Ui, t: &TaskView, ids: &[TaskId], acts: &mut Vec<Act>) {
        let lang = self.lang;
        let one = ids.len() == 1;
        // A narrow window does without the button: Esc and a click beside the rows do it too.
        let roomy = ui.available_width() > 760.0;
        ui.horizontal(|ui| {
            ui.set_height(CONTROL_H);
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
                        // A row that was scrolled away stays there.
                        self.keep_shown = self.in_sight;
                    }
                }
                more_menu(ui, lang.more(), |ui| {
                    task_menu(
                        ui,
                        t,
                        ids.to_vec(),
                        self.fitting(ids),
                        lang,
                        acts,
                        ids.iter().filter_map(|id| self.priority_tier(*id)),
                    );
                });
                ui.spacing_mut().item_spacing.x = 8.0;
                let fitting = |fits: fn(&TaskState) -> bool| {
                    ids.iter()
                        .filter(|id| self.task(**id).is_some_and(|t| fits(&t.state)))
                        .count()
                };
                let (resumable, pausable) = (fitting(model::can_start), fitting(model::can_pause));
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
                if one && let Some(step) = model::next_step(&t.state) {
                    use model::RecoveryStep::{OpenFolder, OpenProxySettings};
                    if let Some((icon, label, act)) = step_button(lang, step, t.id)
                        && primary_ico_button(ui, icon, label).clicked()
                    {
                        acts.push(act);
                    }
                    // Trying again comes after these two, and nobody else would do it.
                    if matches!(step, OpenFolder | OpenProxySettings)
                        && ico_button(ui, I_PLAY, lang.act_retry()).clicked()
                    {
                        acts.push(Act::Resume(ids.to_vec()));
                    }
                } else if resumable > 0 {
                    let asks = fitting(|s| *s == TaskState::AwaitingConfirm);
                    let label = if asks == resumable {
                        lang.act_download()
                    } else {
                        lang.act_resume()
                    };
                    let label = lang.for_some(label, resumable, ids.len());
                    if primary_ico_button(ui, I_PLAY, &label).clicked() {
                        acts.push(Act::Resume(ids.to_vec()));
                    }
                }
                if one
                    && t.retry.is_some()
                    && primary_ico_button(ui, I_PLAY, lang.act_retry_now()).clicked()
                {
                    acts.push(Act::Resume(ids.to_vec()));
                }
                let label = lang.for_some(lang.act_pause(), pausable, ids.len());
                if pausable > 0 && ico_button(ui, I_PAUSE, &label).clicked() {
                    acts.push(Act::Pause(ids.to_vec()));
                }
                if !one
                    && roomy
                    && button(ui, lang.act_deselect())
                        .on_hover_text("Esc")
                        .clicked()
                {
                    self.selection.clear();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let name = if one {
                        t.file_name.clone()
                    } else {
                        self.sum_of(lang.selected(ids.len()), ids)
                    };
                    let room = ui.available_width() - 8.0;
                    let font = FontId::new(14.0, semibold());
                    let g = cut(ui.painter(), &name, font, text(), room);
                    let elided = g.elided;
                    let mods_held = ui.input(|i| i.modifiers.shift || i.modifiers.command);
                    let has_done = ids
                        .iter()
                        .any(|id| self.task(*id).is_some_and(|t| t.state == TaskState::Done));
                    let draggable = has_done && !mods_held;
                    let sense = if draggable {
                        Sense::click() | Sense::DRAG
                    } else {
                        Sense::click()
                    };
                    let (r, resp) = ui.allocate_exact_size(g.size(), sense);
                    ui.painter().galley(r.min, g, text());
                    if resp.has_focus() {
                        focus_ring(ui.painter(), r.expand2(vec2(4.0, 2.0)), 4);
                    }
                    let cursor = if draggable {
                        CursorIcon::Grab
                    } else {
                        CursorIcon::PointingHand
                    };
                    let resp = resp.on_hover_cursor(cursor);
                    let find = lang.t("在列表中定位", "Show in the list");
                    let tip = match (elided, draggable) {
                        (true, true) => {
                            format!("{name}\n{find} · {}", lang.t("拖出文件", "Drag file"))
                        }
                        (true, false) => format!("{name}\n{find}"),
                        (false, true) => {
                            format!("{find} · {}", lang.t("拖出文件", "Drag file"))
                        }
                        (false, false) => find.to_string(),
                    };
                    let resp = resp.on_hover_text(tip);
                    if draggable && resp.drag_started_by(egui::PointerButton::Primary) {
                        self.queue_drag(ids.iter().copied());
                    }
                    if resp.clicked() {
                        // Its row may have been scrolled away.
                        self.scroll_to = self.selection.focus().or(self.selection.primary());
                    }
                    if !one {
                        self.state_counts(ui, ids);
                    }
                });
            });
        });
    }

    /// What the selected tasks are doing, when they differ. Each count picks just those.
    fn state_counts(&mut self, ui: &mut Ui, ids: &[TaskId]) {
        let lang = self.lang;
        let tasks = ids.iter().filter_map(|id| self.task(*id));
        let groups = model::groups(tasks.map(|t| (t.id, &t.state)));
        if groups.len() < 2 {
            return;
        }
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(8.0);
        // All of them or none: a missing group would read as "there are no others".
        let full = |n: usize, status: Status| format!("{n} {}", status.label(lang));
        let widths = |short: bool| -> f32 {
            let one = |(status, ids): &(Status, BTreeSet<TaskId>)| {
                let label = if short {
                    ids.len().to_string()
                } else {
                    full(ids.len(), *status)
                };
                count_chip_width(ui, &label)
            };
            groups.iter().map(one).sum()
        };
        let room = ui.available_width();
        let short = widths(false) > room;
        if short && widths(true) > room {
            return;
        }
        for (status, ids) in groups {
            let long = full(ids.len(), status);
            let tip = format!("{long} · {}", lang.only_these());
            let label = if short { ids.len().to_string() } else { long };
            let (icon, tone) = (status_icon(status), tone_of_status(status));
            if count_chip(ui, icon, &label, tone, &tip).clicked() {
                self.selection.narrow(ids);
            }
        }
    }

    fn details_body(&mut self, ui: &mut Ui, t: &TaskView, acts: &mut Vec<Act>) {
        let lang = self.lang;
        ui.add_space(4.0);
        in_line(ui, 16.0, |ui| details_facts(ui, lang, t));
        ui.add_space(8.0);
        let labels = [
            lang.connections(),
            lang.link(),
            lang.saved_to(),
            lang.added_at(),
        ];
        let wide = |label: &str| {
            let font = plain(12.0);
            let g = ui.painter().layout_no_wrap(label.to_owned(), font, text3());
            g.size().x
        };
        let label_w = labels.map(wide).into_iter().fold(0.0, f32::max).ceil() + 16.0;
        if t.state == TaskState::Done {
            fact(ui, label_w, lang.added_at(), |ui| {
                ui.label(txt(lang.moment(t.created_unix), 12.0, text2()));
            });
        } else {
            let size = vec2(ui.available_width(), 8.0);
            let (bar, bar_resp) = ui.allocate_exact_size(size, Sense::hover());
            paint_pieces(ui.painter(), bar, t);
            if !t.pieces.is_empty() {
                let (done, all) = t
                    .pieces_done
                    .map(|(d, a)| (d as usize, a as usize))
                    .unwrap_or_else(|| {
                        let completed = t
                            .pieces
                            .iter()
                            .filter(|p| {
                                let len = p.end.saturating_sub(p.start);
                                len > 0 && p.done >= len
                            })
                            .count();
                        (completed, t.pieces.len())
                    });
                let active = t.pieces.iter().filter(|p| p.active).count();
                let summary = match lang {
                    Lang::Zh => format!("{done}/{all} 个分段已完成 · {active} 个活跃连接"),
                    Lang::En => format!("{done}/{all} segments done · {active} active"),
                };
                bar_resp.on_hover_text(summary);
            }
            ui.add_space(8.0);
            fact(ui, label_w, lang.connections(), |ui| self.tune(ui, t));
        }
        let dir = t.dir.display().to_string();
        let lines = [
            (
                lang.link(),
                &t.url,
                true,
                lang.act_copy_link(),
                Act::CopyLinks(vec![t.id]),
            ),
            (
                lang.saved_to(),
                &dir,
                false,
                lang.act_open_folder(),
                Act::OpenFolder(t.id),
            ),
        ];
        for (label, value, is_copy, tip, act) in lines {
            fact(ui, label_w, label, |ui| {
                // The button stands right behind the text and keeps its room when that is long.
                ui.spacing_mut().item_spacing.x = 4.0;
                let room = ui.available_width() - ICON_BUTTON.x - 4.0;
                let g = cut(ui.painter(), value, plain(12.0), text2(), room);
                let elided = g.elided;
                let (r, resp) = ui.allocate_exact_size(g.size(), Sense::hover());
                ui.painter().galley(r.min, g, text2());
                if elided {
                    resp.on_hover_text(value);
                }
                let clicked = if is_copy {
                    copy_icon_button(ui, ("detail-link", t.id.0), tip, lang.t("已复制", "Copied"))
                        .clicked()
                } else {
                    icon_button(ui, I_FOLDER, tip).clicked()
                };
                if clicked {
                    acts.push(act);
                }
            });
        }
    }

    /// Connections and speed limit of a task, and when it was added.
    fn tune(&mut self, ui: &mut Ui, t: &TaskView) {
        let lang = self.lang;
        let mut tune = match &self.tuning {
            Some(x) if x.id == t.id => (x.connections, x.speed_limit),
            _ => (t.connections, t.speed_limit),
        };
        let drag = egui::DragValue::new(&mut tune.0).range(1..=32).speed(0.1);
        let mut changed = inline_number(ui, drag).changed();
        ui.add_space(24.0);
        ui.label(txt(lang.speed_limit(), 12.0, text3()));
        changed |= inline_limit(ui, &mut tune.1, lang.no_limit()).changed();
        if changed {
            self.tuning = Some(Tuning {
                id: t.id,
                connections: tune.0,
                speed_limit: tune.1,
                due: self.now + 0.5,
            });
            ui.ctx().request_repaint();
        }
        ui.add_space(24.0);
        ui.label(txt(lang.added_at(), 12.0, text3()));
        ui.label(txt(lang.moment(t.created_unix), 12.0, text2()));
    }

    // ------------------------------------------------------------ notes

    pub fn toasts_ui(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        // Not over the buttons of the details.
        let above = match self.view {
            View::List => self.details_height,
            View::Settings | View::Plugins => 0.0,
        };
        let (mut undo, mut close, mut held, mut has_finite_undo) = (None, None, false, false);
        let area = egui::Area::new(Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-24.0, -20.0 - above))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for i in self.notes_shown() {
                    let toast = &self.toasts[i];
                    let enter = toast_entrance(ctx, toast.id);
                    let alpha = 0.25 + 0.75 * enter;
                    let dy = 4.0 * (1.0 - enter);
                    let layer = ui.layer_id();
                    let from = ctx.graphics_mut(|g| g.entry(layer).next_idx());
                    let frame = Frame::new()
                        .fill(popup())
                        .stroke(Stroke::new(1.0, border_strong()))
                        .corner_radius(8)
                        .inner_margin(Margin::symmetric(14, 10))
                        .shadow(shadow(6, 18, 36, 110));
                    ui.scope(|ui| {
                        if alpha < 1.0 {
                            ui.multiply_opacity(alpha);
                        }
                        let shown = frame.show(ui, |ui| {
                            ui.set_max_width(440.0);
                            ui.horizontal(|ui| {
                                let icon = match toast.tone {
                                    Tone::Red | Tone::Yellow => I_WARN,
                                    Tone::Gray => I_INFO,
                                    _ => I_CHECK,
                                };
                                ui.label(ico(icon, 17.0, toast.tone.solid()));
                                ui.add(egui::Label::new(txt(&toast.text, 13.0, text())).wrap());
                                if toast.undo.is_some() {
                                    let r =
                                        button(ui, self.lang.act_undo()).on_hover_text("Ctrl+Z");
                                    held |= r.has_focus();
                                    if r.clicked() {
                                        undo = Some(i);
                                    }
                                }
                                let tip = self.lang.t("关闭", "Dismiss");
                                if icon_button(ui, I_CLOSE, tip).clicked() {
                                    close = Some(i);
                                }
                            });
                        });
                        if toast.undo.is_some() && toast.until.is_finite() {
                            has_finite_undo = true;
                            let frac = ((toast.until - self.now) / 10.0).clamp(0.0, 1.0) as f32;
                            if frac > 0.0 {
                                let rect = shown.response.rect;
                                let track_x = rect.x_range().shrink(6.0);
                                let full_w = (track_x.max - track_x.min).max(0.0);
                                let bar = Rect::from_min_size(
                                    egui::pos2(track_x.min, rect.bottom() - 3.0),
                                    vec2(full_w * frac, 2.0),
                                );
                                ui.painter()
                                    .rect_filled(bar, 1, accent().gamma_multiply(0.45));
                            }
                        }
                    });
                    let to = ctx.graphics_mut(|g| g.entry(layer).next_idx());
                    if dy > 0.0 {
                        let xform = egui::emath::TSTransform::from_translation(vec2(0.0, dy));
                        ctx.graphics_mut(|g| {
                            g.entry(layer).transform_range(from, to, xform);
                        });
                    }
                    ui.add_space(8.0);
                }
            });
        self.toast_hover = area.response.contains_pointer() || held;
        if has_finite_undo && !self.toast_hover {
            crate::app::wake(ctx, 0.05);
        }
        if let Some(i) = undo {
            self.undo(i);
        } else if let Some(i) = close {
            self.drop_toast(i);
        }
    }
}

/// Entrance progress (0..=1) for a toast card over ~110ms when animations are enabled.
fn toast_entrance(ctx: &egui::Context, toast_id: u64) -> f32 {
    if !motion::on() {
        return 1.0;
    }
    let dur = motion::secs(0.11);
    if dur <= 0.0 {
        return 1.0;
    }
    let key = Id::new(("toast-enter", toast_id));
    let now = ctx.input(|i| i.time);
    let start = ctx.data_mut(|d| *d.get_temp_mut_or(key, now));
    let t = (((now - start) as f32) / dur).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    1.0 - (1.0 - t).powi(3)
}

/// A line that is exactly this high, whatever is in it.
fn in_line(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui)) {
    let size = vec2(ui.available_width(), height);
    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
    let line = egui::UiBuilder::new()
        .max_rect(r)
        .layout(Layout::left_to_right(Align::Center));
    add(&mut ui.new_child(line));
}

/// One line of the details: what it is in a fixed column, then the value.
fn fact(ui: &mut Ui, label_w: f32, label: &str, value: impl FnOnce(&mut Ui)) {
    in_line(ui, FACT_H, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (r, _) = ui.allocate_exact_size(vec2(label_w - 8.0, FACT_H), Sense::hover());
        ui.painter().text(
            r.left_center(),
            Align2::LEFT_CENTER,
            label,
            plain(12.0),
            text3(),
        );
        value(ui);
    });
}

/// State, size and whether it can be resumed, in one line under the name.
fn details_facts(ui: &mut Ui, lang: Lang, t: &TaskView) {
    let done = t.state == TaskState::Done;
    let mut facts = Vec::new();
    match &t.state {
        TaskState::Failed { error } => {
            let text = model::failure_text(lang, error);
            facts.push(text.trim_end_matches('.').to_string());
        }
        state => facts.push(
            waiting_retry(ui.ctx(), lang, t)
                .unwrap_or_else(|| model::status_of(state).label(lang).to_string()),
        ),
    }
    if done {
        facts.push(lang.moment(t.finished_unix.unwrap_or(t.created_unix)));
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
    ui.spacing_mut().item_spacing.x = 6.0;
    let tone = tone_of(&t.state);
    ui.label(ico(row_icon(t), 15.0, tone.solid()));
    let line = facts.join(" · ");
    let room = ui.available_width();
    let g = cut(ui.painter(), &line, plain(12.0), text2(), room);
    let elided = g.elided;
    let (r, resp) = ui.allocate_exact_size(g.size(), Sense::hover());
    ui.painter().galley(r.min, g, text2());
    if elided {
        resp.on_hover_text(line);
    }
}

/// The heading over the kinds of files; a click opens and closes them.
fn kinds_head(ui: &mut Ui, label: &str, open: bool) -> Response {
    let paint = |ui: &mut Ui| {
        let size = vec2(ui.available_width(), 28.0);
        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
        let p = ui.painter();
        let color = if resp.hovered() { text() } else { text3() };
        if resp.has_focus() {
            focus_ring(p, r.shrink(1.0), 6);
        }
        let at = r.left_center() + vec2(12.0, 0.0);
        p.text(at, Align2::LEFT_CENTER, label, plain(12.0), color);
        let icon = if open { I_CHEVRON_UP } else { I_CHEVRON_DOWN };
        let at = r.right_center() - vec2(16.0, 0.0);
        let font = FontId::new(12.0, icons());
        p.text(at, Align2::CENTER_CENTER, icon, font, color);
        resp
    };
    feel(ui, Feel::Tile, paint)
        .0
        .on_hover_cursor(CursorIcon::PointingHand)
}

/// An item of a list of pages. Its symbol has the colour of `tone`, its count stays quiet.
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
        let h = ui.spacing().interact_size.y;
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
            focus_ring(p, rect.shrink(1.0), 6);
        }
        p.text(
            rect.left_center() + vec2(21.0, 0.0),
            Align2::CENTER_CENTER,
            icon,
            FontId::new(18.0, icons()),
            match tone {
                Tone::Gray if on => accent(),
                Tone::Gray => text2(),
                _ => tone.solid(),
            },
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
            let at = rect.right_center() - vec2(10.0, 0.0);
            p.text(at, Align2::RIGHT_CENTER, n, plain(12.0), text3());
        }
        resp
    };
    let (resp, down) = feel(ui, Feel::Tile, paint);
    (resp.on_hover_cursor(CursorIcon::PointingHand), down)
}

/// The count of unfinished tasks stands out when one waits for the user or is running.
fn active_tone<'a>(states: impl Iterator<Item = &'a TaskState>) -> Tone {
    let mut tone = Tone::Gray;
    for state in states {
        match tone_of(state) {
            Tone::Yellow => return Tone::Yellow,
            Tone::Accent => tone = Tone::Accent,
            _ => {}
        }
    }
    tone
}

pub fn tone_of(s: &TaskState) -> Tone {
    tone_of_status(model::status_of(s))
}

fn tone_of_status(s: Status) -> Tone {
    match s {
        Status::Running | Status::Probing | Status::Merging => Tone::Accent,
        Status::Done => Tone::Green,
        Status::Failed => Tone::Red,
        Status::Awaiting => Tone::Yellow,
        Status::Queued | Status::Paused => Tone::Gray,
    }
}

/// The symbol of a state: it differs by shape, so colour is never the only sign.
pub fn state_icon(s: &TaskState) -> char {
    status_icon(model::status_of(s))
}

fn status_icon(s: Status) -> char {
    match s {
        Status::Running | Status::Probing => I_ACTIVE,
        Status::Merging => I_REFRESH,
        Status::Done => I_CHECK,
        Status::Failed => I_FAILED,
        Status::Awaiting => I_WARN,
        Status::Queued => I_QUEUE,
        Status::Paused => I_PAUSE,
    }
}

/// The symbol of a task: one that tries again by itself waits, it is not in the queue.
fn row_icon(t: &TaskView) -> char {
    if t.retry.is_some() {
        I_CLOCK
    } else {
        state_icon(&t.state)
    }
}

/// How a row stands among the others.
#[derive(Clone, Copy, Default)]
struct Look {
    priority: Option<sluice_core::protocol::QueueTier>,
    selected: bool,
    /// At most one is selected: it keeps its buttons and the bar on its left. With
    /// several, the bar below has the buttons and each has a tick.
    sole: bool,
    /// Reached last of several.
    focus: bool,
    /// The one row that Tab stops at.
    stop: bool,
}

pub fn row_id(id: TaskId) -> Id {
    Id::new(("task", id.0))
}

struct RowOut {
    resp: Response,
    clicked: bool,
    double_clicked: bool,
    secondary_clicked: bool,
    drag_started: bool,
    menu_pos: Option<egui::Pos2>,
}

/// One task: file and state, progress over speed and time left, size and two buttons.
fn row(ui: &mut Ui, t: &TaskView, look: Look, lang: Lang, acts: &mut Vec<Act>) -> RowOut {
    let Look { selected, sole, .. } = look;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let sense = if look.stop {
        Sense::click()
    } else {
        Sense::CLICK
    };
    let resp = ui
        .interact(rect, row_id(t.id), sense)
        .on_hover_cursor(CursorIcon::PointingHand);
    let over = ui.rect_contains_pointer(rect) && ui.ctx().dragged_id().is_none();
    let columns = Columns::new(rect);
    let p = ui.painter();
    let fade = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), over, motion::secs(0.08));
    let time = motion::secs(if selected { 0.08 } else { 0.11 });
    let lit = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("selected"), selected, time);
    // A gap between two selected rows, so each stays one thing.
    let back = rect.shrink2(vec2(0.0, 1.0));
    let outline = |opacity: f32| {
        let line = Stroke::new(1.0, accent().gamma_multiply(opacity));
        p.rect_stroke(back, 8, line, StrokeKind::Inside);
    };
    if lit < 1.0 && fade > 0.0 {
        p.rect_filled(back, 8, hover().gamma_multiply(fade * (1.0 - lit)));
    }
    if lit > 0.0 {
        // With several, the ticked boxes say it already.
        let strength = if sole { 1.0 } else { 0.6 };
        p.rect_filled(back, 8, selected_bg().gamma_multiply(lit * strength));
    }
    let down = motion::pushed(ui.ctx(), &resp) && ui.ctx().dragged_id().is_none();
    let press = resp.id.with("press");
    let press = ui
        .ctx()
        .animate_bool_with_time(press, down, motion::secs(0.06));
    if press > 0.0 {
        p.rect_filled(back, 8, btn_active().gamma_multiply(0.5 * press));
    }
    if selected {
        if sole {
            let bar = Rect::from_center_size(back.left_center() + vec2(1.5, 0.0), vec2(3.0, 20.0));
            p.rect_filled(bar, 2, accent());
        } else if look.focus {
            outline(0.85);
        } else if fade > 0.0 {
            outline(0.3 * fade);
        }
    }
    if resp.has_focus() {
        focus_ring(p, back.shrink(1.0), 8);
        // Up and down go through the list, not to whatever is above or below.
        let filter = egui::EventFilter {
            vertical_arrows: true,
            ..Default::default()
        };
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, filter));
    }
    let y = rect.center().y;
    let name = columns.0[0];
    let symbol = egui::pos2(name.min + 12.0, y);
    let ticked = ui.ctx().animate_bool_with_time(
        resp.id.with("tick"),
        selected && !sole,
        motion::secs(0.08),
    );
    if ticked < 1.0 {
        let icon = category_icon(model::category_of(t));
        let color = if t.state == TaskState::Done {
            text3()
        } else {
            text2()
        };
        let color = color.gamma_multiply(1.0 - ticked);
        let font = FontId::new(20.0, icons());
        p.text(symbol, Align2::CENTER_CENTER, icon, font, color);
    }
    if ticked > 0.0 {
        tick(p, symbol, ticked);
    }
    let left = name.min + TEXT_AT;
    let room = name.max - left;
    let (upper, lower) = (y - LINE, y + LINE);

    // What moves or waits for the user is heavier than what only lies there.
    let status = model::status_of(&t.state);
    let moving = matches!(
        status,
        Status::Running | Status::Probing | Status::Merging | Status::Awaiting
    );
    let done = status == Status::Done;
    let title = if t.file_name.is_empty() {
        t.url.as_str()
    } else {
        &t.file_name
    };
    let family = if moving {
        semibold()
    } else {
        FontFamily::Proportional
    };
    let color = if done { text2() } else { text() };
    let g = cut(p, title, FontId::new(13.0, family), color, room);
    let name_size = g.size();
    let name_min = egui::pos2(left, upper - name_size.y / 2.0);
    p.galley(name_min, g, color);

    let state = waiting_retry(ui.ctx(), lang, t)
        .or_else(|| {
            crate::priority_ui::waiting_text(lang, &t.state, look.priority).map(str::to_string)
        })
        .unwrap_or_else(|| match &t.state {
            TaskState::Failed { error } => model::failure_text(lang, error),
            TaskState::Done => {
                let at = lang.moment(t.finished_unix.unwrap_or(t.created_unix));
                format!("{} · {at}", status.label(lang))
            }
            _ => status.label(lang).to_string(),
        });
    // Only the symbol has a colour. A finished one is quiet: there may be hundreds.
    let (mark, color) = if done {
        (text3(), text3())
    } else {
        (tone_of_status(status).solid(), text2())
    };
    let at = egui::pos2(left + 7.0, lower);
    let font = FontId::new(15.0, icons());
    p.text(at, Align2::CENTER_CENTER, row_icon(t), font, mark);
    // The bar stands beside the name. Below it is room for a long reason, unless speed and
    // time left are there.
    let end = if status == Status::Running {
        name.max
    } else {
        columns.0[2].max
    };
    let g = cut(p, &state, plain(12.0), color, end - left - 20.0);
    let resp = if g.elided {
        resp.on_hover_text(&state)
    } else {
        resp
    };
    p.galley(egui::pos2(left + 20.0, lower - g.size().y / 2.0), g, color);

    let progress = columns.0[1];
    // An empty bar would look like a download that hangs.
    let started = status == Status::Running || fmt::progress_fraction(t) > 0.0;
    if let Some(percent) = fmt::row_percent(t).filter(|_| started && !done) {
        let (fill, color) = match status {
            Status::Paused | Status::Queued | Status::Failed => (border_strong(), text3()),
            _ => (accent(), text()),
        };
        let bar = Rect::from_min_size(
            egui::pos2(progress.min, upper - 3.0),
            vec2(progress.span() - PERCENT_W, 6.0),
        );
        let bed = if selected { track_selected() } else { track() };
        progress_bar_in(p, bar, fmt::progress_fraction(t), fill, bed);
        let end = egui::pos2(progress.max, upper);
        if moving {
            paint_tabular(p, end, Align2::RIGHT_CENTER, &percent, plain(12.0), color);
        } else {
            p.text(end, Align2::RIGHT_CENTER, percent, plain(12.0), color);
        }
    }
    if status == Status::Running {
        let mut from = progress.min;
        if t.bytes_per_sec > 0 {
            let speed = fmt::fmt_speed(t.bytes_per_sec);
            let at = egui::pos2(from, lower);
            let font = plain(12.0);
            // Plain digits: padded ones would not begin under the bar.
            from = p
                .text(at, Align2::LEFT_CENTER, &speed, font, text2())
                .right()
                + 8.0;
        }
        if t.eta_secs.is_some() {
            let left = fmt::fmt_eta(lang, t.eta_secs);
            let g = cut_tabular(p, &left, plain(12.0), text3(), progress.max - from);
            let at = egui::pos2(progress.max - g.size().x, lower - g.size().y / 2.0);
            p.galley(at, g, text3());
        }
    }
    let at = egui::pos2(columns.0[2].max, upper);
    let color = if done { text3() } else { text2() };
    p.text(
        at,
        Align2::RIGHT_CENTER,
        fmt::size_text(t),
        plain(12.0),
        color,
    );

    // The popup owns the pointer once it opens. Keep its anchor alive even on an unselected row.
    let anchor = Id::new("task-menu-anchor");
    let menu_open = ui
        .data(|d| d.get_temp::<(TaskId, Id)>(anchor))
        .is_some_and(|(task, popup)| task == t.id && egui::Popup::is_id_open(ui.ctx(), popup));
    if (over && !selected) || (selected && sole) || menu_open {
        let place = Rect::from_x_y_ranges(columns.0[3], rect.y_range());
        let builder = egui::UiBuilder::new()
            .id_salt(("buttons", t.id.0))
            .max_rect(place)
            .layout(Layout::right_to_left(Align::Center));
        ui.scope_builder(builder, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let more = more_menu(ui, lang.more(), |ui| {
                let fits = [model::can_pause(&t.state), model::can_start(&t.state)];
                let [pause, start] = fits.map(usize::from);
                task_menu(ui, t, vec![t.id], (pause, start), lang, acts, look.priority);
            });
            if more.clicked() {
                let popup = egui::Popup::default_response_id(&more);
                ui.data_mut(|d| d.insert_temp(anchor, (t.id, popup)));
            }
            let quick = if model::can_pause(&t.state) {
                Some((I_PAUSE, lang.act_pause(), Act::Pause(vec![t.id])))
            } else if let Some(step) = model::next_step(&t.state) {
                step_button(lang, step, t.id)
            } else if t.state == TaskState::AwaitingConfirm {
                Some((I_PLAY, lang.act_download(), Act::Resume(vec![t.id])))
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
    let mut clicked = resp.clicked();
    let mut double_clicked = resp.double_clicked();
    let mut secondary_clicked = resp.secondary_clicked();
    let mut drag_started = false;
    let mut hotspot_secondary = false;
    let mods_held = ui.input(|i| i.modifiers.shift || i.modifiers.command);
    if done && !mods_held {
        let drag_sense = Sense::CLICK | Sense::DRAG;
        let tip = lang.t("拖出文件", "Drag file");
        let icon_rect = Rect::from_center_size(symbol, vec2(32.0, 36.0));
        let icon_resp = ui
            .interact(icon_rect, resp.id.with("drag-icon"), drag_sense)
            .on_hover_cursor(CursorIcon::Grab)
            .on_hover_text(tip);
        clicked |= icon_resp.clicked();
        double_clicked |= icon_resp.double_clicked();
        hotspot_secondary |= icon_resp.secondary_clicked();
        drag_started |= icon_resp.drag_started_by(egui::PointerButton::Primary);
        if selected {
            let name_rect = Rect::from_min_size(name_min, name_size).expand2(vec2(2.0, 3.0));
            let name_resp = ui
                .interact(name_rect, resp.id.with("drag-name"), drag_sense)
                .on_hover_cursor(CursorIcon::Grab)
                .on_hover_text(tip);
            clicked |= name_resp.clicked();
            double_clicked |= name_resp.double_clicked();
            hotspot_secondary |= name_resp.secondary_clicked();
            drag_started |= name_resp.drag_started_by(egui::PointerButton::Primary);
        }
    }
    secondary_clicked |= hotspot_secondary;
    let menu_pos = hotspot_secondary.then(|| {
        ui.input(|i| i.pointer.interact_pos())
            .unwrap_or(rect.left_center())
    });
    RowOut {
        resp,
        clicked,
        double_clicked,
        secondary_clicked,
        drag_started,
        menu_pos,
    }
}

/// The button that helps a failed task on; none when nothing would.
fn step_button(
    lang: Lang,
    step: model::RecoveryStep,
    id: TaskId,
) -> Option<(char, &'static str, Act)> {
    use model::RecoveryStep::*;
    Some(match step {
        Retry => (I_PLAY, lang.act_retry(), Act::Resume(vec![id])),
        SignIn | FetchNewLink => (I_LINK, lang.act_relink(), Act::Relink(id)),
        SaveAsNew => (I_REFRESH, lang.act_again(), Act::Again(vec![id])),
        OpenFolder => (I_FOLDER, lang.act_open_folder(), Act::OpenFolder(id)),
        OpenProxySettings => (I_PROXY, lang.recover_proxy(), Act::ProxySettings),
        ExplainLimits => return None,
    })
}

/// The text of a task that waits for the network, counting down.
pub fn waiting_retry(ctx: &egui::Context, lang: Lang, t: &TaskView) -> Option<String> {
    let text = model::retry_text(lang, t, crate::win::now_unix())?;
    crate::app::wake(ctx, 1.0);
    Some(text)
}

/// Everything that can be done with a task, or with all the chosen ones.
fn task_menu(
    ui: &mut Ui,
    t: &TaskView,
    ids: Vec<TaskId>,
    (pausable, startable): (usize, usize),
    lang: Lang,
    acts: &mut Vec<Act>,
    tiers: impl IntoIterator<Item = sluice_core::protocol::QueueTier>,
) {
    menu_space(ui);
    // Room for the keys beside the words.
    ui.set_max_width(264.0);
    let one = ids.len() == 1;
    let copy_all = format!("{} ({})", lang.act_copy_links(), ids.len());
    let done = t.state == TaskState::Done;
    let stopped = model::can_resume(&t.state);
    let mut item = |ui: &mut Ui, icon, label: &str, keys: &str, act: Act| {
        if menu_item_keys(ui, icon, label, keys).clicked() {
            acts.push(act);
            ui.close();
        }
    };
    if one && done {
        item(ui, I_OPEN, lang.act_open(), "Enter", Act::Open(t.id));
    }
    // What helps comes first; trying a dead link again would only fail again.
    use model::RecoveryStep::{FetchNewLink, SignIn};
    let step = model::next_step(&t.state);
    let dead = one && matches!(step, Some(SignIn | FetchNewLink));
    if dead {
        item(ui, I_LINK, lang.act_relink(), "Enter", Act::Relink(t.id));
    }
    if one && t.state == TaskState::AwaitingConfirm {
        let act = Act::Resume(ids.clone());
        item(ui, I_PLAY, lang.act_download(), "Space", act);
    }
    if one && t.retry.is_some() {
        item(
            ui,
            I_PLAY,
            lang.act_retry_now(),
            "",
            Act::Resume(ids.clone()),
        );
    }
    // Space pauses as long as there is something to pause.
    let space = |on: bool| if on { "Space" } else { "" };
    if pausable > 0 {
        let label = lang.for_some(lang.act_pause(), pausable, ids.len());
        item(ui, I_PAUSE, &label, "Space", Act::Pause(ids.clone()));
    }
    if stopped && one || !one && startable > 0 {
        let failed = one && matches!(t.state, TaskState::Failed { .. });
        let label = if failed {
            lang.act_retry()
        } else {
            lang.act_resume()
        };
        let label = lang.for_some(label, startable, ids.len());
        let act = Act::Resume(ids.clone());
        item(ui, I_PLAY, &label, space(pausable == 0), act);
    }
    use sluice_core::protocol::QueueTier;
    let (mut normal, mut priority) = (false, false);
    for tier in tiers {
        normal |= tier == QueueTier::Normal;
        priority |= tier == QueueTier::Priority;
    }
    if normal {
        item(
            ui,
            I_CHEVRON_UP,
            crate::priority_ui::label(lang, "priority.set_next"),
            "Ctrl+Shift+↑",
            Act::Priority(ids.clone(), true),
        );
    }
    if priority {
        item(
            ui,
            I_CHEVRON_DOWN,
            crate::priority_ui::label(lang, "priority.restore_normal"),
            "Ctrl+Shift+↓",
            Act::Priority(ids.clone(), false),
        );
    }
    if one {
        let act = Act::OpenFolder(t.id);
        item(ui, I_FOLDER, lang.act_open_folder(), "Ctrl+Enter", act);
        let act = Act::CopyLinks(vec![t.id]);
        item(ui, I_COPY, lang.act_copy_link(), "Ctrl+C", act);
        if stopped && !dead {
            item(ui, I_LINK, lang.act_relink(), "", Act::Relink(t.id));
        }
    } else {
        item(ui, I_COPY, &copy_all, "Ctrl+C", Act::CopyLinks(ids.clone()));
    }
    if t.state.is_finished() || !one {
        item(ui, I_REFRESH, lang.act_again(), "", Act::Again(ids.clone()));
    }
    menu_line(ui);
    item(
        ui,
        I_CLOSE,
        lang.act_remove(),
        "Del",
        Act::Remove(ids.clone()),
    );
    let act = Act::RemoveFiles(ids);
    item(ui, I_DELETE, lang.act_remove_file(), "Shift+Del", act);
}

/// How far each part of the file is.
pub fn paint_pieces(p: &egui::Painter, rect: Rect, t: &TaskView) {
    let fill = match model::status_of(&t.state) {
        Status::Done => success(),
        // What is there is not what is wrong: the symbol and the words are red.
        Status::Paused | Status::Queued | Status::Failed => border_strong(),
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
        let r = if block.width() > 6.0 { 2 } else { 0 };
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
    fn the_unfinished_count_shows_what_needs_the_user_first() {
        use TaskState::*;
        let tone = |states: &[TaskState]| active_tone(states.iter());
        assert_eq!(tone(&[Paused, Queued, Done]), Tone::Gray);
        assert_eq!(tone(&[Paused, Running, Queued]), Tone::Accent);
        assert_eq!(tone(&[Running, AwaitingConfirm, Running]), Tone::Yellow);
    }

    #[test]
    fn columns_do_not_overlap_at_any_width() {
        // The smallest window leaves 572; the sidebar and the margins take the rest.
        for width in 560..=4000 {
            let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(width as f32, ROW_H));
            let columns = Columns::new(rect).0;
            assert!(columns[0].span() - TEXT_AT > 140.0, "{width}");
            assert!(columns[1].span() - PERCENT_W > 100.0, "{width}");
            for pair in columns.windows(2) {
                assert!((pair[1].min - pair[0].max - GAP).abs() < 0.01, "{width}");
            }
            assert!(columns[3].max <= rect.right() - 8.0);
        }
    }

    /// Long names, every state, both languages: what is written never lies on something else.
    #[test]
    fn no_text_lies_on_another_at_any_size_and_scale() {
        for (scale, lang) in [1.0, 1.25, 1.5, 1.75, 2.0]
            .into_iter()
            .flat_map(|s| [(s, Lang::En), (s, Lang::Zh)])
        {
            let ctx = egui::Context::default();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let shot = Some(".".into());
            let options = crate::app::Options {
                shot,
                ..Default::default()
            };
            let mut app = App::new(&cc, options);
            app.lang = lang;
            ctx.set_pixels_per_point(scale);
            let mut tasks =
                crate::demo::demo_tasks(r"C:\Downloads\a folder\with a long path\that goes on");
            for (i, t) in tasks.iter_mut().enumerate() {
                if i % 2 == 0 {
                    t.file_name =
                        format!("{}-很长的文件名-{}", "long-name".repeat(12), t.file_name);
                }
                if t.state == TaskState::Running {
                    t.bytes_per_sec = 1023 * 1024;
                    t.eta_secs = Some(3599 + i as u64 * 86_000_000);
                }
            }
            let ids: Vec<TaskId> = tasks.iter().map(|t| t.id).collect();
            app.replace_tasks(tasks);
            let mut time = 0.0;
            for size in [
                [820., 640.],
                [959., 640.],
                [961., 700.],
                [1120., 740.],
                [2560., 1400.],
            ] {
                for (n, chosen) in ids.iter().map(Some).chain([None]).enumerate() {
                    match chosen {
                        Some(id) => app.selection.select_only(*id),
                        None => app.selection.clear(),
                    }
                    app.search = if n % 2 == 0 {
                        "e".into()
                    } else {
                        String::new()
                    };
                    // Both ends of the list, or a low window never shows the running ones.
                    app.visible = ids.clone();
                    if n % 4 < 2 {
                        app.visible.reverse();
                    }
                    let mut out = None;
                    for _ in 0..4 {
                        time += 1.0;
                        let input = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                            time: Some(time),
                            ..Default::default()
                        };
                        out = Some(ctx.run_ui(input, |ui| app.main_ui(ui)));
                    }
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, size.into());
                    let written: Vec<_> = out
                        .unwrap()
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) => {
                                let r = t.visual_bounding_rect();
                                let seen = r.intersect(s.clip_rect).shrink(0.75);
                                let what = t.galley.text().to_owned();
                                let there = seen.is_positive() && !what.trim().is_empty();
                                there.then_some((what, r, seen))
                            }
                            _ => None,
                        })
                        .collect();
                    assert!(written.len() > 20);
                    for (i, (a, whole, at)) in written.iter().enumerate() {
                        assert!(
                            whole.left() >= -0.5 && whole.right() <= screen.right() + 0.5,
                            "{a} leaves the window, {size:?} x{scale}"
                        );
                        for (b, _, other) in &written[i + 1..] {
                            assert!(
                                !at.intersects(*other),
                                "{a} {at:?} lies on {b} {other:?}, {size:?} x{scale}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// The real list with made-up tasks, and a pointer that moves as a hand would.
    struct Hand {
        ctx: egui::Context,
        app: App,
        time: f64,
    }

    impl Hand {
        fn new(tasks: usize) -> Self {
            let ctx = egui::Context::default();
            let options = crate::app::Options {
                mode: crate::app::Mode::Main,
                play: Some(String::new()),
                theme: Some("dark".into()),
                lang: Some("en".into()),
                ..Default::default()
            };
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = App::new(&cc, options);
            let mut many = crate::demo::demo_many("temp");
            many.truncate(tasks);
            app.replace_tasks(many);
            app.visible = app.tasks.iter().map(|t| t.id).collect();
            let mut hand = Hand {
                ctx,
                app,
                time: 0.0,
            };
            hand.frame(vec![]);
            hand.frame(vec![]);
            hand
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900., 400.))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let _ = self.ctx.run_ui(input, |ui| self.app.rows(ui));
        }

        fn go(&mut self, x: f32, y: f32) {
            self.frame(vec![egui::Event::PointerMoved(egui::pos2(x, y))]);
        }

        fn press(&mut self, x: f32, y: f32, pressed: bool) {
            self.go(x, y);
            self.frame(vec![egui::Event::PointerButton {
                pos: egui::pos2(x, y),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }

        fn chosen(&self) -> Vec<usize> {
            let at = |id| self.app.visible.iter().position(|x| *x == id).unwrap();
            let mut at: Vec<_> = self.app.selection.ids().map(at).collect();
            at.sort();
            at
        }
    }

    /// The middle of a row on the screen.
    fn middle(row: usize) -> f32 {
        HEAD_H + (row as f32 + 0.5) * ROW_H
    }

    #[test]
    fn a_box_pulled_over_rows_selects_them_as_it_goes() {
        let mut hand = Hand::new(5);
        hand.press(300.0, middle(1), true);
        hand.go(320.0, middle(2));
        hand.go(320.0, middle(3));
        assert_eq!(hand.chosen(), [1, 2, 3]);
        hand.go(320.0, middle(2));
        assert_eq!(hand.chosen(), [1, 2]);
        hand.press(320.0, middle(2), false);
        hand.go(320.0, middle(4));
        assert_eq!(hand.chosen(), [1, 2], "letting go must not click or go on");
        assert!(hand.app.pull.is_none());
    }

    #[test]
    fn a_focused_editor_keeps_the_priority_shortcut() {
        let mut hand = Hand::new(2);
        let ctx = hand.ctx.clone();
        let editor = egui::Id::new(crate::app::SEARCH_ID);
        ctx.memory_mut(|memory| memory.request_focus(editor));
        hand.app.priorities = Some(Default::default());
        let key = egui::Event::Key {
            key: egui::Key::ArrowUp,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        };
        ctx.input_mut(|input| input.events.push(key.clone()));
        hand.app.handle_keys(&ctx);
        assert!(ctx.input(|input| input.events.contains(&key)));
        ctx.memory_mut(|memory| memory.surrender_focus(editor));
        hand.app.handle_keys(&ctx);
        assert!(!ctx.input(|input| input.events.contains(&key)));
    }

    #[test]
    fn esc_gives_back_what_was_selected_before_the_box() {
        let mut hand = Hand::new(5);
        hand.press(300.0, middle(4), true);
        hand.press(300.0, middle(4), false);
        hand.press(300.0, middle(0), true);
        hand.go(300.0, middle(2));
        assert_eq!(hand.chosen(), [0, 1, 2]);
        hand.ctx.input_mut(|i| {
            i.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            })
        });
        let ctx = hand.ctx.clone();
        hand.app.handle_keys(&ctx);
        assert_eq!(hand.chosen(), [4]);
        hand.go(300.0, middle(3));
        assert_eq!(
            hand.chosen(),
            [4],
            "it stays cancelled while the button is down"
        );
    }

    #[test]
    fn a_box_can_start_below_the_last_row() {
        let mut hand = Hand::new(3);
        hand.press(300.0, 350.0, true);
        hand.go(300.0, 300.0);
        assert!(hand.chosen().is_empty());
        hand.go(300.0, middle(1));
        assert_eq!(hand.chosen(), [1, 2]);
    }

    #[test]
    fn a_click_still_picks_one_and_empty_space_picks_none() {
        let mut hand = Hand::new(3);
        hand.press(300.0, middle(1), true);
        hand.press(300.0, middle(1), false);
        assert_eq!(hand.chosen(), [1]);
        hand.press(300.0, 350.0, true);
        hand.press(300.0, 350.0, false);
        assert!(hand.chosen().is_empty());
    }

    #[test]
    fn the_list_moves_along_past_its_edge() {
        let mut hand = Hand::new(200);
        hand.press(300.0, middle(2), true);
        hand.go(300.0, 460.0);
        for _ in 0..60 {
            hand.frame(vec![]);
        }
        let chosen = hand.chosen();
        assert_eq!(chosen[0], 2, "the start stays with its row");
        assert!(chosen.len() > 10, "{}", chosen.len());
        let all = chosen.last().unwrap() - chosen[0] + 1;
        assert_eq!(all, chosen.len(), "no holes");
    }

    #[test]
    fn sidebar_clicks_preserve_selection_and_footer_position() {
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(
            &cc,
            crate::app::Options {
                shot: Some(".".into()),
                ..Default::default()
            },
        );
        app.lang = Lang::Zh;
        let mut click = |label: &str| {
            let mut pos = egui::Pos2::ZERO;
            for phase in 0..5 {
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(820., 640.))),
                    ..Default::default()
                };
                input.events.push(egui::Event::PointerMoved(pos));
                if phase >= 3 {
                    input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: phase == 3,
                        modifiers: Default::default(),
                    });
                }
                let out = ctx.run_ui(input, |ui| app.main_ui(ui));
                if phase == 1 {
                    pos = out
                        .shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.text() == label && t.pos.x < 192. => {
                                Some(t.visual_bounding_rect().center())
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("Missing {label}"));
                }
            }
            (app.view, app.filter, app.categories, pos.y)
        };
        let y = click("插件").3;
        assert_eq!(click("类型").2, Some(true));
        assert_eq!(click("视频").1, Filter::Kind(Category::Video));
        let (_, filter, expanded, _) = click("类型");
        assert_eq!(filter, Filter::Kind(Category::Video));
        assert_eq!(expanded, Some(false));
        click("视频");
        let (page, _, _, after) = click("插件");
        assert_eq!(page, View::Plugins);
        assert_eq!(after, y);
    }

    #[test]
    fn expanded_categories_leave_room_for_update_and_footer() {
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(
            &cc,
            crate::app::Options {
                shot: Some(".".into()),
                ..Default::default()
            },
        );
        app.categories = Some(true);
        app.update = Some(crate::demo::demo_update(true));
        app.open_plugins();
        for lang in [Lang::En, Lang::Zh] {
            app.lang = lang;
            for height in [640., 690., 693., 699., 700., 740.] {
                let out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(820., height),
                        )),
                        ..Default::default()
                    },
                    |ui| app.main_ui(ui),
                );
                let y = |label: &str| {
                    out.shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.pos.x < 192. && t.galley.text() == label => {
                                Some(t.visual_bounding_rect().center().y)
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("missing {label} at {height}"))
                };
                let last = y(Filter::Kind(Category::Other).label(lang));
                let update = y(lang.update_ready());
                let plugins = y(lang.t("插件", "Plugins"));
                assert!(
                    update - last >= 26.
                        && plugins - update >= 25.
                        && y(lang.settings()) - plugins >= 25.,
                    "height {height}: {last} {update} {plugins}"
                );
            }
        }
    }

    #[test]
    fn category_override_wins_over_compact_default() {
        assert!(!categories_open(None, 640.));
        assert!(categories_open(None, 740.));
        assert!(categories_open(Some(true), 640.));
        assert!(!categories_open(Some(false), 740.));
    }
    #[test]
    fn a_narrow_row_shows_the_whole_reason_and_no_empty_bar() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply_style(&ctx, Some(false));
        let tasks = crate::demo::demo_tasks("temp");
        let gone = tasks.iter().find(|t| t.id == TaskId(1011)).unwrap();
        let TaskState::Failed { error } = &gone.state else {
            panic!("{gone:?}");
        };
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(560., 500.))),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            row(ui, gone, Look::default(), Lang::En, &mut vec![]);
        });
        let said: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if !t.galley.elided => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        let why = model::failure_text(Lang::En, error);
        assert!(said.contains(&why.as_str()), "{said:?}");
        assert!(!said.contains(&"—") && !said.contains(&"0%"), "{said:?}");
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
                row(ui, &task, Look::default(), Lang::En, &mut acts);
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
        assert!(matches!(acts.as_slice(), [Act::CopyLinks(ids)] if *ids == [TaskId(7)]));
    }
}
