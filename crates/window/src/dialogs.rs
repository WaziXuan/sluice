//! Dialogs of the main window: new download, replace link, delete files.

use eframe::egui::{self, Align, Id, Key, Layout, Modifiers, ScrollArea, TextEdit, Ui, vec2};
use sluice_core::{ProbeInfo, TaskKind, Variant};

use crate::app::{App, NewPanel, wake};
use crate::fmt;
use crate::i18n::Lang;
use crate::model;
use crate::motion;
use crate::theme::*;
use crate::widgets::*;

pub fn title(ui: &mut Ui, text_: &str) {
    ui.label(sbt(text_, 17.0, text()));
    ui.add_space(10.0);
}

/// The buttons at the bottom right, the main one first.
pub fn buttons(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    // A height of its own: a dialog that gets shorter would otherwise keep the old one.
    let size = vec2(ui.available_width(), CONTROL_H);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), add);
}

/// Enter stands for the main button, but a button that has the keyboard keeps it for
/// itself, and so does an open menu. With Shift it is a new line.
pub fn enter(ctx: &egui::Context) -> bool {
    let free = ctx.memory(|m| m.focused()).is_none() || ctx.text_edit_focused();
    free && !egui::Popup::is_any_open(ctx)
        && ctx.input_mut(|i| {
            !i.modifiers.shift
                && (i.consume_key(Modifiers::NONE, Key::Enter)
                    || i.consume_key(Modifiers::COMMAND, Key::Enter))
        })
}

/// Esc closes a dialog. A click beside it does so only when nothing `typed` would be lost.
pub fn leaves(shown: &egui::ModalResponse<()>, typed: bool) -> bool {
    shown.should_close() && !(typed && shown.backdrop_response.clicked())
}

/// The first word that is not a link. The beginning of a link that is still being typed
/// is no mistake yet.
fn mistake(input: &str) -> Option<&str> {
    let mut words = input.split_whitespace();
    let bad = words.find(|w| !model::looks_like_url(w))?;
    let low = bad.to_ascii_lowercase();
    let begun = ["http://", "https://", "ftp://"]
        .iter()
        .any(|s| s.starts_with(&low));
    (!begun || words.next().is_some()).then_some(bad)
}

/// The same links, those without a scheme with `https://`; `None` when that is not all
/// that is missing.
fn with_scheme(input: &str) -> Option<String> {
    let words: Option<Vec<String>> = input
        .split_whitespace()
        .map(|w| {
            if model::looks_like_url(w) {
                return Some(w.to_string());
            }
            let host = w.split(['/', '?', '#']).next().unwrap_or_default();
            let bare = !w.contains("://") && host.contains('.') && !host.starts_with('.');
            let full = format!("https://{w}");
            (bare && model::looks_like_url(&full)).then_some(full)
        })
        .collect();
    words.map(|w| w.join("\n"))
}

impl NewPanel {
    /// Everything that was found out belongs to the link that was there before. It goes at
    /// once, and answers that are still on their way find nobody: whatever is added next
    /// is the link that is in the field, with nothing of another one.
    pub fn link_changed(&mut self) {
        (self.probe_seq, self.probe, self.probe_error) = (None, None, None);
        self.variant = None;
        self.probed.clear();
        let skip = std::mem::take(&mut self.plugin).skip;
        self.plugin.skip = skip.filter(|link| *link == self.links);
        if !self.name_edited {
            self.file_name.clear();
        }
    }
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

/// While the service is asked nothing can be changed. It only looks like that once it takes
/// longer than a moment, so that a quick answer does not flash.
pub(crate) fn hold_still(ui: &mut Ui, now: f64, adding: Option<&crate::app::Adding>) {
    if adding.is_some_and(|a| !a.slow(now)) {
        ui.visuals_mut().disabled_alpha = 1.0;
        wake(ui.ctx(), crate::app::ADDING_SHOWN);
    }
}

/// Above the buttons: that the service is asked, or why it did not take everything.
pub(crate) fn add_note(ui: &mut Ui, lang: Lang, now: f64, p: &crate::app::NewPanel) {
    if p.adding.as_ref().is_some_and(|a| a.slow(now)) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            busy_mark(ui);
            ui.label(txt(lang.adding(), 12.0, text3()));
        });
    } else if let Some(why) = &p.failed {
        ui.add_space(8.0);
        say(ui, Tone::Red, why);
    }
}

/// Advisory message when known required bytes strictly exceed known free disk bytes.
pub(crate) fn low_disk_note(lang: Lang, needed: Option<u64>, free: Option<u64>) -> Option<String> {
    let (Some(need), Some(free)) = (needed, free) else {
        return None;
    };
    (need > 0 && free < need).then(|| lang.low_disk(&fmt::fmt_size(free), &fmt::fmt_size(need)))
}

/// Queries free disk bytes at most once every 3 seconds per directory (or immediately on change).
pub(crate) fn cached_free_disk(
    ctx: &egui::Context,
    dir: &std::path::Path,
    now: f64,
) -> Option<u64> {
    const TTL: f64 = 3.0;
    let id = Id::new("free-disk-cache");
    let hit: Option<(std::path::PathBuf, f64, Option<u64>)> = ctx.data(|d| d.get_temp(id));
    if let Some((cached_dir, at, free)) = hit
        && cached_dir == dir
        && (now - at) >= 0.0
        && (now - at) < TTL
    {
        return free;
    }
    let free = crate::win::free_disk_bytes(dir);
    ctx.data_mut(|d| d.insert_temp(id, (dir.to_path_buf(), now, free)));
    free
}

#[cfg(test)]
pub(crate) fn seed_free_disk(
    ctx: &egui::Context,
    dir: &std::path::Path,
    now: f64,
    free: Option<u64>,
) {
    let id = Id::new("free-disk-cache");
    ctx.data_mut(|d| d.insert_temp(id, (dir.to_path_buf(), now, free)));
}

impl App {
    pub fn new_dialog(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let now = self.now;
        let demo = self.demo;
        let dir = self.default_dir();
        let by_kind = self.settings.category_folders;
        let online = self.connected;
        let Some(p) = &mut self.new_panel else {
            return;
        };
        if p.batch.is_some() {
            if let Some(paused) = crate::batch::show(ctx, lang, p, &dir, online, now) {
                self.submit_batch(paused);
            }
            return;
        }
        let enter = enter(ctx);
        let (mut go, mut close) = (None, false);
        let link_id = Id::new(LINK_ID);
        let (mut applied, mut batch) = (false, false);

        let resp = dialog("new-download", ctx, 520.0, |ui| {
            title(ui, lang.act_new());
            hold_still(ui, now, p.adding.as_ref());
            ui.add_enabled_ui(p.adding.is_none(), |ui| {
                let before = p.links.clone();
                let sign_in = (p.user.clone(), p.password.clone());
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
                if p.links != before {
                    p.link_changed();
                    p.failed = None;
                }
                let links = model::links_in(&p.links);
                let one = links.as_ref().is_none_or(|l| l.len() == 1);
                let many = links.as_ref().map(Vec::len).filter(|n| *n > 1);
                if let Some(fixed) = link_note(ui, lang, p, many, online) {
                    p.links = fixed;
                    p.link_changed();
                    p.focus = true;
                }
                ui.add_space(8.0);
                if one {
                    applied = self.plugins.suggest(ui, p, lang);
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
                    if folder(ui, lang, &shown) {
                        let start = p.dir.clone().unwrap_or_else(|| dir.clone());
                        p.folder.open(ctx, start, lang.save_to());
                    }
                });
                if !demo && links.as_ref().is_some_and(|l| l.len() == 1) {
                    let plugin_total = p.plugin.found.as_ref().and_then(|f| {
                        let sum: u64 = f
                            .files
                            .iter()
                            .zip(&p.plugin.picked)
                            .filter(|(_, on)| **on)
                            .filter_map(|(file, _)| file.size)
                            .sum();
                        (sum > 0).then_some(sum)
                    });
                    let needed = p
                        .probe
                        .as_ref()
                        .and_then(|i| i.total)
                        .filter(|t| *t > 0)
                        .or(plugin_total);
                    if let Some(total) = needed {
                        let target_dir = p.dir.as_deref().unwrap_or(&dir);
                        let free = cached_free_disk(ctx, target_dir, now);
                        if let Some(warn) = low_disk_note(lang, Some(total), free) {
                            say(ui, Tone::Yellow, &warn);
                        }
                    }
                }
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
                            let label = ui.painter().layout_no_wrap(
                                lang.password().into(),
                                plain(13.0),
                                text2(),
                            );
                            // Two equal fields with a label between them.
                            let w = (ui.available_width() - label.size().x - 16.0) / 2.0;
                            let edit = line_edit(&mut p.user, "new-user", lang.optional());
                            field(ui, edit.desired_width(w));
                            ui.label(txt(lang.password(), 13.0, text2()));
                            let edit = line_edit(&mut p.password, "new-password", lang.optional());
                            field(ui, edit.password(true).desired_width(w));
                        });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().interact_size.y = 16.0;
                            ui.add_space(86.0);
                            wrap_label(ui, lang.sign_in_note(), 12.0, text3());
                        });
                        form_row(ui, lang.referer(), |ui| {
                            field(ui, line_edit(&mut p.referer, "new-page", lang.optional()));
                        });
                    });
                }
                if p.links != before || sign_in != (p.user.clone(), p.password.clone()) {
                    p.probe_at = Some(now + 0.4);
                }
            });
            add_note(ui, lang, now, p);
            // As it is now, after everything that was typed or clicked above.
            let links = model::links_in(&p.links);
            let one = links.as_ref().is_some_and(|l| l.len() == 1);
            let nothing = p.plugin.found.is_some() && !p.plugin.picked.contains(&true);
            let many = links.as_ref().is_some_and(|l| l.len() > 1);
            let free = p.adding.is_none();
            let ready = links.is_some() && online && free && !(one && nothing);
            ui.add_space(16.0);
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
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let label = if many {
                        lang.act_review_links()
                    } else {
                        lang.act_open_batch()
                    };
                    ui.add_enabled_ui(free, |ui| {
                        batch = ico_button(ui, I_ALL, label).clicked();
                    });
                });
            });
            if enter && ready && !applied {
                go = go.or(Some(false));
            }
        });
        if batch {
            // Several links are there already: the next thing to see is what they are.
            p.batch = Some(match model::links_in(&p.links) {
                Some(l) if l.len() > 1 => crate::batch::Dialog::preview_of(&l.join("\n")),
                _ => crate::batch::Dialog::open(&p.links),
            });
            ctx.request_repaint();
            return;
        }
        let typed = !p.links.trim().is_empty();
        if let Some(paused) = go {
            self.submit_new(paused);
        } else if close || leaves(&resp, typed) {
            self.new_panel = None;
        }
    }

    pub fn relink_dialog(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let task_meta: Option<(String, u64, Option<String>)> = self.relink.as_ref().and_then(|r| {
            self.tasks.iter().find(|t| t.id == r.id).map(|t| {
                let why = match &t.state {
                    sluice_core::TaskState::Failed { error } => {
                        Some(model::failure_text(lang, error))
                    }
                    _ => None,
                };
                (t.file_name.clone(), t.done, why)
            })
        });
        let Some(r) = &mut self.relink else {
            return;
        };
        let entered = enter(ctx);
        let (mut go, mut close, mut wait) = (false, false, None);
        let resp = dialog("replace-link", ctx, 480.0, |ui| {
            title(ui, lang.relink_title());
            if let Some((name, saved, why)) = &task_meta
                && (!name.is_empty() || *saved > 0)
            {
                let summary = if name.is_empty() {
                    crate::fmt::fmt_size(*saved)
                } else {
                    format!("{name} · {}", crate::fmt::fmt_size(*saved))
                };
                one_line(ui, &summary, 13.0, text());
                if let Some(why) = why {
                    say(ui, Tone::Red, why);
                }
                ui.add_space(8.0);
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
                say(ui, Tone::Red, lang.link_invalid());
            } else if let Some(e) = &r.error {
                say(ui, Tone::Red, e);
            } else {
                wrap_label(ui, lang.relink_body(), 12.0, text3());
            }
            // The other way to a new link.
            ui.add_space(12.0);
            let line = vec2(ui.available_width(), 1.0);
            let (at, _) = ui.allocate_exact_size(line, eframe::egui::Sense::hover());
            ui.painter().rect_filled(at, 0, border());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 16.0;
                if r.waiting {
                    busy_mark(ui);
                }
                let note = if r.waiting {
                    lang.relink_waiting()
                } else {
                    lang.relink_browser()
                };
                wrap_label(ui, note, 12.0, text2());
            });
            let label = if r.waiting {
                lang.act_stop_waiting()
            } else {
                lang.act_from_browser()
            };
            if button(ui, label).clicked() {
                wait = Some(!r.waiting);
            }
            ui.add_space(16.0);
            buttons(ui, |ui| {
                let ready = !r.busy && !r.link.trim().is_empty();
                ui.add_enabled_ui(ready, |ui| {
                    go = primary_button(ui, lang.act_replace()).clicked() || (entered && ready);
                });
                close = button(ui, lang.act_cancel()).clicked();
            });
        });
        let typed = r.waiting || !r.link.trim().is_empty();
        if let Some(on) = wait {
            self.await_link(on);
        } else if close || leaves(&resp, typed) {
            self.close_relink();
        } else if go {
            self.submit_relink();
        }
    }

    pub fn delete_dialog(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let Some(ids) = &self.confirm_delete else {
            return;
        };
        let n = ids.len();
        // One line more is not worth an "and 1 more".
        let most = if n > 4 { 3 } else { 4 };
        let named = ids.iter().filter_map(|id| self.task(*id)).take(most);
        let files: Vec<(String, u64)> = named
            .map(|t| {
                let name = if t.file_name.is_empty() {
                    t.url.clone()
                } else {
                    t.file_name.clone()
                };
                (name, t.done)
            })
            .collect();
        let (mut go, mut close) = (false, false);
        let resp = dialog("delete", ctx, 420.0, |ui| {
            title(ui, lang.delete_title());
            for (name, size) in &files {
                let row = vec2(ui.available_width(), 20.0);
                let side = Layout::right_to_left(Align::Center);
                ui.allocate_ui_with_layout(row, side, |ui| {
                    ui.label(txt(fmt::fmt_size(*size), 12.0, text3()));
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        one_line(ui, name, 13.0, text());
                    });
                });
            }
            if n > files.len() && !files.is_empty() {
                wrap_label(ui, &lang.and_more(n - files.len()), 12.0, text3());
            }
            ui.add_space(8.0);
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

/// What is known about the link, or wrong with it. Returns the links with their scheme
/// when the user asks for that.
fn link_note(
    ui: &mut Ui,
    lang: Lang,
    p: &NewPanel,
    many: Option<usize>,
    online: bool,
) -> Option<String> {
    let quiet = |ui: &mut Ui, words: &str| wrap_label(ui, words, 12.0, text3());
    let mut fixed = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size.y = 20.0;
        ui.set_min_height(20.0);
        if p.links.trim().is_empty() {
            quiet(ui, lang.link_kinds());
        } else if let Some(word) = mistake(&p.links) {
            let better = with_scheme(&p.links);
            let side = if better.is_some() { 104.0 } else { 0.0 };
            let room = vec2(ui.available_width() - side, 20.0);
            ui.allocate_ui_with_layout(room, Layout::top_down(Align::Min), |ui| {
                say(ui, Tone::Red, &lang.bad_link(word));
            });
            if better.is_some() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button(ui, lang.act_add_scheme()).clicked() {
                        fixed = better;
                    }
                });
            }
        } else if !online {
            say(ui, Tone::Red, lang.err_offline());
        } else if let Some(n) = many {
            quiet(ui, &lang.many_links(n));
        } else if p.probe_seq.is_some() {
            busy_mark(ui);
            quiet(ui, lang.probing());
        } else if let Some(e) = &p.probe_error {
            say(ui, Tone::Yellow, &lang.probe_failed(e));
        } else if let Some(info) = &p.probe {
            quiet(ui, &describe(lang, info));
        } else if let Some(note) = p.plugin.note(lang) {
            quiet(ui, &note);
        }
    });
    fixed
}

/// Where files go, and the button that changes it. True when it was clicked.
pub fn folder(ui: &mut Ui, lang: Lang, path: &str) -> bool {
    let mut choose = false;
    buttons(ui, |ui| {
        choose = button(ui, lang.act_choose()).clicked();
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            // In line with what stands in the fields.
            ui.add_space(10.0);
            one_line(ui, path, 13.0, text());
        });
    });
    choose
}

/// The link field of a new download.
pub const LINK_ID: &str = "new-link";

/// Puts the cursor into a field once; a dialog's first frame is too early for that.
pub fn take_focus(wanted: &mut bool, field: &egui::Response) {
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
    let b = egui::Button::new((ico(icon, 14.0, text3()), txt(label, 13.0, text2())))
        .frame_when_inactive(false)
        .gap(6.0);
    // Its symbol stands below the labels.
    let r = ui.scope(|ui| {
        ui.spacing_mut().button_padding.x = 0.0;
        motion::feel(ui, motion::Feel::Chevron, |ui| ui.add(b)).0
    });
    let r = r.inner;
    if r.has_focus() {
        focus_ring(ui.painter(), r.rect.expand2(vec2(4.0, 0.0)), 6);
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_disk_note_warns_only_when_known_positive_need_exceeds_free() {
        let mib = 1024 * 1024;
        // Sufficient or equal space: no warning.
        assert_eq!(
            low_disk_note(Lang::Zh, Some(100 * mib), Some(100 * mib)),
            None
        );
        assert_eq!(
            low_disk_note(Lang::En, Some(100 * mib), Some(101 * mib)),
            None
        );
        // Zero or unknown need / unknown free: no warning.
        assert_eq!(low_disk_note(Lang::Zh, Some(0), Some(0)), None);
        assert_eq!(low_disk_note(Lang::En, None, Some(0)), None);
        assert_eq!(low_disk_note(Lang::Zh, Some(100 * mib), None), None);
        assert_eq!(low_disk_note(Lang::En, None, None), None);
        // Strictly less free space than positive need: concise bilingual warning without '!'.
        let zh = low_disk_note(Lang::Zh, Some(200 * mib), Some(50 * mib)).unwrap();
        assert!(zh.contains("50 MB") && zh.contains("200 MB"), "{zh}");
        assert!(!zh.contains(['！', '!']), "{zh}");
        let en = low_disk_note(Lang::En, Some(200 * mib), Some(50 * mib)).unwrap();
        assert!(en.contains("50 MB") && en.contains("200 MB"), "{en}");
        assert!(!en.contains('!'), "{en}");
    }

    #[test]
    fn cached_free_disk_reuses_value_within_ttl_per_directory() {
        let ctx = egui::Context::default();
        let dir_a = std::path::Path::new(r"C:\Downloads\A");
        seed_free_disk(&ctx, dir_a, 10.0, Some(1234));
        assert_eq!(cached_free_disk(&ctx, dir_a, 10.0), Some(1234));
        assert_eq!(cached_free_disk(&ctx, dir_a, 12.9), Some(1234));
    }

    #[test]
    fn new_dialog_shows_low_disk_warning_for_probe_or_plugin_files() {
        use crate::app::Options;
        let mib = 1024 * 1024;
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = App::new(
            &cc,
            Options {
                lang: Some("en".into()),
                play: Some(String::new()),
                ..Default::default()
            },
        );
        app.demo = false;
        app.connected = true;
        app.now = 5.0;
        let target_dir = app.default_dir();

        fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => {
                    for s in shapes {
                        collect_texts(s, out);
                    }
                }
                _ => {}
            }
        }

        let render_texts = |ctx: &egui::Context, app: &mut App| -> Vec<String> {
            let mut texts = Vec::new();
            for _ in 0..2 {
                texts.clear();
                let input = egui::RawInput {
                    time: Some(app.now),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        vec2(900.0, 640.0),
                    )),
                    ..Default::default()
                };
                let out = ctx.run_ui(input, |ui| app.new_dialog(ui.ctx()));
                for clipped in &out.shapes {
                    collect_texts(&clipped.shape, &mut texts);
                }
            }
            texts
        };

        let mut panel = NewPanel {
            links: "https://example.test/archive.iso".into(),
            connections: 8,
            ..Default::default()
        };
        panel.probe = Some(ProbeInfo {
            kind: TaskKind::Http,
            file_name: "archive.iso".into(),
            total: Some(500 * mib),
            resumable: true,
            content_type: None,
            etag: None,
            last_modified: None,
            variants: Vec::new(),
        });
        app.new_panel = Some(panel);

        // Low free space -> warning shown for single probed link.
        seed_free_disk(&ctx, &target_dir, 5.0, Some(120 * mib));
        let texts = render_texts(&ctx, &mut app);
        assert!(
            texts.iter().any(|t| t.contains("Not enough disk space")),
            "{texts:?}"
        );

        // Sufficient free space -> zero clutter.
        seed_free_disk(&ctx, &target_dir, 5.0, Some(500 * mib));
        let texts = render_texts(&ctx, &mut app);
        assert!(
            !texts.iter().any(|t| t.contains("Not enough disk space")),
            "{texts:?}"
        );

        // Picked plugin files total exceeding free space -> warning shown.
        let p = app.new_panel.as_mut().unwrap();
        p.probe = None;
        let resolved = sluice_core::Resolved {
            plugin: "demo".into(),
            name: "Bundle".into(),
            files: vec![
                sluice_core::ResolvedFile {
                    request: sluice_core::RequestSpec::new("https://example.test/a.bin"),
                    name: "a.bin".into(),
                    path: String::new(),
                    size: Some(300 * mib),
                },
                sluice_core::ResolvedFile {
                    request: sluice_core::RequestSpec::new("https://example.test/b.bin"),
                    name: "b.bin".into(),
                    path: String::new(),
                    size: Some(400 * mib),
                },
            ],
        };
        p.plugin.picked = vec![true, false];
        p.plugin.found = Some(resolved);
        seed_free_disk(&ctx, &target_dir, 5.0, Some(350 * mib));
        let texts = render_texts(&ctx, &mut app);
        assert!(
            !texts.iter().any(|t| t.contains("Not enough disk space")),
            "{texts:?}"
        );
        app.new_panel.as_mut().unwrap().plugin.picked = vec![true, true];
        let texts = render_texts(&ctx, &mut app);
        assert!(
            texts.iter().any(|t| t.contains("Not enough disk space")),
            "{texts:?}"
        );
    }
}
