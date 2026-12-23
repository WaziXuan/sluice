//! Updates as the user sees them: their settings section, and this window making way for
//! the one of the new version.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{self, Ui};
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

static MAKE_WAY: AtomicBool = AtomicBool::new(false);

/// Opens the window of the new version when this one has closed for it.
pub fn start_new_window() {
    if MAKE_WAY.load(Ordering::SeqCst)
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = std::process::Command::new(exe).arg("--updated").spawn();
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
        let other = status.version != env!("CARGO_PKG_VERSION");
        if other && !self.updated && ctx.input(|i| i.focused) {
            MAKE_WAY.store(true, Ordering::SeqCst);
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
        let loading = self.tasks.iter().any(|t| crate::model::can_pause(&t.state));
        if offer.is_some() && status.can_install && status.problem.is_none() && loading {
            note = format!("{note}{}{}", lang.t("。", ". "), lang.update_pauses());
        }
        let mut ask = None;
        group(ui, |ui| {
            let title = format!("Sluice {}", status.version);
            setting_row(ui, I_INFO, &title, &note, tone, |ui| {
                if !free {
                    busy_mark(ui);
                } else if offer.is_none() {
                    if button(ui, lang.act_check_update()).clicked() {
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
        let news = status.offer.as_ref().map(|o| {
            let notes = match lang {
                Lang::Zh => &o.notes_zh,
                Lang::En => &o.notes_en,
            };
            (o.version.as_str(), notes.trim())
        });
        if let Some((version, notes)) = news.filter(|(_, notes)| !notes.is_empty()) {
            group(ui, |ui| {
                egui::Frame::new().inner_margin(16).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(sbt(lang.update_news(version), 13.0, text()));
                    ui.add_space(8.0);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for line in notes.lines() {
                        let line = line
                            .strip_prefix("- ")
                            .map_or_else(|| line.to_string(), |rest| format!("·  {rest}"));
                        wrap_label(ui, &line, 13.0, text2());
                    }
                });
            });
        }
        if let Some(command) = ask {
            if let Some(status) = &mut self.update {
                status.problem = None;
                status.phase = match command {
                    Command::InstallUpdate => UpdatePhase::Downloading { done: 0, total: 0 },
                    _ => UpdatePhase::Checking,
                };
            }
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
