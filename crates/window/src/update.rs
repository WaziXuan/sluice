//! Updates as the user sees them: their settings section, and this window making way for
//! the one of the new version.

use std::sync::Mutex;

use eframe::egui::{self, Ui, vec2};
use sluice_core::protocol::{Command, UpdatePhase, UpdateProblem, UpdateStatus};

use crate::app::{App, Intent, View, wake};
use crate::i18n::Lang;
use crate::settings::group;
use crate::theme::*;
use crate::widgets::*;

/// Place of "Updates" among the sections of the settings page.
pub const SECTION: usize = 5;
const PAGE: &str = "https://github.com/WaziXuan/sluice/releases";
/// The service is back much sooner, whether the update worked or not.
const AWAY: f64 = 90.0;

/// The version of the service this window closes for.
static MAKE_WAY: Mutex<Option<String>> = Mutex::new(None);

/// Opens the window of the new version when this one has closed for it.
pub fn start_new_window() {
    let version = MAKE_WAY.lock().ok().and_then(|mut v| v.take());
    if let (Some(version), Ok(exe)) = (version, std::env::current_exe()) {
        let args = ["--updated", &version];
        let _ = std::process::Command::new(exe).args(args).spawn();
    }
}

/// How soon to ask again.
fn pace(phase: UpdatePhase, looking: bool) -> f64 {
    match phase {
        UpdatePhase::Checking | UpdatePhase::Downloading { .. } | UpdatePhase::Restarting => 0.3,
        _ if looking => 3.0,
        _ => 60.0,
    }
}

/// What the first row says, and whether that is a problem.
fn line(lang: Lang, status: &UpdateStatus) -> (String, Tone) {
    let quiet = |text: String| (text, Tone::Gray);
    let offer = status.offer.as_ref().map(|o| o.version.as_str());
    match (status.phase, offer) {
        (UpdatePhase::Checking, _) => return quiet(lang.update_checking().into()),
        (UpdatePhase::Restarting, _) => return quiet(lang.update_restarting().into()),
        (UpdatePhase::Downloading { total: 0, .. }, _) => {
            return quiet(lang.update_preparing().into());
        }
        (UpdatePhase::Downloading { done, total }, _) => {
            return quiet(lang.update_loading(done * 100 / total));
        }
        (UpdatePhase::Waiting, Some(version)) => return quiet(lang.update_waiting(version)),
        _ => {}
    }
    let problem = status.problem.map(|problem| match problem {
        UpdateProblem::Unreachable => lang.err_update_unreachable(),
        UpdateProblem::ProxyDown => lang.err_update_proxy(),
        UpdateProblem::BadFile => lang.err_update_file(),
        UpdateProblem::NotSigned => lang.err_update_signature(),
        UpdateProblem::NotReplaced => lang.err_update_replace(),
        UpdateProblem::DidNotStart => lang.err_update_start(),
    });
    match (problem, offer, status.checked) {
        (Some(problem), ..) => (problem.into(), Tone::Red),
        (None, Some(version), _) => quiet(lang.update_offer(version)),
        (None, None, Some(at)) => quiet(lang.update_latest(at)),
        (None, None, None) => quiet(lang.update_never().into()),
    }
}

impl App {
    /// Opening the window counts as a start: the service looks if it has not just done so.
    pub fn ask_for_updates(&mut self) {
        if !self.demo && self.small.is_none() {
            self.request(Command::CheckUpdate { force: false }, Intent::Update);
            self.update_at = self.now + 0.3;
        }
    }

    pub fn on_update(&mut self, status: UpdateStatus) {
        self.updating = (status.phase == UpdatePhase::Restarting).then_some(self.now);
        let looking = self.view == View::Settings && self.section == SECTION;
        self.update_at = self.now + pace(status.phase, looking);
        self.update = Some(status);
    }

    /// The service has another version than this window. If that was so before and a new
    /// window did not help, another one would not either.
    fn is_outdated(&self, service: &str) -> bool {
        service != env!("CARGO_PKG_VERSION") && self.updated.as_deref() != Some(service)
    }

    /// Something would be lost if the window closed now.
    fn in_the_middle(&self) -> bool {
        self.new_panel.is_some()
            || self.relink.is_some()
            || self.confirm_delete.is_some()
            || self.view == View::Plugins
            || self.form.due.is_some()
            || self.form.unsaved
            || (self.view == View::Settings && self.form.proxy_bad())
            || self.toasts.iter().any(|t| t.undo.is_some())
    }

    pub fn tick_update(&mut self, ctx: &egui::Context) {
        if self.demo {
            return;
        }
        if let Some(since) = self.updating {
            if self.now - since > AWAY {
                self.updating = None;
            } else {
                wake(ctx, 1.0);
            }
        }
        let Some(status) = self.update.as_ref().filter(|_| self.connected) else {
            return;
        };
        // Files of both versions are in place by now; the window of this one is the last
        // thing left of it. It closes only while the user looks at it, so that nothing
        // comes up over what they are doing.
        if self.is_outdated(&status.version) && ctx.input(|i| i.focused) && !self.in_the_middle() {
            if let Ok(mut version) = MAKE_WAY.lock() {
                *version = Some(status.version.clone());
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let looking = self.view == View::Settings && self.section == SECTION;
        let soon = self.now + pace(status.phase, looking);
        self.update_at = self.update_at.min(soon);
        if self.update_at <= self.now {
            self.update_at = soon;
            self.request(Command::UpdateStatus, Intent::Update);
        }
        wake(ctx, self.update_at - self.now);
    }

    pub fn set_update(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let status = self.update.clone().unwrap_or_else(|| UpdateStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        });
        let (mut note, tone) = line(lang, &status);
        let free = matches!(status.phase, UpdatePhase::Idle | UpdatePhase::Waiting);
        let offer = status.offer.as_ref().filter(|_| free);
        let mut name = format!("Sluice {}", status.version);
        // The news is what matters; the version in use is a detail of it.
        if let Some(offer) = offer.filter(|_| status.phase == UpdatePhase::Idle) {
            name = lang.update_offer(&offer.version);
            if status.problem.is_none() {
                note = lang.update_from(&status.version);
            }
        }
        let loading = self.tasks.iter().any(|t| crate::model::can_pause(&t.state));
        if offer.is_some() && status.can_install && status.problem.is_none() && loading {
            note = format!("{note}{}{}", lang.t("。", ". "), lang.update_pauses());
        }
        let news = status.offer.as_ref().map(|o| match lang {
            Lang::Zh => (o.version.as_str(), o.notes_zh.trim()),
            Lang::En => (o.version.as_str(), o.notes_en.trim()),
        });
        let mut ask = None;
        group(ui, |ui| {
            setting_row(ui, I_INFO, &name, &note, tone, |ui| {
                if !free {
                    busy_mark(ui);
                } else if offer.is_none() {
                    let label = if status.problem.is_some() {
                        lang.act_retry()
                    } else {
                        lang.act_check_update()
                    };
                    if button(ui, label).clicked() {
                        ask = Some(Command::CheckUpdate { force: true });
                    }
                } else if !status.can_install {
                    if button(ui, lang.act_open_releases()).clicked() {
                        crate::win::open_page(PAGE);
                    }
                } else if primary_button(ui, lang.act_update()).clicked() {
                    ask = Some(Command::InstallUpdate);
                }
            });
            if let UpdatePhase::Downloading { done, total } = status.phase {
                let room = vec2(ui.available_width(), 16.0);
                let (r, _) = ui.allocate_exact_size(room, egui::Sense::hover());
                let bar =
                    egui::Rect::from_min_size(r.min + vec2(48.0, 0.0), vec2(r.width() - 64.0, 4.0));
                let part = done as f32 / total.max(1) as f32;
                progress_bar(ui.painter(), bar, part, accent_fill());
            }
            if let Some((version, notes)) = news.filter(|(_, notes)| !notes.is_empty()) {
                let margin = egui::Margin {
                    left: 48,
                    right: 16,
                    top: 0,
                    bottom: 16,
                };
                egui::Frame::new().inner_margin(margin).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(txt(lang.update_news(version), 12.0, text3()));
                    for line in notes.lines() {
                        let line = line
                            .strip_prefix("- ")
                            .map_or_else(|| line.to_string(), |rest| format!("·  {rest}"));
                        wrap_label(ui, &line, 13.0, text2());
                    }
                });
            }
            divider(ui);
            let d = &mut self.form.draft;
            let note = if d.auto_update {
                lang.update_auto_note()
            } else {
                lang.update_manual_note()
            };
            let (name, quiet) = (lang.set_auto_update(), Tone::Gray);
            setting_row(ui, I_REFRESH, name, note, quiet, |ui| {
                let labels = [lang.update_auto(), lang.update_manual()];
                if let Some(i) = segmented(ui, &labels, usize::from(!d.auto_update)) {
                    d.auto_update = i == 0;
                }
            });
        });
        if let Some(command) = ask {
            // The click is seen at once, also before the first answer of the service.
            let status = self.update.insert(status);
            status.problem = None;
            status.phase = match command {
                Command::InstallUpdate => UpdatePhase::Downloading { done: 0, total: 0 },
                _ => UpdatePhase::Checking,
            };
            // A refusal is worth saying.
            self.request(command, Intent::Other);
            self.update_at = self.now + 0.3;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::protocol::UpdateOffer;

    #[test]
    fn a_window_makes_way_for_each_new_version_once_and_loses_nothing() {
        let (ctx, mut app, _asked) = crate::app::tests::main_window(vec![]);
        app.connected = true;
        let closes = |app: &mut App, service: &str| {
            app.update = Some(UpdateStatus {
                version: service.into(),
                ..Default::default()
            });
            let out = ctx.run_ui(egui::RawInput::default(), |ui| app.tick_update(ui.ctx()));
            let mut sent = out.viewport_output.values().flat_map(|v| &v.commands);
            sent.any(|c| *c == egui::ViewportCommand::Close)
        };
        assert!(!closes(&mut app, env!("CARGO_PKG_VERSION")));
        app.open_new("https://a.test/x");
        assert!(!closes(&mut app, "9.0.0"), "a dialog is open");
        app.new_panel = None;
        app.form.due = Some(9.0);
        assert!(!closes(&mut app, "9.0.0"), "a setting is not saved yet");
        app.form.due = None;
        assert!(closes(&mut app, "9.0.0"));
        app.updated = Some("9.0.0".into());
        assert!(!closes(&mut app, "9.0.0"), "not again and again");
        assert!(closes(&mut app, "9.0.1"), "the update after that");
        MAKE_WAY.lock().unwrap().take();
    }

    #[test]
    fn the_line_says_what_matters_most() {
        let mut status = UpdateStatus::default();
        let says = |s: &UpdateStatus| line(Lang::Zh, s);
        assert_eq!(says(&status).0, "还没有检查过更新");
        status.checked = Some(0);
        assert!(says(&status).0.starts_with("已是最新版本"));
        status.offer = Some(UpdateOffer {
            version: "2.0.0".into(),
            notes_zh: String::new(),
            notes_en: String::new(),
        });
        assert_eq!(says(&status).0, "有新版本 2.0.0");
        status.problem = Some(UpdateProblem::BadFile);
        assert!(says(&status).1 == Tone::Red);
        status.phase = UpdatePhase::Downloading { done: 1, total: 4 };
        assert_eq!(says(&status).0, "正在下载新版本 25%");
        status.phase = UpdatePhase::Downloading { done: 0, total: 0 };
        assert_eq!(says(&status).0, "正在准备更新…");
    }
}
