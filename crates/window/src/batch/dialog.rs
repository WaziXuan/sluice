//! Batch dialog rendering and optional local directory scan.
use super::{DEFAULT_TEMPLATE, NAME_UNITS, Preview, ProbeResult, Probes, Status, template_parts};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use crate::app::{FolderPick, NewPanel};
use crate::dialogs::{buttons, take_focus, title};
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

    /// The second step at once, for the pictures.
    pub(crate) fn preview_of(links: &str) -> Self {
        Self {
            preview: Some(Preview::parse(links)),
            ..Self::open(links)
        }
    }

    /// What would be added now: nothing while the names are still being worked out.
    pub(crate) fn chosen(&self) -> Vec<(String, Option<String>)> {
        let settled = self.scan.is_none() && self.template == self.applied_template;
        match &self.preview {
            Some(preview) if settled => preview.chosen(self.template != DEFAULT_TEMPLATE),
            _ => Vec::new(),
        }
    }

    /// The folder picked here, if any.
    pub(crate) fn dir(&self) -> Option<&Path> {
        self.picked_dir.as_deref()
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
) -> Option<bool> {
    let batch = panel.batch.as_mut()?;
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
    let width = if batch.preview.is_some() {
        760.0
    } else {
        520.0
    };
    let response = dialog("batch-preview", ctx, width, |ui| {
        title(ui, lang.batch_add());
        if batch.preview.is_none() {
            back = batch.links_ui(ui, lang, &dir);
        } else {
            go = batch.preview_ui(ui, lang, &dir, online);
        }
    });
    if back || response.should_close() {
        panel.batch = None;
        return None;
    }
    go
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
            wrap_label(ui, lang.batch_split_input(), 12.0, danger());
        }
        ui.add_space(8.0);
        self.folder_row(ui, lang, dir);
        ui.add_space(14.0);
        let mut back = false;
        buttons(ui, |ui| {
            let ready = bounded && !self.input.trim().is_empty();
            ui.add_enabled_ui(ready, |ui| {
                if primary_button(ui, lang.batch_preview()).clicked() {
                    self.preview = Some(Preview::parse(&self.input));
                    self.directory = None;
                    ui.ctx().request_repaint();
                }
            });
            back = button(ui, lang.batch_back()).clicked();
        });
        back
    }

    fn folder_row(&mut self, ui: &mut Ui, lang: Lang, dir: &Path) {
        form_row(ui, lang.save_to(), |ui| {
            buttons(ui, |ui| {
                if button(ui, lang.act_choose()).clicked() {
                    self.folder.open(ui.ctx(), dir.into(), lang.save_to());
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    one_line(ui, &dir.to_string_lossy(), 13.0, text());
                });
            });
        });
    }

    /// The second step: what the links are and what they will be called.
    fn preview_ui(&mut self, ui: &mut Ui, lang: Lang, dir: &Path, online: bool) -> Option<bool> {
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
            let edit = TextEdit::singleline(&mut self.template).desired_width(220.0);
            retarget |= field(ui, edit).changed();
            let (note, color) = if template_parts(&self.template).is_none() {
                (lang.batch_template_invalid(), danger())
            } else if self.scan_failed {
                (lang.batch_scan_invalid(), warning())
            } else if self.scan.is_some() {
                (lang.batch_scan(), text3())
            } else {
                (lang.batch_name_template(), text3())
            };
            ui.add_space(4.0);
            one_line(ui, note, 12.0, color);
        });
        if batch_key(ui, egui::Key::P) {
            self.problems = !self.problems;
        }
        let (mut all, mut none) = (batch_key(ui, egui::Key::A), batch_key(ui, egui::Key::C));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let problems = check(ui, lang.batch_problems(), self.problems);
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
        let sum = match preview.summary() {
            _ if !self.asked.is_empty() => lang.sizes_probing().to_string(),
            (0, 0) => String::new(),
            (size, 0) => lang.sizes_total(&crate::fmt::fmt_size(size)),
            (0, _) => lang.batch_unknown_size().to_string(),
            (size, unknown) => lang
                .batch_summary()
                .replace("{size}", &crate::fmt::fmt_size(size))
                .replace("{unknown}", &unknown.to_string()),
        };
        one_line(ui, &sum, 12.0, text3());
        ui.add_space(10.0);
        let mut go = None;
        buttons(ui, |ui| {
            let count = self.chosen().len();
            ui.add_enabled_ui(online && count > 0, |ui| {
                let label = lang.batch_download().replace("{n}", &count.to_string());
                if primary_button(ui, &label).clicked() {
                    go = Some(false);
                }
                if button(ui, lang.act_later()).clicked() {
                    go = Some(true);
                }
            });
            if button(ui, lang.batch_edit_links()).clicked() {
                self.preview = None;
                self.focus = true;
                self.forget_sizes();
            }
        });
        go
    }

    /// The links whose size is to be asked for now, a few at a time.
    pub(crate) fn wanted(&mut self) -> Vec<(usize, String)> {
        let Some(preview) = &self.preview else {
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
const COLUMNS: [f32; 3] = [150.0, 72.0, 96.0];
/// Width of the button that gives a row its own name back.
const UNDO: f32 = 36.0;

fn show_rows(ui: &mut Ui, lang: Lang, preview: &mut Preview, problems: bool) -> (bool, usize) {
    let visible: Vec<_> = preview
        .visible(problems)
        .map(|row| row.number - 1)
        .collect();
    let mut renamed = false;
    ui.spacing_mut().item_spacing.y = 0.0;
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

/// One link: whether to take it, its name to be, host, size and state.
fn show_row(ui: &mut Ui, lang: Lang, row: &mut super::Row) -> bool {
    let mut renamed = false;
    let size = vec2(ui.available_width(), ROW);
    let middle = Layout::left_to_right(Align::Center);
    ui.allocate_ui_with_layout(size, middle, |ui| {
        ui.set_min_height(ROW);
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.add_enabled_ui(row.downloadable(), |ui| {
            if check(ui, "", row.selected).clicked() {
                row.selected = !row.selected;
            }
        });
        let rest = COLUMNS.iter().sum::<f32>() + 10.0 * 4.0 + UNDO;
        let width = (ui.available_width() - rest - 10.0).max(120.0);
        if row.source.is_some() {
            let id = ui.make_persistent_id("batch-target");
            let editing = ui.memory(|m| m.has_focus(id));
            let mut target = match &row.manual {
                Some(name) if editing => name.clone(),
                _ => row.target.clone(),
            };
            let edit = TextEdit::singleline(&mut target)
                .id(id)
                .desired_width(width)
                .char_limit(NAME_UNITS);
            if quiet_field(ui, edit).changed() {
                row.manual = Some(target);
                renamed = true;
            }
        } else {
            cell(ui, width, Align::Min, "—", text3());
        }
        // Its place stays empty while there is nothing to take back.
        let undo = vec2(UNDO, 28.0);
        ui.allocate_ui_with_layout(undo, middle, |ui| {
            ui.set_min_size(undo);
            if row.manual.is_some() && icon_button(ui, I_REFRESH, lang.batch_reset()).clicked() {
                row.manual = None;
                renamed = true;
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
        let tone = if row.fine() { text3() } else { warning() };
        cell(ui, COLUMNS[0], Align::Min, &row.host, text2());
        cell(ui, COLUMNS[1], Align::Max, &size, text2());
        cell(ui, COLUMNS[2], Align::Min, state, tone);
    });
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
            show(ui.ctx(), Lang::En, &mut panel, dir, true);
        });
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("batch-paste")));
        let typed = egui::RawInput {
            events: vec![egui::Event::Text("typed".into())],
            ..Default::default()
        };
        let _ = ctx.run_ui(typed, |ui| {
            show(ui.ctx(), Lang::En, &mut panel, dir, true);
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
            show(ui.ctx(), Lang::En, &mut panel, dir, true);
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
                show(ui.ctx(), Lang::En, &mut panel, dir, true);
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
}
