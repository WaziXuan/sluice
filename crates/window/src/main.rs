//! `sluice-window`: the main window, `--confirm <id>`, `--progress <id>` and `--done <id>`.

#![windows_subsystem = "windows"]

mod app;
mod backend;
pub mod batch;
mod demo;
mod dialogs;
mod fmt;
mod glyphs;
mod i18n;
mod model;
mod motion;
mod play;
mod plugins;
mod png;
mod priority_ui;
mod scripts;
mod settings;
mod shot;
mod small;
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
use small::PROGRESS_SIZE;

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
            "--play" => {
                opt.play = args.get(i + 1).cloned();
                i += 1;
            }
            // The script of --play acts on the real service instead of made-up data.
            "--live" => opt.live = true,
            // Started by the window of the version before.
            "--updated" => opt.updated = true,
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
        match win::InstanceLock::acquire("Sluice.Window") {
            Some(l) => Some(l),
            None => {
                win::show_existing_window("Sluice");
                return;
            }
        }
    } else {
        None
    };

    let size = parse_size(
        opt.size.as_deref(),
        match opt.mode {
            Mode::Confirm(_) => [520.0, 330.0],
            Mode::Progress(_) => PROGRESS_SIZE,
            Mode::Done(_) => [460.0, 200.0],
            Mode::Main => [1120.0, 740.0],
        },
    );

    let glass = win::mica_available() && !headless;
    theme::set_glass(glass);
    let title = match opt.mode {
        Mode::Confirm(_) => "Sluice - 确认下载",
        Mode::Progress(_) => "Sluice - 下载中",
        Mode::Done(_) => "Sluice - 下载完成",
        Mode::Main => "Sluice",
    };

    let mut gpu = eframe::WgpuConfiguration::default();
    if glass && let eframe::egui_wgpu::WgpuSetup::CreateNew(s) = &mut gpu.wgpu_setup {
        // The one way to a see-through window that every Windows 11 driver has.
        s.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
        s.instance_descriptor
            .backend_options
            .dx12
            .presentation_system = eframe::wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }

    let icon_data = egui::IconData {
        rgba: sluice_core::logo::render(64, false, false),
        width: 64,
        height: 64,
    };
    let native = eframe::NativeOptions {
        wgpu_options: gpu,
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            .with_min_inner_size(match opt.mode {
                Mode::Confirm(_) => [460.0, 310.0],
                Mode::Progress(_) | Mode::Done(_) => [400.0, 190.0],
                Mode::Main => [820.0, 640.0],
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

    let res = eframe::run_native(
        title,
        native,
        Box::new(move |cc| {
            // Record the native window handle for the DWM calls (mica, dark title bar).
            if let Some(w) = cc.winit_window() {
                use eframe::egui_wgpu::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = w.window_handle()
                    && let RawWindowHandle::Win32(w32) = handle.as_raw()
                {
                    win::set_hwnd(w32.hwnd.get());
                }
            }
            if glass {
                win::set_mica();
            }
            Ok(Box::new(App::new(cc, opt)))
        }),
    );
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
