//! `sluice-host`: Chrome native messaging host for the Sluice extension.

use std::io::Write;

use sluice_cli::native::{self, Disposition};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let origin = args.first().map(String::as_str).unwrap_or("");
    if !native::origin_allowed(origin) {
        eprintln!("sluice-host: 拒绝的来源");
        std::process::exit(2);
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("sluice-host: 无法启动：{error}");
            std::process::exit(1);
        }
    };

    let code = runtime.block_on(async {
        let mut host = native::Host::new();
        let mut stdout = std::io::stdout().lock();
        loop {
            let next = tokio::task::spawn_blocking(native::read_frame).await;
            let frame = match next {
                Ok(Some(frame)) => frame,
                // stdin closed (or a truncated frame): exit quietly.
                Ok(None) => return 0,
                Err(_) => return 1,
            };
            match host.handle_frame(&frame).await {
                Disposition::Silent => {}
                Disposition::Reply(bytes) => {
                    if let Err(error) = native::write_frame(&mut stdout, &bytes) {
                        eprintln!("sluice-host: 无法写回扩展：{error}");
                        return 1;
                    }
                    let _ = stdout.flush();
                }
                Disposition::Fatal(message) => {
                    let _ = writeln!(std::io::stderr(), "sluice-host: {message}");
                    return 1;
                }
            }
        }
    });
    std::process::exit(code);
}
