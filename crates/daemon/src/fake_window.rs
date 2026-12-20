//! Test stand-in for `sluice-window.exe`: records how it was launched and exits.
//! Integration tests copy this binary next to `sluice.exe` as
//! `sluice-window.exe` so the daemon's confirm-window path can be checked
//! without putting a window on the user's desktop.

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let line = format!("{} {}\n", std::process::id(), args.join(" "));
    if let Some(path) = std::env::var_os("SLUICE_FAKE_WINDOW_LOG") {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    } else {
        print!("{line}");
    }
}
