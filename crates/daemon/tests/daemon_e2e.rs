//! End-to-end tests of the `sluice` background process.
//! Every test uses a temporary data folder, a random pipe name, the local test
//! server and `--no-tray --no-window`, so nothing appears on the user's desktop.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sluice_core::protocol::{Capture, Command as IpcCommand, Reply};
use sluice_core::{CaptureMode, ErrorKind, NewTask, RequestSpec, Settings, TaskKind, TaskState};
use sluice_ipc::Client;
use sluice_testserver::{Route, TestServer, pattern};
use tempfile::TempDir;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const EXE: &str = env!("CARGO_BIN_EXE_sluice");
const FAKE_WINDOW_EXE: &str = env!("CARGO_BIN_EXE_fake-window");

fn random_pipe(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("sluice-e2e-{prefix}-{}-{nanos:x}-{n}", std::process::id())
}

/// A temporary data folder plus the environment pointing at it.
struct Home {
    dir: TempDir,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("home");
        // The store creates `tasks` and `logs`; make sure settings exist so the
        // download folder is the temporary one, not the user's Downloads.
        fs::create_dir_all(dir.path().join("tasks")).expect("tasks dir");
        fs::create_dir_all(dir.path().join("downloads")).expect("downloads dir");
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn downloads(&self) -> PathBuf {
        self.dir.path().join("downloads")
    }

    fn logs(&self) -> PathBuf {
        self.dir.path().join("logs")
    }
}

struct Daemon {
    child: Child,
    pipe: String,
    home: PathBuf,
}

impl Daemon {
    fn start(home: &Home, pipe: &str, extra: &[&str]) -> Self {
        let mut command = Command::new(EXE);
        command
            .args(["--no-tray", "--no-window"])
            .args(extra)
            .env("SLUICE_HOME", home.path())
            .env("SLUICE_PIPE", pipe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Do not inherit a test-only marker from the parent process.
        command.env_remove("SLUICE_FAKE_WINDOW_LOG");
        let child = command.spawn().expect("spawn sluice");
        Self {
            child,
            pipe: pipe.to_string(),
            home: home.path().to_path_buf(),
        }
    }

    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Waits until the pipe answers `Hello`, which also proves the daemon is up.
    async fn connect(&mut self, timeout: Duration) -> Client {
        let deadline = Instant::now() + timeout;
        loop {
            match Client::connect(&self.pipe).await {
                Ok(client) => return client,
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(err) => {
                    let status = self.child.try_wait().ok().flatten();
                    let log = fs::read_to_string(self.home.join("logs").join("sluice.log"))
                        .unwrap_or_default();
                    panic!("daemon did not come up ({err:?}); status={status:?}; log={log}");
                }
            }
        }
    }

    /// Kills the process without letting it save anything (simulates a crash).
    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Waits for the process to exit on its own and returns the exit code.
    fn wait(mut self, timeout: Duration) -> Option<i32> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(_) => return None,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        None
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn set_download_dir(client: &Client, home: &Home) {
    let settings = Settings {
        download_dir: home.downloads(),
        connections: 4,
        max_active: 3,
        ..Settings::default()
    };
    client
        .request(IpcCommand::SetSettings { settings })
        .await
        .expect("set settings");
}

async fn wait_for_state(client: &Client, id: u64, want: impl Fn(&TaskState) -> bool) -> TaskView {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let reply = client
            .request(IpcCommand::Get {
                id: sluice_core::TaskId(id),
            })
            .await
            .expect("get task");
        match reply {
            Reply::Task { task } if want(&task.state) => return *task,
            other if Instant::now() >= deadline => {
                panic!("task {id} did not reach the expected state; last={other:?}");
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

use sluice_core::TaskView;

fn add_task_command(url: &str, name: Option<&str>) -> IpcCommand {
    IpcCommand::Add {
        task: NewTask {
            request: RequestSpec::new(url),
            kind: None,
            dir: None,
            file_name: name.map(str::to_string),
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        },
    }
}

fn task_id(reply: Reply) -> u64 {
    match reply {
        Reply::Task { task } => task.id.0,
        other => panic!("expected a task reply, got {other:?}"),
    }
}

#[tokio::test]
async fn http_download_survives_a_forced_kill_and_finishes_with_identical_bytes() {
    let server = TestServer::start().await;
    // Paced so the download is still running when we kill the daemon.
    let payload = pattern(4 * 1024 * 1024, 7);
    server.set(
        "/files/big.bin",
        Route {
            body: payload.clone(),
            bytes_per_sec: Some(256 * 1024),
            ..Route::default()
        },
    );
    let home = Home::new();
    let pipe = random_pipe("resume");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;

    let id = task_id(
        client
            .request(add_task_command(
                &server.url("/files/big.bin?sig=SECRET"),
                Some("big.bin"),
            ))
            .await
            .expect("add"),
    );
    // Wait until some bytes are on disk, then kill the daemon mid-download.
    let started = wait_for_state(&client, id, |s| matches!(s, TaskState::Running)).await;
    assert_eq!(started.file_name, "big.bin");
    let deadline = Instant::now() + Duration::from_secs(10);
    let part = home.downloads().join("big.bin.part");
    loop {
        let reply = client
            .request(IpcCommand::Get {
                id: sluice_core::TaskId(id),
            })
            .await
            .expect("get");
        let view = match reply {
            Reply::Task { task } => *task,
            other => panic!("unexpected reply {other:?}"),
        };
        // Both the engine's progress and the checkpoint on disk must exist, so
        // the restart has something to resume from.
        let checkpointed = fs::read_to_string(home.path().join("tasks").join(format!("{id}.json")))
            .map(|text| text.contains("\"segments\""))
            .unwrap_or(false);
        if view.done > 0 && checkpointed {
            break;
        }
        assert!(Instant::now() < deadline, "download never made progress");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(client);
    daemon.kill();

    assert!(part.exists(), "the partial file must survive a crash");
    let partial_len = fs::metadata(&part).expect("part metadata").len();
    assert_eq!(
        partial_len,
        payload.len() as u64,
        "the part file is pre-sized"
    );
    assert!(
        !home.downloads().join("big.bin").exists(),
        "the final name must not appear before the file is complete"
    );

    // Restart on the same home and pipe: the active task comes back queued
    // and resumes from its checkpoint.
    server.set(
        "/files/big.bin",
        Route {
            body: payload.clone(),
            ..Route::default()
        },
    );
    let before_restart = server.seen().len();
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let done = wait_for_state(&client, id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(done.file_name, "big.bin");
    let path = home.downloads().join(&done.file_name);
    assert_eq!(fs::read(&path).expect("read"), payload.as_ref());

    // Resume asked only for the missing ranges: the requests after restart do
    // not cover the whole file again.
    let seen = server.seen();
    let ranged: Vec<&sluice_testserver::Seen> = seen[before_restart..]
        .iter()
        .filter(|s| s.path == "/files/big.bin?sig=SECRET")
        .collect();
    assert!(!ranged.is_empty(), "server must have been contacted again");
    let total_requested = range_bytes(&ranged);
    assert!(
        total_requested < payload.len() as u64,
        "resume re-downloaded {total_requested} bytes of {}",
        payload.len()
    );
    assert!(
        !part.exists(),
        "the part file must be gone after completion"
    );
}

/// Sum of the byte ranges the client asked for, ignoring probe (`bytes=0-0`)
/// and non-range requests.
fn range_bytes(requests: &[&sluice_testserver::Seen]) -> u64 {
    let mut total = 0u64;
    for request in requests {
        let mut range = None;
        for (name, value) in &request.headers {
            if name == "range" {
                range = Some(value.as_str());
            }
        }
        let Some(range) = range else {
            continue;
        };
        let span = range.trim_start_matches("bytes=");
        let Some((start, end)) = span.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (start.parse::<u64>(), end.parse::<u64>()) else {
            continue;
        };
        if start == 0 && end == 0 {
            continue;
        }
        total = total.saturating_add(end.saturating_sub(start) + 1);
    }
    total
}

#[tokio::test]
async fn mark_of_the_web_is_written_and_contains_no_url() {
    let server = TestServer::start().await;
    let payload = pattern(64 * 1024, 11);
    server.set(
        "/docs/report.pdf",
        Route {
            body: payload.clone(),
            ..Route::default()
        },
    );
    let home = Home::new();
    let pipe = random_pipe("motw");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;
    let id = task_id(
        client
            .request(add_task_command(
                &server.url("/docs/report.pdf?token=SECRET"),
                Some("report.pdf"),
            ))
            .await
            .expect("add"),
    );
    let done = wait_for_state(&client, id, |s| matches!(s, TaskState::Done)).await;
    let path = home.downloads().join(&done.file_name);
    assert_eq!(fs::read(&path).expect("read"), payload.as_ref());

    // The zone stream is written asynchronously after the Done event.
    let stream = {
        let mut os = path.as_os_str().to_os_string();
        os.push(":Zone.Identifier");
        PathBuf::from(os)
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let content = loop {
        if let Ok(text) = fs::read_to_string(&stream)
            && !text.is_empty()
        {
            break text;
        }
        assert!(Instant::now() < deadline, "Zone.Identifier was not written");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(content, "[ZoneTransfer]\r\nZoneId=3\r\n");
    assert!(!content.contains("SECRET"));
    assert!(!content.contains("127.0.0.1"));
    // The main file itself is untouched by the zone write.
    assert_eq!(fs::read(&path).expect("read"), payload.as_ref());
}

#[tokio::test]
async fn hls_task_downloads_joins_and_completes() {
    let server = TestServer::start().await;
    let mut playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n");
    let mut expected = Vec::new();
    for index in 0..3u64 {
        let data = pattern(4096, 300 + index);
        server.set(
            &format!("/clip/s{index}.ts"),
            Route {
                body: data.clone(),
                ..Route::default()
            },
        );
        playlist.push_str(&format!("#EXTINF:2,\ns{index}.ts\n"));
        expected.extend_from_slice(&data);
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    server.set(
        "/clip/index.m3u8",
        Route {
            body: playlist.into(),
            headers: vec![(
                "Content-Type".into(),
                "application/vnd.apple.mpegurl".into(),
            )],
            ..Route::default()
        },
    );
    let home = Home::new();
    let pipe = random_pipe("hls");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;
    let id = task_id(
        client
            .request(add_task_command(&server.url("/clip/index.m3u8"), None))
            .await
            .expect("add hls"),
    );
    let done = wait_for_state(&client, id, |s| {
        matches!(s, TaskState::Done | TaskState::Failed { .. })
    })
    .await;
    assert_eq!(done.state, TaskState::Done, "HLS task failed");
    assert_eq!(done.kind, TaskKind::Hls);
    // ffmpeg may or may not be present; the result is `.ts` without it and
    // `.mp4` when remuxing succeeded.
    let path = home.downloads().join(&done.file_name);
    assert!(path.exists(), "joined file {} missing", path.display());
    if done.file_name.ends_with(".ts") {
        assert_eq!(
            fs::read(&path).expect("read"),
            expected,
            "joined TS must equal the concatenated pieces"
        );
    }
    assert!(
        !home.downloads().join("index.mp4.part").exists(),
        "the piece folder must be cleaned up"
    );
}

#[tokio::test]
async fn second_instance_exits_and_quit_stops_cleanly() {
    let home = Home::new();
    let pipe = random_pipe("single");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;

    // A second instance on the same pipe exits on its own with code 0.
    let second = Daemon::start(&home, &pipe, &[]);
    let code = second.wait(Duration::from_secs(10));
    assert_eq!(code, Some(0), "second instance must exit cleanly");

    // The first instance is still serving.
    assert!(daemon.is_running());
    let reply = client.request(IpcCommand::List).await.expect("list");
    assert!(matches!(reply, Reply::Tasks { .. }));

    // `--background` second instance is silent and also exits 0.
    let quiet = Daemon::start(&home, &pipe, &["--background"]);
    let code = quiet.wait(Duration::from_secs(10));
    assert_eq!(code, Some(0), "--background must exit quietly");

    // Quit ends the daemon promptly and normally.
    let started = Instant::now();
    let reply = client.request(IpcCommand::Quit).await.expect("quit");
    assert_eq!(reply, Reply::Ok);
    let code = daemon.wait(Duration::from_secs(5));
    assert_eq!(code, Some(0), "Quit must exit with code 0");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "Quit must finish within 5 s"
    );

    // After Quit the pipe is free: a new instance can start.
    let mut again = Daemon::start(&home, &pipe, &[]);
    let _client = again.connect(Duration::from_secs(10)).await;
}

#[tokio::test]
async fn await_confirm_launches_the_window_next_to_the_daemon() {
    let server = TestServer::start().await;
    server.set(
        "/a/file.bin",
        Route {
            body: pattern(64, 5),
            ..Route::default()
        },
    );
    let home = Home::new();
    // Copy the fake window next to a copy of the daemon so exe_dir lookup finds it.
    let bin_dir = tempfile::tempdir().expect("bin");
    let daemon_exe = bin_dir.path().join("sluice.exe");
    fs::copy(EXE, &daemon_exe).expect("copy daemon");
    let window_exe = bin_dir.path().join("sluice-window.exe");
    fs::copy(FAKE_WINDOW_EXE, &window_exe).expect("copy window");
    let window_log = home.path().join("window.log");

    let pipe = random_pipe("confirm");
    let mut command = Command::new(&daemon_exe);
    command
        .args(["--no-tray", "--background"])
        .env("SLUICE_HOME", home.path())
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_FAKE_WINDOW_LOG", &window_log)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().expect("spawn copied sluice");
    let mut daemon = Daemon {
        child,
        pipe: pipe.clone(),
        home: home.path().to_path_buf(),
    };
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;
    client
        .request(IpcCommand::SetSettings {
            settings: Settings {
                download_dir: home.downloads(),
                capture: CaptureMode::Ask,
                capture_min_bytes: 0,
                ..Settings::default()
            },
        })
        .await
        .expect("settings");

    let reply = client
        .request(IpcCommand::Capture {
            capture: Capture {
                request: RequestSpec::new(server.url("/a/file.bin")),
                kind: None,
                file_name: Some("file.bin".into()),
                size: Some(64),
                page_title: None,
                explicit: true,
            },
        })
        .await
        .expect("capture");
    let id = task_id(reply);
    let awaiting = wait_for_state(&client, id, |s| matches!(s, TaskState::AwaitingConfirm)).await;
    assert_eq!(awaiting.state, TaskState::AwaitingConfirm);

    let deadline = Instant::now() + Duration::from_secs(5);
    let launch = loop {
        if let Ok(text) = fs::read_to_string(&window_log)
            && !text.trim().is_empty()
        {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "sluice-window.exe --confirm was not launched"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(
        launch.contains(&format!("--confirm {id}")),
        "unexpected window arguments: {launch}"
    );
    // Exactly one launch for the one task.
    assert_eq!(launch.lines().count(), 1, "{launch}");

    // ShowWindow also reaches the window program.
    client
        .request(IpcCommand::ShowWindow)
        .await
        .expect("show window");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = fs::read_to_string(&window_log).unwrap_or_default();
        if text.lines().count() >= 2 {
            assert!(
                text.lines()
                    .any(|line| line.ends_with(' ') || !line.contains("--confirm")),
                "ShowWindow must start the window without arguments: {text}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "ShowWindow did not launch the window"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn logs_are_written_under_the_home_folder_without_query_strings() {
    let server = TestServer::start().await;
    server.set(
        "/q/item.bin",
        Route {
            body: pattern(1024, 21),
            ..Route::default()
        },
    );
    let home = Home::new();
    let pipe = random_pipe("logs");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;
    let id = task_id(
        client
            .request(add_task_command(
                &server.url("/q/item.bin?sig=SECRET-QUERY"),
                Some("item.bin"),
            ))
            .await
            .expect("add"),
    );
    let _ = wait_for_state(&client, id, |s| matches!(s, TaskState::Done)).await;

    let log_file = home.logs().join("sluice.log");
    let text = fs::read_to_string(&log_file).expect("log file");
    assert!(!text.is_empty());
    assert!(
        !text.contains("SECRET-QUERY"),
        "query string leaked into the log: {text}"
    );
    assert!(!text.to_lowercase().contains("cookie"));
    for entry in fs::read_dir(home.logs()).expect("logs dir") {
        let entry = entry.expect("entry");
        let size = entry.metadata().expect("meta").len();
        assert!(size <= 5 * 1024 * 1024, "log file too large: {size}");
    }
}

#[tokio::test]
async fn a_panic_is_recorded_in_the_log() {
    let home = Home::new();
    let pipe = random_pipe("panic");
    let mut child = tokio::process::Command::new(EXE)
        .arg("--panicked")
        .env("SLUICE_HOME", home.path())
        .env("SLUICE_PIPE", &pipe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("run panicking sluice");
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("panicking sluice did not exit within 10 s")
        .expect("wait panicking sluice");
    assert!(!status.success(), "the panic must abort the process");
    let text = fs::read_to_string(home.logs().join("sluice.log")).expect("log file");
    assert!(text.contains("[panic]"), "{text}");
    assert!(text.contains("simulated panic"), "{text}");
    assert!(
        !text.contains("SECRET"),
        "query leaked in panic payload: {text}"
    );
}

#[tokio::test]
async fn unknown_route_is_an_error_reply_not_a_crash() {
    let home = Home::new();
    let pipe = random_pipe("errors");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let err = client
        .request(IpcCommand::Add {
            task: NewTask {
                request: RequestSpec::new("gopher://example.test/x"),
                kind: None,
                dir: None,
                file_name: None,
                connections: None,
                variant: None,
                speed_limit: None,
                paused: false,
            },
        })
        .await
        .expect_err("gopher must be refused");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert!(daemon.is_running());
}

#[allow(dead_code)]
fn unused_os_string(_: OsString) {}

/// Started by hand, for example from the Start menu, it shows its window; at sign-in,
/// with `--background`, the test above sees none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_by_hand_opens_the_main_window() {
    let home = Home::new();
    let bin_dir = tempfile::tempdir().expect("bin");
    let daemon_exe = bin_dir.path().join("sluice.exe");
    fs::copy(EXE, &daemon_exe).expect("copy daemon");
    fs::copy(FAKE_WINDOW_EXE, bin_dir.path().join("sluice-window.exe")).expect("copy window");
    let window_log = home.path().join("window.log");
    let pipe = random_pipe("by-hand");
    let child = Command::new(&daemon_exe)
        .arg("--no-tray")
        .env("SLUICE_HOME", home.path())
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_FAKE_WINDOW_LOG", &window_log)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn copied sluice");
    let _daemon = Daemon {
        child,
        pipe,
        home: home.path().to_path_buf(),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !window_log.exists() {
        assert!(Instant::now() < deadline, "no window");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let launches = fs::read_to_string(&window_log).expect("log");
    assert_eq!(launches.lines().count(), 1, "{launches}");
    assert!(launches.ends_with(" \n"), "no arguments: {launches:?}");
}
