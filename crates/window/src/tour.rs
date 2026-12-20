//! `--shot <folder>`: pictures of the main screens with made-up data.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use sluice_core::TaskId;

use crate::app::{App, Mode, NewPanel, View};
use crate::model::Filter;

const MAIN: [&str; 12] = [
    "1-main-empty",
    "2-main-tasks",
    "3-main-failed",
    "4-new-download",
    "5-settings-1",
    "5-settings-2",
    "5-settings-3",
    "5-settings-4",
    "5-settings-5",
    "5-settings-6",
    "5-settings-7",
    "6-many-tasks",
];

pub struct Tour {
    dir: PathBuf,
    names: &'static [&'static str],
    step: usize,
    frames: u32,
    waiting: bool,
}

impl Tour {
    pub fn new(dir: PathBuf, mode: Mode) -> Self {
        Tour {
            dir,
            names: match mode {
                Mode::Main => &MAIN,
                Mode::Confirm(_) => &["confirm"],
                Mode::Progress(_) => &["progress"],
                Mode::Done(_) => &["done"],
            },
            step: 0,
            frames: 0,
            waiting: false,
        }
    }
}

impl App {
    /// Sets up each screen, gives it a few frames and takes the picture.
    pub fn tour_step(&mut self, ctx: &egui::Context) {
        let Some(mut t) = self.tour.take() else {
            return;
        };
        ctx.request_repaint();
        if t.waiting {
            let images: Vec<_> = ctx.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::Screenshot { image, .. } => Some(image.clone()),
                        _ => None,
                    })
                    .collect()
            });
            if let (Some(image), Some(shots)) = (images.first(), &self.shots) {
                shots.take(image);
                (t.waiting, t.frames, t.step) = (false, 0, t.step + 1);
            }
            self.tour = Some(t);
            return;
        }
        let Some(name) = t.names.get(t.step) else {
            if let Some(s) = &self.shots {
                s.wait_idle(Duration::from_secs(10));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        if t.frames == 0 && self.mode == Mode::Main {
            self.set_up_screen(t.step);
        }
        t.frames += 1;
        if t.frames >= 45 {
            if let Some(s) = &self.shots {
                let _ = s.arm(t.dir.join(format!("{name}.png")));
            }
            t.waiting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        self.tour = Some(t);
    }

    fn set_up_screen(&mut self, step: usize) {
        let dir = r"C:\Downloads";
        self.new_panel = None;
        match step {
            0 => self.replace_tasks(Vec::new()),
            1 => {
                self.replace_tasks(crate::demo::demo_tasks(dir));
                self.selection.select_only(TaskId(1001));
            }
            2 => {
                self.show(Filter::Failed);
                self.selection.select_only(TaskId(1008));
            }
            3 => {
                self.show(Filter::All);
                self.new_panel = Some(NewPanel {
                    links: "https://video.example.test/course/lecture-08/master.m3u8".into(),
                    probe_at: Some(0.0),
                    connections: 16,
                    ..Default::default()
                });
            }
            4..=8 => {
                self.open_settings();
                self.section = step - 4;
            }
            9 | 10 => {
                self.section = crate::update::SECTION;
                self.update = Some(crate::demo::demo_update(step == 10));
            }
            _ => {
                self.update = None;
                self.view = View::List;
                self.replace_tasks(crate::demo::demo_many(dir));
            }
        }
    }
}
