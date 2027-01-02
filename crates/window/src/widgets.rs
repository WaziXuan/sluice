//! The controls of the window, shaped and moving like LogonLoom's, in Sluice's colours.

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontFamily, FontId, Frame, Id, Layout, Margin, Rect,
    Response, RichText, Sense, Stroke, StrokeKind, Ui, text::LayoutJob, vec2,
};

use crate::motion::{self, Feel, feel, glide};
use crate::theme::*;

pub fn txt(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(s).size(size).color(color)
}

pub fn sbt(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    txt(s, size, color).family(semibold())
}

pub fn ico(code: char, size: f32, color: Color32) -> RichText {
    txt(code, size, color).family(icons())
}

pub fn plain(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// One line of text, cut to the width with an ellipsis.
pub fn cut(
    p: &egui::Painter,
    text: &str,
    font: FontId,
    col: Color32,
    w: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, col);
    job.wrap = egui::text::TextWrapping::truncate_at_width(w.max(10.0));
    p.layout_job(job)
}

/// Text whose numbers take the same room whatever their digits are, so that one that changes
/// does not move what stands beside it. The spare room goes before a number, or behind it
/// after a point; between its digits it would look like a gap.
pub fn tabular(p: &egui::Painter, text: &str, font: FontId, color: Color32) -> LayoutJob {
    let slot = p.fonts_mut(|fonts| {
        let width = |c| fonts.glyph_width(&font, c);
        ('0'..='9').map(width).fold(0.0, f32::max)
    });
    let format = egui::TextFormat::simple(font.clone(), color);
    let mut job = LayoutJob::default();
    let (mut rest, mut spare, mut fraction) = (text, 0.0, false);
    while let Some(c) = rest.chars().next() {
        let number = c.is_ascii_digit();
        let end = rest.find(|c: char| c.is_ascii_digit() != number);
        let (part, after) = rest.split_at(end.unwrap_or(rest.len()));
        let mut before = std::mem::take(&mut spare);
        if number {
            let g = p.layout_no_wrap(part.to_owned(), font.clone(), color);
            let room = (slot * part.len() as f32 - g.size().x).max(0.0);
            *(if fraction { &mut spare } else { &mut before }) += room;
        }
        job.append(part, before, format.clone());
        fraction = part.ends_with('.');
        rest = after;
    }
    job
}

/// Draws changing numbers at a place; returns where they are.
pub fn paint_tabular(
    p: &egui::Painter,
    at: egui::Pos2,
    align: Align2,
    text: &str,
    font: FontId,
    color: Color32,
) -> Rect {
    let galley = p.layout_job(tabular(p, text, font, color));
    let r = align.anchor_size(at, galley.size());
    p.galley(r.min, galley, color);
    r
}

/// Like `cut`, for a text with a number that counts.
pub fn cut_tabular(
    p: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    w: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = tabular(p, text, font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(w.max(10.0));
    p.layout_job(job)
}

/// One cut line in the layout; the whole text under the pointer when it didn't fit.
pub fn one_line(ui: &mut Ui, text: &str, size: f32, color: Color32) -> Response {
    let galley = cut(ui.painter(), text, plain(size), color, ui.available_width());
    let elided = galley.elided;
    let (rect, resp) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
    if elided {
        resp.on_hover_text(text)
    } else {
        resp
    }
}

pub fn wrap_label(ui: &mut Ui, text: &str, size: f32, color: Color32) {
    ui.add(egui::Label::new(txt(text, size, color)).wrap());
}

// ---------------------------------------------------------------- frames

pub fn card() -> Frame {
    Frame::new()
        .fill(surface())
        .stroke(Stroke::new(1.0, border()))
        .corner_radius(8)
}

pub fn page_header(ui: &mut Ui, title: &str, note: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(32.0);
        ui.label(sbt(title, 20.0, text()));
        if !note.is_empty() {
            ui.label(txt(note, 13.0, text3()));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
    ui.add_space(16.0);
}

/// Symbol, title and description on the left, the control on the right. Without a symbol
/// the row belongs to the one above it, whose text it lines up with.
pub fn setting_row(
    ui: &mut Ui,
    icon: char,
    title: &str,
    note: &str,
    tone: Tone,
    right: impl FnOnce(&mut Ui),
) {
    let row_id = ui.id().with(("setting", title));
    let mut icon_range = None;
    let frame_resp = Frame::new()
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.spacing_mut().item_spacing.x = 12.0;
                let (r, _) = ui.allocate_exact_size(vec2(20.0, 32.0), Sense::hover());
                if icon != '\0' {
                    let layer = ui.layer_id();
                    let ico_from = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                    let font = FontId::new(18.0, icons());
                    ui.painter()
                        .text(r.center(), Align2::CENTER_CENTER, icon, font, text2());
                    let ico_to = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                    icon_range = Some((layer, ico_from, ico_to));
                }
                let id = row_id;
                // The control's width on the last frame leaves the rest to the text.
                let taken: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(120.0);
                let w = (ui.available_width() - taken - 20.0).max(140.0);
                ui.vertical(|ui| {
                    ui.set_max_width(w);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if note.is_empty() {
                        // Alone, the title sits level with its symbol.
                        ui.add_space(8.0);
                    }
                    ui.label(sbt(title, 13.0, text()));
                    if !note.is_empty() {
                        say(ui, tone, note);
                    }
                });
                let used = ui
                    .with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        right(ui);
                        ui.min_rect().width()
                    })
                    .inner;
                if (used - taken).abs() > 0.5 {
                    ui.data_mut(|d| d.insert_temp(id, used));
                    ui.ctx().request_repaint();
                }
            });
        });
    if let Some((layer, ico_from, ico_to)) = icon_range {
        let hovered =
            ui.rect_contains_pointer(frame_resp.response.rect) && ui.ctx().dragged_id().is_none();
        motion::animate_icons(ui.ctx(), layer, row_id, hovered, ico_from, ico_to);
    }
}

/// The thin line between two rows of a card.
pub fn divider(ui: &mut Ui) {
    let r = ui.available_rect_before_wrap();
    ui.painter().hline(
        r.x_range().shrink(16.0),
        r.top(),
        Stroke::new(1.0, border()),
    );
}

/// Centered dialog over a dimmed window.
pub fn dialog(
    id: &str,
    ctx: &egui::Context,
    width: f32,
    add: impl FnOnce(&mut Ui),
) -> egui::ModalResponse<()> {
    let id = Id::new(id);
    let k = motion::modal_entrance(ctx, id);
    let vis = if k < 1.0 {
        egui::lerp(0.35..=1.0, k)
    } else {
        1.0
    };
    let fade = |c: Color32| if vis < 1.0 { c.gamma_multiply(vis) } else { c };
    let mut sh = modal_shadow();
    if vis < 1.0 {
        sh.color = sh.color.gamma_multiply(vis);
    }
    let frame = Frame::new()
        .fill(fade(popup()))
        .stroke(Stroke::new(1.0, fade(border())))
        .corner_radius(8)
        .inner_margin(Margin::same(24))
        .shadow(sh);
    let screen = ctx.content_rect().size();
    let width = width.min(screen.x - 80.0);
    let pass = ctx.cumulative_pass_nr();
    let last: Option<Held> = ctx.data(|d| d.get_temp(id.with("held")));
    let mut held = last
        .filter(|h| h.pass + 1 >= pass && h.screen == screen)
        .unwrap_or(Held {
            pass,
            left: 4,
            screen,
            top: 0.0,
            height: last.map_or(300.0, |h| h.height),
        });
    if held.left > 0 {
        held.top = (screen.y - held.height) / 2.0;
    }
    held.top = held.top.min(screen.y - held.height - 16.0).max(16.0);
    let top = vec2(0.0, held.top);
    let backdrop_alpha = ((if is_dark() { 150.0 } else { 70.0 }) * k).round() as u8;
    let shown = egui::Modal::new(id)
        .area(egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, top))
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(backdrop_alpha))
        .show(ctx, |ui| {
            ui.set_width(width);
            if vis < 1.0 {
                ui.set_opacity(vis);
            }
            add(ui);
        });
    let scaled_key = id.with("scaled");
    if k < 1.0 {
        let center = shown.response.rect.center();
        let scale = egui::lerp(0.97..=1.0, k);
        let transform = egui::emath::TSTransform::new(center.to_vec2() * (1.0 - scale), scale);
        ctx.set_transform_layer(shown.response.layer_id, transform);
        ctx.data_mut(|d| d.insert_temp(scaled_key, true));
        ctx.request_repaint();
    } else if ctx
        .data(|d| d.get_temp::<bool>(scaled_key))
        .unwrap_or(false)
    {
        ctx.set_transform_layer(shown.response.layer_id, egui::emath::TSTransform::IDENTITY);
        ctx.data_mut(|d| d.remove::<bool>(scaled_key));
    }
    let height = shown.response.rect.height();
    if held.left > 0 || height != held.height {
        ctx.request_repaint();
    }
    (held.pass, held.height, held.left) = (pass, height, held.left.saturating_sub(1));
    ctx.data_mut(|d| d.insert_temp(id.with("held"), held));
    shown
}

/// Where an open dialog is. It opens in the middle and then keeps its upper edge, so that
/// the field that is typed into stays where it is when a line appears below.
#[derive(Clone, Copy)]
struct Held {
    pass: u64,
    /// Frames in which its height is still being found out.
    left: u8,
    screen: egui::Vec2,
    top: f32,
    height: f32,
}

/// Label in a fixed column, controls to its right.
pub fn form_row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            vec2(78.0, CONTROL_H),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(78.0);
                ui.label(txt(label, 13.0, text2()));
            },
        );
        add(ui);
    });
}

// ---------------------------------------------------------------- buttons

/// Height of buttons and fields.
pub const CONTROL_H: f32 = 32.0;

fn hand(r: Response) -> Response {
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// Shows what the keyboard is at. Only Tab brings the focus to something that is not
/// typed into, so nobody sees this who uses the mouse.
pub fn focus_ring(p: &egui::Painter, r: Rect, radius: u8) {
    p.rect_stroke(r, radius, Stroke::new(2.0, accent()), StrokeKind::Inside);
}

/// Around a button, with a gap: some are filled with the same colour.
fn ringed(ui: &Ui, r: Response) -> Response {
    if r.has_focus() {
        focus_ring(ui.painter(), r.rect.expand(3.0), 8);
    }
    r
}

fn press(ui: &mut Ui, b: egui::Button) -> Response {
    let r = hand(feel(ui, Feel::Button, |ui| ui.add(b)).0);
    ringed(ui, r)
}

pub fn button(ui: &mut Ui, label: &str) -> Response {
    press(ui, egui::Button::new(label).min_size(vec2(0.0, CONTROL_H)))
}

/// For what is seldom needed: only text until the pointer is over it.
pub fn quiet_button(ui: &mut Ui, label: &str) -> Response {
    let b = egui::Button::new(txt(label, 13.0, text2()))
        .frame_when_inactive(false)
        .min_size(vec2(0.0, CONTROL_H));
    press(ui, b)
}

pub fn ico_button(ui: &mut Ui, code: char, label: &str) -> Response {
    let b = egui::Button::new((ico(code, 16.0, text()), txt(label, 13.0, text())))
        .gap(6.0)
        .min_size(vec2(0.0, CONTROL_H));
    press(ui, b)
}

fn filled_button(ui: &mut Ui, b: egui::Button<'_>, fill: Color32, line: Stroke) -> Response {
    let b = b.fill(fill).stroke(line).min_size(vec2(0.0, CONTROL_H));
    let r = hand(feel(ui, Feel::Accent, |ui| ui.add(b)).0);
    ringed(ui, r)
}

fn filled(ui: &mut Ui, job: LayoutJob, fill: Color32, line: Stroke) -> Response {
    filled_button(ui, egui::Button::new(job), fill, line)
}

fn bold(label: &str, color: Color32) -> LayoutJob {
    // In the middle of its line like the text of the other buttons, not at the bottom.
    let mut job = LayoutJob::default();
    let format = egui::TextFormat {
        valign: Align::Center,
        ..egui::TextFormat::simple(FontId::new(13.0, semibold()), color)
    };
    job.append(label, 0.0, format);
    job
}

/// The main action of a page or dialog.
pub fn primary_button(ui: &mut Ui, label: &str) -> Response {
    filled(ui, bold(label, on_accent()), accent_fill(), Stroke::NONE)
}

pub fn primary_ico_button(ui: &mut Ui, code: char, label: &str) -> Response {
    let b =
        egui::Button::new((ico(code, 16.0, on_accent()), sbt(label, 13.0, on_accent()))).gap(6.0);
    filled_button(ui, b, accent_fill(), Stroke::NONE)
}

pub fn danger_button(ui: &mut Ui, label: &str) -> Response {
    let tone = Tone::Red;
    let line = Stroke::new(1.0, tone.solid().gamma_multiply(0.45));
    filled(ui, bold(label, tone.fg()), tone.bg(), line)
}

/// Size of a button that is only a symbol.
pub const ICON_BUTTON: egui::Vec2 = vec2(32.0, 28.0);

fn symbol(code: char) -> egui::Button<'static> {
    egui::Button::new(ico(code, 17.0, text2()))
        .frame_when_inactive(false)
        .min_size(ICON_BUTTON)
}

/// The room round a symbol comes from `ICON_BUTTON`; the style's would make it wider.
fn snug<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let space = ui.spacing_mut();
    let usual = (space.button_padding, space.interact_size);
    (space.button_padding, space.interact_size) = (egui::Vec2::ZERO, ICON_BUTTON);
    let r = add(ui);
    let space = ui.spacing_mut();
    (space.button_padding, space.interact_size) = usual;
    r
}

pub fn icon_button(ui: &mut Ui, code: char, tip: &str) -> Response {
    let b = symbol(code);
    let r = hand(feel(ui, Feel::Icon, |ui| snug(ui, |ui| ui.add(b))).0);
    let r = ringed(ui, r);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tip));
    if tip.is_empty() {
        r
    } else {
        r.on_hover_text(tip)
    }
}

const COPY_HOLD: f64 = 1.2;

fn copy_state(ui: &mut Ui, id_salt: impl std::hash::Hash + std::fmt::Debug) -> (Id, f64, bool) {
    let stamp_id = ui.id().with(("copy-ok", &id_salt));
    let global_id = Id::new(("copy-ok-global", &id_salt));
    let now = ui.input(|i| i.time);
    let local_until: Option<f64> = ui.data(|d| d.get_temp(stamp_id));
    let global_until: Option<f64> = ui.data(|d| d.get_temp(global_id));
    let until = match (local_until, global_until) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let copied = until.is_some_and(|u| u > now);
    if let Some(u) = until.filter(|u| *u > now) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64((u - now).max(0.02)));
    } else {
        if local_until.is_some() {
            ui.data_mut(|d| d.remove::<f64>(stamp_id));
        }
        if global_until.is_some() {
            ui.data_mut(|d| d.remove::<f64>(global_id));
        }
    }
    (stamp_id, now, copied)
}

fn mark_copied(ui: &mut Ui, stamp_id: Id, now: f64) {
    ui.data_mut(|d| d.insert_temp(stamp_id, now + COPY_HOLD));
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs_f64(COPY_HOLD));
}

/// Flashes a `copy_button` / `copy_icon_button` matching `id_salt` as copied for 1.2s.
pub fn flash_copied(
    ctx: &egui::Context,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    now: f64,
) {
    let global_id = Id::new(("copy-ok-global", &id_salt));
    ctx.data_mut(|d| d.insert_temp(global_id, now + COPY_HOLD));
    ctx.request_repaint_after(std::time::Duration::from_secs_f64(COPY_HOLD));
}

/// A copy symbol button that turns into a green tick for a moment after it is clicked.
pub fn copy_icon_button(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    tip: &str,
    copied_tip: &str,
) -> Response {
    let (stamp_id, now, copied) = copy_state(ui, id_salt);
    let b = if copied {
        egui::Button::new(ico(I_CHECK, 17.0, success()))
            .frame_when_inactive(false)
            .min_size(ICON_BUTTON)
    } else {
        symbol(I_COPY)
    };
    let shown_tip = if copied && !copied_tip.is_empty() {
        copied_tip
    } else {
        tip
    };
    let r = hand(feel(ui, Feel::Icon, |ui| snug(ui, |ui| ui.add(b))).0);
    let r = ringed(ui, r);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, shown_tip));
    let r = if shown_tip.is_empty() {
        r
    } else {
        r.on_hover_text(shown_tip)
    };
    if r.clicked() {
        mark_copied(ui, stamp_id, now);
    }
    r
}

/// A copy button with text that shows a green tick and `copied_label` for 1.2s after click.
pub fn copy_button(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    copied_label: &str,
) -> Response {
    let (stamp_id, now, copied) = copy_state(ui, id_salt);
    const GAP: f32 = 6.0;
    let measure = |icon: char, words: &str| {
        let p = ui.painter();
        let iw = p
            .layout_no_wrap(icon.to_string(), FontId::new(16.0, icons()), text())
            .size()
            .x;
        let tw = p
            .layout_no_wrap(words.to_owned(), plain(13.0), text())
            .size()
            .x;
        iw + GAP + tw
    };
    let idle_w = measure(I_COPY, label);
    let done_w = measure(I_CHECK, copied_label);
    let max_w = idle_w.max(done_w);
    let (cur_w, icon, words, icon_color) = if copied {
        (done_w, I_CHECK, copied_label, success())
    } else {
        (idle_w, I_COPY, label, text())
    };
    let min_w = (max_w + ui.spacing().button_padding.x * 2.0).ceil();
    let b = egui::Button::new((ico(icon, 16.0, icon_color), txt(words, 13.0, text())))
        .gap(GAP)
        .min_size(vec2(min_w, CONTROL_H));
    let r = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding.x += ((max_w - cur_w) * 0.5).max(0.0);
            press(ui, b)
        })
        .inner;
    if r.clicked() {
        mark_copied(ui, stamp_id, now);
    }
    r
}

/// Symbol button with a menu behind it.
pub fn more_menu(ui: &mut Ui, tip: &str, add: impl FnOnce(&mut Ui)) -> Response {
    let usual = ui.spacing().clone();
    snug(ui, |ui| {
        menu(ui, Feel::Icon, symbol(I_MORE), tip, |ui| {
            *ui.spacing_mut() = usual;
            menu_space(ui);
            add(ui);
        })
    })
}

/// Button that says what is chosen and opens a menu.
pub fn choice_menu(ui: &mut Ui, label: &str, tip: &str, add: impl FnOnce(&mut Ui)) -> Response {
    // The arrow is a text of its own, so that it can dip by itself.
    let b = egui::Button::new((txt(label, 13.0, text()), ico(I_CHEVRON_DOWN, 14.0, text3())))
        .gap(6.0)
        .min_size(vec2(0.0, CONTROL_H));
    menu(ui, Feel::Chevron, b, tip, add)
}

fn menu(
    ui: &mut Ui,
    kind: Feel,
    b: egui::Button,
    tip: &str,
    add: impl FnOnce(&mut Ui),
) -> Response {
    let (r, _) = feel(ui, kind, |ui| {
        egui::containers::menu::MenuButton::from_button(b)
            .ui(ui, |ui| {
                menu_space(ui);
                add(ui);
            })
            .0
    });
    let r = ringed(ui, hand(r));
    if tip.is_empty() || egui::Popup::is_any_open(ui.ctx()) {
        r
    } else {
        r.on_hover_text(tip)
    }
}

/// Menus are as wide as their longest line, and at least this wide.
pub fn menu_space(ui: &mut Ui) {
    ui.set_max_width(176.0);
    ui.spacing_mut().item_spacing.y = 2.0;
}

/// A line of a menu; `code` 0 leaves the symbol's place empty.
pub fn menu_item(ui: &mut Ui, code: char, label: &str) -> Response {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), plain(13.0), text());
    let w = ui.available_width().max(g.size().x + 52.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    let p = ui.painter();
    if resp.hovered() || resp.has_focus() {
        p.rect_filled(rect, 5, hover());
    }
    if code != '\0' {
        let layer = ui.layer_id();
        let ico_from = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
        p.text(
            rect.left_center() + vec2(18.0, 0.0),
            Align2::CENTER_CENTER,
            code,
            FontId::new(16.0, icons()),
            text2(),
        );
        let ico_to = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
        motion::animate_icons(ui.ctx(), layer, resp.id, resp.hovered(), ico_from, ico_to);
    }
    p.galley(
        egui::pos2(rect.left() + 36.0, rect.center().y - g.size().y / 2.0),
        g,
        text(),
    );
    hand(resp)
}

/// A line of a menu with the keys that do the same.
pub fn menu_item_keys(ui: &mut Ui, code: char, label: &str, keys: &str) -> Response {
    let r = menu_item(ui, code, label);
    let at = r.rect.right_center() - vec2(10.0, 0.0);
    ui.painter()
        .text(at, Align2::RIGHT_CENTER, keys, plain(11.0), text3());
    r
}

pub fn menu_line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
    ui.painter().hline(
        rect.x_range().shrink(8.0),
        rect.center().y,
        Stroke::new(1.0, border()),
    );
}

// ---------------------------------------------------------------- inputs

/// Outlined text field.
pub fn field(ui: &mut Ui, edit: egui::TextEdit<'_>) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.bg_stroke = Stroke::new(1.0, border_strong());
        w.hovered.bg_stroke = Stroke::new(1.0, text3());
        ui.add(edit.margin(Margin::symmetric(10, 7)))
    })
    .inner
}

/// A field in a list: its outline shows under the pointer and while it is used.
pub fn quiet_field(ui: &mut Ui, edit: egui::TextEdit<'_>) -> Response {
    ui.scope(|ui| {
        let v = ui.visuals_mut();
        v.widgets.inactive.bg_stroke = Stroke::NONE;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, border_strong());
        v.extreme_bg_color = Color32::TRANSPARENT;
        v.text_edit_bg_color = None;
        ui.add(edit.margin(Margin::symmetric(10, 5)))
    })
    .inner
}

pub fn line_edit<'t>(value: &'t mut String, id: &str, hint: &str) -> egui::TextEdit<'t> {
    egui::TextEdit::singleline(value)
        .id(Id::new(id))
        .hint_text(txt(hint, 13.0, text3()))
        .desired_width(f32::INFINITY)
}

/// A number that can be typed or dragged, outlined like the other fields.
pub fn number(ui: &mut Ui, drag: egui::DragValue<'_>) -> Response {
    number_in(ui, drag, CONTROL_H)
}

fn number_in(ui: &mut Ui, drag: egui::DragValue<'_>, height: f32) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets.inactive;
        (w.bg_stroke, w.weak_bg_fill) = (Stroke::new(1.0, border_strong()), field_bg());
        ui.spacing_mut().interact_size = vec2(76.0, height);
        ui.add(drag)
    })
    .inner
}

/// A speed limit in KB/s, kept in bytes; 0 = none.
pub fn limit_number(ui: &mut Ui, bytes: &mut u64, none: &'static str) -> Response {
    limit_number_in(ui, bytes, none, CONTROL_H)
}

/// Height of a number in a line of text.
pub const INLINE_H: f32 = 24.0;

/// A number that stands in a line of text.
pub fn inline_number(ui: &mut Ui, drag: egui::DragValue<'_>) -> Response {
    number_in(ui, drag, INLINE_H)
}

pub fn inline_limit(ui: &mut Ui, bytes: &mut u64, none: &'static str) -> Response {
    limit_number_in(ui, bytes, none, INLINE_H)
}

fn limit_number_in(ui: &mut Ui, bytes: &mut u64, none: &'static str, height: f32) -> Response {
    let mut kb = *bytes / 1024;
    let r = number_in(
        ui,
        egui::DragValue::new(&mut kb)
            .range(0..=4_000_000)
            .speed(16)
            .custom_formatter(move |n, _| {
                if n < 1.0 {
                    none.to_string()
                } else {
                    format!("{n:.0} KB/s")
                }
            })
            .custom_parser(|s| {
                let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
                let unit = s[digits.len()..].trim().to_ascii_lowercase();
                let n = digits.parse::<f64>().ok().or(Some(0.0))?;
                Some(if unit.starts_with('m') { n * 1024.0 } else { n })
            }),
        height,
    );
    if r.changed() {
        *bytes = kb * 1024;
    }
    r
}

pub fn switch(ui: &mut Ui, on: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(36.0, 20.0), Sense::click());
    let k = if motion::on() {
        ui.ctx().animate_bool_responsive(resp.id, on)
    } else {
        f32::from(on)
    };
    let p = ui.painter();
    p.rect_filled(rect, 10, if on { accent_fill() } else { raised() });
    if !on {
        p.rect_stroke(rect, 10, Stroke::new(1.0, outline()), StrokeKind::Inside);
    }
    // WinUI's knob: 12 at rest, 14 under the pointer, stretched to 17 × 14 while pushed.
    let (w, h) = if resp.is_pointer_button_down_on() {
        (17.0, 14.0)
    } else if resp.hovered() {
        (14.0, 14.0)
    } else {
        (12.0, 12.0)
    };
    let secs = motion::secs(0.083);
    let w = ui.ctx().animate_value_with_time(resp.id.with("w"), w, secs);
    let h = ui.ctx().animate_value_with_time(resp.id.with("h"), h, secs);
    let inset = 10.0 + (w - h) / 2.0;
    let x = egui::lerp(rect.left() + inset..=rect.right() - inset, k);
    let knob = if on { on_accent() } else { text3() };
    p.rect_filled(
        Rect::from_center_size(egui::pos2(x, rect.center().y), vec2(w, h)),
        h / 2.0,
        knob,
    );
    if resp.has_focus() {
        p.rect_stroke(
            rect.expand(2.0),
            12,
            Stroke::new(1.5, accent()),
            StrokeKind::Inside,
        );
    }
    hand(resp)
}

/// A check box and its label, all of it clickable.
pub fn check(ui: &mut Ui, label: &str, on: bool) -> Response {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), plain(13.0), text2());
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 24.0, 28.0), Sense::click());
    let p = ui.painter();
    let b = Rect::from_center_size(
        egui::pos2(rect.left() + 8.0, rect.center().y),
        vec2(16.0, 16.0),
    );
    if on {
        p.rect_filled(b, 4, accent_fill());
        p.text(
            b.center(),
            Align2::CENTER_CENTER,
            I_CHECK,
            FontId::new(14.0, icons()),
            on_accent(),
        );
    } else {
        let line = if resp.hovered() { text2() } else { outline() };
        p.rect_filled(b, 4, field_bg());
        p.rect_stroke(b, 4, Stroke::new(1.0, line), StrokeKind::Inside);
    }
    if resp.has_focus() {
        p.rect_stroke(
            b.expand(2.0),
            5,
            Stroke::new(1.5, accent()),
            StrokeKind::Inside,
        );
    }
    p.galley(
        egui::pos2(rect.left() + 24.0, rect.center().y - g.size().y / 2.0),
        g,
        text2(),
    );
    hand(resp)
}

/// Locks Left/Right arrow keys to `id` so egui's spatial focus mover leaves them for WAI-ARIA group wrap.
fn lock_arrows(ui: &Ui, id: Id) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            egui::EventFilter {
                horizontal_arrows: true,
                ..Default::default()
            },
        );
    });
}

/// WAI-ARIA arrow/Home/End navigation across a horizontal control group.
fn arrow_nav(ui: &Ui, current: usize, len: usize) -> Option<usize> {
    if len <= 1 {
        return None;
    }
    ui.input_mut(|input| {
        let mut hit = |key| input.consume_key(egui::Modifiers::NONE, key);
        if hit(egui::Key::ArrowRight) {
            Some((current + 1) % len)
        } else if hit(egui::Key::ArrowLeft) {
            Some((current + len - 1) % len)
        } else if hit(egui::Key::Home) {
            Some(0)
        } else if hit(egui::Key::End) {
            Some(len - 1)
        } else {
            None
        }
    })
}

/// Scales the most recently painted label slightly around `center` while pressed.
fn paint_galley_pressed(
    ui: &Ui,
    r: Rect,
    g: std::sync::Arc<egui::Galley>,
    color: Color32,
    down: bool,
) {
    let layer = ui.layer_id();
    let from = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
    ui.painter().galley(r.center() - g.size() / 2.0, g, color);
    if down && motion::on() {
        let to = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
        let c = r.center();
        let s = 0.98;
        let xform = egui::emath::TSTransform::new(c.to_vec2() * (1.0 - s), s);
        ui.ctx()
            .graphics_mut(|gfx| gfx.entry(layer).transform_range(from, to, xform));
    }
}

/// One of a few choices. Returns the newly picked one.
pub fn segmented(ui: &mut Ui, items: &[&str], sel: usize) -> Option<usize> {
    let gs: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let (family, color) = if i == sel {
                (semibold(), text())
            } else {
                (FontFamily::Proportional, text2())
            };
            let font = FontId::new(12.0, family);
            let g = ui.painter().layout_no_wrap((*s).to_owned(), font, color);
            let w = g.size().x + 26.0;
            (g, w)
        })
        .collect();
    let total = gs.iter().map(|g| g.1).sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 30.0), Sense::hover());
    ui.painter().rect_filled(rect, 7, raised());
    let first = items.first().copied().unwrap_or("");
    let base = ui.id().with(("segmented", first, items.len()));
    // The thumb slides to the new choice, under the labels.
    if let Some(s) = gs.get(sel) {
        let l = 2.0 + gs[..sel].iter().map(|g| g.1).sum::<f32>();
        let [a, b] = glide(ui.ctx(), base.with("thumb"), [l, l + s.1], 0.2, false);
        let r = Rect::from_min_max(
            egui::pos2(rect.left() + a, rect.top() + 2.0),
            egui::pos2(rect.left() + b, rect.top() + 28.0),
        );
        if !is_dark() {
            ui.painter().add(shadow(1, 3, 30, 0).as_shape(r, 6));
        }
        ui.painter().rect_filled(r, 6, c(0xFFFFFF, 0x434D49));
    }
    let len = gs.len();
    let (mut x, mut hit, mut focused) = (rect.left() + 2.0, None, None);
    for (i, (g, w)) in gs.into_iter().enumerate() {
        let r = Rect::from_min_size(egui::pos2(x, rect.top() + 2.0), vec2(w, 26.0));
        x += w;
        let label = items[i];
        let selected = i == sel;
        let resp = hand(ui.interact(r, base.with(i), Sense::click()));
        resp.widget_info(move || {
            egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, label)
        });
        if resp.has_focus() {
            focused = Some(i);
            lock_arrows(ui, resp.id);
        }
        let down =
            i != sel && (resp.is_pointer_button_down_on() || motion::pushed(ui.ctx(), &resp));
        let p = ui.painter();
        if i != sel && down {
            p.rect_filled(r, 6, btn_active());
        } else if i != sel && resp.hovered() {
            p.rect_filled(r, 6, btn_hover());
        }
        if resp.has_focus() {
            p.rect_stroke(r, 6, Stroke::new(2.0, accent()), StrokeKind::Inside);
        }
        paint_galley_pressed(ui, r, g, text(), down);
        if resp.clicked() && i != sel {
            hit = Some(i);
        }
    }
    if let Some(i) = focused
        && let Some(next) = arrow_nav(ui, i, len)
    {
        let next_id = base.with(next);
        ui.memory_mut(|m| m.request_focus(next_id));
        lock_arrows(ui, next_id);
        if next != sel {
            hit = Some(next);
        }
    }
    hit
}

// ---------------------------------------------------------------- marks

/// A short state on a tinted plate: its symbol and its words.
pub fn pill(ui: &mut Ui, icon: char, label: &str, tone: Tone) {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), plain(12.0), tone.fg());
    let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 32.0, 22.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 5, tone.bg());
    let at = r.left_center() + vec2(14.0, 0.0);
    let font = FontId::new(14.0, icons());
    p.text(at, Align2::CENTER_CENTER, icon, font, tone.fg());
    let at = egui::pos2(r.left() + 24.0, r.center().y - g.size().y / 2.0);
    p.galley(at, g, tone.fg());
}

/// Something is going on. Ten frames a second are enough for that.
pub fn busy_mark(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let n = (ui.input(|i| i.time) * 10.0) as i32 % 8;
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::TAU / 8.0;
        let age = (n - k).rem_euclid(8) as f32 / 8.0;
        ui.painter().circle_filled(
            r.center() + vec2(a.sin(), -a.cos()) * 5.0,
            1.2,
            text2().gamma_multiply(1.0 - age * 0.85),
        );
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(100));
}

pub fn progress_bar(p: &egui::Painter, rect: Rect, fraction: f32, fill: Color32) {
    progress_bar_in(p, rect, fraction, fill, track());
}

pub fn progress_bar_in(
    p: &egui::Painter,
    rect: Rect,
    fraction: f32,
    fill: Color32,
    track: Color32,
) {
    let r = rect.height() / 2.0;
    p.rect_filled(rect, r, track);
    let w = rect.width() * fraction.clamp(0.0, 1.0);
    if w > 0.5 {
        let bar = Rect::from_min_size(rect.min, vec2(w.max(rect.height()), rect.height()));
        p.rect_filled(bar, r, fill);
    }
}

/// The ticked box of a selected row: selected, also without seeing the colour.
/// `shown` fades it in.
pub fn tick(p: &egui::Painter, at: egui::Pos2, shown: f32) {
    let r = Rect::from_center_size(at, vec2(16.0, 16.0));
    p.rect_filled(r, 4, accent_fill().gamma_multiply(shown));
    let color = on_accent().gamma_multiply(shown);
    let font = FontId::new(14.0, icons());
    p.text(at, Align2::CENTER_CENTER, I_CHECK, font, color);
}

/// A sentence below something. When it needs a look, the colour is on its symbol only.
pub fn say(ui: &mut Ui, tone: Tone, words: &str) {
    let icon = match tone {
        Tone::Gray => return wrap_label(ui, words, 12.0, text3()),
        Tone::Red => I_FAILED,
        Tone::Yellow => I_WARN,
        _ => I_CHECK,
    };
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.spacing_mut().interact_size.y = 0.0;
        let (r, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
        let font = FontId::new(14.0, icons());
        let p = ui.painter();
        p.text(r.center(), Align2::CENTER_CENTER, icon, font, tone.solid());
        wrap_label(ui, words, 12.0, text2());
    });
}

/// Parts of a page side by side, the chosen one underlined. Returns the newly picked one.
#[cfg(test)]
pub fn tabs(ui: &mut Ui, id: &str, labels: &[&str], sel: usize) -> Option<usize> {
    let items: Vec<(char, &str)> = labels.iter().map(|&l| ('\0', l)).collect();
    tabs_icons(ui, id, &items, sel)
}

/// Parts of a page side by side with optional leading icons (`'\0'` omits the icon),
/// shrinking horizontal padding when tight so all tabs stay inside the available width.
pub fn tabs_icons(ui: &mut Ui, id: &str, items: &[(char, &str)], sel: usize) -> Option<usize> {
    let (mut under, mut hit, mut focused) = (None, None, None);
    let len = items.len();
    let avail = ui.available_width();
    let icon_size = 15.0;
    let icon_gap = 5.0;
    let base_pad = 10.0;
    let min_pad = 4.0;
    let base_item_gap = 4.0;
    let min_item_gap = 2.0;

    let measured: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, &(icon, label))| {
            let bold = FontId::new(13.0, semibold());
            let (font, color) = if i == sel {
                (bold.clone(), text())
            } else {
                (plain(13.0), text2())
            };
            let p = ui.painter();
            let g = p.layout_no_wrap(label.to_owned(), font, color);
            // Room for the bold text, so that nothing moves when another one is chosen.
            let bold_w = p
                .layout_no_wrap(label.to_owned(), bold, color)
                .size()
                .x
                .ceil();
            let icon_w = if icon != '\0' {
                p.layout_no_wrap(icon.to_string(), FontId::new(icon_size, icons()), color)
                    .size()
                    .x
                    .ceil()
            } else {
                0.0
            };
            let content_w = if icon != '\0' {
                icon_w + icon_gap + bold_w
            } else {
                bold_w
            };
            (icon, label, g, icon_w, content_w, color)
        })
        .collect();

    let gaps = len.saturating_sub(1) as f32;
    let content_sum: f32 = measured.iter().map(|m| m.4).sum();
    let natural_w = content_sum + len as f32 * (base_pad * 2.0) + gaps * base_item_gap;
    let (pad_x, item_gap) = if natural_w <= avail || len == 0 {
        (base_pad, base_item_gap)
    } else {
        let deficit = natural_w - avail;
        let max_pad_shrink = len as f32 * ((base_pad - min_pad) * 2.0);
        let pad_shrink = deficit.min(max_pad_shrink);
        let pad_x = base_pad - pad_shrink / (len as f32 * 2.0);
        let left = deficit - pad_shrink;
        let item_gap = if gaps > 0.0 && left > 0.0 {
            (base_item_gap - left / gaps).max(min_item_gap)
        } else {
            base_item_gap
        };
        (pad_x, item_gap)
    };

    let row = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = item_gap;
        for (i, (icon, label, g, icon_w, content_w, color)) in measured.into_iter().enumerate() {
            let room = (content_w + pad_x * 2.0).ceil();
            let (r, _) = ui.allocate_exact_size(vec2(room, 36.0), Sense::hover());
            let tab_id = Id::new((id, "tab", i));
            let selected = i == sel;
            let resp = ui.interact(r, tab_id, Sense::click());
            resp.widget_info(move || {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, label)
            });
            if resp.has_focus() {
                focused = Some(i);
                lock_arrows(ui, resp.id);
            }
            let down =
                i != sel && (resp.is_pointer_button_down_on() || motion::pushed(ui.ctx(), &resp));
            let p = ui.painter();
            if down {
                p.rect_filled(r.shrink2(vec2(0.0, 3.0)), 6, btn_active());
            } else if resp.hovered() && !resp.has_focus() {
                p.rect_filled(r.shrink2(vec2(0.0, 3.0)), 6, hover());
            }
            if resp.has_focus() {
                focus_ring(p, r.shrink(1.0), 6);
            }
            if icon != '\0' {
                let layer = ui.layer_id();
                let start_x = r.left() + pad_x;
                let ico_color = if i == sel { accent() } else { color };
                let ico_from = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
                ui.painter().text(
                    egui::pos2(start_x + icon_w / 2.0, r.center().y),
                    Align2::CENTER_CENTER,
                    icon,
                    FontId::new(icon_size, icons()),
                    ico_color,
                );
                let ico_to = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
                if down && motion::on() {
                    let c = r.center();
                    let s = 0.98;
                    let xform = egui::emath::TSTransform::new(c.to_vec2() * (1.0 - s), s);
                    ui.ctx().graphics_mut(|gfx| {
                        gfx.entry(layer).transform_range(ico_from, ico_to, xform)
                    });
                }
                motion::animate_icons(ui.ctx(), layer, resp.id, resp.hovered(), ico_from, ico_to);
                let text_from = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
                let text_pos =
                    egui::pos2(start_x + icon_w + icon_gap, r.center().y - g.size().y / 2.0);
                ui.painter().galley(text_pos, g, color);
                if down && motion::on() {
                    let text_to = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
                    let c = r.center();
                    let s = 0.98;
                    let xform = egui::emath::TSTransform::new(c.to_vec2() * (1.0 - s), s);
                    ui.ctx().graphics_mut(|gfx| {
                        gfx.entry(layer).transform_range(text_from, text_to, xform)
                    });
                }
            } else {
                paint_galley_pressed(ui, r, g, color, down);
            }
            if i == sel {
                under = Some(r);
            }
            if hand(resp).clicked() && i != sel {
                hit = Some(i);
            }
        }
    });
    if let Some(i) = focused
        && let Some(next) = arrow_nav(ui, i, len)
    {
        let next_id = Id::new((id, "tab", next));
        ui.memory_mut(|m| m.request_focus(next_id));
        lock_arrows(ui, next_id);
        if next != sel {
            hit = Some(next);
        }
    }
    let y = row.response.rect.bottom();
    let line = ui.max_rect().x_range();
    ui.painter().hline(line, y, Stroke::new(1.0, border()));
    if let Some(r) = under {
        let inset = pad_x.min(10.0);
        let place = [r.left() + inset, r.right() - inset];
        let [a, b] = glide(ui.ctx(), Id::new((id, "line")), place, 0.2, false);
        let line = Rect::from_min_max(egui::pos2(a, y - 1.5), egui::pos2(b, y + 0.5));
        ui.painter().rect_filled(line, 1, accent());
    }
    hit
}

pub fn count_chip_width(ui: &Ui, label: &str) -> f32 {
    let g = ui
        .painter()
        .layout_no_wrap(label.into(), plain(12.0), text2());
    g.size().x + 34.0
}

/// "2 已完成" with the symbol of the state; a click picks just those.
pub fn count_chip(ui: &mut Ui, icon: char, label: &str, tone: Tone, tip: &str) -> Response {
    let font = plain(12.0);
    let g = ui.painter().layout_no_wrap(label.into(), font, text2());
    let size = vec2(g.size().x + 34.0, 26.0);
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    if resp.hovered() || resp.has_focus() {
        p.rect_filled(r, 6, hover());
    }
    let layer = ui.layer_id();
    let ico_from = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
    let at = r.left_center() + vec2(14.0, 0.0);
    let font = FontId::new(14.0, icons());
    p.text(at, Align2::CENTER_CENTER, icon, font, tone.solid());
    let ico_to = ui.ctx().graphics_mut(|gfx| gfx.entry(layer).next_idx());
    motion::animate_icons(ui.ctx(), layer, resp.id, resp.hovered(), ico_from, ico_to);
    p.galley(
        egui::pos2(r.left() + 26.0, r.center().y - g.size().y / 2.0),
        g,
        text2(),
    );
    hand(resp).on_hover_text(tip)
}

/// The symbol of a file's kind, as large as fits well in `rect`.
pub fn file_tile(p: &egui::Painter, rect: Rect, category: sluice_core::Category) {
    let font = FontId::new((rect.width() * 0.8).round(), icons());
    let icon = category_icon(category);
    p.text(rect.center(), Align2::CENTER_CENTER, icon, font, text2());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_painter(scale: f32, look: impl Fn(&egui::Painter)) {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        ctx.set_pixels_per_point(scale);
        for _ in 0..2 {
            let _ = ctx.run_ui(Default::default(), |ui| look(ui.painter()));
        }
    }

    /// Where the ink of a text is, from its left edge.
    fn ink(g: &egui::Galley) -> Rect {
        g.rows[0].visuals.mesh_bounds
    }

    #[test]
    fn numbers_that_change_keep_their_width() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            with_painter(scale, |p| {
                for family in [FontFamily::Proportional, semibold()] {
                    let width = |s: &str| {
                        let font = FontId::new(12.0, family.clone());
                        p.layout_job(tabular(p, s, font, text())).size().x
                    };
                    for (a, b) in [
                        ("1.1 MB/s", "8.8 MB/s"),
                        ("11%", "40%"),
                        ("11 分 11 秒", "48 分 50 秒"),
                        ("trying again in 11 s", "trying again in 48 s"),
                    ] {
                        assert!((width(a) - width(b)).abs() <= 1.0 / scale, "{a} {b}");
                    }
                    let all = "a1b22c".to_owned();
                    let job = tabular(p, &all, plain(12.0), text());
                    assert_eq!(job.text, all);
                }
            });
        }
    }

    #[test]
    fn symbols_stand_in_the_middle_of_their_place() {
        with_painter(2.0, |p| {
            for code in [I_ADD, I_CLOSE, I_PAUSE, I_MORE, I_CHEVRON_DOWN, I_FAILED] {
                let g = p.layout_no_wrap(code.to_string(), FontId::new(20.0, icons()), text());
                let off = ink(&g).center().x - g.size().x / 2.0;
                assert!(off.abs() < 1.0, "{code:?} is off by {off}");
            }
        });
    }

    fn key_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn segmented_supports_arrow_home_and_end_navigation() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let items = ["Ask", "Direct", "Off"];
        let mut sel = 0usize;
        let mut base = Id::NULL;
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            base = ui.id().with(("segmented", items[0], items.len()));
            let _ = segmented(ui, &items, sel);
        });
        let tab_in = egui::RawInput {
            events: vec![key_event(egui::Key::Tab)],
            ..Default::default()
        };
        let _ = ctx.run_ui(tab_in, |ui| {
            let _ = segmented(ui, &items, sel);
        });
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = segmented(ui, &items, sel);
        });
        assert!(ctx.memory(|m| m.has_focus(base.with(0usize))));
        for (key, want) in [
            (egui::Key::ArrowRight, 1usize),
            (egui::Key::ArrowRight, 2),
            (egui::Key::ArrowRight, 0),
            (egui::Key::ArrowLeft, 2),
            (egui::Key::Home, 0),
            (egui::Key::End, 2),
        ] {
            let input = egui::RawInput {
                events: vec![key_event(key)],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                if let Some(next) = segmented(ui, &items, sel) {
                    sel = next;
                }
            });
            assert_eq!(sel, want, "{key:?}");
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = segmented(ui, &items, sel);
            });
            assert!(
                ctx.memory(|m| m.has_focus(base.with(want))),
                "focus moved to {want} on {key:?} (actual={:?}, want_id={:?})",
                ctx.memory(|m| m.focused()),
                base.with(want),
            );
        }
    }

    #[test]
    fn tabs_support_arrow_home_and_end_navigation() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let labels = ["Discover", "Installed", "MCP"];
        let mut sel = 0usize;
        let tab_id = |i: usize| Id::new(("test-tabs", "tab", i));
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = tabs(ui, "test-tabs", &labels, sel);
        });
        let tab_in = egui::RawInput {
            events: vec![key_event(egui::Key::Tab)],
            ..Default::default()
        };
        let _ = ctx.run_ui(tab_in, |ui| {
            let _ = tabs(ui, "test-tabs", &labels, sel);
        });
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = tabs(ui, "test-tabs", &labels, sel);
        });
        assert!(ctx.memory(|m| m.has_focus(tab_id(0))));
        for (key, want) in [
            (egui::Key::ArrowRight, 1usize),
            (egui::Key::End, 2),
            (egui::Key::ArrowRight, 0),
            (egui::Key::ArrowLeft, 2),
            (egui::Key::Home, 0),
        ] {
            let input = egui::RawInput {
                events: vec![key_event(key)],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                if let Some(next) = tabs(ui, "test-tabs", &labels, sel) {
                    sel = next;
                }
            });
            assert_eq!(sel, want, "{key:?}");
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = tabs(ui, "test-tabs", &labels, sel);
            });
            assert!(
                ctx.memory(|m| m.has_focus(tab_id(want))),
                "focus moved to {want} on {key:?} (actual={:?}, want_id={:?})",
                ctx.memory(|m| m.focused()),
                tab_id(want),
            );
        }
    }

    #[test]
    fn copy_icon_button_shows_tick_for_1_2s_then_resets() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let run = |time: f64, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut pos = egui::Pos2::ZERO;
            let mut clicked = false;
            let out = ctx.run_ui(input, |ui| {
                let r = copy_icon_button(ui, "demo", "Copy", "Copied");
                pos = r.rect.center();
                clicked = r.clicked();
            });
            let text_glyphs: String = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect();
            (pos, clicked, text_glyphs)
        };
        let (pos, _, initial) = run(0.0, vec![]);
        assert!(initial.contains(I_COPY));
        let _ = run(0.05, vec![egui::Event::PointerMoved(pos)]);
        let _ = run(
            0.06,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let (_, clicked, _) = run(
            0.10,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(clicked);
        let (_, _, during) = run(1.29, vec![]);
        assert!(during.contains(I_CHECK), "still showing tick before 1.2s");
        let (_, _, after) = run(1.30, vec![]);
        assert!(after.contains(I_COPY), "resets to copy icon after 1.2s");
    }

    #[test]
    fn copy_button_keeps_steady_width_across_copied_state() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let run = |time: f64, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut rect = Rect::NOTHING;
            let mut clicked = false;
            let _ = ctx.run_ui(input, |ui| {
                let r = copy_button(ui, "install", "Copy install command", "Copied");
                rect = r.rect;
                clicked = r.clicked();
            });
            (rect, clicked)
        };
        let (idle_rect, _) = run(0.0, vec![]);
        let pos = idle_rect.center();
        let _ = run(0.05, vec![egui::Event::PointerMoved(pos)]);
        let _ = run(
            0.06,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let (_, clicked) = run(
            0.10,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(clicked);
        let (copied_rect, _) = run(0.50, vec![]);
        assert!(
            (copied_rect.width() - idle_rect.width()).abs() < 0.5,
            "width stays stable: idle={} copied={}",
            idle_rect.width(),
            copied_rect.width()
        );
        let (after_rect, _) = run(1.35, vec![]);
        assert!((after_rect.width() - idle_rect.width()).abs() < 0.5);
    }

    #[test]
    fn dialog_keeps_layout_height_during_entrance_and_respects_reduced_motion() {
        crate::motion::with_motion(true, || {
            let ctx = egui::Context::default();
            install_fonts(&ctx);
            let mut heights = Vec::new();
            for t in [0.0, 0.04, 0.12, 0.25] {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
                    time: Some(t),
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    let shown = dialog("entrance-test", ui.ctx(), 420.0, |ui| {
                        ui.label("Calm modal entrance");
                        let _ = primary_button(ui, "OK");
                    });
                    heights.push(shown.response.rect.height());
                });
            }
            for h in &heights[1..] {
                assert!(
                    (h - heights[0]).abs() < 0.5,
                    "Held layout height unaffected by layer scale: {heights:?}"
                );
            }
        });
    }
}
