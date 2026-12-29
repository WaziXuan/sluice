//! Batch dialog rendering and optional local directory scan.
use super::{DEFAULT_TEMPLATE, NAME_UNITS, Preview, ProbeResult, Probes, Status, template_parts};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use crate::app::{FolderPick, NewPanel};
use crate::dialogs::{add_note, buttons, folder, hold_still, leaves, take_focus, title};
use crate::i18n::Lang;
use crate::theme::*;
use crate::widgets::*;
use eframe::egui::{self, Align, Id, Layout, ScrollArea, TextEdit, Ui, vec2};

#[derive(Default)]
pub(crate) struct Dialog {
    input: String,
    focus: bool,
    probes: Option<Probes>,
    /// Requests for a size on their way, and the row each is for.
    asked: HashMap<u64, usize>,
    preview: Option<Preview>,
    /// The links are being changed; the preview stays for the case that they are not.
    editing: bool,
    /// What the preview was made from.
    read: String,
    template: String,
    applied_template: String,
    problems: bool,
    scan: Option<Receiver<Option<Vec<String>>>>,
    directory: Option<PathBuf>,
    picked_dir: Option<PathBuf>,
    folder: FolderPick,
    existing: Vec<String>,
    scan_failed: bool,
}

impl fmt::Debug for Dialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dialog")
            .field("preview", &self.preview)
            .finish_non_exhaustive()
    }
}

impl Dialog {
    /// `links`: what is in the link field already.
    pub(crate) fn open(links: &str) -> Self {
        Self {
            input: links.trim().into(),
            focus: true,
            template: DEFAULT_TEMPLATE.into(),
            applied_template: DEFAULT_TEMPLATE.into(),
            ..Self::default()
        }
    }

    /// The second step at once.
    pub(crate) fn preview_of(links: &str) -> Self {
        Self {
            preview: Some(Preview::parse(links)),
            read: links.trim().into(),
            ..Self::open(links)
        }
    }

    /// Whether the second step is shown.
    fn reviewing(&self) -> bool {
        self.preview.is_some() && !self.editing
    }

    /// To the second step. What was chosen and named there is kept while the links are
    /// still the same.
    fn review(&mut self) {
        self.editing = false;
        if self.preview.is_none() || self.read != self.input.trim() {
            self.forget_sizes();
            self.probes = None;
            self.read = self.input.trim().into();
            self.preview = Some(Preview::parse(&self.input));
            self.directory = None;
        }
    }

    /// What would be added now: nothing while the names are still being worked out.
    pub(crate) fn chosen(&self) -> Vec<(usize, String, Option<String>)> {
        let settled = self.scan.is_none() && self.template == self.applied_template;
        match &self.preview {
            Some(preview) if settled && !self.editing => {
                preview.chosen(self.template != DEFAULT_TEMPLATE)
            }
            _ => Vec::new(),
        }
    }

    /// These rows are on the list of downloads now; the links that are left stay.
    pub(crate) fn drop_rows(&mut self, numbers: &std::collections::BTreeSet<usize>) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        preview.drop_rows(numbers);
        // One row for each line that is not empty.
        let lines = self.read.lines().filter(|l| !l.trim().is_empty());
        let left = lines
            .enumerate()
            .filter(|(i, _)| !numbers.contains(&(i + 1)));
        self.read = left.map(|(_, line)| line).collect::<Vec<_>>().join("\n");
        self.input.clone_from(&self.read);
        self.asked.clear();
        self.probes = None;
    }

    /// The folder picked here, if any.
    pub(crate) fn dir(&self) -> Option<&Path> {
        self.picked_dir.as_deref()
    }

    /// Appends deduplicated links dropped into an already-open batch dialog.
    pub(crate) fn append_links(&mut self, links: &[String]) {
        if links.is_empty() {
            return;
        }
        let was_reviewing = self.reviewing();
        let existing: std::collections::HashSet<String> = self
            .input
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let added: Vec<&str> = links
            .iter()
            .map(String::as_str)
            .filter(|u| !existing.contains(*u))
            .collect();
        if added.is_empty() {
            return;
        }
        if self.input.trim().is_empty() {
            self.input = added.join("\n");
        } else {
            if !self.input.ends_with('\n') {
                self.input.push('\n');
            }
            self.input.push_str(&added.join("\n"));
        }
        if was_reviewing {
            self.review();
        } else {
            self.focus = true;
        }
    }

    fn apply_names(
        preview: &mut Preview,
        dir: &Path,
        template: &str,
        applied: &mut String,
        existing: &[String],
    ) {
        if preview.retarget_in(dir, template, existing) {
            applied.clear();
            applied.push_str(template);
        } else {
            preview.retarget_in(dir, applied, existing);
        }
    }

    fn scan(&mut self, ctx: &egui::Context, dir: &Path) {
        self.directory = Some(dir.into());
        self.existing.clear();
        self.scan_failed = false;
        let (send, recv) = mpsc::channel();
        self.scan = Some(recv);
        let ctx = ctx.clone();
        let dir = dir.to_path_buf();
        std::thread::spawn(move || {
            let result = match std::fs::read_dir(dir) {
                Ok(entries) => entries
                    .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
                    .collect::<Result<Vec<_>, _>>()
                    .ok(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
                Err(_) => None,
            };
            let _ = send.send(result);
            ctx.request_repaint();
        });
    }
}

/// Returns whether to add the chosen links, `true` for "download later".
pub(crate) fn show(
    ctx: &egui::Context,
    lang: Lang,
    panel: &mut NewPanel,
    default_dir: &Path,
    online: bool,
    now: f64,
) -> Option<bool> {
    let free = panel.adding.is_none();
    // Taken out for this frame: the note above the buttons needs the rest of the panel.
    let mut batch = panel.batch.take()?;
    let go = show_batch(ctx, lang, panel, &mut batch, default_dir, (online, now));
    if let Some(go) = go {
        panel.batch = Some(batch);
        return go.filter(|_| free);
    }
    None
}

/// `None` when the batch dialog was left for the one it came from.
fn show_batch(
    ctx: &egui::Context,
    lang: Lang,
    panel: &mut NewPanel,
    batch: &mut Dialog,
    default_dir: &Path,
    (online, now): (bool, f64),
) -> Option<Option<bool>> {
    let free = panel.adding.is_none();
    if let Some(folder) = batch.folder.poll() {
        batch.picked_dir = Some(folder);
    }
    let dir = batch
        .picked_dir
        .as_deref()
        .or(panel.dir.as_deref())
        .unwrap_or(default_dir)
        .to_owned();
    let (mut back, mut go) = (false, None);
    let reviewing = batch.reviewing();
    let (id, width) = if reviewing {
        ("batch-preview", 760.0)
    } else {
        ("batch-links", 520.0)
    };
    let shown = dialog(id, ctx, width, |ui| {
        title(ui, lang.batch_add());
        if reviewing {
            hold_still(ui, now, panel.adding.as_ref());
            ui.add_enabled_ui(free, |ui| {
                go = batch.preview_ui(ui, lang, &dir, online, |ui| add_note(ui, lang, now, panel));
            });
        } else {
            back = batch.links_ui(ui, lang, &dir);
        }
    });
    if free && (back || leaves(&shown, !batch.input.trim().is_empty())) {
        if reviewing {
            (batch.editing, batch.focus) = (true, true);
            panel.failed = None;
        } else {
            // The links go along to where the user came from.
            let links = std::mem::take(&mut batch.input);
            let dir = batch.picked_dir.take();
            if links.trim() != panel.links.trim() {
                panel.links = links.trim().into();
                panel.link_changed();
                panel.probe_at = Some(0.0);
            }
            panel.dir = dir.or(panel.dir.take());
            panel.focus = true;
            ctx.request_repaint();
            return None;
        }
        ctx.request_repaint();
        return Some(None);
    }
    Some(go)
}

impl Dialog {
    /// The first step: the links. Returns whether to go back.
    fn links_ui(&mut self, ui: &mut Ui, lang: Lang, dir: &Path) -> bool {
        ScrollArea::vertical()
            .id_salt("batch-links")
            .max_height(260.0)
            .show(ui, |ui| {
                let edit = TextEdit::multiline(&mut self.input)
                    .id(Id::new("batch-paste"))
                    .desired_rows(8)
                    .desired_width(f32::INFINITY)
                    .hint_text(txt(lang.batch_paste(), 13.0, text3()));
                take_focus(&mut self.focus, &field(ui, edit));
            });
        let bounded = self.input.len() <= 8 * 1024 * 1024
            && self.input.lines().take(10_001).count() <= 10_000;
        if !bounded {
            say(ui, Tone::Red, lang.batch_split_input());
        } else if self.input.trim().is_empty() {
            wrap_label(ui, lang.link_kinds(), 12.0, text3());
        } else {
            let n = self.input.lines().filter(|l| !l.trim().is_empty()).count();
            wrap_label(ui, &lang.lines(n), 12.0, text3());
        }
        ui.add_space(8.0);
        self.folder_row(ui, lang, dir);
        ui.add_space(16.0);
        let mut back = false;
        buttons(ui, |ui| {
            let ready = bounded && !self.input.trim().is_empty();
            let cmd_enter = ready
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
            let mut preview_clicked = cmd_enter;
            ui.add_enabled_ui(ready, |ui| {
                preview_clicked |= primary_button(ui, lang.batch_preview()).clicked();
            });
            if preview_clicked {
                self.review();
                ui.ctx().request_repaint();
            }
            back = button(ui, lang.batch_back()).clicked();
        });
        back
    }

    fn folder_row(&mut self, ui: &mut Ui, lang: Lang, dir: &Path) {
        form_row(ui, lang.save_to(), |ui| {
            if folder(ui, lang, &dir.to_string_lossy()) {
                self.folder.open(ui.ctx(), dir.into(), lang.save_to());
            }
        });
    }

    /// The second step: what the links are and what they will be called.
    fn preview_ui(
        &mut self,
        ui: &mut Ui,
        lang: Lang,
        dir: &Path,
        online: bool,
        note: impl FnOnce(&mut Ui),
    ) -> Option<bool> {
        let idle_focus = ui.ctx().memory(|m| m.focused()).is_none();
        let mut retarget = false;
        if self.directory.as_deref() != Some(dir) {
            self.scan(ui.ctx(), dir);
            retarget = true;
        }
        if let Some(scan) = &self.scan {
            match scan.try_recv() {
                Ok(result) => {
                    self.scan_failed = result.is_none();
                    self.existing = result.unwrap_or_default();
                    self.scan = None;
                    retarget = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.scan_failed = true;
                    self.scan = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        self.folder_row(ui, lang, dir);
        form_row(ui, lang.file_name(), |ui| {
            let edit = TextEdit::singleline(&mut self.template)
                .id(Id::new("batch-template"))
                .desired_width(220.0);
            retarget |= field(ui, edit).changed();
            let (note, tone) = if template_parts(&self.template).is_none() {
                (lang.batch_template_invalid(), Tone::Red)
            } else if self.scan_failed {
                (lang.batch_scan_invalid(), Tone::Yellow)
            } else if self.scan.is_some() {
                (lang.batch_scan(), Tone::Gray)
            } else {
                (lang.batch_name_template(), Tone::Gray)
            };
            ui.add_space(4.0);
            say(ui, tone, note);
        });
        if batch_key(ui, egui::Key::P) {
            self.problems = !self.problems;
        }
        let (mut all, mut none) = (batch_key(ui, egui::Key::A), batch_key(ui, egui::Key::C));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let n = self.preview.as_ref().map_or(0, |p| p.visible(true).count());
            let label = match n {
                0 => lang.batch_problems().to_string(),
                n => format!("{} ({n})", lang.batch_problems()),
            };
            let problems = check(ui, &label, self.problems);
            if problems.on_hover_text("Alt+P").clicked() {
                self.problems = !self.problems;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clear = quiet_button(ui, lang.batch_clear_selection());
                none |= clear.on_hover_text("Alt+C").clicked();
                let select = quiet_button(ui, lang.batch_select_downloadable());
                all |= select.on_hover_text("Alt+A").clicked();
            });
        });
        let Some(preview) = &mut self.preview else {
            return None;
        };
        if all {
            preview.select_all();
        }
        if none {
            preview.cancel_selection();
        }
        let (edit, _) = show_rows(ui, lang, preview, self.problems);
        if retarget || edit {
            Self::apply_names(
                preview,
                dir,
                &self.template,
                &mut self.applied_template,
                &self.existing,
            );
        }
        ui.add_space(6.0);
        let left = self.probes.as_ref().map_or(0, |p| {
            // Without the service nothing is on its way.
            if online {
                p.pending.len() + p.active.len()
            } else {
                0
            }
        });
        ui.horizontal(|ui| {
            ui.set_min_height(16.0);
            let sum = match preview.summary() {
                (_, 0) if preview.chosen(false).is_empty() => String::new(),
                (size, 0) => lang.sizes_total(&crate::fmt::fmt_size(size)),
                (0, _) if left > 0 => String::new(),
                (0, _) => lang.batch_unknown_size().to_string(),
                (size, unknown) => lang
                    .batch_summary()
                    .replace("{size}", &crate::fmt::fmt_size(size))
                    .replace("{unknown}", &unknown.to_string()),
            };
            if left > 0 {
                busy_mark(ui);
                let words = lang.sizes_left(left);
                ui.label(tabular(ui.painter(), &words, plain(12.0), text3()));
            } else {
                ui.label(txt(sum, 12.0, text3()));
            }
        });
        note(ui);
        ui.add_space(10.0);
        let mut go = None;
        buttons(ui, |ui| {
            let count = self.chosen().len();
            let ready = online && count > 0;
            let submit_key = ready
                && !egui::Popup::is_any_open(ui.ctx())
                && ui.input_mut(|i| {
                    i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)
                        || (idle_focus && i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                });
            if submit_key {
                go = Some(false);
            }
            ui.add_enabled_ui(ready, |ui| {
                let label = match count {
                    0 => lang.act_download().to_string(),
                    n => lang.download_many(n),
                };
                if primary_button(ui, &label).clicked() {
                    go = Some(false);
                }
                if button(ui, lang.act_later()).clicked() {
                    go = Some(true);
                }
            });
            if button(ui, lang.batch_edit_links()).clicked() {
                (self.editing, self.focus) = (true, true);
            }
        });
        go
    }

    /// The links whose size is to be asked for now, a few at a time.
    pub(crate) fn wanted(&mut self) -> Vec<(usize, String)> {
        let Some(preview) = self.preview.as_ref().filter(|_| !self.editing) else {
            return Vec::new();
        };
        let probes = self
            .probes
            .get_or_insert_with(|| Probes::new(&preview.rows, 4));
        let link = |n: usize| Some((n, preview.rows.get(n - 1)?.source()?.to_string()));
        probes.take_ready().into_iter().filter_map(link).collect()
    }

    /// Row `number` was asked about with request `seq`.
    pub(crate) fn asked(&mut self, seq: u64, number: usize) {
        self.asked.insert(seq, number);
    }

    /// The answer to `seq`, if it was a question of this dialog.
    pub(crate) fn on_size(&mut self, seq: u64, result: ProbeResult) -> bool {
        let Some(number) = self.asked.remove(&seq) else {
            return false;
        };
        if let (Some(probes), Some(preview)) = (&mut self.probes, &mut self.preview) {
            probes.finish(preview, number, result);
        }
        true
    }

    /// Answers to what was asked will not come, or do not matter any more.
    pub(crate) fn forget_sizes(&mut self) {
        self.asked.clear();
        match &mut self.probes {
            // Kept, so that they are not all asked again.
            Some(probes) if self.preview.is_some() => probes.cancel(),
            _ => self.probes = None,
        }
    }
}

fn batch_key(ui: &egui::Ui, key: egui::Key) -> bool {
    ui.input_mut(|input| input.consume_key(egui::Modifiers::ALT, key))
}
/// Height of a row, and the width of its host, size and state.
const ROW: f32 = 36.0;
const COLUMNS: [f32; 3] = [140.0, 72.0, 124.0];
/// Width of the button that gives a row its own name back.
const UNDO: f32 = 36.0;

fn show_rows(ui: &mut Ui, lang: Lang, preview: &mut Preview, problems: bool) -> (bool, usize) {
    let visible: Vec<_> = preview
        .visible(problems)
        .map(|row| row.number - 1)
        .collect();
    let mut renamed = false;
    ui.spacing_mut().item_spacing.y = 0.0;
    head(ui, lang);
    if visible.is_empty() {
        // As high as a few rows, so that the dialog does not jump.
        let room = vec2(ui.available_width(), ROW * 3.0);
        let (r, _) = ui.allocate_exact_size(room, egui::Sense::hover());
        let (at, font) = (r.center(), plain(13.0));
        let p = ui.painter();
        p.text(
            at,
            egui::Align2::CENTER_CENTER,
            lang.no_problems(),
            font,
            text3(),
        );
        ui.spacing_mut().item_spacing.y = 6.0;
        return (false, 0);
    }
    let visible_widgets = ScrollArea::vertical()
        .max_height(ROW * 7.5)
        .min_scrolled_height(120.0)
        .show_rows(ui, ROW, visible.len(), |ui, range| {
            let count = range.len();
            for &index in &visible[range] {
                let row = &mut preview.rows[index];
                ui.push_id(row.number, |ui| renamed |= show_row(ui, lang, row));
            }
            count
        })
        .inner;
    ui.spacing_mut().item_spacing.y = 6.0;
    (renamed, visible_widgets)
}

/// The names of the columns, where `show_row` puts them.
fn head(ui: &mut Ui, lang: Lang) {
    let size = vec2(ui.available_width(), 24.0);
    let (r, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let y = r.center().y;
    let state = r.right() - 10.0 - COLUMNS[2];
    let size = state - 10.0;
    let host = size - COLUMNS[1] - 10.0 - COLUMNS[0];
    let (left, right) = (egui::Align2::LEFT_CENTER, egui::Align2::RIGHT_CENTER);
    let p = ui.painter();
    for (x, align, words) in [
        (r.left() + 44.0, left, lang.col_name()),
        (host, left, lang.t("网站", "Site")),
        (size, right, lang.col_size()),
        (state, left, lang.t("状态", "Status")),
    ] {
        p.text(egui::pos2(x, y), align, words, plain(12.0), text3());
    }
    p.hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, border()));
}

/// One link: whether to take it, its name to be, host, size and state.
fn show_row(ui: &mut Ui, lang: Lang, row: &mut super::Row) -> bool {
    let mut renamed = false;
    let size = vec2(ui.available_width(), ROW);
    let middle = Layout::left_to_right(Align::Center);
    let bg_idx = ui.painter().add(egui::Shape::Noop);
    let mut row_focused = false;
    let out = ui.allocate_ui_with_layout(size, middle, |ui| {
        ui.set_min_height(ROW);
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.add_enabled_ui(row.downloadable(), |ui| {
            let check = check(ui, "", row.selected);
            row_focused |= check.has_focus();
            if check.clicked() {
                row.selected = !row.selected;
            }
        });
        let rest = COLUMNS.iter().sum::<f32>() + 10.0 * 4.0 + UNDO;
        let width = (ui.available_width() - rest - 10.0).max(120.0);
        if row.source.is_some() {
            let id = ui.make_persistent_id("batch-target");
            let editing = ui.memory(|m| m.has_focus(id));
            row_focused |= editing;
            let mut target = match &row.manual {
                Some(name) if editing => name.clone(),
                _ => row.target.clone(),
            };
            let edit = TextEdit::singleline(&mut target)
                .id(id)
                .desired_width(width)
                .char_limit(NAME_UNITS);
            let edit = quiet_field(ui, edit);
            // The field shows only its beginning.
            let long = row.target.chars().count() > 32 && !editing;
            let edit = if long {
                edit.on_hover_text(&row.target)
            } else {
                edit
            };
            if edit.changed() {
                row.manual = Some(target);
                renamed = true;
            }
        } else {
            ui.allocate_ui_with_layout(vec2(width, ROW), middle, |ui| {
                ui.set_min_width(width);
                ui.add_space(10.0);
                one_line(ui, &lang.nth_link(row.number), 13.0, text3());
            });
        }
        // Its place stays empty while there is nothing to take back.
        let undo = vec2(UNDO, 28.0);
        ui.allocate_ui_with_layout(undo, middle, |ui| {
            ui.set_min_size(undo);
            if row.manual.is_some() {
                let btn = icon_button(ui, I_REFRESH, lang.batch_reset());
                row_focused |= btn.has_focus();
                if btn.clicked() {
                    row.manual = None;
                    renamed = true;
                }
            }
        });
        let size = row.size.map_or_else(|| "—".into(), crate::fmt::fmt_size);
        let state = if row.source.is_some() && row.target.is_empty() {
            lang.batch_path_too_long()
        } else {
            match row.status {
                Status::Invalid => lang.batch_invalid_link(),
                Status::Duplicate => lang.batch_duplicate(),
                Status::NeedsLogin => lang.batch_needs_login(),
                Status::UnknownSize => lang.batch_unknown_size(),
                Status::ProbeFailed => lang.batch_probe_failed(),
                Status::Ready => lang.batch_ready(),
            }
        };
        cell(ui, COLUMNS[0], Align::Min, &row.host, text2());
        cell(ui, COLUMNS[1], Align::Max, &size, text2());
        ui.allocate_ui_with_layout(vec2(COLUMNS[2], ROW), middle, |ui| {
            ui.set_min_width(COLUMNS[2]);
            ui.spacing_mut().item_spacing.x = 6.0;
            let fine = row.fine();
            if !fine {
                ui.label(ico(I_WARN, 14.0, warning()));
            }
            one_line(ui, state, 12.0, if fine { text3() } else { text2() });
        });
    });
    let hovered =
        !egui::Popup::is_any_open(ui.ctx()) && ui.rect_contains_pointer(out.response.rect);
    if ui.is_enabled() && (row_focused || hovered) {
        ui.painter().set(
            bg_idx,
            egui::Shape::rect_filled(out.response.rect, 6.0, hover()),
        );
    }
    renamed
}

fn cell(ui: &mut Ui, width: f32, align: Align, text: &str, color: egui::Color32) {
    let layout = match align {
        Align::Max => Layout::right_to_left(Align::Center),
        _ => Layout::left_to_right(Align::Center),
    };
    ui.allocate_ui_with_layout(vec2(width, ROW), layout, |ui| {
        ui.set_min_width(width);
        one_line(ui, text, 12.0, color);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousand_row_frame_only_builds_visible_widgets_in_both_palettes() {
        let input: String = (0..1000)
            .map(|n| format!("http://127.0.0.1/file-{n}.txt\n"))
            .collect();
        let mut preview = Preview::parse(&input);
        for dark in [false, true] {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            ctx.set_visuals(if dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            });

            let out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let bg = ui.visuals().widgets.inactive.bg_fill;
                let selection = ui.visuals().selection.bg_fill;
                assert_eq!(ui.visuals().dark_mode, dark);
                let (_, visible_widgets) = show_rows(ui, Lang::En, &mut preview, false);
                assert!((1..=16).contains(&visible_widgets));
                assert_eq!(ui.visuals().widgets.inactive.bg_fill, bg);
                assert_eq!(ui.visuals().selection.bg_fill, selection);
            });
            assert!(out.shapes.len() > 30 && out.shapes.len() < 300);
        }
    }

    #[test]
    fn batch_input_is_edited_like_any_text_and_never_reads_clipboard() {
        let implementation = include_str!("dialog.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        for forbidden in ["arboard", "Clipboard::", "read_clipboard", "get_clipboard"] {
            assert!(!implementation.contains(forbidden));
        }
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut panel = NewPanel {
            batch: Some(Dialog::open("")),
            ..NewPanel::default()
        };
        let dir = Path::new("chosen");
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
        });
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("batch-paste")));
        let typed = egui::RawInput {
            events: vec![egui::Event::Text("typed".into())],
            ..Default::default()
        };
        let _ = ctx.run_ui(typed, |ui| {
            show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
        });
        assert_eq!(panel.batch.as_ref().unwrap().input, "typed");
        // A paste goes to the cursor and leaves the rest.
        let home = egui::Event::Key {
            key: egui::Key::Home,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let pasted = egui::RawInput {
            events: vec![home, egui::Event::Paste("http://127.0.0.1/file\n".into())],
            ..Default::default()
        };
        let _ = ctx.run_ui(pasted, |ui| {
            show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
        });
        let input = &panel.batch.as_ref().unwrap().input;
        assert_eq!(input, "http://127.0.0.1/file\ntyped");
    }

    #[test]
    fn sizes_are_asked_for_a_few_at_a_time() {
        let links: String = (1..=6).map(|n| format!("http://127.0.0.1/{n}\n")).collect();
        let mut batch = Dialog::open("");
        assert!(batch.wanted().is_empty(), "nothing before the preview");
        batch.preview = Some(Preview::parse(&links));
        let first = batch.wanted();
        assert_eq!(first.len(), 4);
        assert_eq!(first[0], (1, "http://127.0.0.1/1".into()));
        for (n, _) in first {
            batch.asked(10 + n as u64, n);
        }
        assert!(!batch.on_size(1, ProbeResult::Size(1)), "not ours");
        assert!(batch.on_size(11, ProbeResult::Size(500)));
        assert!(batch.on_size(12, ProbeResult::Failed));
        assert_eq!(batch.wanted().len(), 2);
        let preview = batch.preview.as_ref().unwrap();
        assert_eq!(preview.summary(), (500, 5));
        // One that did not answer may still be tried.
        assert_eq!(batch.chosen().len(), 6);
        batch.forget_sizes();
        assert!(!batch.on_size(13, ProbeResult::Size(1)));
        assert!(batch.wanted().is_empty());
    }
    #[test]
    fn esc_goes_one_step_back_and_loses_nothing() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut panel = NewPanel {
            batch: Some(Dialog::preview_of("http://127.0.0.1/a\nhttp://127.0.0.1/b")),
            ..NewPanel::default()
        };
        let dir = Path::new("chosen");
        let esc = |panel: &mut NewPanel| {
            let key = egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            for events in [vec![], vec![key]] {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    show(ui.ctx(), Lang::En, panel, dir, true, 0.0);
                });
            }
        };
        let batch = panel.batch.as_mut().unwrap();
        batch.preview.as_mut().unwrap().rows[1].selected = false;
        esc(&mut panel);
        let batch = panel.batch.as_mut().unwrap();
        assert!(batch.editing && batch.chosen().is_empty());
        batch.review();
        assert!(!batch.preview.as_ref().unwrap().rows[1].selected, "kept");
        batch.editing = true;
        batch.input += "\nhttp://127.0.0.1/c";
        batch.review();
        assert_eq!(batch.preview.as_ref().unwrap().rows.len(), 3);
        batch.editing = true;
        esc(&mut panel);
        assert!(panel.batch.is_none());
        assert_eq!(panel.links.lines().count(), 3);
        assert!(panel.probe_at.is_some());
    }
    #[test]
    fn dialog_formats_are_redacted_when_paste_contains_a_secret() {
        let batch = Dialog {
            input: "https://user:private-marker@127.0.0.1/a?q=private-marker".into(),
            ..Dialog::open("")
        };
        for text in [format!("{batch:?}"), format!("{batch}")] {
            assert!(!text.contains("private-marker") && !text.contains("https://"));
        }
    }
    #[test]
    fn keyboard_handles_filter_select_and_cancel() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut preview = Preview::parse("http://127.0.0.1/file\ninvalid");
        preview.cancel_selection();
        let batch = Dialog {
            preview: Some(preview),
            directory: Some("chosen".into()),
            ..Dialog::open("")
        };
        let mut panel = NewPanel {
            batch: Some(batch),
            ..NewPanel::default()
        };
        let dir = Path::new("chosen");
        for key in [egui::Key::P, egui::Key::A, egui::Key::C] {
            let input = egui::RawInput {
                modifiers: egui::Modifiers::ALT,
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::ALT,
                }],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
            });
            let batch = panel.batch.as_ref().unwrap();
            assert!(batch.problems);
            assert_eq!(
                batch.preview.as_ref().unwrap().summary().1,
                usize::from(key == egui::Key::A)
            );
        }
    }
    #[test]
    fn nothing_is_added_before_the_names_are_settled() {
        let mut batch = Dialog {
            preview: Some(Preview::parse("http://127.0.0.1/a.pdf")),
            ..Dialog::open("")
        };
        assert_eq!(batch.chosen().len(), 1);
        batch.template = "{bad}".into();
        assert!(batch.chosen().is_empty());
        batch.template = DEFAULT_TEMPLATE.into();
        let (_send, recv) = mpsc::channel();
        batch.scan = Some(recv);
        assert!(batch.chosen().is_empty());
    }
    #[test]
    fn invalid_template_keeps_last_valid_rule_on_directory_change() {
        let mut preview = Preview::parse("https://127.0.0.1/file.pdf");
        let mut applied = DEFAULT_TEMPLATE.to_owned();
        Dialog::apply_names(
            &mut preview,
            Path::new("chosen"),
            "Lesson-{index}.{ext}",
            &mut applied,
            &[],
        );
        Dialog::apply_names(
            &mut preview,
            Path::new("chosen"),
            "{bad}",
            &mut applied,
            &["Lesson-01.pdf.part".into()],
        );
        assert_eq!(preview.rows[0].target, "Lesson-01 (2).pdf");
    }

    #[test]
    fn ctrl_enter_previews_and_enter_submits_settled_batch() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut panel = NewPanel {
            batch: Some(Dialog::open(
                "http://127.0.0.1/a.pdf\nhttp://127.0.0.1/b.pdf",
            )),
            ..NewPanel::default()
        };
        let dir = Path::new("chosen");
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
        });
        let ctrl_enter = egui::RawInput {
            modifiers: egui::Modifiers::COMMAND,
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
            ..Default::default()
        };
        let mut out = None;
        let _ = ctx.run_ui(ctrl_enter, |ui| {
            out = show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
        });
        assert_eq!(out, None);
        assert!(panel.batch.as_ref().unwrap().reviewing());

        // settle directory scan for "chosen"
        panel.batch.as_mut().unwrap().scan = None;
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            out = show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
        });
        // Unfocused Enter in preview triggers the primary Download action.
        let enter = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run_ui(enter, |ui| {
            out = show(ui.ctx(), Lang::En, &mut panel, dir, true, 0.0);
        });
        assert_eq!(out, Some(false));
    }
}
