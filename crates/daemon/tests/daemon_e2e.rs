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

#[path = "../src/factory.rs"]
mod factory;

#[tokio::test]
async fn batch_ledger_query_survives_daemon_restart() {
    use std::sync::Arc;

    use sluice_manager::Manager;
    use sluice_manager::batch::{Batch, Outcome, Row};
    use sluice_manager::batch_sink::ManagerSink;
    use sluice_store::Store;

    let server = TestServer::start().await;
    let bytes = pattern(8192, 7);
    server.set(
        "/batch.bin",
        Route {
            body: bytes.clone(),
            ..Route::default()
        },
    );
    let home = Home::new();
    let store = Arc::new(Store::open(home.path().to_path_buf()).unwrap());
    store
        .save_settings(&Settings {
            download_dir: home.downloads(),
            ..Settings::default()
        })
        .unwrap();
    let manager = Manager::start(store, factory::engine_factory(None))
        .await
        .unwrap();
    let runtime = tokio::runtime::Handle::current();
    let dir = home.downloads();
    let url = server.url("/batch.bin");
    let submission = {
        let manager = manager.clone();
        tokio::task::spawn_blocking(move || {
            let mut sink = ManagerSink::new(manager, runtime);
            Batch::new(928).submit(&mut sink, &dir, &Row::new(1, &url, "batch.bin"), false)
        })
        .await
        .unwrap()
    };
    let Outcome::Created(id) = submission else {
        panic!("expected a committed row")
    };
    manager.shutdown().await;

    let pipe = random_pipe("batch-restart");
    for _ in 0..2 {
        let mut daemon = Daemon::start(&home, &pipe, &[]);
        let client = daemon.connect(Duration::from_secs(10)).await;
        assert!(client.supports("batch_ledger"));
        for (row, status) in [(1, "created"), (2, "absent")] {
            let query = serde_json::from_value::<IpcCommand>(serde_json::json!({
                "cmd": "lookup_batch_row", "batch": format!("{:032x}", 928), "row": row,
            }))
            .unwrap();
            let reply = serde_json::to_value(client.request(query).await.unwrap()).unwrap();
            assert_eq!(reply["status"], status);
            if row == 1 {
                assert_eq!(reply["task"], id);
            } else {
                assert!(reply.get("task").is_none());
            }
        }
        let task = wait_for_state(&client, id, |state| *state == TaskState::Done).await;
        assert_eq!(fs::read(task.dir.join(task.file_name)).unwrap(), bytes);
        let Reply::Tasks { tasks } = client.request(IpcCommand::List).await.unwrap() else {
            panic!("task list")
        };
        assert_eq!(tasks.len(), 1);
        daemon.kill();
    }
}

#[tokio::test]
async fn bound_browser_relink_rejects_forgery_and_survives_only_in_its_daemon_session() {
    use sluice_core::TaskId;

    let server = TestServer::start().await;
    let bytes = pattern(8192, 4);
    server.set(
        "/relink.bin",
        Route {
            body: bytes.clone(),
            ..Route::default()
        },
    );
    let home = Home::new();
    let pipe = random_pipe("bound-relink");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;
    let mut original = NewTask::new(RequestSpec::new(server.url("/relink.bin")));
    original.paused = true;
    original
        .request
        .headers
        .push(("Referer".into(), server.url("/page")));
    let id = TaskId(task_id(
        client
            .request(IpcCommand::Add { task: original })
            .await
            .unwrap(),
    ));
    let await_link = IpcCommand::AwaitLink { id, on: true };
    let capture = |session: &str, host: &str, path: &str| {
        serde_json::from_value::<IpcCommand>(serde_json::json!({
        "cmd": "capture", "capture": { "request": RequestSpec::new(server.url(path)), "relink": session, "site": host, "explicit": true }
    })).unwrap()
    };
    let Reply::AwaitingLink {
        session: Some(stale),
        ..
    } = client.request(await_link.clone()).await.unwrap()
    else {
        panic!("session")
    };
    daemon.kill();
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    assert_eq!(
        client
            .request(capture(&stale, "127.0.0.1", "/relink.bin"))
            .await
            .unwrap(),
        Reply::Declined
    );
    let Reply::AwaitingLink {
        session: Some(session),
        ..
    } = client.request(await_link).await.unwrap()
    else {
        panic!("new session")
    };
    for (token, host, path) in [
        ("forged_session", "127.0.0.1", "/relink.bin"),
        (&session, "wrong.test", "/relink.bin"),
        (&session, "127.0.0.1", "/other.bin"),
    ] {
        assert_eq!(
            client.request(capture(token, host, path)).await.unwrap(),
            Reply::Declined
        );
    }
    let renewed = capture(&session, "127.0.0.1", "/relink.bin?renewed=1");
    assert_eq!(
        task_id(client.request(renewed.clone()).await.unwrap()),
        id.0
    );
    assert_eq!(client.request(renewed).await.unwrap(), Reply::Declined);
    let task = wait_for_state(&client, id.0, |state| *state == TaskState::Done).await;
    assert_eq!(fs::read(task.dir.join(task.file_name)).unwrap(), bytes);
    let Reply::Tasks { tasks } = client.request(IpcCommand::List).await.unwrap() else {
        panic!("task list")
    };
    assert_eq!(tasks.len(), 1);
}

#[tokio::test]
async fn owner_site_rules_explain_capture_without_bypassing_filters() {
    let server = TestServer::start().await;
    for name in ["/b.bin", "/other.bin", "/direct.bin"] {
        server.set(name, small_file());
    }
    let home = Home::new();
    let pipe = random_pipe("owner-rules");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    assert!(client.supports("rules"));
    let settings = |mode| {
        serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "set_settings", "settings": {
                "download_dir": home.downloads(), "capture": mode, "capture_min_bytes": 20,
                "capture_skip_ext": ["exe"], "capture_site_rules": {
                    "SITE-A.TEST.": "browser", "site-b.test": "ask", "site-c.test": "direct"
                }
            }
        }))
        .unwrap()
    };
    client.request(settings("direct")).await.unwrap();
    daemon.kill();
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let capture = |site, name: &str, size, correlation| {
        serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "capture", "capture": {
                "request": RequestSpec::new(server.url(&format!("/{name}"))),
                "site": site, "size": size, "file_name": name, "correlation": correlation,
                "rule": "direct", "reason": "forged"
            }
        }))
        .unwrap()
    };
    for (site, name, size, corr, disposition, reason) in [
        (
            Some("site-a.test"),
            "a.bin",
            Some(30),
            "rule-deny",
            "declined",
            "site-browser",
        ),
        (
            None,
            "missing.bin",
            Some(30),
            "rule-missing",
            "declined",
            "origin-unknown-restricted",
        ),
        (
            Some("site-b.test"),
            "b.bin",
            Some(30),
            "rule-ask",
            "pending_confirm",
            "site-ask",
        ),
        (
            Some("sub.site-a.test"),
            "other.bin",
            Some(30),
            "rule-other",
            "accepted",
            "global-direct",
        ),
        (
            Some("site-c.test"),
            "small.bin",
            Some(10),
            "rule-small",
            "declined",
            "size-filter",
        ),
        (
            Some("site-c.test"),
            "unknown.bin",
            None,
            "rule-unknown",
            "declined",
            "size-filter",
        ),
        (
            Some("site-c.test"),
            "skip.exe",
            Some(30),
            "rule-type",
            "declined",
            "type-filter",
        ),
    ] {
        let reply = serde_json::to_value(
            client
                .request(capture(site, name, size, corr))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(reply["disposition"], disposition, "{corr}");
        assert_eq!(reply["reason"], reason, "{corr}");
    }
    client.request(settings("ask")).await.unwrap();
    let reply = serde_json::to_value(
        client
            .request(capture(
                Some("site-c.test"),
                "direct.bin",
                Some(30),
                "rule-direct",
            ))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reply["disposition"], "accepted");
    assert_eq!(reply["reason"], "site-direct");
    client.request(settings("off")).await.unwrap();
    let reply = serde_json::to_value(
        client
            .request(capture(
                Some("site-c.test"),
                "off.bin",
                Some(30),
                "rule-off",
            ))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reply["disposition"], "declined");
    assert_eq!(reply["reason"], "global-off");
    let prior = || capture(Some("site-c.test"), "direct.bin", Some(30), "rule-direct");
    let denied = serde_json::to_value(client.request(prior()).await.unwrap()).unwrap();
    assert_eq!(denied["reason"], "global-off");
    client.request(settings("ask")).await.unwrap();
    let replay = serde_json::to_value(client.request(prior()).await.unwrap()).unwrap();
    assert_eq!(replay["disposition"], "reused");
}

#[tokio::test]
async fn correlated_capture_retries_create_one_task_and_save_anyway_creates_another() {
    let home = Home::new();
    let pipe = random_pipe("correlated-capture");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                capture: CaptureMode::Ask,
                ..Settings::default()
            },
        })
        .await
        .unwrap();
    let capture = |correlation: Option<&str>, save_anyway: bool| {
        serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "capture",
            "capture": {
                "request": RequestSpec::new("http://127.0.0.1:1/sample.bin"),
                "explicit": true,
                "correlation": correlation,
                "save_anyway": save_anyway,
            }
        }))
        .unwrap()
    };
    assert!(matches!(
        client.request(capture(None, false)).await.unwrap(),
        Reply::Task { .. }
    ));
    let (first, double_click) = tokio::join!(
        client.request(capture(Some("first-intent"), true)),
        client.request(capture(Some("first-intent"), true)),
    );
    let first = serde_json::to_value(first.unwrap()).unwrap();
    assert_eq!(first["reply"], "capture_result");
    let double_click = serde_json::to_value(double_click.unwrap()).unwrap();
    assert_eq!(double_click["task"]["id"], first["task"]["id"]);
    assert!(
        [
            first["disposition"].as_str(),
            double_click["disposition"].as_str()
        ]
        .contains(&Some("pending_confirm"))
    );
    let retry = client
        .request(capture(Some("first-intent"), true))
        .await
        .unwrap();
    let retry = serde_json::to_value(retry).unwrap();
    assert_eq!(retry["task"]["id"], first["task"]["id"]);
    assert_eq!(retry["reused"], true);
    assert_eq!(retry["candidate"], first["task"]["id"]);
    let copy = client
        .request(capture(Some("second-intent"), true))
        .await
        .unwrap();
    let copy = serde_json::to_value(copy).unwrap();
    assert_ne!(copy["task"]["id"], first["task"]["id"]);
    let Reply::Tasks { tasks } = client.request(IpcCommand::List).await.unwrap() else {
        panic!("expected task list");
    };
    assert_eq!(tasks.len(), 3);
}

const EXE: &str = env!("CARGO_BIN_EXE_sluice");
const FAKE_WINDOW_EXE: &str = env!("CARGO_BIN_EXE_fake-window");

#[tokio::test]
async fn forged_correlation_and_policy_changes_cannot_rebind_an_intent() {
    let server = TestServer::start().await;
    server.set("/one.bin", small_file());
    let home = Home::new();
    let mut daemon = Daemon::start(&home, &random_pipe("forged-correlation"), &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let settings = |mode| IpcCommand::SetSettings {
        only: None,
        settings: Settings {
            download_dir: home.downloads(),
            capture: mode,
            capture_min_bytes: 0,
            ..Settings::default()
        },
    };
    let cap = |name: &str, correlation: &str| {
        serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "capture",
            "capture": { "request": RequestSpec::new(server.url(&format!("/{name}.bin"))),
                "correlation": correlation }
        }))
        .unwrap()
    };
    client.request(settings(CaptureMode::Ask)).await.unwrap();
    let oversize = "x".repeat(129);
    let mut reasons = Vec::new();
    for id in ["", "forged!input", "control\ninput", oversize.as_str()] {
        let err = client.request(cap("one", id)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        reasons.push(err.message);
    }
    assert!(reasons.iter().all(|reason| reason == &reasons[0]));
    let Reply::CaptureResult {
        task: Some(first), ..
    } = client.request(cap("one", "shared-intent")).await.unwrap()
    else {
        panic!("expected first task")
    };
    let mismatch = client
        .request(cap("two", "shared-intent"))
        .await
        .unwrap_err();
    assert_eq!(mismatch.kind, ErrorKind::InvalidInput);
    client.request(settings(CaptureMode::Off)).await.unwrap();
    let _ = client.request(cap("two", "shared-intent")).await;
    client.request(settings(CaptureMode::Ask)).await.unwrap();
    let Reply::CaptureResult {
        task: Some(replayed),
        reused: true,
        ..
    } = client.request(cap("one", "shared-intent")).await.unwrap()
    else {
        panic!("expected replay of first task")
    };
    assert_eq!(first.id, replayed.id);
    assert_eq!(
        client
            .request(cap("two", "shared-intent"))
            .await
            .unwrap_err()
            .kind,
        ErrorKind::InvalidInput
    );
}

#[tokio::test]
async fn capture_variant_and_track_reach_the_loopback_hls_engine() {
    let server = TestServer::start().await;
    let master = concat!(
        "#EXTM3U\n",
        "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Default\",URI=\"default.m3u8\",DEFAULT=YES\n",
        "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Alternate\",URI=\"audio.m3u8\"\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=640x360,AUDIO=\"a\"\nlow.m3u8\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=400,RESOLUTION=1280x720\nhigh.m3u8\n",
    );
    server.set(
        "/master.m3u8",
        Route {
            body: master.into(),
            ..Route::default()
        },
    );
    for name in ["low", "high", "default", "audio"] {
        let playlist =
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n{name}.ts\n#EXT-X-ENDLIST\n");
        server.set(
            &format!("/{name}.m3u8"),
            Route {
                body: playlist.into(),
                ..Route::default()
            },
        );
        server.set(
            &format!("/{name}.ts"),
            Route {
                body: pattern(4096, 17),
                ..Route::default()
            },
        );
    }
    let home = Home::new();
    // Picture and sound in separate files are refused without ffmpeg. What counts here is
    // which files are fetched, so an empty one will do on a computer that has none.
    let tools = home.path().join("tools");
    fs::create_dir_all(&tools).expect("tools");
    fs::write(tools.join("ffmpeg.exe"), b"").expect("ffmpeg");
    let mut daemon = Daemon::start_with(&home, &random_pipe("track-wire"), &[], |command| {
        command.env("PATH", &tools);
    });
    let client = daemon.connect(Duration::from_secs(10)).await;
    assert!(client.supports("track") && client.supports("corr"));
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                capture: CaptureMode::Direct,
                ..Settings::default()
            },
        })
        .await
        .unwrap();
    let request = RequestSpec::new(server.url("/master.m3u8"));
    let Reply::Probe { info } = client
        .request(IpcCommand::Probe {
            request: request.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("expected HLS catalog");
    };
    let variant = info.variants[1].id.clone();
    let (_, version) = variant.rsplit_once(':').unwrap();
    let reply = client
        .request(IpcCommand::Capture {
            capture: Capture {
                request,
                kind: Some(TaskKind::Hls),
                file_name: None,
                size: None,
                page_title: None,
                site: None,
                site_mode: None,
                quiet: false,
                relink: None,
                explicit: true,
                correlation: Some("track-intent".into()),
                save_anyway: false,
                track: Some(format!("t1:1:{version}")),
                variant: Some(variant),
            },
        })
        .await
        .unwrap();
    let Reply::CaptureResult {
        task: Some(task), ..
    } = reply
    else {
        panic!("expected correlated task");
    };
    wait_for_state(&client, task.id.0, TaskState::is_finished).await;
    let seen = server.seen();
    assert!(seen.iter().any(|req| req.path == "/low.ts"));
    assert!(seen.iter().any(|req| req.path == "/audio.ts"));
    assert!(!seen.iter().any(|req| req.path == "/high.ts"));
    assert!(!seen.iter().any(|req| req.path == "/default.ts"));
}

#[tokio::test]
async fn wire_queue_priority_sets_restores_and_keeps_legacy_pause() {
    use sluice_core::TaskId;
    use sluice_core::protocol::QueueTier;

    let server = TestServer::start().await;
    server.set(
        "/held.bin",
        Route {
            body: pattern(512 * 1024, 14),
            bytes_per_sec: Some(1024),
            ..Route::default()
        },
    );
    let home = Home::new();
    let mut daemon = Daemon::start(&home, &random_pipe("queue-priority"), &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    assert!(client.supports("qprio"));
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                max_active: 1,
                connections: 1,
                ..Settings::default()
            },
        })
        .await
        .unwrap();
    let held = task_id(
        client
            .request(add_task_command(&server.url("/held.bin"), None))
            .await
            .unwrap(),
    );
    wait_for_state(&client, held, |state| *state == TaskState::Running).await;
    let waiting = TaskId(task_id(
        client
            .request(add_task_command(&server.url("/waiting.bin"), None))
            .await
            .unwrap(),
    ));
    let priority = |prioritized| IpcCommand::SetQueuePriority {
        ids: vec![TaskId(held), waiting, waiting, TaskId(0)],
        prioritized,
    };
    let flood = (0..10_000)
        .map(|n| {
            if n % 2 == 0 {
                waiting
            } else {
                TaskId(900_000 + n)
            }
        })
        .collect();
    let error = client
        .request(IpcCommand::SetQueuePriority {
            ids: flood,
            prioritized: true,
        })
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    for (prioritized, tier) in [(true, QueueTier::Priority), (false, QueueTier::Normal)] {
        assert_eq!(
            client.request(priority(prioritized)).await.unwrap(),
            Reply::QueuePrioritySet { changed: 1 }
        );
        let Reply::QueuePriorities { entries } = client
            .request(IpcCommand::GetQueuePriorities)
            .await
            .unwrap()
        else {
            panic!("expected queue priorities");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].id, entries[0].tier), (waiting, tier));
    }
    client
        .request(IpcCommand::Pause { id: waiting })
        .await
        .unwrap();
    let Reply::Tasks { tasks } = client.request(IpcCommand::List).await.unwrap() else {
        panic!("expected legacy list");
    };
    assert!(
        tasks
            .iter()
            .any(|task| task.id == waiting && task.state == TaskState::Paused)
    );
}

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
        Self::start_with(home, pipe, extra, |_| {})
    }

    fn start_with(
        home: &Home,
        pipe: &str,
        extra: &[&str],
        change: impl FnOnce(&mut Command),
    ) -> Self {
        let mut command = Command::new(EXE);
        command
            .args(["--no-tray", "--no-window"])
            .args(extra)
            .env("SLUICE_HOME", home.path())
            .env("SLUICE_PIPE", pipe)
            .env("SLUICE_NO_AUTOSTART", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Do not inherit a test-only marker from the parent process.
        command.env_remove("SLUICE_FAKE_WINDOW_LOG");
        change(&mut command);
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

/// Something for a capture to find on the test server.
fn small_file() -> Route {
    Route {
        body: pattern(64, 1),
        ..Route::default()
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
        .request(IpcCommand::SetSettings {
            only: None,
            settings,
        })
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

    // A game is running.
    let desktop = home.path().join("desktop");
    fs::write(&desktop, "3").expect("desktop");

    let pipe = random_pipe("confirm");
    let mut command = Command::new(&daemon_exe);
    command
        .args(["--no-tray", "--background"])
        .env("SLUICE_HOME", home.path())
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_FAKE_WINDOW_LOG", &window_log)
        .env("SLUICE_DESKTOP_STATE", format!("@{}", desktop.display()))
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
            only: None,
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
                site: None,
                site_mode: None,
                quiet: false,
                relink: None,
                correlation: None,
                save_anyway: false,
                variant: None,
                track: None,
                explicit: true,
            },
        })
        .await
        .expect("capture");
    let id = task_id(reply);
    let awaiting = wait_for_state(&client, id, |s| matches!(s, TaskState::AwaitingConfirm)).await;
    assert_eq!(awaiting.state, TaskState::AwaitingConfirm);

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!window_log.exists(), "a window over the game");
    fs::write(&desktop, "5").expect("desktop");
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
    assert!(text.contains(concat!("starting: version ", env!("CARGO_PKG_VERSION"))));
    assert!(
        text.contains("task 1: new, Http from 127.0.0.1, "),
        "{text}"
    );
    assert!(text.contains("task 1: running"), "{text}");
    assert!(!text.contains("/q/"), "{text}");
    for _ in 0..50 {
        // The line comes from the same event as the state above, but a moment later.
        if fs::read_to_string(&log_file).is_ok_and(|text| text.contains("task 1: done, 1024 bytes"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let text = fs::read_to_string(&log_file).expect("log file");
    assert!(text.contains("task 1: done, 1024 bytes"), "{text}");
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

/// Correlation, queue priority and the single task per click all survive a forced
/// kill of the daemon (loopback only, own home and pipe).
#[tokio::test]
async fn correlation_and_queue_priority_survive_a_daemon_restart() {
    use sluice_core::TaskId;
    use sluice_core::protocol::QueueTier;

    let server = TestServer::start().await;
    for name in ["/held.bin", "/waiting.bin"] {
        server.set(
            name,
            Route {
                body: pattern(512 * 1024, 15),
                bytes_per_sec: Some(1024),
                ..Route::default()
            },
        );
    }
    let home = Home::new();
    let pipe = random_pipe("core-restart");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                max_active: 1,
                connections: 1,
                ..Settings::default()
            },
        })
        .await
        .unwrap();
    let held = task_id(
        client
            .request(add_task_command(&server.url("/held.bin"), None))
            .await
            .unwrap(),
    );
    wait_for_state(&client, held, |state| *state == TaskState::Running).await;
    let waiting = TaskId(task_id(
        client
            .request(add_task_command(&server.url("/waiting.bin"), None))
            .await
            .unwrap(),
    ));
    client
        .request(IpcCommand::SetQueuePriority {
            ids: vec![waiting],
            prioritized: true,
        })
        .await
        .unwrap();
    let capture = || {
        serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "capture",
            "capture": {
                "request": RequestSpec::new(server.url("/clicked.bin")),
                "explicit": true,
                "correlation": "one-click",
            }
        }))
        .unwrap()
    };
    server.set(
        "/clicked.bin",
        Route {
            body: pattern(64 * 1024, 16),
            bytes_per_sec: Some(1024),
            ..Route::default()
        },
    );
    let first = serde_json::to_value(client.request(capture()).await.unwrap()).unwrap();
    assert_eq!(first["reply"], "capture_result");
    let clicked = first["task"]["id"].clone();
    drop(client);
    daemon.kill();

    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    // After the restart both old tasks are queued with one slot: the priority tier
    // that was set before the kill must make `waiting` start first.
    wait_for_state(&client, waiting.0, |state| *state == TaskState::Running).await;
    let Reply::QueuePriorities { entries } = client
        .request(IpcCommand::GetQueuePriorities)
        .await
        .unwrap()
    else {
        panic!("expected queue priorities");
    };
    assert!(
        entries.iter().all(|e| e.tier == QueueTier::Normal),
        "the running task left the queue list: {entries:?}"
    );
    let Reply::Task { task } = client
        .request(IpcCommand::Get { id: TaskId(held) })
        .await
        .unwrap()
    else {
        panic!("expected task");
    };
    assert_ne!(
        task.state,
        TaskState::Running,
        "the old running task must wait behind the priority one"
    );
    let retry = serde_json::to_value(client.request(capture()).await.unwrap()).unwrap();
    assert_eq!(retry["task"]["id"], clicked, "same click, same task");
    assert_eq!(retry["reused"], true);
    let Reply::Tasks { tasks } = client.request(IpcCommand::List).await.unwrap() else {
        panic!("expected task list");
    };
    assert_eq!(
        tasks.len(),
        3,
        "the retry after restart created no new task"
    );
    daemon.kill();
}

// ---- Gap-report verification, driven against the real daemon process. ----

#[tokio::test]
async fn site_rules_reject_bad_hosts_and_keep_previous_rules() {
    use sluice_core::{SiteCaptureRule, TaskId};
    use std::collections::BTreeMap;

    let home = Home::new();
    let pipe = random_pipe("site-rules-hostile");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;

    let rules = |entries: &[(&str, SiteCaptureRule)]| Settings {
        download_dir: home.downloads(),
        capture_site_rules: Some(
            entries
                .iter()
                .map(|(host, mode)| ((*host).to_string(), *mode))
                .collect::<BTreeMap<_, _>>(),
        ),
        ..Settings::default()
    };
    let reply = client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: rules(&[
                ("SITE-A.TEST.", SiteCaptureRule::Browser),
                ("site-b.test", SiteCaptureRule::Ask),
            ]),
        })
        .await
        .expect("set rules");
    assert_eq!(reply, Reply::Ok);
    let Reply::Settings { settings } = client.request(IpcCommand::GetSettings).await.unwrap()
    else {
        panic!("expected settings");
    };
    let stored = settings.capture_site_rules.expect("rules");
    assert_eq!(stored.len(), 2);
    assert!(stored.contains_key("site-a.test"));
    assert!(stored.contains_key("site-b.test"));

    // A forged or duplicate host cannot replace the trusted owner rules.
    for bad in [
        vec![
            ("site-a.test".to_string(), SiteCaptureRule::Browser),
            ("SITE-A.TEST.".to_string(), SiteCaptureRule::Ask),
        ],
        vec![("bad host".to_string(), SiteCaptureRule::Direct)],
    ] {
        let error = client
            .request(IpcCommand::SetSettings {
                only: None,
                settings: Settings {
                    download_dir: home.downloads(),
                    capture_site_rules: Some(bad.into_iter().collect()),
                    ..Settings::default()
                },
            })
            .await
            .expect_err("bad host must be rejected");
        assert_eq!(error.kind, ErrorKind::InvalidInput);
    }
    // An update that omits the field preserves the stored rules; an empty map clears them.
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                capture: sluice_core::CaptureMode::Ask,
                ..Settings::default()
            },
        })
        .await
        .expect("omitted rules");
    let Reply::Settings { settings } = client.request(IpcCommand::GetSettings).await.unwrap()
    else {
        panic!("expected settings");
    };
    assert_eq!(settings.capture_site_rules.expect("rules").len(), 2);
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: rules(&[]),
        })
        .await
        .expect("clear rules");
    let Reply::Settings { settings } = client.request(IpcCommand::GetSettings).await.unwrap()
    else {
        panic!("expected settings");
    };
    assert!(settings.capture_site_rules.expect("map").is_empty());
    // The public list/hello wire never carries the trusted rule input.
    let Reply::Hello { features, .. } = client
        .request(IpcCommand::Hello { version: 1 })
        .await
        .unwrap()
    else {
        panic!("expected hello");
    };
    assert!(!features.iter().any(|feature| feature == "set_settings"));
    let _ = TaskId(1);
    daemon.kill();
}

#[tokio::test]
async fn batch_ledger_query_rejects_forged_input_and_never_creates_a_task() {
    let home = Home::new();
    let pipe = random_pipe("batch-hostile");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;

    for (batch, row) in [
        ("short", 1),
        ("0000000000000000000000000000000g", 1),
        ("00000000000000000000000000000000", 1),
        ("0123456789abcdef0123456789abcdef", 0),
    ] {
        let error = client
            .request(IpcCommand::LookupBatchRow {
                batch: batch.to_string(),
                row,
            })
            .await
            .expect_err("forged batch input must fail");
        assert_eq!(error.kind, ErrorKind::InvalidInput);
    }
    let reply = client
        .request(IpcCommand::LookupBatchRow {
            batch: "0123456789ABCDEF0123456789abcdef".to_string(),
            row: 7,
        })
        .await
        .expect("unknown row is a valid query");
    let value = serde_json::to_value(&reply).unwrap();
    assert_eq!(value["reply"], "batch_row");
    assert_eq!(value["status"], "absent");
    assert!(value.get("task").is_none());
    let Reply::Tasks { tasks } = client.request(IpcCommand::List).await.unwrap() else {
        panic!("expected list");
    };
    assert!(tasks.is_empty(), "a lookup must not create a task");
    // The ledger is deliberately absent on a fresh store: no history is fabricated.
    assert!(!home.path().join("tasks").join("batch-ledger.json").exists());
    daemon.kill();
}

#[tokio::test]
async fn priority_waiting_task_starts_before_normal_waiter_after_slot_frees() {
    let server = TestServer::start().await;
    for (name, seed) in [("held.bin", 1u64), ("normal.bin", 2), ("priority.bin", 3)] {
        server.set(
            &format!("/{name}"),
            Route {
                body: pattern(512 * 1024, seed),
                bytes_per_sec: Some(256 * 1024),
                ..Route::default()
            },
        );
    }
    let home = Home::new();
    let pipe = random_pipe("priority-order");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                connections: 1,
                max_active: 1,
                ..Settings::default()
            },
        })
        .await
        .expect("settings");
    let add = |name: &str| add_task_command(&server.url(&format!("/{name}")), Some(name));
    let held = task_id(client.request(add("held.bin")).await.expect("add held"));
    let normal = task_id(client.request(add("normal.bin")).await.expect("add normal"));
    let priority = task_id(
        client
            .request(add("priority.bin"))
            .await
            .expect("add priority"),
    );
    wait_for_state(&client, held, |state| matches!(state, TaskState::Running)).await;
    client
        .request(IpcCommand::SetQueuePriority {
            ids: vec![sluice_core::TaskId(priority)],
            prioritized: true,
        })
        .await
        .expect("prioritize");
    client
        .request(IpcCommand::Pause {
            id: sluice_core::TaskId(held),
        })
        .await
        .expect("pause held");
    let started = wait_for_state(&client, priority, |state| {
        matches!(state, TaskState::Running | TaskState::Done)
    })
    .await;
    assert!(
        matches!(started.state, TaskState::Running | TaskState::Done),
        "priority task must get the freed slot first"
    );
    let Reply::Task { task } = client
        .request(IpcCommand::Get {
            id: sluice_core::TaskId(normal),
        })
        .await
        .unwrap()
    else {
        panic!("expected task");
    };
    assert!(
        task.state != TaskState::Running,
        "normal waiter must not take the slot before the priority task"
    );
    daemon.kill();
}

#[tokio::test]
async fn http_relink_keeps_partial_progress_and_finishes_byte_exact() {
    let server = TestServer::start().await;
    let payload = pattern(2 * 1024 * 1024, 41);
    server.set(
        "/asset.bin",
        Route {
            body: payload.clone(),
            headers: vec![("ETag".into(), "\"v1\"".into())],
            bytes_per_sec: Some(256 * 1024),
            ..Route::default()
        },
    );
    let home = Home::new();
    let pipe = random_pipe("http-relink");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;
    let id = task_id(
        client
            .request(add_task_command(
                &server.url("/asset.bin?token=old"),
                Some("asset.bin"),
            ))
            .await
            .expect("add"),
    );
    wait_for_state(&client, id, |state| matches!(state, TaskState::Running)).await;
    let part = home.downloads().join("asset.bin.part");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let Reply::Task { task } = client
            .request(IpcCommand::Get {
                id: sluice_core::TaskId(id),
            })
            .await
            .unwrap()
        else {
            panic!("expected task");
        };
        let checkpointed = fs::read_to_string(home.path().join("tasks").join(format!("{id}.json")))
            .map(|text| text.contains("\"segments\""))
            .unwrap_or(false);
        if task.done > 0 && checkpointed {
            break;
        }
        assert!(Instant::now() < deadline, "download never made progress");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    client
        .request(IpcCommand::Pause {
            id: sluice_core::TaskId(id),
        })
        .await
        .expect("pause");
    wait_for_state(&client, id, |state| matches!(state, TaskState::Paused)).await;
    assert!(part.exists(), "partial file must survive the pause");
    // The old link is dead; the new one serves identical bytes with the same ETag.
    server.set(
        "/asset.bin",
        Route {
            status: 410,
            ..Route::default()
        },
    );
    let probe = client
        .request(IpcCommand::Probe {
            request: RequestSpec::new(server.url("/asset.bin?token=old")),
        })
        .await
        .expect_err("expired link");
    assert_eq!(probe.kind, ErrorKind::LinkExpired);
    server.set(
        "/asset.bin",
        Route {
            body: payload.clone(),
            headers: vec![("ETag".into(), "\"v1\"".into())],
            ..Route::default()
        },
    );
    let seen_before = server.seen().len();
    // Pause cancels the run asynchronously; the manager refuses a relink until
    // the old run slot is fully released. Retry until the guarded hand-off opens.
    let deadline = Instant::now() + Duration::from_secs(10);
    let reply = loop {
        match client
            .request(IpcCommand::Relink {
                id: sluice_core::TaskId(id),
                request: RequestSpec::new(server.url("/asset.bin?token=fresh")),
            })
            .await
        {
            Ok(reply) => break reply,
            Err(err) if Instant::now() < deadline => {
                assert_eq!(
                    err.kind,
                    ErrorKind::InvalidInput,
                    "unexpected relink error: {err:?}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => panic!("relink never accepted: {err:?}"),
        }
    };
    assert_eq!(task_id(reply), id);
    let done = wait_for_state(&client, id, |state| matches!(state, TaskState::Done)).await;
    assert_eq!(
        fs::read(home.downloads().join(&done.file_name)).unwrap(),
        payload.as_ref()
    );
    assert!(
        !done.url.contains("token"),
        "task view must not expose query parts"
    );
    let seen = server.seen();
    let fresh: Vec<&sluice_testserver::Seen> = seen[seen_before..]
        .iter()
        .filter(|seen| seen.path.contains("token=fresh"))
        .collect();
    assert!(!fresh.is_empty(), "the new link must be contacted");
    let requested: u64 = fresh
        .iter()
        .map(|seen| range_bytes(std::slice::from_ref(seen)))
        .sum();
    assert!(
        requested < payload.len() as u64,
        "relink must resume instead of redownloading everything"
    );
    daemon.kill();
}

// ---- Round 2 hostile review and real-wire upgrades ----

#[tokio::test]
async fn declined_correlation_keeps_its_reason_after_policy_opens() {
    let home = Home::new();
    let pipe = random_pipe("declined-corr-reason");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let set = |mode, rules: Option<serde_json::Value>| {
        let mut settings = serde_json::json!({
            "download_dir": home.downloads(),
            "capture": mode,
            "capture_min_bytes": 0,
        });
        if let Some(rules) = rules {
            settings["capture_site_rules"] = rules;
        }
        serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "set_settings",
            "settings": settings,
        }))
        .unwrap()
    };
    let capture = |site: &str, name: &str, corr: &str| {
        serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "capture",
            "capture": {
                "request": RequestSpec::new(format!("http://127.0.0.1:1/{name}")),
                "site": site,
                "correlation": corr,
            }
        }))
        .unwrap()
    };

    client.request(set("off", None)).await.unwrap();
    let first_off = serde_json::to_value(
        client
            .request(capture("site-a.test", "off.bin", "declined-off"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first_off["disposition"], "declined");
    assert_eq!(first_off["reason"], "global-off");

    client.request(set("direct", None)).await.unwrap();
    let replay_off = serde_json::to_value(
        client
            .request(capture("site-a.test", "off.bin", "declined-off"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay_off["disposition"], "declined");
    assert_eq!(
        replay_off["reason"], "global-off",
        "a cached decline must keep its original reason instead of reporting the new live mode"
    );

    client
        .request(set(
            "direct",
            Some(serde_json::json!({ "site-a.test": "browser" })),
        ))
        .await
        .unwrap();
    let first_site = serde_json::to_value(
        client
            .request(capture("site-a.test", "site.bin", "declined-site"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first_site["disposition"], "declined");
    assert_eq!(first_site["reason"], "site-browser");

    // Replaying the earlier global-off decline while site-browser is active
    // must still report its original reason, not the new live decline reason.
    let replay_off_under_site_deny = serde_json::to_value(
        client
            .request(capture("site-a.test", "off.bin", "declined-off"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay_off_under_site_deny["disposition"], "declined");
    assert_eq!(
        replay_off_under_site_deny["reason"], "global-off",
        "a cached global-off decline must keep its original reason even when another decline rule is live"
    );

    client
        .request(set("direct", Some(serde_json::json!({}))))
        .await
        .unwrap();
    let replay_site = serde_json::to_value(
        client
            .request(capture("site-a.test", "site.bin", "declined-site"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay_site["disposition"], "declined");
    assert_eq!(
        replay_site["reason"], "site-browser",
        "a cached site-browser decline must not claim global-direct after rule removal"
    );
    daemon.kill();
}

#[tokio::test]
async fn unnormalized_stored_site_rules_cannot_bypass_browser_deny() {
    let home = Home::new();
    fs::write(
        home.path().join("settings.json"),
        serde_json::json!({
            "version": 1,
            "settings": {
                "download_dir": home.downloads(),
                "capture": "direct",
                "capture_min_bytes": 0,
                "capture_site_rules": {
                    "SITE-A.TEST.": "browser",
                    "site-b.test": "direct",
                    "SITE-B.TEST.": "browser",
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let pipe = random_pipe("unnorm-rules");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    for (site, corr) in [
        ("site-a.test", "unnorm-a"),
        ("site-b.test", "unnorm-conflict"),
    ] {
        let cmd = serde_json::from_value::<IpcCommand>(serde_json::json!({
            "cmd": "capture",
            "capture": {
                "request": RequestSpec::new("http://127.0.0.1:1/file.bin"),
                "site": site,
                "correlation": corr,
            }
        }))
        .unwrap();
        let reply = serde_json::to_value(client.request(cmd).await.unwrap()).unwrap();
        assert_eq!(reply["disposition"], "declined", "{corr}");
        assert_eq!(reply["reason"], "site-browser", "{corr}");
    }
    daemon.kill();
}

#[tokio::test]
async fn batch_ledger_survives_mid_batch_restart_and_corruption_without_creating_tasks() {
    use std::sync::Arc;

    use sluice_manager::Manager;
    use sluice_manager::batch::{Batch, Outcome, Row};
    use sluice_manager::batch_sink::ManagerSink;
    use sluice_store::{BatchRowOutcome, BatchRowRecord, Store};

    let server = TestServer::start().await;
    let bytes = pattern(4096, 11);
    server.set(
        "/mid-batch.bin",
        Route {
            body: bytes.clone(),
            ..Route::default()
        },
    );
    let home = Home::new();
    let store = Arc::new(Store::open(home.path().to_path_buf()).unwrap());
    store
        .save_settings(&Settings {
            download_dir: home.downloads(),
            ..Settings::default()
        })
        .unwrap();
    let manager = Manager::start(store.clone(), factory::engine_factory(None))
        .await
        .unwrap();
    let runtime = tokio::runtime::Handle::current();
    let dir = home.downloads();
    let url = server.url("/mid-batch.bin");
    let (batch_id, id1) = {
        let manager = manager.clone();
        tokio::task::spawn_blocking(move || {
            let mut sink = ManagerSink::new(manager, runtime);
            let mut batch = Batch::new(929);
            let _ = sink.new_batch().unwrap();
            let outcome = batch.submit(&mut sink, &dir, &Row::new(1, &url, "mid-batch.bin"), false);
            let Outcome::Created(id1) = outcome else {
                panic!("expected created row 1");
            };
            (929u128, id1)
        })
        .await
        .unwrap()
    };
    // Row 2: skipped; row 3: orphan Created reservation with no task file (mid-batch crash).
    let batch_bytes = batch_id.to_be_bytes();
    store
        .put_batch_row(BatchRowRecord {
            batch: batch_bytes,
            row: 2,
            outcome: BatchRowOutcome::Skipped,
        })
        .unwrap();
    store
        .put_batch_row(BatchRowRecord {
            batch: batch_bytes,
            row: 3,
            outcome: BatchRowOutcome::Created(sluice_core::TaskId(999_999)),
        })
        .unwrap();
    manager.shutdown().await;

    let pipe = random_pipe("mid-batch");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let lookup = |batch: String, row: u32| {
        let client = &client;
        async move {
            let cmd = IpcCommand::LookupBatchRow { batch, row };
            serde_json::to_value(client.request(cmd).await.unwrap()).unwrap()
        }
    };
    let batch_hex = format!("{batch_id:032x}");
    let r1 = lookup(batch_hex.clone(), 1).await;
    assert_eq!(r1["status"], "created");
    assert_eq!(r1["task"], id1);
    let r2 = lookup(batch_hex.clone(), 2).await;
    assert_eq!(r2["status"], "skipped");
    assert!(r2.get("task").is_none());
    let r3 = lookup(batch_hex.clone(), 3).await;
    assert_eq!(r3["status"], "unavailable");
    assert!(r3.get("task").is_none());
    let r4 = lookup(batch_hex.clone(), 4).await;
    assert_eq!(r4["status"], "absent");
    let done = wait_for_state(&client, id1, |state| *state == TaskState::Done).await;
    assert_eq!(fs::read(done.dir.join(done.file_name)).unwrap(), bytes);
    daemon.kill();

    // Legacy store fence: unknown batch becomes unavailable, registered batch row 4 stays absent.
    store
        .put_batch_row(BatchRowRecord {
            batch: [0; 16],
            row: 0,
            outcome: BatchRowOutcome::Unavailable,
        })
        .unwrap();
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let unknown = serde_json::to_value(
        client
            .request(IpcCommand::LookupBatchRow {
                batch: "fedcba9876543210fedcba9876543210".into(),
                row: 1,
            })
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(unknown["status"], "unavailable");
    let row4 = serde_json::to_value(
        client
            .request(IpcCommand::LookupBatchRow {
                batch: batch_hex,
                row: 4,
            })
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(row4["status"], "absent");
    daemon.kill();

    // Damaged batch ledger fails closed to unavailable without losing tasks.
    fs::write(home.path().join("batch-ledger.json"), b"{not json").unwrap();
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let damaged = serde_json::to_value(
        client
            .request(IpcCommand::LookupBatchRow {
                batch: format!("{batch_id:032x}"),
                row: 1,
            })
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(damaged["status"], "unavailable");
    let Reply::Tasks { tasks } = client.request(IpcCommand::List).await.unwrap() else {
        panic!("expected list");
    };
    assert_eq!(tasks.len(), 1);
    daemon.kill();
}

#[tokio::test]
async fn bound_relink_blocks_scheme_change_forged_site_and_secret_leaks() {
    use sluice_core::TaskId;

    let server = TestServer::start().await;
    let home = Home::new();
    let pipe = random_pipe("relink-hostile");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;
    let secret = "super_secret_token_value_99";
    let mut original = NewTask::new(RequestSpec::new(
        server.url(&format!("/file.bin?token={secret}")),
    ));
    original.paused = true;
    original
        .request
        .headers
        .push(("Referer".into(), server.url("/page")));
    original
        .request
        .headers
        .push(("Authorization".into(), format!("Bearer {secret}")));
    original
        .request
        .headers
        .push(("Cookie".into(), format!("sid={secret}")));
    let id = TaskId(task_id(
        client
            .request(IpcCommand::Add { task: original })
            .await
            .unwrap(),
    ));
    let Reply::AwaitingLink {
        session: Some(session),
        page,
    } = client
        .request(IpcCommand::AwaitLink { id, on: true })
        .await
        .unwrap()
    else {
        panic!("session");
    };
    assert!(page.as_deref().is_some_and(|p| !p.contains(secret)));
    let send_raw = |url: String, site: &str, token: &str, corr: Option<&str>| {
        let client = &client;
        let site = site.to_string();
        let token = token.to_string();
        let corr = corr.map(str::to_string);
        async move {
            let mut capture = serde_json::json!({
                "request": RequestSpec::new(url),
                "relink": token,
                "site": site,
                "explicit": true,
            });
            if let Some(corr) = corr {
                capture["correlation"] = serde_json::json!(corr);
            }
            let cmd = serde_json::from_value::<IpcCommand>(serde_json::json!({
                "cmd": "capture",
                "capture": capture,
            }))
            .unwrap();
            client.request(cmd).await.unwrap()
        }
    };
    let https_same_path = server.url("/file.bin").replacen("http://", "https://", 1);
    let wrong_port = "http://127.0.0.1:1/file.bin".to_string();
    let other_path = server.url("/other/file.bin");
    for (url, site, token, corr) in [
        (https_same_path, "127.0.0.1", session.as_str(), None),
        (wrong_port, "127.0.0.1", session.as_str(), None),
        (other_path, "127.0.0.1", session.as_str(), None),
        (
            server.url("/file.bin"),
            &format!("127.0.0.1/path?token={secret}"),
            session.as_str(),
            None,
        ),
        (server.url("/file.bin"), "", session.as_str(), None),
        (
            server.url("/file.bin"),
            "127.0.0.1",
            "",
            Some("with-empty-relink"),
        ),
    ] {
        let reply = send_raw(url, site, token, corr).await;
        assert_eq!(reply, Reply::Declined);
    }
    let Reply::Task { task } = client.request(IpcCommand::Get { id }).await.unwrap() else {
        panic!("task");
    };
    assert!(!task.url.contains(secret) && !task.url.contains('?'));
    // Check invalid site containing a secret does not leak into CaptureResult.reason.
    let bad_site_cmd = serde_json::from_value::<IpcCommand>(serde_json::json!({
        "cmd": "capture",
        "capture": {
            "request": RequestSpec::new(server.url(&format!("/x.bin?token={secret}"))),
            "site": format!("bad host?token={secret}"),
            "correlation": "bad-site-secret",
        }
    }))
    .unwrap();
    let bad_site = serde_json::to_value(client.request(bad_site_cmd).await.unwrap()).unwrap();
    assert_eq!(bad_site["disposition"], "declined");
    assert_eq!(bad_site["reason"], "invalid-site");
    assert!(!bad_site.to_string().contains(secret));
    daemon.kill();

    let logs = home.path().join("logs");
    if let Ok(entries) = fs::read_dir(logs) {
        for entry in entries.flatten() {
            let text = fs::read_to_string(entry.path()).unwrap_or_default();
            assert!(!text.contains(secret), "secret leaked into log");
            assert!(!text.contains("Bearer "), "Authorization leaked into log");
            assert!(!text.contains("sid="), "Cookie leaked into log");
        }
    }
    let settings_text = fs::read_to_string(home.path().join("settings.json")).unwrap_or_default();
    assert!(!settings_text.contains(secret));
}

#[tokio::test]
async fn legacy_client_without_site_and_old_settings_round_trip() {
    let server = TestServer::start().await;
    server.set("/legacy.bin", small_file());
    let home = Home::new();
    fs::write(
        home.path().join("settings.json"),
        serde_json::json!({
            "version": 1,
            "settings": {
                "download_dir": home.downloads(),
                "capture": "ask",
                "capture_min_bytes": 0,
            }
        })
        .to_string(),
    )
    .unwrap();
    let pipe = random_pipe("legacy-wire");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let Reply::Settings { settings } = client.request(IpcCommand::GetSettings).await.unwrap()
    else {
        panic!("settings");
    };
    assert!(settings.capture_site_rules.is_none());

    // Old extension sends no site and no correlation -> legacy Reply::Task without reason.
    let legacy_cmd = serde_json::from_value::<IpcCommand>(serde_json::json!({
        "cmd": "capture",
        "capture": { "request": RequestSpec::new(server.url("/legacy.bin")) }
    }))
    .unwrap();
    let legacy = serde_json::to_value(client.request(legacy_cmd.clone()).await.unwrap()).unwrap();
    assert_eq!(legacy["reply"], "task");
    assert!(legacy.get("reason").is_none());

    // Once an owner adds a Browser deny rule, unknown-origin captures fail closed.
    client
        .request(
            serde_json::from_value::<IpcCommand>(serde_json::json!({
                "cmd": "set_settings",
                "settings": {
                    "download_dir": home.downloads(),
                    "capture": "direct",
                    "capture_min_bytes": 0,
                    "capture_site_rules": { "blocked.test": "browser" }
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let denied_legacy = client.request(legacy_cmd).await.unwrap();
    assert_eq!(denied_legacy, Reply::Declined);
    let denied_corr = serde_json::to_value(
        client
            .request(
                serde_json::from_value::<IpcCommand>(serde_json::json!({
                    "cmd": "capture",
                    "capture": {
                        "request": RequestSpec::new("http://127.0.0.1:1/unknown.bin"),
                        "correlation": "old-ext-corr"
                    }
                }))
                .unwrap(),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(denied_corr["disposition"], "declined");
    assert_eq!(denied_corr["reason"], "origin-unknown-restricted");
    daemon.kill();
}

#[tokio::test]
async fn real_daemon_duplicate_candidate_reused_and_save_anyway_match_wire_contract() {
    let server = TestServer::start().await;
    let body = pattern(8192, 23);
    server.set(
        "/same.bin",
        Route {
            body: body.clone(),
            headers: vec![("ETag".into(), "\"etag-23\"".into())],
            ..Route::default()
        },
    );
    for name in ["/mirror.bin", "/paused-cand.bin"] {
        server.set(name, small_file());
    }
    let home = Home::new();
    let pipe = random_pipe("dup-wire");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                capture: CaptureMode::Direct,
                capture_min_bytes: 0,
                ..Settings::default()
            },
        })
        .await
        .unwrap();
    let send = |url: &str,
                name: Option<&str>,
                size: Option<u64>,
                corr: &str,
                explicit: bool,
                save_anyway: bool| {
        let client = &client;
        let url = url.to_string();
        let name = name.map(str::to_string);
        let corr = corr.to_string();
        async move {
            let cmd = serde_json::from_value::<IpcCommand>(serde_json::json!({
                "cmd": "capture",
                "capture": {
                    "request": RequestSpec::new(url),
                    "file_name": name,
                    "size": size,
                    "explicit": explicit,
                    "correlation": corr,
                    "save_anyway": save_anyway,
                }
            }))
            .unwrap();
            serde_json::to_value(client.request(cmd).await.unwrap()).unwrap()
        }
    };
    let first = send(
        &server.url("/same.bin"),
        Some("same.bin"),
        Some(body.len() as u64),
        "dup-1",
        false,
        false,
    )
    .await;
    assert_eq!(first["disposition"], "accepted");
    let first_id = first["task"]["id"].as_u64().unwrap();
    wait_for_state(&client, first_id, |s| *s == TaskState::Done).await;

    // The server has no such file: the browser keeps its own download.
    let url = server.url("/not-there.zip");
    let left = send(&url, Some("not-there.zip"), None, "dup-404", false, false).await;
    assert_eq!(left["disposition"], "declined", "{left}");
    assert_eq!(left["reason"], "not-fetchable");
    assert!(left["task"].is_null());

    // Replay same correlation after completion -> reused with same task id.
    let replay = send(
        &server.url("/same.bin"),
        Some("same.bin"),
        Some(body.len() as u64),
        "dup-1",
        false,
        false,
    )
    .await;
    assert_eq!(replay["disposition"], "reused");
    assert_eq!(replay["reused"], true);
    assert_eq!(replay["task"]["id"], first_id);

    // Different URL with same name and size -> weak possible_duplicate warning with a new task.
    let weak = send(
        &server.url("/mirror.bin"),
        Some("same.bin"),
        Some(body.len() as u64),
        "dup-weak",
        false,
        false,
    )
    .await;
    assert_eq!(weak["disposition"], "possible_duplicate");
    assert_eq!(weak["possible_duplicate"], true);
    assert_eq!(weak["candidate"], first_id);
    assert_ne!(weak["task"]["id"].as_u64().unwrap(), first_id);

    // Same URL without a server validator is a weak warning, never silently swallowed.
    let paused_cmd = serde_json::from_value::<IpcCommand>(serde_json::json!({
        "cmd": "add",
        "task": {
            "request": RequestSpec::new(server.url("/paused-cand.bin")),
            "file_name": "paused-cand.bin",
            "paused": true,
        }
    }))
    .unwrap();
    let paused_id = task_id(client.request(paused_cmd).await.unwrap());
    let cand = send(
        &server.url("/paused-cand.bin"),
        Some("paused-cand.bin"),
        None,
        "dup-cand",
        false,
        false,
    )
    .await;
    assert_eq!(cand["disposition"], "possible_duplicate");
    assert_eq!(cand["possible_duplicate"], true);
    assert_eq!(cand["candidate"], paused_id);
    assert_ne!(cand["task"]["id"].as_u64().unwrap(), paused_id);

    // Save anyway with a fresh correlation -> creates a second task.
    let copy = send(
        &server.url("/same.bin"),
        Some("same.bin"),
        Some(body.len() as u64),
        "dup-copy",
        true,
        true,
    )
    .await;
    assert_eq!(copy["disposition"], "accepted");
    let copy_id = copy["task"]["id"].as_u64().unwrap();
    assert_ne!(copy_id, first_id);
    wait_for_state(&client, copy_id, |s| *s == TaskState::Done).await;
    // Remove the first task; retrying its old correlation creates a fresh task.
    client
        .request(IpcCommand::Remove {
            id: sluice_core::TaskId(first_id),
            delete_file: false,
        })
        .await
        .unwrap();
    let recreated = send(
        &server.url("/same.bin"),
        Some("same.bin"),
        Some(body.len() as u64),
        "dup-1",
        false,
        false,
    )
    .await;
    assert!(matches!(
        recreated["disposition"].as_str(),
        Some("accepted" | "possible_duplicate")
    ));
    assert_ne!(recreated["task"]["id"], first_id);
    assert_ne!(recreated["reused"], true);
    daemon.kill();
}

#[tokio::test]
async fn real_daemon_priority_finishes_byte_exact_and_keeps_manual_pause_across_restart() {
    let server = TestServer::start().await;
    let normal_bytes = pattern(128 * 1024, 31);
    let priority_bytes = pattern(128 * 1024, 32);
    let paused_bytes = pattern(64 * 1024, 33);
    for (path, body) in [
        ("/held.bin", pattern(256 * 1024, 30)),
        ("/normal.bin", normal_bytes.clone()),
        ("/priority.bin", priority_bytes.clone()),
        ("/paused.bin", paused_bytes),
    ] {
        server.set(
            path,
            Route {
                body,
                bytes_per_sec: Some(256 * 1024),
                ..Route::default()
            },
        );
    }
    let home = Home::new();
    let pipe = random_pipe("prio-e2e");
    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    client
        .request(IpcCommand::SetSettings {
            only: None,
            settings: Settings {
                download_dir: home.downloads(),
                connections: 1,
                max_active: 1,
                ..Settings::default()
            },
        })
        .await
        .unwrap();
    let add = |name: &str| add_task_command(&server.url(&format!("/{name}")), Some(name));
    let held = task_id(client.request(add("held.bin")).await.unwrap());
    let normal = task_id(client.request(add("normal.bin")).await.unwrap());
    let priority = task_id(client.request(add("priority.bin")).await.unwrap());
    let manual_paused = task_id(client.request(add("paused.bin")).await.unwrap());
    wait_for_state(&client, held, |s| *s == TaskState::Running).await;
    client
        .request(IpcCommand::Pause {
            id: sluice_core::TaskId(manual_paused),
        })
        .await
        .unwrap();
    client
        .request(IpcCommand::SetQueuePriority {
            ids: vec![sluice_core::TaskId(priority)],
            prioritized: true,
        })
        .await
        .unwrap();
    client
        .request(IpcCommand::Pause {
            id: sluice_core::TaskId(held),
        })
        .await
        .unwrap();
    let prio_started = wait_for_state(&client, priority, |s| {
        matches!(s, TaskState::Running | TaskState::Done)
    })
    .await;
    assert!(matches!(
        prio_started.state,
        TaskState::Running | TaskState::Done
    ));
    let Reply::Task { task: normal_view } = client
        .request(IpcCommand::Get {
            id: sluice_core::TaskId(normal),
        })
        .await
        .unwrap()
    else {
        panic!("normal task");
    };
    assert_ne!(
        normal_view.state,
        TaskState::Running,
        "normal waiter must not take the slot before the priority task"
    );
    let prio_done = wait_for_state(&client, priority, |s| *s == TaskState::Done).await;
    let norm_done = wait_for_state(&client, normal, |s| *s == TaskState::Done).await;
    assert!(prio_done.finished_unix.unwrap() <= norm_done.finished_unix.unwrap());
    assert_eq!(
        fs::read(home.downloads().join(&prio_done.file_name)).unwrap(),
        priority_bytes
    );
    assert_eq!(
        fs::read(home.downloads().join(&norm_done.file_name)).unwrap(),
        normal_bytes
    );
    daemon.kill();

    let mut daemon = Daemon::start(&home, &pipe, &[]);
    let client = daemon.connect(Duration::from_secs(10)).await;
    let Reply::Task { task } = client
        .request(IpcCommand::Get {
            id: sluice_core::TaskId(manual_paused),
        })
        .await
        .unwrap()
    else {
        panic!("task");
    };
    assert_eq!(task.state, TaskState::Paused);
    daemon.kill();
}

#[tokio::test]
async fn after_all_waits_while_full_screen_then_counts_down_and_cancels() {
    use sluice_core::protocol::AfterAction;

    let server = TestServer::start().await;
    let bytes = pattern(4096, 9);
    server.set(
        "/after.bin",
        Route {
            body: bytes.clone(),
            ..Route::default()
        },
    );
    let home = Home::new();
    let desktop = home.path().join("desktop");
    // Simulate a full-screen game (QUNS_RUNNING_D3D_FULL_SCREEN = 3).
    fs::write(&desktop, "3").expect("desktop");

    let pipe = random_pipe("after-fullscreen");
    let mut command = Command::new(EXE);
    command
        .args(["--no-tray", "--no-window", "--background"])
        .env("SLUICE_HOME", home.path())
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_DESKTOP_STATE", format!("@{}", desktop.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().expect("spawn sluice");
    let mut daemon = Daemon {
        child,
        pipe: pipe.clone(),
        home: home.path().to_path_buf(),
    };
    let client = daemon.connect(Duration::from_secs(10)).await;
    set_download_dir(&client, &home).await;

    let Reply::Surroundings { found } = client
        .request(IpcCommand::SetAfterAction {
            action: AfterAction::Sleep,
        })
        .await
        .expect("arm sleep")
    else {
        panic!("expected surroundings");
    };
    assert_eq!(found.after.action, AfterAction::Sleep);
    assert_eq!(found.after.countdown_secs, None);

    let id = task_id(
        client
            .request(add_task_command(&server.url("/after.bin"), None))
            .await
            .expect("add task"),
    );
    let done = wait_for_state(&client, id, |s| *s == TaskState::Done).await;
    assert_eq!(fs::read(done.dir.join(&done.file_name)).unwrap(), bytes);

    // Wait past one 1-second tick while still full-screen: must NOT start countdown.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let Reply::Surroundings { found } = client
        .request(IpcCommand::Surroundings)
        .await
        .expect("surroundings full-screen")
    else {
        panic!("expected surroundings");
    };
    assert_eq!(found.after.action, AfterAction::Sleep);
    assert_eq!(
        found.after.countdown_secs, None,
        "must not start countdown while full-screen"
    );

    // Exit full-screen (QUNS_ACCEPTS_NOTIFICATIONS = 5): countdown must start promptly.
    fs::write(&desktop, "5").expect("desktop free");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut started = None;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let Reply::Surroundings { found } = client
            .request(IpcCommand::Surroundings)
            .await
            .expect("surroundings free")
        else {
            panic!("expected surroundings");
        };
        if let Some(secs) = found.after.countdown_secs {
            started = Some(secs);
            break;
        }
    }
    // Cancel immediately so the test never sleeps the real system!
    let Reply::Surroundings { found } = client
        .request(IpcCommand::SetAfterAction {
            action: AfterAction::None,
        })
        .await
        .expect("cancel after action")
    else {
        panic!("expected surroundings");
    };
    assert_eq!(found.after.action, AfterAction::None);
    assert_eq!(found.after.countdown_secs, None);

    let secs = started.expect("countdown should start after leaving full-screen");
    assert!((1..=60).contains(&secs), "unexpected countdown: {secs}");
    daemon.kill();
}
