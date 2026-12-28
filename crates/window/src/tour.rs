//! `--shot <folder>`: pictures of the main screens with made-up data.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use sluice_core::TaskId;
use sluice_core::protocol::{Startup, Surroundings};

use crate::app::{Act, App, Mode, NewPanel, View};
use crate::model::Filter;

const MAIN: [&str; 31] = [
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
    "7-new-empty",
    "7-new-several",
    "7-new-wrong",
    "7-new-options",
    "7-new-found",
    "7-batch-links",
    "7-batch-preview",
    "8-replace-link",
    "8-delete",
    "9-plugins-discover",
    "9-plugins-installed",
    "9-plugins-mcp",
    "9-plugins-rule",
    "9-plugins-add",
    "9-plugins-review",
    "9-settings-lacking-browser",
    "9-settings-lacking-finish",
    "9-settings-lacking-general",
    "9-settings-wrong-proxy",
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
                Mode::AfterAll => &["after-all"],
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
                s.wait_idle(Duration::from_secs(60));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        if t.frames == 0 && self.mode == Mode::Main {
            self.set_up_screen(t.step, ctx);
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

    fn set_up_screen(&mut self, step: usize, ctx: &egui::Context) {
        let dir = r"C:\Downloads";
        self.new_panel = None;
        (self.relink, self.confirm_delete) = (None, None);
        match step {
            0 => {
                self.replace_tasks(Vec::new());
                if let Some(around) = &mut self.around {
                    around.extension = false;
                }
            }
            1 => {
                if let Some(around) = &mut self.around {
                    around.extension = true;
                }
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
            11 => {
                self.update = None;
                self.view = View::List;
                self.replace_tasks(crate::demo::demo_many(dir));
            }
            12..=18 => self.set_up_new(step - 12),
            19 => self.act(ctx, Act::Relink(TaskId(1008))),
            20 => self.confirm_delete = Some(vec![TaskId(1006)]),
            21..=26 => {
                self.open_plugins();
                self.plugins.set_up_screen(step - 21);
            }
            27..=29 => {
                self.open_settings();
                self.around = Some(Surroundings {
                    startup: Startup::Blocked,
                    ..Default::default()
                });
                self.section = [1, 3, 4][step - 27];
            }
            _ => {
                self.open_settings();
                self.section = crate::settings::NETWORK;
                let url = String::new();
                self.form.draft.proxy = sluice_core::ProxySetting::Manual { url };
                self.form.proxy.address = "127.0.0.1".into();
            }
        }
    }

    fn set_up_new(&mut self, step: usize) {
        self.replace_tasks(crate::demo::demo_tasks(r"C:\Downloads"));
        let long = "https://cdn.example.test/releases/2026/a-rather-long-name-of-a-file-that-does-not-fit-on-one-line-of-the-field-1080p.tar.zst";
        let several = format!(
            "https://files.example.test/slides/week-01.pdf\n{long}\nhttps://files.example.test/slides/week-02.pdf\nhttps://files.example.test/slides/week-02.pdf\nwww.example.test/no-scheme\nhttps://me@private.example.test/report.docx"
        );
        self.open_new(match step {
            1 => "https://files.example.test/a.zip https://files.example.test/b.zip",
            2 => "files.example.test/a.zip",
            3 => long,
            4 => "https://share.example.test/s/lectures",
            _ => "",
        });
        if step == 4 {
            let list = crate::demo::demo_answer(&sluice_core::protocol::Command::Plugins);
            self.plugins.on_reply(list);
        }
        let Some(p) = &mut self.new_panel else { return };
        p.more = step == 3;
        p.batch = match step {
            5 => Some(crate::batch::Dialog::open("")),
            6 => Some(crate::batch::Dialog::preview_of(&several)),
            _ => None,
        };
    }
}
