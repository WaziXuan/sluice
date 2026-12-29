//! `sluice-window`: the main window, `--confirm <id>`, `--progress <id>` and `--done <id>`.

#![windows_subsystem = "windows"]

mod app;
mod backend;
pub mod batch;
mod demo;
mod dialogs;
mod drag_out;
mod drop_in;
mod fmt;
mod glyphs;
mod gpu;
mod i18n;
mod model;
mod motion;
mod place;
mod play;
mod plugins;
mod png;
mod priority_ui;
mod scripts;
mod settings;
mod shot;
mod small;
#[cfg(test)]
mod small_tests;
mod text;
mod theme;
mod tour;
mod update;
mod views;
mod widgets;
mod win;

use std::path::PathBuf;

use app::{App, Mode, Options};
use eframe::egui;
use small::{AFTER_ALL_SIZE, CONFIRM_SIZE, DONE_SIZE, MIN_SIZE, PROGRESS_SIZE};

fn parse_args(args: &[String]) -> Options {
    let mut opt = Options::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            kind @ ("--confirm" | "--progress" | "--done") => {
                if let Some(id) = args.get(i + 1).and_then(|v| v.parse::<u64>().ok()) {
                    let id = sluice_core::TaskId(id);
                    opt.mode = match kind {
                        "--done" => Mode::Done(id),
                        "--progress" => Mode::Progress(id),
                        _ => Mode::Confirm(id),
                    };
                    i += 1;
                }
            }
            "--after-all" => opt.mode = Mode::AfterAll,
            "--focus" => {
                if let Some(id) = args.get(i + 1).and_then(|v| v.parse::<u64>().ok()) {
                    opt.mode = Mode::Main;
                    opt.focus = Some(sluice_core::TaskId(id));
                    i += 1;
                }
            }
            "--play" => {
                opt.play = args.get(i + 1).cloned();
                i += 1;
            }
            // The script of --play acts on the real service instead of made-up data.
            "--live" => opt.live = true,
            // Started by the window of the version before, for this version of the service.
            // Up to 0.3.1 that was not said.
            "--updated" => {
                let version = args.get(i + 1).filter(|v| !v.starts_with("--"));
                i += usize::from(version.is_some());
                opt.updated = Some(version.cloned().unwrap_or_default());
            }
            "--shot" => {
                opt.shot = args.get(i + 1).map(PathBuf::from);
                i += 1;
            }
            "--theme" => {
                opt.theme = args.get(i + 1).cloned();
                i += 1;
            }
            "--size" => {
                opt.size = args.get(i + 1).cloned();
                i += 1;
            }
            "--lang" => {
                opt.lang = args.get(i + 1).cloned();
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    opt
}

fn parse_size(s: Option<&str>, fallback: [f32; 2]) -> [f32; 2] {
    s.and_then(|s| s.split_once('x'))
        .and_then(|(w, h)| Some([w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?]))
        .filter(|s| s[0] > 100.0 && s[1] > 100.0)
        .unwrap_or(fallback)
}

fn main() {
    let opt = parse_args(&std::env::args().skip(1).collect::<Vec<_>>());
    let headless = opt.play.is_some() || opt.shot.is_some();

    // One main window; a second start brings the first to the front.
    let lock = if opt.mode == Mode::Main && !headless {
        // One window for each service: one set apart by its pipe has its own.
        let name = match std::env::var("SLUICE_PIPE") {
            Ok(pipe) if !pipe.is_empty() => format!("Sluice.Window.{pipe}"),
            _ => "Sluice.Window".to_string(),
        };
        match win::InstanceLock::acquire(&name) {
            Some(l) => Some(l),
            None => {
                win::focus_existing_window("Sluice", opt.focus);
                return;
            }
        }
    } else {
        None
    };

    let glass = win::mica_available() && !headless;
    let mut res = run(opt.clone(), headless, glass, false);
    if res.is_err() {
        // DirectX 12 has no card to draw with, so whatever else this PC has.
        res = run(opt, headless, false, true);
    }
    if let Err(e) = res {
        // No console window here; leave a note in the temp folder for diagnosis.
        let _ = std::fs::write(
            std::env::temp_dir().join("sluice-window-error.txt"),
            format!("window failed: {e}\n"),
        );
    }
    drop(lock);
    update::start_new_window();
}

/// Always with the name of the program; the main window is found by exactly that.
fn title(mode: Mode, lang: i18n::Lang) -> String {
    let what = match mode {
        Mode::Confirm(_) => lang.ask_title(),
        Mode::Progress(_) => lang.progress_title(),
        Mode::Done(_) => lang.done_title(),
        Mode::AfterAll => lang.set_after_all(),
        Mode::Main => return "Sluice".into(),
    };
    format!("Sluice - {what}")
}

/// Shows the window until it is closed. `any_gpu`: not only with DirectX 12.
fn run(mut opt: Options, headless: bool, glass: bool, any_gpu: bool) -> eframe::Result {
    let acts = !headless || opt.live;
    if acts && opt.mode == Mode::Main {
        opt.saved = Some(place::Saved::load());
    }
    let size = parse_size(
        opt.size.as_deref(),
        match opt.mode {
            Mode::Confirm(_) => CONFIRM_SIZE,
            Mode::Progress(_) => PROGRESS_SIZE,
            Mode::Done(_) => DONE_SIZE,
            Mode::AfterAll => AFTER_ALL_SIZE,
            Mode::Main => [1120.0, 740.0],
        },
    );

    theme::set_glass(glass);
    let given = opt.lang.as_deref().and_then(i18n::Lang::from_code);
    let lang = given.unwrap_or_else(|| {
        let chosen = if acts {
            place::chosen_language()
        } else {
            String::new()
        };
        i18n::Lang::pick(&chosen, win::system_lang_zh())
    });
    opt.lang = Some(lang.code().into());
    let title = title(opt.mode, lang);

    let icon_data = egui::IconData {
        rgba: sluice_core::logo::render(64, false, false),
        width: 64,
        height: 64,
    };
    let native = eframe::NativeOptions {
        wgpu_options: gpu::setup(glass, any_gpu),
        viewport: egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size(size)
            .with_min_inner_size(match opt.mode {
                Mode::Main => [820.0, 640.0],
                _ => MIN_SIZE,
            })
            // Small windows come up over the browser, see `App::settle_small`; only the
            // question may take the keyboard.
            .with_window_level(if opt.mode == Mode::Main || headless {
                egui::WindowLevel::Normal
            } else {
                egui::WindowLevel::AlwaysOnTop
            })
            .with_active(matches!(opt.mode, Mode::Main | Mode::Confirm(_)))
            .with_transparent(glass)
            .with_icon(icon_data),
        ..Default::default()
    };

    eframe::run_native(
        &title,
        native,
        Box::new(move |cc| {
            if !any_gpu && gpu::only_software() {
                return Err("no graphics card for DirectX 12".into());
            }
            // Record the native window handle for the DWM calls (mica, dark title bar).
            if let Some(w) = cc.winit_window() {
                use eframe::egui_wgpu::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = w.window_handle()
                    && let RawWindowHandle::Win32(w32) = handle.as_raw()
                {
                    win::set_hwnd(w32.hwnd.get());
                    if opt.mode == Mode::Main {
                        drag_out::install_for_main_window(cc.egui_ctx.clone());
                    }
                }
            }
            if glass {
                win::set_mica();
            }
            // Before the first frame, while the window is still hidden.
            if let Some(area) = opt.saved.as_ref().and_then(|s| s.area) {
                win::move_back(area);
            } else if acts && opt.mode != Mode::Main {
                win::move_to_corner();
            }
            Ok(Box::new(App::new(cc, opt)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_args_reads_focus_in_main_mode() {
        let opt = parse_args(&args(&["--focus", "1042"]));
        assert_eq!(opt.mode, Mode::Main);
        assert_eq!(opt.focus, Some(sluice_core::TaskId(1042)));

        let bad = parse_args(&args(&["--focus", "not-a-number", "--lang", "en"]));
        assert_eq!(bad.mode, Mode::Main);
        assert_eq!(bad.focus, None);
        assert_eq!(bad.lang.as_deref(), Some("en"));
    }
}
