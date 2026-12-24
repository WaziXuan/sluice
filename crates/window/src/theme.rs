//! Palette and egui styling: Windows 11 restraint, mica material when available,
//! follows the system light/dark setting. Accent is deep teal, never blue or purple.

use std::cell::Cell;

pub use crate::glyphs::*;
use eframe::egui::{self, Color32, FontFamily, FontId, Margin, Stroke, TextStyle, Theme, vec2};

// Only the thread that draws asks for colours.
thread_local! {
    static DARK: Cell<bool> = const { Cell::new(false) };
    static GLASS: Cell<bool> = const { Cell::new(false) };
}

pub fn set_dark(dark: bool) {
    DARK.set(dark);
}

pub fn is_dark() -> bool {
    DARK.get()
}

/// On the mica material, surfaces are thin layers of white or black instead of solid fills.
pub fn set_glass(on: bool) {
    GLASS.set(on);
}

pub fn is_glass() -> bool {
    GLASS.get()
}

/// (light, dark)
pub fn c(light: u32, dark: u32) -> Color32 {
    let h = if is_dark() { dark } else { light };
    Color32::from_rgb((h >> 16) as u8, (h >> 8) as u8, h as u8)
}

/// On the window material a surface is a thin layer of white or black (colour, opacity);
/// without it, a solid colour for light and for dark.
fn layer(solid: (u32, u32), light: (u32, u8), dark: (u32, u8)) -> Color32 {
    if !is_glass() {
        return c(solid.0, solid.1);
    }
    let (h, a) = if is_dark() { dark } else { light };
    Color32::from_rgba_unmultiplied((h >> 16) as u8, (h >> 8) as u8, h as u8, a)
}

/// The content sheet; the sidebar and the title bar are the bare material.
pub fn bg() -> Color32 {
    layer((0xF4F5F3, 0x141816), (0xF6F7F5, 190), (0x101412, 150))
}

pub fn sidebar() -> Color32 {
    layer((0xEAEDE9, 0x101312), (0xFFFFFF, 0), (0xFFFFFF, 0))
}

pub fn surface() -> Color32 {
    layer((0xFCFCFB, 0x1D2320), (0xFFFFFF, 190), (0xE6F0EB, 18))
}

pub fn raised() -> Color32 {
    layer((0xE6EAE6, 0x29302D), (0x10241E, 17), (0xE6F0EB, 23))
}

pub fn hover() -> Color32 {
    layer((0xE8ECE8, 0x222926), (0x10241E, 13), (0xE6F0EB, 14))
}

/// Selected row: a tint of the accent, never a saturated block.
pub fn selected_bg() -> Color32 {
    layer((0xDCEBE6, 0x1E322C), (0x0F6256, 30), (0x63C7AD, 34))
}

pub fn border() -> Color32 {
    layer((0xD4DAD4, 0x2B332F), (0x10241E, 30), (0xE6F0EB, 24))
}

/// Outline of a field: at least 3:1 contrast, like `outline`.
pub fn border_strong() -> Color32 {
    c(0x757F7A, 0x7E8883)
}

pub fn field_bg() -> Color32 {
    layer((0xFFFFFF, 0x121614), (0xFFFFFF, 200), (0x000000, 70))
}

/// A button at rest: it must stand out from a panel as well.
pub fn btn() -> Color32 {
    layer((0xFFFFFF, 0x28302C), (0xFFFFFF, 215), (0xE6F0EB, 24))
}

pub fn btn_line() -> Color32 {
    layer((0xC2CAC4, 0x404B46), (0x10241E, 46), (0xE6F0EB, 42))
}

pub fn btn_hover() -> Color32 {
    layer((0xDAE0DB, 0x343D39), (0x10241E, 30), (0xE6F0EB, 35))
}

pub fn btn_active() -> Color32 {
    layer((0xCED6D0, 0x3F4945), (0x10241E, 42), (0xE6F0EB, 44))
}

/// Menus, dialogs and notices: always solid, whatever is under them.
pub fn popup() -> Color32 {
    c(0xFFFFFF, 0x1F2522)
}

pub fn text() -> Color32 {
    c(0x161E1B, 0xE7ECE9)
}

pub fn text2() -> Color32 {
    c(0x3E4A45, 0xB7C2BC)
}

pub fn text3() -> Color32 {
    c(0x58645F, 0x96A19C)
}

/// Outline of an empty box or a switch that is off: at least 3:1 contrast.
pub fn outline() -> Color32 {
    border_strong()
}

pub fn accent() -> Color32 {
    c(0x0E5A4F, 0x63C7AD)
}

/// Filled accent control; white text sits on the light one, near-black on the dark one.
pub fn accent_fill() -> Color32 {
    c(0x0F6256, 0x63C7AD)
}

pub fn on_accent() -> Color32 {
    c(0xFFFFFF, 0x0E1F1B)
}

/// The edge of the water: where a part of the file is being written.
pub fn crest() -> Color32 {
    c(0x083C34, 0xC4F0E3)
}

pub fn success() -> Color32 {
    c(0x1D6942, 0x68C785)
}

pub fn warning() -> Color32 {
    c(0x8C530A, 0xE2A955)
}

pub fn danger() -> Color32 {
    c(0x9E2E2B, 0xE5807A)
}

/// Thin progress bar track and fill.
pub fn track() -> Color32 {
    layer((0xD5DCD8, 0x2C3531), (0x10241E, 32), (0xE6F0EB, 27))
}

/// The track on a selected row, whose tint would swallow the usual one.
pub fn track_selected() -> Color32 {
    layer((0xC1CDC8, 0x3A4C45), (0x10241E, 44), (0xE6F0EB, 40))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Green,
    Yellow,
    Red,
    Gray,
    Accent,
}

impl Tone {
    /// Status colour for text and small marks.
    pub fn solid(self) -> Color32 {
        match self {
            Tone::Green => success(),
            Tone::Yellow => warning(),
            Tone::Red => danger(),
            Tone::Gray => text3(),
            Tone::Accent => accent(),
        }
    }

    /// Soft background for small chips.
    pub fn bg(self) -> Color32 {
        match self {
            Tone::Green => c(0xE4F0E8, 0x1C2F23),
            Tone::Yellow => c(0xF6EBDA, 0x2F2617),
            Tone::Red => c(0xF6E4E2, 0x34211F),
            Tone::Gray => c(0xECEEEC, 0x232826),
            Tone::Accent => c(0xDCEBE6, 0x1E322C),
        }
    }

    pub fn fg(self) -> Color32 {
        match self {
            Tone::Green => c(0x1D6942, 0x68C785),
            Tone::Yellow => c(0x8C530A, 0xE2A955),
            Tone::Red => c(0x9E2E2B, 0xF0A39E),
            Tone::Gray => c(0x3E4A45, 0xB7C2BC),
            Tone::Accent => c(0x0E5A4F, 0x63C7AD),
        }
    }
}

pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Sluice's own symbols, drawn in `icons/icons.json`.
pub fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// The symbol of a kind of file. Kinds differ by shape only: colour is kept for states.
pub fn category_icon(category: sluice_core::Category) -> char {
    use sluice_core::Category::*;
    match category {
        Video => I_KIND_VIDEO,
        Audio => I_KIND_AUDIO,
        Image => I_KIND_IMAGE,
        Document => I_KIND_DOCUMENT,
        Archive => I_KIND_ARCHIVE,
        Program => I_KIND_PROGRAM,
        Other => I_KIND_OTHER,
    }
}

pub fn shadow(y: i8, blur: u8, light: u8, dark: u8) -> egui::epaint::Shadow {
    let a = if is_dark() { dark } else { light };
    egui::epaint::Shadow {
        offset: [0, y],
        blur,
        spread: 0,
        color: Color32::from_black_alpha(a),
    }
}

/// The same stacks serve the main window, dialogs and small task windows.
pub fn install_fonts(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());
}

fn font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let dir = crate::win::system_fonts_dir();
    let mut prop = Vec::new();
    let mut bold = Vec::new();
    let mut mono = Vec::new();
    // Both weights share one variable font file. Keep hinting off at fractional DPI
    // so fine strokes do not jump to full pixels at small sizes.
    let mut add = |name: &str, bytes: &'static [u8], weight: f32, stack: &mut Vec<String>| {
        let mut fd = egui::FontData::from_static(bytes);
        fd.tweak.coords.push(b"wght", weight);
        fd.tweak.hinting = Some(false);
        fonts.font_data.insert(name.into(), fd.into());
        stack.push(name.to_owned());
    };
    let latin = include_bytes!("../fonts/GoogleSans.ttf");
    add("google", latin, 400., &mut prop);
    add("google_medium", latin, 550., &mut bold);
    if let Some(bytes) = crate::win::map_file(&dir.join("NotoSansSC-VF.ttf")) {
        add("noto_sc", bytes, 400., &mut prop);
        add("noto_sc_medium", bytes, 500., &mut bold);
        mono.push("noto_sc".into());
    }
    if let Some(bytes) = crate::win::map_file(&dir.join("consola.ttf")) {
        let mut fd = egui::FontData::from_static(bytes);
        fd.tweak.y_offset_factor = 0.12;
        fonts.font_data.insert("consolas".into(), fd.into());
        mono.insert(0, "consolas".into());
    }
    // Prefer regular YaHei to its heavy bold face when Noto is absent.
    for (name, file, index) in [("yahei", "msyh.ttc", 1), ("simsun", "simsun.ttc", 0)] {
        if let Some(bytes) = crate::win::map_file(&dir.join(file)) {
            let mut fd = egui::FontData::from_static(bytes);
            fd.index = index;
            fd.tweak.hinting = Some(false);
            fonts.font_data.insert(name.into(), fd.into());
            for stack in [&mut prop, &mut bold, &mut mono] {
                stack.push(name.into());
            }
            break;
        }
    }
    let defaults = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for (fam, mut first) in [
        (FontFamily::Proportional, prop),
        (FontFamily::Monospace, mono),
    ] {
        let list = fonts.families.entry(fam).or_default();
        first.append(list);
        *list = first;
    }
    bold.extend(defaults);
    fonts.families.insert(semibold(), bold);
    let symbols = egui::FontData::from_static(include_bytes!("../icons/icons.ttf"));
    fonts.font_data.insert("icons".into(), symbols.into());
    fonts.families.insert(icons(), vec!["icons".into()]);
    fonts
}

/// Both themes are installed once; the palette follows the active egui theme.
pub fn apply_style(ctx: &egui::Context, force: Option<bool>) {
    ctx.set_theme(match force {
        None => egui::ThemePreference::System,
        Some(true) => egui::ThemePreference::Dark,
        Some(false) => egui::ThemePreference::Light,
    });
    for dark in [false, true] {
        set_dark(dark);
        style_for(ctx, dark);
    }
}

fn style_for(ctx: &egui::Context, dark: bool) {
    ctx.style_mut_of(if dark { Theme::Dark } else { Theme::Light }, |s| {
        s.text_styles = [
            (TextStyle::Heading, FontId::new(22.0, semibold())),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(13.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(11.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(12.0, FontFamily::Monospace),
            ),
        ]
        .into();
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(10.0, 4.0);
        s.spacing.interact_size.y = 32.0;
        s.spacing.window_margin = Margin::same(24);
        s.spacing.menu_margin = Margin::same(6);
        s.spacing.scroll.fade.strength = 0.0;
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        v.dark_mode = dark;
        v.panel_fill = bg();
        v.window_fill = popup();
        v.window_stroke = Stroke::new(1.0, border());
        v.window_corner_radius = 8.into();
        v.menu_corner_radius = 8.into();
        v.extreme_bg_color = field_bg();
        v.faint_bg_color = hover();
        v.code_bg_color = raised();
        v.hyperlink_color = accent();
        v.warn_fg_color = warning();
        v.error_fg_color = danger();
        v.weak_text_color = Some(text3());
        v.selection.bg_fill = if dark {
            Color32::from_rgba_unmultiplied(0x63, 0xC7, 0xAD, 70)
        } else {
            Color32::from_rgba_unmultiplied(0x0F, 0x62, 0x56, 56)
        };
        v.selection.stroke = Stroke::new(1.0, accent());
        v.striped = false;
        v.window_shadow = shadow(12, 32, 38, 130);
        v.popup_shadow = shadow(6, 16, 30, 100);
        let w = &mut v.widgets;
        let set = |x: &mut egui::style::WidgetVisuals, bg: Color32, stroke: Stroke, fg: Color32| {
            x.bg_fill = bg;
            x.weak_bg_fill = bg;
            x.bg_stroke = stroke;
            x.fg_stroke = Stroke::new(1.0, fg);
            x.corner_radius = 6.into();
            x.expansion = 0.0;
        };
        set(
            &mut w.noninteractive,
            popup(),
            Stroke::new(1.0, border()),
            text(),
        );
        set(&mut w.inactive, btn(), Stroke::new(1.0, btn_line()), text());
        set(
            &mut w.hovered,
            btn_hover(),
            Stroke::new(1.0, btn_line()),
            text(),
        );
        set(
            &mut w.active,
            btn_active(),
            Stroke::new(1.0, accent()),
            text(),
        );
        set(
            &mut w.open,
            btn_hover(),
            Stroke::new(1.0, btn_line()),
            text(),
        );
    });
}

pub fn modal_shadow() -> egui::epaint::Shadow {
    shadow(12, 32, 38, 130)
}

#[cfg(test)]
mod typography_tests {
    use super::*;
    #[test]
    fn mixed_text_fits_the_controls_at_common_scales() {
        for scale in [1., 1.25, 1.5, 2.] {
            let ctx = egui::Context::default();
            install_fonts(&ctx);
            ctx.set_pixels_per_point(scale);
            let _ = ctx.run_ui(Default::default(), |ui| {
                ui.fonts_mut(|fonts| {
                    for family in [FontFamily::Proportional, semibold()] {
                        let id = FontId::new(13., family);
                        assert!(fonts.has_glyphs(&id, "Sluice 0.1.3 / 12.5 MB/s"));
                        if cfg!(windows)
                            && crate::win::system_fonts_dir().join("msyh.ttc").is_file()
                        {
                            assert!(fonts.has_glyphs(&id, "新建下载已完成简体繁體中文，。"));
                        }
                        assert!(fonts.row_height(&id) <= 22.);
                    }
                    assert!(fonts.has_glyph(&FontId::new(16., icons()), I_ADD));
                });
            });
        }
    }
    #[test]
    fn both_text_styles_start_with_google_sans() {
        let fonts = font_definitions();
        for (family, name, weight) in [
            (FontFamily::Proportional, "google", 400.),
            (semibold(), "google_medium", 550.),
        ] {
            assert_eq!(fonts.families[&family][0], name);
            let data = &fonts.font_data[name];
            assert_eq!(data.tweak.coords.as_ref()[0].1, weight);
            assert!(
                data.variation_axes()
                    .iter()
                    .any(|a| a.tag == "wght" && a.range.contains(weight))
            );
        }
    }
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    fn over(top: Color32, below: [f64; 3]) -> [f64; 3] {
        let [r, g, b, a] = top.to_srgba_unmultiplied();
        let a = f64::from(a) / 255.0;
        let mix = |i: usize, c: u8| f64::from(c) / 255.0 * a + below[i] * (1.0 - a);
        [mix(0, r), mix(1, g), mix(2, b)]
    }

    fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
        let light = |c: [f64; 3]| {
            let part = |x: f64| {
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(c[0]) + 0.7152 * part(c[1]) + 0.0722 * part(c[2])
        };
        let (a, b) = (light(a) + 0.05, light(b) + 0.05);
        a.max(b) / a.min(b)
    }

    /// Every pair that is drawn, in both themes, solid and on the window's material. That is
    /// taken as what Windows shows for a grey desktop: the wallpaper tints it a little.
    #[test]
    fn every_text_and_outline_can_be_read() {
        let mut bad = Vec::new();
        for (dark, glass) in [(false, false), (true, false), (false, true), (true, true)] {
            set_dark(dark);
            set_glass(glass);
            let base = if dark { [0.125; 3] } else { [0.953; 3] };
            let page = over(bg(), base);
            let side = over(sidebar(), base);
            let panel = over(surface(), page);
            let menu = over(popup(), base);
            let grounds = [
                ("page", page),
                ("sidebar", side),
                ("panel", panel),
                ("menu", menu),
                ("row under the pointer", over(hover(), page)),
                ("selected row", over(selected_bg(), page)),
                ("item under the pointer", over(hover(), side)),
                ("selected item", over(selected_bg(), side)),
                ("menu line", over(hover(), menu)),
            ];
            let inks = [
                ("text", text(), 4.5),
                ("text2", text2(), 4.5),
                ("text3", text3(), 4.5),
                ("accent", accent(), 4.5),
                ("success", success(), 4.5),
                ("warning", warning(), 4.5),
                ("danger", danger(), 4.5),
                ("outline", outline(), 3.0),
            ];
            let mut check = |ink: &str, top: Color32, ground: &str, below, least: f64| {
                let got = contrast(over(top, below), below);
                if got < least {
                    bad.push(format!(
                        "{ink} on {ground}: {got:.2} dark={dark} glass={glass}"
                    ));
                }
            };
            for (ground, below) in grounds {
                for (ink, top, least) in inks {
                    check(ink, top, ground, below, least);
                }
            }
            let button = over(accent_fill(), page);
            check("on_accent", on_accent(), "accent", button, 4.5);
            for (name, below) in [("switch", panel), ("switch on the page", page)] {
                check("outline", outline(), name, over(raised(), below), 3.0);
            }
            for tone in [
                Tone::Green,
                Tone::Yellow,
                Tone::Red,
                Tone::Gray,
                Tone::Accent,
            ] {
                check("chip", tone.fg(), "its plate", over(tone.bg(), menu), 4.5);
            }
            let field = over(field_bg(), page);
            check("text", text(), "field", field, 4.5);
            check("hint", text3(), "field", field, 4.5);
        }
        set_dark(false);
        set_glass(false);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
