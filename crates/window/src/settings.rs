//! The settings page. Every change is saved a moment after it was made.

use eframe::egui::{self, Align, Id, Layout, ScrollArea, Ui, vec2};
use sluice_core::protocol::{AfterAction, BridgeStatus, Startup};
use sluice_core::{CaptureMode, ProxySetting};

use crate::app::App;
use crate::i18n::Lang;
use crate::motion;
use crate::theme::*;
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

/// Place of "Browser" among the sections.
pub const BROWSER: usize = 1;
/// Place of "Network" among the sections.
pub const NETWORK: usize = 2;

/// Widest the settings get: a control further away is hard to match with its name.
pub const PAGE_W: f32 = 760.0;
/// Installs what turns m3u8 video into MP4, with the package manager of Windows.
const GET_FFMPEG: &str = "winget install Gyan.FFmpeg";

/// How to connect the browser, in the readme.
fn extension_page(lang: Lang) -> &'static str {
    match lang {
        Lang::Zh => "https://github.com/WaziXuan/sluice/blob/master/README.zh-CN.md#连接浏览器",
        Lang::En => "https://github.com/WaziXuan/sluice#connect-the-browser",
    }
}

/// How long "Saved" is shown.
const SAID: f64 = 2.0;

/// Which section is marked above the page. Clicking one goes there and marks it, also when
/// the page is too short to bring it to the top; scrolling marks the one that is read.
#[derive(Clone, Copy, Default)]
struct Mark {
    at: usize,
    /// Chosen, not read: stays until the page is moved.
    held: bool,
    /// On the way there, and for how many frames it has not moved any more.
    moving: Option<u8>,
    y: f32,
}

impl Mark {
    fn go(&mut self, to: usize) {
        (self.at, self.held, self.moving) = (to, true, Some(0));
    }

    /// `tops`: where each section begins; `y`: how far the page is scrolled, `end` at most;
    /// `wheel`: the user scrolls.
    fn follow(&mut self, tops: &[f32], y: f32, end: f32, wheel: bool) {
        let moved = (y - self.y).abs() > 0.5;
        self.y = y;
        match &mut self.moving {
            Some(_) if wheel => (self.moving, self.held) = (None, false),
            Some(still) if !moved => {
                *still += 1;
                if *still > 4 {
                    self.moving = None;
                }
            }
            Some(still) => *still = 0,
            None if moved => self.held = false,
            None => {}
        }
        if self.held || end < 1.0 {
            return;
        }
        let read = tops.iter().rposition(|top| *top <= y + 48.0).unwrap_or(0);
        self.at = if y >= end - 1.0 {
            tops.len().saturating_sub(1)
        } else {
            read
        };
    }
}

impl App {
    pub fn settings_ui(&mut self, ui: &mut Ui) {
        page_header(ui, self.lang.settings(), "", |ui| self.save_state(ui));
        let before = (
            self.form.draft.clone(),
            self.form.proxy.clone(),
            self.form.skip.clone(),
        );
        self.sections(ui);
        let form = &self.form;
        if before.0 != form.draft || before.1 != form.proxy || before.2 != form.skip {
            // A switch counts at once; typing and dragging are given time to finish.
            let settling = ui.ctx().memory(|m| m.focused()).is_some()
                || ui.ctx().input(|i| i.pointer.any_down());
            self.form.due = Some(self.now + if settling { 0.7 } else { 0.05 });
            ui.ctx().request_repaint();
        }
    }

    /// Whether the service has what is on the page.
    fn save_state(&mut self, ui: &mut Ui) {
        if self.form.unsaved {
            if button(ui, self.lang.act_retry()).clicked() {
                self.save_settings();
            }
            ui.label(txt(self.lang.not_saved(), 13.0, text2()));
            ui.label(ico(I_WARN, 16.0, warning()));
        } else if let Some(at) = self.form.saved_at.filter(|at| self.now - at < SAID) {
            ui.label(txt(self.lang.saved_now(), 13.0, text3()));
            ui.label(ico(I_CHECK, 16.0, text3()));
            crate::app::wake(ui.ctx(), at + SAID - self.now);
        }
    }

    /// All settings one below the other, with a way to each part above them.
    fn sections(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let items = [
            (I_SET_DOWNLOADS, lang.sec_downloads()),
            (I_EXTENSION, lang.sec_browser()),
            (I_PROXY, lang.sec_network()),
            (I_DONE, lang.sec_done()),
            (I_WINDOW, lang.sec_look()),
            (I_REFRESH, lang.sec_update()),
        ];
        let id = Id::new("settings-mark");
        let mut mark: Mark = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        if let Some(i) = tabs_icons(ui, "sections", &items, self.section) {
            self.section = i;
            mark.go(i);
        } else if mark.at != self.section {
            // Another page asked for it.
            mark.go(self.section);
        }
        let jump = mark.moving == Some(0);
        let mut tops = [0.0; 6];
        let shown = ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(PAGE_W));
                let start = ui.min_rect().top();
                for (i, (_, name)) in items.into_iter().enumerate() {
                    ui.add_space(8.0);
                    let row = vec2(ui.available_width(), 32.0);
                    let middle = Layout::left_to_right(Align::Center);
                    let head = ui.allocate_ui_with_layout(row, middle, |ui| {
                        ui.set_min_size(row);
                        ui.label(sbt(name, 14.0, text()));
                    });
                    let head = head.response.rect;
                    tops[i] = head.top() - start;
                    if jump && i == self.section {
                        let how = if motion::on() {
                            ui.style().scroll_animation
                        } else {
                            egui::style::ScrollAnimation::none()
                        };
                        ui.scroll_to_rect_animation(head, Some(Align::TOP), how);
                    }
                    match i {
                        0 => self.set_downloads(ui),
                        1 => self.set_browser(ui),
                        2 => self.set_network(ui),
                        3 => self.set_finish(ui),
                        4 => self.set_look(ui),
                        _ => self.set_update(ui),
                    }
                }
            });
        let end = (shown.content_size.y - shown.inner_rect.height()).max(0.0);
        let wheel = ui.input(|i| i.smooth_scroll_delta().y != 0.0);
        mark.follow(&tops, shown.state.offset.y, end, wheel);
        if mark.moving.is_some() || mark.at != self.section {
            ui.ctx().request_repaint();
        }
        self.section = mark.at;
        ui.data_mut(|d| d.insert_temp(id, mark));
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
        let around = self.around.clone();
        let unpacking = self.unpacking_extension();
        let mut unpack_req: Option<(bool, bool, bool)> = None;
        let mut copy_dir: Option<std::path::PathBuf> = None;
        let mut open_dir: Option<std::path::PathBuf> = None;
        let form = &mut self.form;
        let d = &mut form.draft;
        let quiet = Tone::Gray;
        group(ui, |ui| {
            if let Some(around) = &around {
                let own = crate::app::APP_VERSION;
                let ext_dir = around.extension_dir.clone();
                let (note, tone, outdated, has_local) = match around.extension_version.as_deref() {
                    Some(ver) if crate::app::version_older(ver, own) => {
                        (lang.extension_outdated(ver, own), Tone::Yellow, true, true)
                    }
                    Some(ver) if around.extension => {
                        (lang.extension_ready(ver), Tone::Green, false, true)
                    }
                    Some(ver) => (lang.extension_unpacked_load(ver), quiet, false, true),
                    None if around.extension => {
                        (lang.extension_seen().to_string(), Tone::Green, false, false)
                    }
                    None => (
                        lang.extension_unpack_note().to_string(),
                        quiet,
                        false,
                        false,
                    ),
                };
                setting_row(ui, I_EXTENSION, lang.set_extension(), &note, tone, |ui| {
                    if unpacking {
                        busy_mark(ui);
                    }
                    if outdated {
                        more_menu(ui, lang.more(), |ui| {
                            if let Some(dir) = &ext_dir {
                                if menu_item(ui, I_COPY, lang.act_copy_path()).clicked() {
                                    copy_dir = Some(dir.clone());
                                    ui.close();
                                }
                                if menu_item(ui, I_FOLDER, lang.act_open_dir()).clicked() {
                                    open_dir = Some(dir.clone());
                                    ui.close();
                                }
                                menu_line(ui);
                            }
                            if menu_item(ui, I_INFO, lang.act_how_to_install()).clicked() {
                                crate::win::open_page(extension_page(lang));
                                ui.close();
                            }
                        });
                        if ui
                            .add_enabled(!unpacking, |ui: &mut Ui| {
                                primary_button(ui, lang.act_update_ext())
                            })
                            .clicked()
                        {
                            unpack_req = Some((false, false, true));
                        }
                    } else if has_local {
                        more_menu(ui, lang.more(), |ui| {
                            if let Some(dir) = &ext_dir
                                && menu_item(ui, I_FOLDER, lang.act_open_dir()).clicked()
                            {
                                open_dir = Some(dir.clone());
                                ui.close();
                            }
                            if !unpacking
                                && menu_item(ui, I_REFRESH, lang.act_reunpack_ext()).clicked()
                            {
                                unpack_req = Some((true, false, false));
                                ui.close();
                            }
                            menu_line(ui);
                            if menu_item(ui, I_INFO, lang.act_how_to_install()).clicked() {
                                crate::win::open_page(extension_page(lang));
                                ui.close();
                            }
                        });
                        if let Some(dir) = &ext_dir
                            && copy_button(ui, "ext-path", lang.act_copy_path(), lang.copied())
                                .clicked()
                        {
                            copy_dir = Some(dir.clone());
                        }
                    } else {
                        more_menu(ui, lang.more(), |ui| {
                            if menu_item(ui, I_INFO, lang.act_how_to_install()).clicked() {
                                crate::win::open_page(extension_page(lang));
                                ui.close();
                            }
                        });
                        let clicked = ui
                            .add_enabled(!unpacking, |ui: &mut Ui| {
                                if around.extension {
                                    button(ui, lang.act_unpack_ext())
                                } else {
                                    primary_button(ui, lang.act_unpack_ext())
                                }
                            })
                            .clicked();
                        if clicked {
                            unpack_req = Some((true, true, false));
                        }
                    }
                });
                divider(ui);
            }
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
            setting_row(ui, I_LINK, lang.set_ndm(), &note, quiet, |ui| {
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
        if let Some(dir) = copy_dir {
            ui.ctx().copy_text(dir.display().to_string());
        }
        if let Some(dir) = open_dir {
            self.open_extension_folder(dir);
        }
        if let Some((copy_path, reveal_folder, is_update)) = unpack_req {
            self.unpack_extension(ui.ctx(), copy_path, reveal_folder, is_update);
        }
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
                let (note, tone) = if !bad {
                    (lang.proxy_hint(), quiet)
                } else if form.proxy.address.trim().is_empty() {
                    (lang.proxy_empty(), Tone::Yellow)
                } else {
                    (lang.proxy_invalid(), Tone::Red)
                };
                setting_row(ui, '\0', lang.proxy_address(), note, tone, |ui| {
                    let edit = line_edit(&mut form.proxy.address, "set-proxy", "127.0.0.1:2048");
                    field(ui, edit.desired_width(220.0));
                });
                divider(ui);
                setting_row(ui, '\0', lang.proxy_sign_in(), "", quiet, |ui| {
                    // In the order in which Tab goes through them.
                    let room = vec2(220.0, CONTROL_H);
                    let row = Layout::left_to_right(Align::Center);
                    ui.allocate_ui_with_layout(room, row, |ui| {
                        let edit = line_edit(&mut form.proxy.user, "set-proxy-user", lang.user());
                        field(ui, edit.desired_width(106.0));
                        let hint = lang.password();
                        let edit = line_edit(&mut form.proxy.password, "set-proxy-pw", hint);
                        field(ui, edit.password(true).desired_width(106.0));
                    });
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
        let no_ffmpeg = self.around.as_ref().is_some_and(|around| !around.ffmpeg);
        let after = self
            .around
            .as_ref()
            .map(|around| around.after)
            .unwrap_or_default();
        let d = &mut self.form.draft;
        let quiet = Tone::Gray;
        let mut copied = false;
        let mut new_after = None;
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
            let actions = [AfterAction::None, AfterAction::Sleep, AfterAction::Shutdown];
            let at = actions.iter().position(|a| *a == after.action).unwrap_or(0);
            let (note, tone) = match (after.action, after.countdown_secs) {
                (action, Some(secs)) if action != AfterAction::None => {
                    (lang.after_countdown_body(action, secs), Tone::Yellow)
                }
                _ => (lang.set_after_all_note().to_string(), quiet),
            };
            setting_row(ui, I_CLOCK, lang.set_after_all(), &note, tone, |ui| {
                if let Some(secs) = after.countdown_secs
                    && after.action != AfterAction::None
                {
                    let label = lang.after_countdown_short(after.action, secs);
                    pill(ui, I_CLOCK, &label, Tone::Yellow);
                    if button(ui, lang.act_cancel()).clicked() {
                        new_after = Some(AfterAction::None);
                    }
                } else {
                    let labels = [lang.after_none(), lang.after_sleep(), lang.after_shutdown()];
                    if let Some(i) = segmented(ui, &labels, at) {
                        new_after = Some(actions[i]);
                    }
                }
            });
            divider(ui);
            let lacking = no_ffmpeg && d.remux_mp4;
            let (note, tone) = if lacking {
                (lang.remux_missing(), Tone::Yellow)
            } else {
                (lang.set_remux_note(), quiet)
            };
            setting_row(ui, I_KIND_VIDEO, lang.set_remux(), note, tone, |ui| {
                toggle(ui, &mut d.remux_mp4);
                if lacking {
                    let get = copy_button(
                        ui,
                        "ffmpeg-install",
                        lang.act_copy_install(),
                        lang.t("已复制", "Copied"),
                    )
                    .on_hover_text(GET_FFMPEG);
                    copied = get.clicked();
                }
            });
        });
        if let Some(action) = new_after {
            self.set_after_action(action);
        }
        if copied {
            ui.ctx().copy_text(GET_FFMPEG.into());
            self.toast(lang.install_copied(), Tone::Gray);
        }
    }

    fn set_look(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let startup = self.around.as_ref().map(|around| around.startup);
        let mut starts = startup == Some(Startup::On);
        let was = starts;
        let mut export_clicked = false;
        let mut import_clicked = false;
        let d = &mut self.form.draft;
        group(ui, |ui| {
            if startup.is_some_and(|s| s != Startup::Unavailable) {
                let (note, tone) = if startup == Some(Startup::Blocked) {
                    (lang.set_startup_blocked(), Tone::Yellow)
                } else {
                    (lang.set_startup_note(), Tone::Gray)
                };
                setting_row(ui, I_PLAY, lang.set_startup(), note, tone, |ui| {
                    toggle(ui, &mut starts);
                });
                divider(ui);
            }
            setting_row(ui, I_LANGUAGE, lang.set_language(), "", Tone::Gray, |ui| {
                let codes = ["", "zh-CN", "en"];
                let at = codes.iter().position(|c| *c == d.language).unwrap_or(0);
                let labels = [lang.lang_system(), lang.lang_zh(), lang.lang_en()];
                if let Some(i) = segmented(ui, &labels, at) {
                    d.language = codes[i].into();
                }
            });
            divider(ui);
            setting_row(
                ui,
                I_FOLDER,
                lang.set_backup(),
                lang.set_backup_note(),
                Tone::Gray,
                |ui| {
                    // Right-to-left: Import sits on the right, Export to its left.
                    if button(ui, lang.act_import()).clicked() {
                        import_clicked = true;
                    }
                    if button(ui, lang.act_export()).clicked() {
                        export_clicked = true;
                    }
                },
            );
            divider(ui);
            let id = Id::new("font-license");
            let mut open = ui.data(|d| d.get_temp(id).unwrap_or(false));
            setting_row(ui, I_INFO, lang.font_license(), "", Tone::Gray, |ui| {
                let label = if open {
                    lang.act_collapse()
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
        if export_clicked {
            self.form
                .export_pick
                .open_save(ui.ctx(), "sluice-settings.json", lang.set_backup());
        }
        if import_clicked {
            self.form.import_pick.open_load(ui.ctx(), lang.set_backup());
        }
        if starts != was {
            self.set_startup(starts);
        }
    }
}

fn toggle(ui: &mut Ui, on: &mut bool) {
    if switch(ui, *on).clicked() {
        *on = !*on;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPS: [f32; 6] = [0.0, 400.0, 800.0, 1000.0, 1250.0, 1400.0];

    #[test]
    fn the_mark_goes_where_it_is_sent_and_then_follows_the_page() {
        let mut m = Mark::default();
        m.go(4);
        // The page ends before that section reaches the top.
        for y in [
            200.0, 600.0, 900.0, 900.0, 900.0, 900.0, 900.0, 900.0, 900.0,
        ] {
            m.follow(&TOPS, y, 900.0, false);
            assert_eq!(m.at, 4);
        }
        assert!(m.moving.is_none(), "it asks for no more frames");
        m.follow(&TOPS, 860.0, 900.0, true);
        assert_eq!(m.at, 2);
        m.follow(&TOPS, 0.0, 900.0, false);
        assert_eq!(m.at, 0);
        m.follow(&TOPS, 900.0, 900.0, true);
        assert_eq!(m.at, 5, "the end of the page is its last section");
    }

    #[test]
    fn the_wheel_wins_over_a_jump() {
        let mut m = Mark::default();
        m.go(5);
        m.follow(&TOPS, 300.0, 2000.0, false);
        m.follow(&TOPS, 420.0, 2000.0, true);
        assert_eq!((m.at, m.moving), (1, None));
    }
}
