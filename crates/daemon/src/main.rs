//! `sluice`: background process with engines, pipe server and tray.

#![windows_subsystem = "windows"]

mod after_all;
mod args;
mod awake;
mod daemon;
mod extension;
mod factory;
#[cfg(test)]
mod factory_tests;
mod hand_over;
mod host_file;
mod journal;
mod launcher;
mod logs;
mod ndm;
mod notices;
mod notify;
mod paths;
mod questions;
mod release;
mod startup;
mod swap;
mod tools;
mod tray_win;
mod update;
mod words;

use std::ffi::OsString;
use std::sync::Arc;

use args::Args;
use logs::Log;

/// Worker threads for the tokio runtime; the daemon is light enough that two
/// keep idle CPU at zero without oversubscribing the machine.
const RUNTIME_WORKERS: usize = 2;

fn main() {
    let mut raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Asked by an older version before it makes way for this one.
    if raw.iter().any(|a| a == "--version") {
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), "{}", update::VERSION);
        return;
    }
    if raw.first().is_some_and(|a| a == sluice_plugin::CHILD_FLAG) {
        sluice_plugin::run_child();
    }
    let panic_test = raw.iter().any(|a| a == "--panicked");
    raw.retain(|a| a != "--panicked");
    let args = Args::parse(raw);
    let home = paths::home_dir_from_env();
    let log = match Log::open(home.join("logs")) {
        Ok(log) => Arc::new(log),
        Err(_) => {
            // Without a log folder there is nowhere to report errors; exit silently.
            std::process::exit(1);
        }
    };
    daemon::install_panic_hook(Arc::clone(&log));
    let notes = Arc::clone(&log);
    sluice_core::set_note_sink(move |line| notes.warn(line));
    if panic_test {
        // Test hook: verify the panic hook writes a scrubbed line to the log.
        panic!("simulated panic?token=SECRET");
    }
    let _ = args;

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKERS)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            log.error(&format!("cannot start the async runtime: {err}"));
            std::process::exit(1);
        }
    };

    let code = runtime.block_on(daemon::run(args, Arc::clone(&log), home));
    std::process::exit(code);
}
