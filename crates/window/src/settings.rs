//! The settings page. Every change is saved a moment after it was made.

use eframe::egui::{
    self, Align2, CursorIcon, FontFamily, FontId, Id, Rect, ScrollArea, Sense, Stroke, Ui, vec2,
};
use sluice_core::protocol::BridgeStatus;
use sluice_core::{CaptureMode, ProxySetting};

use crate::app::App;
use crate::motion::glide;
use crate::theme::*;
use crate::views::nav_item;
use crate::widgets::*;

const MB: u64 = 1024 * 1024;

pub fn group(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui);
    });
    ui.add_space(16.0);
}

/// Place of "Network" among the sections.
pub const NETWORK: usize = 2;

/// Width of the list of sections; a narrow page has them in a row above instead.
const RAIL: f32 = 148.0;

impl App {
    pub fn settings_ui(&mut self, ui: &mut Ui) {
        page_header(ui, self.lang.settings(), "", |_| {});
        let before = (
            self.form.draft.clone(),
            self.form.proxy.clone(),
            self.form.skip.clone(),
        );
        if ui.available_width() < 700.0 {
            ScrollArea::horizontal()
                .id_salt("sections")
                .show(ui, |ui| self.section_tabs(ui));
            self.section(ui);
        } else {
            let whole = ui.available_rect_before_wrap();
            let (mut rail, mut page) = (whole, whole);
            rail.set_width(RAIL);
            page.min.x += RAIL + 24.0;
            ui.scope_builder(egui::UiBuilder::new().max_rect(rail), |ui| {
                self.section_rail(ui);
            });
            ui.scope_builder(egui::UiBuilder::new().max_rect(page), |ui| {
                self.section(ui);
            });
        }
        let form = &self.form;
        if before.0 != form.draft || before.1 != form.proxy || before.2 != form.skip {
            // A switch counts at once; typing and dragging are given time to finish.
            let settling = ui.ctx().memory(|m| m.focused()).is_some()
                || ui.ctx().input(|i| i.pointer.any_down());
            self.form.due = Some(self.now + if settling { 0.7 } else { 0.05 });
            ui.ctx().request_repaint();
        }
    }

    fn sections(&self) -> [(char, &'static str); 7] {
        let lang = self.lang;
        [
            (I_SET_DOWNLOADS, lang.sec_downloads()),
            (I_SET_BROWSER, lang.sec_browser()),
            (I_SET_NETWORK, lang.sec_network()),
            (I_SET_FINISH, lang.sec_done()),
            (I_SET_LOOK, lang.sec_look()),
            (I_REFRESH, lang.sec_update()),
            (I_COPY, "MCP"),
        ]
    }

    /// The sections one below the other; the bar travels as in the sidebar.
    fn section_rail(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 2.0;
        let mut bar = None;
        for (i, (icon, label)) in self.sections().into_iter().enumerate() {
            let on = i == self.section;
            let (r, pushed) = nav_item(ui, icon, label, 0, Tone::Gray, on);
            if on {
                bar = Some((r.rect, pushed));
            }
            if r.clicked() {
                self.section = i;
            }
        }
        if let Some((r, pushed)) = bar {
            let y = r.center().y;
            let place = [y - 8.0, y + 8.0];
            let [a, b] = glide(ui.ctx(), Id::new("section-bar"), place, 0.5, true);
            let bar = Rect::from_min_max(
                egui::pos2(r.left(), a + 3.5 * pushed),
                egui::pos2(r.left() + 3.0, b - 3.5 * pushed),
            );
            ui.painter().rect_filled(bar, 2, accent());
        }
    }

    /// The sections side by side, the chosen one underlined.
    fn section_tabs(&mut self, ui: &mut Ui) {
        let mut under = None;
        let row = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, (icon, label)) in self.sections().into_iter().enumerate() {
                let on = i == self.section;
                let (family, color) = if on {
                    (semibold(), text())
                } else {
                    (FontFamily::Proportional, text2())
                };
                let font = FontId::new(13.0, family);
                let g = ui.painter().layout_no_wrap(label.into(), font, color);
                let size = vec2(g.size().x + 34.0, 36.0);
                let (r, resp) = ui.allocate_exact_size(size, Sense::click());
                let p = ui.painter();
                if resp.has_focus() {
                    focus_ring(p, r.shrink(1.0), 6);
                } else if resp.hovered() {
                    p.rect_filled(r.shrink2(vec2(0.0, 3.0)), 6, hover());
                }
                let tint = if on { accent() } else { text2() };
                let at = r.left_center() + vec2(16.0, 0.0);
                let font = FontId::new(17.0, icons());
                p.text(at, Align2::CENTER_CENTER, icon, font, tint);
                let at = egui::pos2(r.left() + 29.0, r.center().y - g.size().y / 2.0);
                p.galley(at, g, color);
                if on {
                    under = Some(r);
                }
                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    self.section = i;
                }
            }
        });
        let y = row.response.rect.bottom();
        let line = ui.max_rect().x_range();
        ui.painter().hline(line, y, Stroke::new(1.0, border()));
        if let Some(r) = under {
            let place = [r.left() + 8.0, r.right() - 8.0];
            let [a, b] = glide(ui.ctx(), Id::new("section-line"), place, 0.3, false);
            let line = Rect::from_min_max(egui::pos2(a, y - 1.5), egui::pos2(b, y + 0.5));
            ui.painter().rect_filled(line, 1, accent());
        }
        ui.add_space(12.0);
    }

    fn section(&mut self, ui: &mut Ui) {
        ScrollArea::vertical()
            .id_salt(("settings", self.section))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(720.0));
                match self.section {
                    0 => self.set_downloads(ui),
                    1 => self.set_browser(ui),
                    2 => self.set_network(ui),
                    3 => self.set_finish(ui),
                    4 => self.set_look(ui),
                    5 => self.set_update(ui),
                    _ => crate::plugins::mcp_ui(ui, self.lang),
                }
            });
    }

    fn set_downloads(&mut self, ui: &mut Ui) {
        let (lang, dir) = (self.lang, self.default_dir());
        let form = &mut self.form;
        let d = &mut form.draft;
        let quiet = Tone::Gray;
        group(ui, |ui| {
            let dir = if d.download_dir.as_os_str().is_empty() {
                dir
            } else {
                d.download_dir.clone()
            };
            let shown = dir.display().to_string();
            setting_row(ui, I_FOLDER, lang.set_dir(), &shown, quiet, |ui| {
                if button(ui, lang.act_choose()).clicked() {
                    form.folder.open(ui.ctx(), dir, lang.set_dir());
                }
            });
            divider(ui);
            setting_row(
                ui,
                I_ALL,
                lang.set_kinds(),
                lang.set_kinds_note(),
                quiet,
                |ui| {
                    toggle(ui, &mut d.category_folders);
                },
            );
            divider(ui);
            let (name, note) = (lang.set_date(), lang.set_date_note());
            setting_row(ui, I_CLOCK, name, note, quiet, |ui| {
                toggle(ui, &mut d.server_date);
            });
            divider(ui);
            let (name, note) = (lang.set_connections(), lang.set_connections_note());
            setting_row(ui, I_CONNECTIONS, name, note, quiet, |ui| {
                let drag = egui::DragValue::new(&mut d.connections).range(1..=32);
                number(ui, drag.speed(0.1));
            });
            divider(ui);
            let (name, note) = (lang.set_max_active(), lang.set_max_active_note());
            setting_row(ui, I_QUEUE, name, note, quiet, |ui| {
                let drag = egui::DragValue::new(&mut d.max_active).range(1..=16);
                number(ui, drag.speed(0.1));
            });
            divider(ui);
            setting_row(
                ui,
                I_LIMIT,
                lang.set_limit(),
                lang.zero_no_limit(),
                quiet,
                |ui| {
                    limit_number(ui, &mut d.speed_limit, lang.no_limit());
                },
            );
        });
    }

    fn set_browser(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let (status, saved) = (self.bridge, self.settings.ndm_bridge);
        let form = &mut self.form;
        let d = &mut form.draft;
        let quiet = Tone::Gray;
        group(ui, |ui| {
            let modes = [CaptureMode::Ask, CaptureMode::Direct, CaptureMode::Off];
            let notes = [
                lang.capture_ask_note(),
                lang.capture_direct_note(),
                lang.capture_off_note(),
            ];
            let at = modes.iter().position(|m| *m == d.capture).unwrap_or(0);
            setting_row(
                ui,
                I_SET_DOWNLOADS,
                lang.set_capture(),
                notes[at],
                quiet,
                |ui| {
                    let labels = [
                        lang.capture_ask(),
                        lang.capture_direct(),
                        lang.capture_off(),
                    ];
                    if let Some(i) = segmented(ui, &labels, at) {
                        d.capture = modes[i];
                    }
                },
            );
            if d.capture != CaptureMode::Off {
                divider(ui);
                setting_row(
                    ui,
                    I_KIND_OTHER,
                    lang.set_min(),
                    lang.set_min_note(),
                    quiet,
                    |ui| {
                        let mut mb = d.capture_min_bytes / MB;
                        let drag = egui::DragValue::new(&mut mb).range(0..=10_000);
                        if number(ui, drag.speed(0.2).suffix(" MB")).changed() {
                            d.capture_min_bytes = mb * MB;
                        }
                    },
                );
                divider(ui);
                setting_row(
                    ui,
                    I_SHIELD,
                    lang.set_skip(),
                    lang.set_skip_note(),
                    quiet,
                    |ui| {
                        let edit = line_edit(&mut form.skip, "set-skip", lang.optional());
                        field(ui, edit.desired_width(220.0));
                    },
                );
            }
            divider(ui);
            // The status is about the saved setting, which the page may be ahead of.
            let mut state = None;
            let note = match status {
                _ if !d.ndm_bridge => lang.ndm_off().to_string(),
                Some(BridgeStatus::Busy) if saved => {
                    state = Some((I_WARN, lang.pill_busy().to_string(), Tone::Yellow));
                    lang.ndm_busy().into()
                }
                Some(BridgeStatus::Listening { browsers: 0 }) => {
                    state = Some((I_INFO, lang.pill_idle().into(), Tone::Gray));
                    lang.ndm_ready().into()
                }
                Some(BridgeStatus::Listening { browsers }) => {
                    state = Some((I_CHECK, lang.ndm_connected(browsers), Tone::Green));
                    String::new()
                }
                _ => String::new(),
            };
            setting_row(ui, I_EXTENSION, lang.set_ndm(), &note, quiet, |ui| {
                toggle(ui, &mut d.ndm_bridge);
                if let Some((icon, label, tone)) = state {
                    pill(ui, icon, &label, tone);
                }
            });
            if d.ndm_bridge {
                divider(ui);
                setting_row(
                    ui,
                    I_WINDOW,
                    lang.set_panel(),
                    lang.set_panel_note(),
                    quiet,
                    |ui| {
                        toggle(ui, &mut d.ndm_panel);
                    },
                );
            }
        });
    }

    fn set_network(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let bad = self.form.proxy_bad();
        let form = &mut self.form;
        let d = &mut form.draft;
        let quiet = Tone::Gray;
        group(ui, |ui| {
            let at = match d.proxy {
                ProxySetting::None => 0,
                ProxySetting::System => 1,
                ProxySetting::Manual { .. } => 2,
            };
            setting_row(ui, I_PROXY, lang.set_proxy(), "", quiet, |ui| {
                let labels = [lang.proxy_none(), lang.proxy_system(), lang.proxy_manual()];
                if let Some(i) = segmented(ui, &labels, at) {
                    d.proxy = match i {
                        0 => ProxySetting::None,
                        1 => ProxySetting::System,
                        // The address itself is kept in the form.
                        _ => ProxySetting::Manual { url: String::new() },
                    };
                }
            });
            if at == 2 {
                divider(ui);
                let (note, tone) = if bad && !form.proxy.address.trim().is_empty() {
                    (lang.proxy_invalid(), Tone::Red)
                } else {
                    (lang.proxy_hint(), quiet)
                };
                setting_row(ui, '\0', lang.proxy_address(), note, tone, |ui| {
                    let edit = line_edit(&mut form.proxy.address, "set-proxy", "127.0.0.1:2048");
                    field(ui, edit.desired_width(220.0));
                });
                divider(ui);
                setting_row(ui, '\0', lang.proxy_sign_in(), "", quiet, |ui| {
                    let edit = line_edit(&mut form.proxy.password, "set-proxy-pw", lang.password());
                    field(ui, edit.password(true).desired_width(110.0));
                    let edit = line_edit(&mut form.proxy.user, "set-proxy-user", lang.user());
                    field(ui, edit.desired_width(110.0));
                });
                divider(ui);
                let note = if d.proxy_fallback {
                    lang.proxy_fallback_on()
                } else {
                    lang.proxy_fallback_off()
                };
                setting_row(ui, '\0', lang.proxy_fallback(), note, quiet, |ui| {
                    toggle(ui, &mut d.proxy_fallback);
                });
            }
            divider(ui);
            setting_row(
                ui,
                I_INFO,
                lang.set_agent(),
                lang.set_agent_note(),
                quiet,
                |ui| {
                    let edit = line_edit(&mut d.user_agent, "set-agent", lang.auto_name());
                    field(ui, edit.desired_width(220.0));
                },
            );
        });
    }

    fn set_finish(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let d = &mut self.form.draft;
        let quiet = Tone::Gray;
        group(ui, |ui| {
            setting_row(ui, I_BELL, lang.set_notify(), "", quiet, |ui| {
                toggle(ui, &mut d.notify_done);
            });
            divider(ui);
            setting_row(
                ui,
                I_SPEED,
                lang.set_progress(),
                lang.set_progress_note(),
                quiet,
                |ui| {
                    toggle(ui, &mut d.progress_window);
                },
            );
            divider(ui);
            setting_row(
                ui,
                I_DONE,
                lang.set_window(),
                lang.set_window_note(),
                quiet,
                |ui| {
                    toggle(ui, &mut d.done_window);
                },
            );
            divider(ui);
            setting_row(
                ui,
                I_KIND_VIDEO,
                lang.set_remux(),
                lang.set_remux_note(),
                quiet,
                |ui| {
                    toggle(ui, &mut d.remux_mp4);
                },
            );
        });
    }

    fn set_look(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let d = &mut self.form.draft;
        group(ui, |ui| {
            setting_row(ui, I_LANGUAGE, lang.set_language(), "", Tone::Gray, |ui| {
                let codes = ["", "zh-CN", "en"];
                let at = codes.iter().position(|c| *c == d.language).unwrap_or(0);
                let labels = [lang.lang_system(), lang.lang_zh(), lang.lang_en()];
                if let Some(i) = segmented(ui, &labels, at) {
                    d.language = codes[i].into();
                }
            });
            divider(ui);
            let id = Id::new("font-license");
            let mut open = ui.data(|d| d.get_temp(id).unwrap_or(false));
            setting_row(ui, I_INFO, lang.font_license(), "", Tone::Gray, |ui| {
                let label = if open {
                    lang.act_hide()
                } else {
                    lang.act_view()
                };
                if button(ui, label).clicked() {
                    open = !open;
                    ui.data_mut(|d| d.insert_temp(id, open));
                }
            });
            if open {
                divider(ui);
                egui::Frame::new().inner_margin(16).show(ui, |ui| {
                    let license = include_str!("../fonts/GoogleSans-OFL.txt");
                    wrap_label(ui, license, 12.0, text2());
                });
            }
        });
    }
}

fn toggle(ui: &mut Ui, on: &mut bool) {
    if switch(ui, *on).clicked() {
        *on = !*on;
    }
}
