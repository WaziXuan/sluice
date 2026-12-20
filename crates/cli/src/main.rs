//! `sluicectl`: command line and `sluicectl mcp` (stdio).

use std::ffi::OsString;

use sluice_cli::cli;

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let code = match runtime {
        Ok(runtime) => runtime.block_on(cli::run(args)),
        Err(error) => {
            eprintln!("无法启动：{error}");
            cli::EXIT_FAILURE
        }
    };
    // Exit explicitly: a dropped runtime would wait for blocking work.
    std::process::exit(code);
}
