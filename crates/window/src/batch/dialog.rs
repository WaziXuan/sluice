//! Batch dialog rendering and optional local directory scan.
use super::{DEFAULT_TEMPLATE, NAME_UNITS, Preview, Status, template_parts};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use crate::app::{FolderPick, NewPanel};
use crate::i18n::Lang;
use crate::widgets::{button, dialog, primary_button};
use eframe::egui::{self, ScrollArea, TextEdit};

#[derive(Default)]
pub(crate) struct Dialog {
    input: String,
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
    pub(crate) fn open() -> Self {
        Self {
            template: DEFAULT_TEMPLATE.into(),
            applied_template: DEFAULT_TEMPLATE.into(),
            ..Self::default()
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
    let response = dialog("batch-preview", ctx, 820.0, |ui| {
        ui.heading(lang.batch_add());
        ui.horizontal(|ui| {
            if button(ui, lang.act_choose()).clicked() {
                batch.folder.open(ctx, dir.clone(), lang.save_to());
            }
            ui.add(egui::Label::new(dir.to_string_lossy()).truncate());
        });
        let mut retarget = false;
        if batch.preview.is_none() {
            paste_input(ui, &mut batch.input, lang);
            let bounded = batch.input.len() <= 8 * 1024 * 1024
                && batch.input.lines().take(10_001).count() <= 10_000;
            if !bounded {
                ui.label(lang.batch_split_input());
            }
            if ui
                .add_enabled(
                    bounded && !batch.input.trim().is_empty(),
                    egui::Button::new(lang.batch_preview()),
                )
                .clicked()
            {
                batch.preview = Some(Preview::parse(&batch.input));
                retarget = true;
            }
        } else if button(ui, lang.batch_edit_links()).clicked() {
            batch.preview = None;
        }
        if batch.preview.is_some() && batch.directory.as_deref() != Some(dir.as_path()) {
            batch.scan(ctx, &dir);
            retarget = true;
        }
        if let Some(scan) = &batch.scan {
            match scan.try_recv() {
                Ok(result) => {
                    batch.scan_failed = result.is_none();
                    batch.existing = result.unwrap_or_default();
                    batch.scan = None;
                    retarget = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    batch.scan_failed = true;
                    batch.scan = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(preview) = &mut batch.preview {
            ui.label(lang.batch_name_template());
            retarget |= ui.text_edit_singleline(&mut batch.template).changed();
            if template_parts(&batch.template).is_none() {
                ui.label(lang.batch_template_invalid());
            }
            if batch.scan.is_some() {
                ui.label(lang.batch_scan());
            }
            if batch.scan_failed {
                ui.label(lang.batch_scan_invalid());
            }
            if batch_key(ui, egui::Key::P) {
                batch.problems = !batch.problems;
            }
            if batch_key(ui, egui::Key::A) {
                preview.select_all();
            }
            if batch_key(ui, egui::Key::C) {
                preview.cancel_selection();
            }
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut batch.problems, lang.batch_problems())
                    .on_hover_text("Alt+P");
                if button(ui, lang.batch_select_downloadable())
                    .on_hover_text("Alt+A")
                    .clicked()
                {
                    preview.select_all();
                }
                if button(ui, lang.batch_clear_selection())
                    .on_hover_text("Alt+C")
                    .clicked()
                {
                    preview.cancel_selection();
                }
            });
            let (edit, _) = show_rows(ui, lang, preview, batch.problems);
            if retarget || edit {
                Dialog::apply_names(
                    preview,
                    &dir,
                    &batch.template,
                    &mut batch.applied_template,
                    &batch.existing,
                );
            }
            let (size, unknown) = preview.summary();
            let size = crate::fmt::fmt_size(size);
            ui.label(
                lang.batch_summary()
                    .replace("{size}", &size)
                    .replace("{unknown}", &unknown.to_string()),
            );
        }
        ui.horizontal(|ui| {
            if batch.preview.is_some() {
                let count = batch.chosen().len();
                ui.add_enabled_ui(online && count > 0, |ui| {
                    let label = lang.batch_download().replace("{n}", &count.to_string());
                    if primary_button(ui, &label).clicked() {
                        go = Some(false);
                    }
                    if button(ui, lang.act_later()).clicked() {
                        go = Some(true);
                    }
                });
            }
            back = button(ui, lang.batch_back()).clicked();
        });
    });
    if back || response.should_close() {
        panel.batch = None;
        return None;
    }
    go
}

fn paste_input(ui: &mut egui::Ui, input: &mut String, lang: Lang) {
    let id = egui::Id::new("batch-paste");
    if ui.memory(|memory| memory.has_focus(id)) {
        ui.input_mut(|state| {
            state.events.retain(|event| {
                if let egui::Event::Paste(text) = event {
                    input.clear();
                    input.push_str(text);
                    false
                } else {
                    true
                }
            });
        });
    }
    ui.add(
        TextEdit::multiline(&mut input.as_str())
            .id(id)
            .desired_rows(5)
            .desired_width(f32::INFINITY)
            .hint_text(lang.batch_paste()),
    );
}

fn batch_key(ui: &egui::Ui, key: egui::Key) -> bool {
    ui.input_mut(|input| input.consume_key(egui::Modifiers::ALT, key))
}
fn show_rows(
    ui: &mut egui::Ui,
    lang: Lang,
    preview: &mut Preview,
    problems: bool,
) -> (bool, usize) {
    let visible: Vec<_> = preview
        .visible(problems)
        .map(|row| row.number - 1)
        .collect();
    let mut renamed = false;
    let visible_widgets = ScrollArea::vertical()
        .max_height(280.0)
        .show_rows(ui, 28.0, visible.len(), |ui, range| {
            let count = range.len();
            for &index in &visible[range] {
                let row = &mut preview.rows[index];
                ui.push_id(row.number, |ui| {
                    ui.horizontal(|ui| {
                        let width = ui.available_width();
                        ui.add_enabled(
                            row.downloadable(),
                            egui::Checkbox::without_text(&mut row.selected),
                        );
                        ui.add_sized([width * 0.17, 24.0], egui::Label::new(&row.name).truncate());
                        ui.add_sized([width * 0.13, 24.0], egui::Label::new(&row.host).truncate());
                        let target_id = ui.make_persistent_id("batch-target");
                        let editing = ui.memory(|m| m.has_focus(target_id));
                        let mut target = if editing {
                            row.manual.as_ref().unwrap_or(&row.target).clone()
                        } else {
                            row.target.clone()
                        };
                        let target_edit = TextEdit::singleline(&mut target)
                            .id(target_id)
                            .desired_width(width * 0.23)
                            .char_limit(NAME_UNITS);
                        if ui.add_enabled(row.source.is_some(), target_edit).changed() {
                            row.manual = Some(target);
                            renamed = true;
                        }
                        if ui
                            .add_enabled(
                                row.manual.is_some(),
                                egui::Button::new(lang.batch_reset()),
                            )
                            .clicked()
                        {
                            row.manual = None;
                            renamed = true;
                        }
                        let size = row.size.map_or_else(|| "—".into(), crate::fmt::fmt_size);
                        ui.label(size);
                        ui.label(if row.source.is_some() && row.target.is_empty() {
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
                        });
                    });
                });
            }
            count
        })
        .inner;
    (renamed, visible_widgets)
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
    fn batch_input_consumes_only_focused_paste_and_never_reads_clipboard() {
        let implementation = include_str!("dialog.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        for forbidden in ["arboard", "Clipboard::", "read_clipboard", "get_clipboard"] {
            assert!(!implementation.contains(forbidden));
        }
        let ctx = egui::Context::default();
        let mut panel = NewPanel {
            batch: Some(Dialog::open()),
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
        assert!(panel.batch.as_ref().unwrap().input.is_empty());
        let pasted = egui::RawInput {
            events: vec![egui::Event::Paste("http://127.0.0.1/file".into())],
            ..Default::default()
        };
        let _ = ctx.run_ui(pasted, |ui| {
            show(ui.ctx(), Lang::En, &mut panel, dir, true);
        });
        assert_eq!(panel.batch.as_ref().unwrap().input, "http://127.0.0.1/file");
    }
    #[test]
    fn dialog_formats_are_redacted_when_paste_contains_a_secret() {
        let batch = Dialog {
            input: "https://user:private-marker@127.0.0.1/a?q=private-marker".into(),
            ..Dialog::open()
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
            ..Dialog::open()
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
            ..Dialog::open()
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
