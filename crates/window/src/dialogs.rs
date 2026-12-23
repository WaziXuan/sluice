//! Dialogs of the main window: new download, replace link, delete files.

use eframe::egui::{
    self, Align, Frame, Id, Key, Layout, Margin, Modifiers, ScrollArea, TextEdit, Ui, vec2,
};
use sluice_core::{ProbeInfo, TaskKind, Variant};

use crate::app::App;
use crate::fmt;
use crate::i18n::Lang;
use crate::model;
use crate::motion;
use crate::theme::*;
use crate::widgets::*;

fn title(ui: &mut Ui, text_: &str) {
    ui.label(sbt(text_, 17.0, text()));
    ui.add_space(10.0);
}

/// The buttons at the bottom right, the main one first.
pub fn buttons(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    // A height of its own: a dialog that gets shorter would otherwise keep the old one.
    let size = vec2(ui.available_width(), CONTROL_H);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), add);
}

/// Size, kind and whether it can be resumed, in one line.
pub fn describe(lang: Lang, info: &ProbeInfo) -> String {
    let mut parts = vec![match info.total {
        Some(total) => fmt::fmt_size(total),
        None => lang.size_unknown().to_string(),
    }];
    if info.kind == TaskKind::Http {
        parts.push(if info.resumable {
            lang.resumable().into()
        } else {
            lang.not_resumable().into()
        });
    } else {
        parts.insert(0, lang.hls_video().into());
    }
    parts.join(" · ")
}

pub fn variant_menu(ui: &mut Ui, lang: Lang, variants: &[Variant], chosen: &mut Option<String>) {
    let now = chosen
        .as_ref()
        .and_then(|id| variants.iter().find(|v| v.id == *id))
        .or(variants.first());
    let label = now.map_or(lang.best_quality().to_string(), fmt::variant_label);
    let now = now.map(|v| v.id.clone());
    choice_menu(ui, &label, "", |ui| {
        for v in variants {
            let tick = if now.as_ref() == Some(&v.id) {
                I_CHECK
            } else {
                '\0'
            };
            if menu_item(ui, tick, &fmt::variant_label(v)).clicked() {
                *chosen = Some(v.id.clone());
            }
        }
    });
}

impl App {
    pub fn new_dialog(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let now = self.now;
        let dir = self.default_dir();
        let by_kind = self.settings.category_folders;
        let online = self.connected;
        let Some(p) = &mut self.new_panel else {
            return;
        };
        if p.batch.is_some() {
            if let Some(paused) = crate::batch::show(ctx, lang, p, &dir, online) {
                self.submit_batch(paused);
            }
            return;
        }
        let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        let (mut go, mut close) = (None, false);
        let links = model::links_in(&p.links);
        let one = links.as_ref().is_none_or(|l| l.len() == 1);
        let nothing = p.plugin.found.is_some() && !p.plugin.picked.contains(&true);
        let ready = links.is_some() && online && !(one && nothing);
        let link_id = Id::new("new-link");
        let mut applied = false;
        let mut batch = false;

        let resp = dialog("new-download", ctx, 520.0, |ui| {
            title(ui, lang.act_new());
            if button(ui, lang.batch_add()).clicked() {
                batch = true;
                return;
            }
            let before = (p.links.clone(), p.user.clone(), p.password.clone());
            // One line for one short link, up to four for a long one or for several.
            ScrollArea::vertical()
                .id_salt("links")
                .max_height(92.0)
                .show(ui, |ui| {
                    let edit = TextEdit::multiline(&mut p.links)
                        .id(link_id)
                        .desired_rows(1)
                        .hint_text(txt(lang.link_hint(), 13.0, text3()))
                        .desired_width(f32::INFINITY);
                    take_focus(&mut p.focus, &field(ui, edit));
                });
            let empty = p.links.trim().is_empty();
            ui.horizontal(|ui| {
                ui.set_min_height(20.0);
                let (note, color) = if empty {
                    (lang.link_kinds().to_string(), text3())
                } else if links.is_none() {
                    (lang.link_invalid().to_string(), danger())
                } else if let Some(n) = links.as_ref().map(Vec::len).filter(|n| *n > 1) {
                    (lang.many_links(n), text3())
                } else if p.probe_seq.is_some() {
                    busy_mark(ui);
                    (lang.probing().to_string(), text3())
                } else if let Some(e) = &p.probe_error {
                    (lang.probe_failed(e), warning())
                } else if let Some(info) = &p.probe {
                    (describe(lang, info), text3())
                } else {
                    (String::new(), text3())
                };
                wrap_label(ui, &note, 12.0, color);
            });
            ui.add_space(8.0);
            if one {
                applied = self.plugins.suggest(ui, p, lang, enter);
                p.plugin.ui(ui, lang);
            }
            if one && p.plugin.found.as_ref().is_none_or(|f| f.files.len() == 1) {
                form_row(ui, lang.file_name(), |ui| {
                    let edit = line_edit(&mut p.file_name, "new-name", lang.auto_name());
                    if field(ui, edit).changed() {
                        p.name_edited = !p.file_name.trim().is_empty();
                    }
                });
            }
            form_row(ui, lang.save_to(), |ui| {
                let shown = match &p.dir {
                    Some(dir) => dir.display().to_string(),
                    None if by_kind => lang.by_kind().to_string(),
                    None => dir.display().to_string(),
                };
                buttons(ui, |ui| {
                    if button(ui, lang.act_choose()).clicked() {
                        let start = p.dir.clone().unwrap_or(dir);
                        p.folder.open(ctx, start, lang.save_to());
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        one_line(ui, &shown, 13.0, text());
                    });
                });
            });
            if let Some(info) = p.probe.as_ref().filter(|i| one && i.variants.len() > 1) {
                form_row(ui, lang.quality(), |ui| {
                    variant_menu(ui, lang, &info.variants, &mut p.variant);
                });
            }
            ui.add_space(2.0);
            if disclosure(ui, lang.more_options(), p.more).clicked() {
                p.more = !p.more;
            }
            let k = motion::opening(ctx, Id::new("new-more"), p.more);
            if k > 0.0 {
                reveal(ui, "new-more-size", k, |ui| {
                    form_row(ui, lang.connections(), |ui| {
                        let drag = egui::DragValue::new(&mut p.connections).range(1..=32);
                        number(ui, drag.speed(0.1));
                        ui.add_space(16.0);
                        ui.label(txt(lang.speed_limit(), 13.0, text2()));
                        limit_number(ui, &mut p.speed_limit, lang.no_limit());
                    });
                    form_row(ui, lang.user(), |ui| {
                        let w = (ui.available_width() - 60.0) / 2.0;
                        let edit = line_edit(&mut p.user, "new-user", lang.optional());
                        field(ui, edit.desired_width(w - 24.0));
                        ui.label(txt(lang.password(), 13.0, text2()));
                        let edit = line_edit(&mut p.password, "new-password", lang.optional());
                        field(ui, edit.password(true));
                    });
                    form_row(ui, "", |ui| {
                        ui.label(txt(lang.sign_in_note(), 12.0, text3()));
                    });
                    form_row(ui, lang.referer(), |ui| {
                        field(ui, line_edit(&mut p.referer, "new-page", lang.optional()));
                    });
                });
            }
            if before != (p.links.clone(), p.user.clone(), p.password.clone()) {
                p.probe_at = Some(now + 0.4);
            }
            ui.add_space(14.0);
            buttons(ui, |ui| {
                let label = match &links {
                    Some(l) if l.len() > 1 => lang.download_many(l.len()),
                    _ if p.plugin.picked.len() > 1 => {
                        lang.download_many(p.plugin.picked.iter().filter(|on| **on).count())
                    }
                    _ => lang.act_download().to_string(),
                };
                ui.add_enabled_ui(ready, |ui| {
                    if primary_button(ui, &label).clicked() {
                        go = Some(false);
                    }
                    if button(ui, lang.act_later()).clicked() {
                        go = Some(true);
                    }
                });
                if button(ui, lang.act_cancel()).clicked() {
                    close = true;
                }
            });
        });
        if batch {
            p.batch = Some(crate::batch::Dialog::open());
            ctx.request_repaint();
            return;
        }
        if enter && ready && !applied {
            go = go.or(Some(false));
        }
        if let Some(paused) = go {
            self.submit_new(paused);
        } else if close || resp.should_close() {
            self.new_panel = None;
        }
    }

    pub fn relink_dialog(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let task_meta: Option<(String, u64, Option<crate::model::RecoveryHint>)> =
            self.relink.as_ref().and_then(|r| {
                self.tasks.iter().find(|t| t.id == r.id).map(|t| {
                    let hint = match &t.state {
                        sluice_core::TaskState::Failed { error } => {
                            Some(crate::model::recovery_hint(lang, error))
                        }
                        _ => None,
                    };
                    (t.file_name.clone(), t.done, hint)
                })
            });
        let Some(r) = &mut self.relink else {
            return;
        };
        let mut go = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        let (mut close, mut wait) = (false, None);
        let resp = dialog("replace-link", ctx, 500.0, |ui| {
            title(ui, lang.relink_title());
            if let Some((name, saved, hint)) = &task_meta
                && (!name.is_empty() || *saved > 0)
            {
                let summary = if name.is_empty() {
                    crate::fmt::fmt_size(*saved)
                } else {
                    format!("{name} · {}", crate::fmt::fmt_size(*saved))
                };
                wrap_label(ui, &summary, 12.0, text2());
                if let Some(hint) = hint {
                    let step = match hint.primary {
                        crate::model::RecoveryStep::Retry => lang.act_retry(),
                        crate::model::RecoveryStep::SignIn => lang.recover_sign_in(),
                        crate::model::RecoveryStep::FetchNewLink => lang.act_relink(),
                        crate::model::RecoveryStep::SaveAsNew => lang.recover_save_new(),
                        crate::model::RecoveryStep::OpenFolder => lang.recover_open_folder(),
                        crate::model::RecoveryStep::OpenProxySettings => lang.recover_proxy(),
                        crate::model::RecoveryStep::ExplainLimits => lang.recover_explain(),
                    };
                    wrap_label(ui, &format!("{} · {step}", hint.message), 12.0, text3());
                }
                ui.add_space(4.0);
            }
            let edit = line_edit(&mut r.link, "relink", lang.new_link());
            ui.add_enabled_ui(!r.busy, |ui| {
                let edited = field(ui, edit);
                take_focus(&mut r.focus, &edited);
                if edited.changed() {
                    (r.invalid, r.error) = (false, None);
                }
            });
            if r.busy {
                ui.horizontal(|ui| {
                    busy_mark(ui);
                    ui.label(txt(lang.relink_checking(), 12.0, text3()));
                });
            } else if r.invalid {
                wrap_label(ui, lang.link_invalid(), 12.0, danger());
            } else if let Some(e) = &r.error {
                wrap_label(ui, e, 12.0, danger());
            } else {
                wrap_label(ui, lang.relink_body(), 12.0, text3());
            }
            ui.add_space(10.0);
            Frame::new()
                .fill(raised())
                .corner_radius(8)
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if r.waiting {
                            busy_mark(ui);
                        }
                        let note = if r.waiting {
                            lang.relink_waiting()
                        } else {
                            lang.relink_browser()
                        };
                        let size = vec2(ui.available_width() - 120.0, 28.0);
                        let middle = Layout::left_to_right(Align::Center);
                        ui.allocate_ui_with_layout(size, middle, |ui| {
                            wrap_label(ui, note, 12.0, text2());
                        });
                        buttons(ui, |ui| {
                            let label = if r.waiting {
                                lang.act_stop_waiting()
                            } else {
                                lang.act_from_browser()
                            };
                            if button(ui, label).clicked() {
                                wait = Some(!r.waiting);
                            }
                        });
                    });
                });
            ui.add_space(14.0);
            buttons(ui, |ui| {
                ui.add_enabled_ui(!r.busy && !r.link.trim().is_empty(), |ui| {
                    go |= primary_button(ui, lang.act_replace()).clicked();
                });
                close = button(ui, lang.act_cancel()).clicked();
            });
        });
        if let Some(on) = wait {
            self.await_link(on);
        } else if close || resp.should_close() {
            self.close_relink();
        } else if go {
            self.submit_relink();
        }
    }

    pub fn delete_dialog(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let Some(n) = self.confirm_delete.as_ref().map(Vec::len) else {
            return;
        };
        let (mut go, mut close) = (false, false);
        let resp = dialog("delete", ctx, 420.0, |ui| {
            title(ui, lang.delete_title());
            wrap_label(ui, &lang.delete_body(n), 13.0, text2());
            ui.add_space(16.0);
            buttons(ui, |ui| {
                go = danger_button(ui, lang.act_delete_file()).clicked();
                close = button(ui, lang.act_cancel()).clicked();
            });
        });
        if go {
            let ids = self.confirm_delete.take().unwrap_or_default();
            self.remove_now(&ids, true);
            self.toast(lang.removed(ids.len()), Tone::Gray);
        } else if close || resp.should_close() {
            self.confirm_delete = None;
        }
    }
}

/// Puts the cursor into a field once; a dialog's first frame is too early for that.
fn take_focus(wanted: &mut bool, field: &egui::Response) {
    if *wanted {
        if field.has_focus() {
            *wanted = false;
        } else {
            field.request_focus();
        }
    }
}

/// A heading that opens what is below it.
fn disclosure(ui: &mut Ui, label: &str, open: bool) -> egui::Response {
    let icon = if open { I_CHEVRON_UP } else { I_CHEVRON_DOWN };
    let b = egui::Button::new((ico(icon, 14.0, text3()), txt(label, 12.0, text2())))
        .frame_when_inactive(false)
        .gap(8.0);
    motion::feel(ui, motion::Feel::Chevron, |ui| ui.add(b))
        .0
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Shows the top part `k` (0 to 1) of something that is being opened.
fn reveal(ui: &mut Ui, id: &str, k: f32, add: impl FnOnce(&mut Ui)) {
    let id = Id::new(id);
    let full: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
    let top = ui.cursor().top();
    let clip = ui.clip_rect();
    let mut space = ui.available_rect_before_wrap();
    space.set_height(full.max(1.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(space));
    let mut seen = clip;
    seen.max.y = seen.max.y.min(top + full * k);
    child.set_clip_rect(seen);
    add(&mut child);
    let height = child.min_rect().height();
    if (height - full).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, height));
        ui.ctx().request_repaint();
    }
    ui.allocate_space(vec2(ui.available_width(), height * k));
}
