//! The Neat Download Manager extension against a real `sluice` process, on a port of
//! its own. Nothing here touches port 10007 or shows a window.

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use sluice_core::protocol::{BridgeStatus, Command as IpcCommand, Reply, Startup};
use sluice_core::{CaptureMode, Settings, TaskState, TaskView};
use sluice_ipc::Client;
use sluice_testserver::{Route, TestServer, pattern};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest};
use tokio_tungstenite::{WebSocketStream, client_async};

const ORIGIN: &str = "chrome-extension://cpcifbdmkopohnnofedkjghjiclmhdah";
/// What Windows calls a desktop that takes notifications, and one with a game on it.
const FREE_DESKTOP: &str = "5";
const GAME: &str = "3";
const LIMIT: Duration = Duration::from_secs(20);

struct Running {
    child: Child,
    home: TempDir,
    _bin: TempDir,
    client: Client,
    port: u16,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port")
        .port()
}

impl Running {
    /// Starts a copy of the service with the stand-in window program next to it.
    async fn start(port: u16, change: impl FnOnce(&mut Settings)) -> Self {
        Self::start_on(FREE_DESKTOP, port, change).await
    }

    async fn start_on(desktop: &str, port: u16, change: impl FnOnce(&mut Settings)) -> Self {
        let home = tempfile::tempdir().expect("home");
        let bin = tempfile::tempdir().expect("bin");
        let exe = bin.path().join("sluice.exe");
        fs::copy(env!("CARGO_BIN_EXE_sluice"), &exe).expect("copy service");
        fs::copy(
            env!("CARGO_BIN_EXE_fake-window"),
            bin.path().join("sluice-window.exe"),
        )
        .expect("copy window");
        let pipe = format!("sluice-ndm-{}-{port}", std::process::id());
        let child = Command::new(&exe)
            .arg("--no-tray")
            .env("SLUICE_HOME", home.path())
            .env("SLUICE_PIPE", &pipe)
            .env("SLUICE_DESKTOP_STATE", desktop)
            .env("SLUICE_NDM_PORT", port.to_string())
            .env("SLUICE_FAKE_WINDOW_LOG", home.path().join("window.log"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start service");
        let deadline = Instant::now() + LIMIT;
        let client = loop {
            match Client::connect(&pipe).await {
                Ok(client) => break client,
                Err(err) => assert!(Instant::now() < deadline, "no service: {err:?}"),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let running = Self {
            child,
            home,
            _bin: bin,
            client,
            port,
        };
        let mut settings = Settings {
            download_dir: running.downloads(),
            capture: CaptureMode::Direct,
            ..Settings::default()
        };
        change(&mut settings);
        running.settings(settings).await;
        running
    }

    fn downloads(&self) -> PathBuf {
        self.home.path().join("downloads")
    }

    async fn settings(&self, settings: Settings) {
        let reply = self.client.request(IpcCommand::SetSettings {
            only: None,
            settings,
        });
        assert_eq!(reply.await.expect("settings"), Reply::Ok);
    }

    async fn status(&self) -> BridgeStatus {
        match self.client.request(IpcCommand::BridgeStatus).await {
            Ok(Reply::Bridge { status }) => status,
            other => panic!("unexpected: {other:?}"),
        }
    }

    async fn wait_status(&self, want: BridgeStatus) {
        let deadline = Instant::now() + LIMIT;
        while self.status().await != want {
            assert!(Instant::now() < deadline, "never became {want:?}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn wait_done(&self, count: usize) -> Vec<TaskView> {
        let deadline = Instant::now() + LIMIT;
        loop {
            let Ok(Reply::Tasks { tasks }) = self.client.request(IpcCommand::List).await else {
                panic!("no list");
            };
            if tasks.iter().filter(|t| t.state == TaskState::Done).count() >= count {
                return tasks;
            }
            assert!(Instant::now() < deadline, "not finished: {tasks:?}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn browser(
        &self,
        origin: &str,
    ) -> Result<WebSocketStream<TcpStream>, tungstenite::Error> {
        let mut request = format!("ws://127.0.0.1:{}/download", self.port).into_client_request()?;
        let headers = request.headers_mut();
        headers.insert("Origin", origin.parse().expect("origin"));
        headers.insert("User-Agent", "Test Browser/9".parse().expect("agent"));
        headers.insert(
            "Sec-WebSocket-Protocol",
            "neatextension.v1".parse().expect("protocol"),
        );
        let stream = TcpStream::connect(("127.0.0.1", self.port)).await?;
        let (socket, response) = client_async(request, stream).await?;
        assert_eq!(
            response.headers()["Sec-WebSocket-Protocol"],
            "neatextension.v1"
        );
        Ok(socket)
    }
}

async fn text(socket: &mut WebSocketStream<TcpStream>) -> String {
    let message = tokio::time::timeout(LIMIT, socket.next()).await;
    match message.expect("in time").expect("open").expect("message") {
        Message::Text(text) => text.to_string(),
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test]
async fn the_extension_hands_over_links_and_forms() {
    let server = TestServer::start().await;
    let file = pattern(300_000, 3);
    for path in ["/f.zip", "/export.csv"] {
        server.set(
            path,
            Route {
                body: file.clone(),
                accept_post: true,
                require_header: Some(("cookie".into(), "sid=TOPSECRET".into())),
                ..Route::default()
            },
        );
    }
    let running = Running::start(free_port(), |_| {}).await;
    running
        .wait_status(BridgeStatus::Listening { browsers: 0 })
        .await;
    let mut socket = running.browser(ORIGIN).await.expect("connect");
    assert_eq!(text(&mut socket).await, "nowaiting");
    assert_eq!(text(&mut socket).await, "ShowPanelChrome=1");
    running
        .wait_status(BridgeStatus::Listening { browsers: 1 })
        .await;

    socket
        .send(Message::text(format!(
            "1:GET\r\n2:{}\r\n6:normal\r\n4:Page\r\nReferer: https://p.test/x\r\nCookie: sid=TOPSECRET\r\n",
            server.url("/f.zip?sig=TOPSECRET")
        )))
        .await
        .expect("send");
    running.wait_done(1).await;
    socket
        .send(Message::text(format!(
            "1:POST\r\n2:{}\r\n6:normal\r\nCookie: sid=TOPSECRET\r\n7:7\r\n8:application/x-www-form-urlencoded\r\n__0NeatPostData9__:a=1&b=2",
            server.url("/export.csv")
        )))
        .await
        .expect("send");
    running.wait_done(2).await;

    for name in ["f.zip", "export.csv"] {
        assert_eq!(
            fs::read(running.downloads().join(name)).expect("file"),
            &file[..]
        );
    }
    let seen = server.seen();
    let value = |request: &sluice_testserver::Seen, name: &str| {
        request
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let get = seen
        .iter()
        .find(|s| s.path.starts_with("/f.zip"))
        .expect("get");
    assert_eq!(value(get, "user-agent").as_deref(), Some("Test Browser/9"));
    assert_eq!(value(get, "referer").as_deref(), Some("https://p.test/x"));
    let posts: Vec<_> = seen.iter().filter(|s| s.path == "/export.csv").collect();
    assert!(posts.iter().all(|s| s.method == "POST"), "{posts:?}");
    assert!(posts.iter().all(|s| s.body == b"a=1&b=2"), "{posts:?}");
    assert_eq!(
        value(posts[0], "content-type").as_deref(),
        Some("application/x-www-form-urlencoded")
    );
    for entry in fs::read_dir(running.home.path().join("logs")).expect("logs") {
        let log = fs::read_to_string(entry.expect("entry").path()).expect("log");
        assert!(!log.contains("TOPSECRET"), "{log}");
    }
}

#[tokio::test]
async fn web_pages_cannot_connect_and_settings_apply_at_once() {
    let running = Running::start(free_port(), |_| {}).await;
    running
        .wait_status(BridgeStatus::Listening { browsers: 0 })
        .await;
    let refused = running.browser("https://evil.test").await;
    assert!(
        matches!(&refused, Err(tungstenite::Error::Http(r)) if r.status() == 403),
        "{refused:?}"
    );

    let mut socket = running.browser(ORIGIN).await.expect("connect");
    text(&mut socket).await;
    text(&mut socket).await;
    let settings = Settings {
        download_dir: running.downloads(),
        ndm_panel: false,
        ..Settings::default()
    };
    running.settings(settings.clone()).await;
    assert_eq!(text(&mut socket).await, "ShowPanelChrome=0");
    running
        .settings(Settings {
            ndm_bridge: false,
            ..settings.clone()
        })
        .await;
    running.wait_status(BridgeStatus::Off).await;
    let end = tokio::time::timeout(LIMIT, socket.next())
        .await
        .expect("closed");
    assert!(
        !matches!(end, Some(Ok(Message::Text(_)))),
        "still connected: {end:?}"
    );
    running.settings(settings).await;
    running
        .wait_status(BridgeStatus::Listening { browsers: 0 })
        .await;
}

#[tokio::test]
async fn a_port_in_use_is_reported_and_taken_later() {
    let other = std::net::TcpListener::bind("127.0.0.1:0").expect("other program");
    let port = other.local_addr().expect("address").port();
    let running = Running::start(port, |_| {}).await;
    running.wait_status(BridgeStatus::Busy).await;
    drop(other);
    // A settings change makes it look again at once instead of after the pause.
    running
        .settings(Settings {
            download_dir: running.downloads(),
            ndm_panel: false,
            ..Settings::default()
        })
        .await;
    running
        .wait_status(BridgeStatus::Listening { browsers: 0 })
        .await;
}

/// What the stand-in window program was started with, once `want` is among it.
async fn windows(running: &Running, want: &str) -> String {
    let log = running.home.path().join("window.log");
    let deadline = Instant::now() + LIMIT;
    loop {
        let text = fs::read_to_string(&log).unwrap_or_default();
        if text.contains(want) {
            return text;
        }
        assert!(Instant::now() < deadline, "no {want}: {text:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_download_from_the_browser_opens_the_progress_window() {
    let server = TestServer::start().await;
    for path in ["/a.bin", "/b.bin", "/c.bin"] {
        server.set(
            path,
            Route {
                body: pattern(200_000, 5),
                bytes_per_sec: Some(100_000),
                ..Route::default()
            },
        );
    }
    let running = Running::start(free_port(), |_| {}).await;
    let mut socket = running.browser(ORIGIN).await.expect("connect");
    let link =
        |path: &str| Message::text(format!("1:GET\r\n2:{}\r\n6:normal\r\n", server.url(path)));
    socket.send(link("/a.bin")).await.expect("send");
    windows(&running, "--progress 1").await;

    // Switched off, and for downloads from elsewhere, there is none.
    running
        .settings(Settings {
            download_dir: running.downloads(),
            capture: CaptureMode::Direct,
            progress_window: false,
            ..Settings::default()
        })
        .await;
    socket.send(link("/b.bin")).await.expect("send");
    running.wait_done(2).await;
    running
        .settings(Settings {
            download_dir: running.downloads(),
            capture: CaptureMode::Ask,
            ..Settings::default()
        })
        .await;
    // Asking first: the confirm window goes on as the progress window by itself.
    socket.send(link("/c.bin")).await.expect("send");
    let text = windows(&running, "--confirm 3").await;
    assert_eq!(text.matches("--progress").count(), 1, "{text}");
}

#[tokio::test]
async fn a_download_the_browser_tells_about_itself_opens_no_progress_window() {
    let server = TestServer::start().await;
    let running = Running::start(free_port(), |_| {}).await;
    for (n, quiet) in [(1, true), (2, false)] {
        let path = format!("/{n}.bin");
        server.set(&path, Route::default());
        let capture = serde_json::json!({
            "request": sluice_core::RequestSpec::new(server.url(&path)),
            "explicit": true,
            "quiet": quiet,
        });
        let command = serde_json::json!({ "cmd": "capture", "capture": capture });
        let command = serde_json::from_value::<IpcCommand>(command).expect("command");
        let reply = running.client.request(command).await;
        assert!(matches!(reply, Ok(Reply::Task { .. })), "{reply:?}");
        running.wait_done(n).await;
    }
    // Windows open in order, so the first one would be there by now.
    let text = windows(&running, "--progress 2").await;
    assert!(!text.contains("--progress 1"), "{text}");
}

/// Finishes one download with the finished window on, and waits until `seen` is in the
/// windows opened or the service's log. Returns the windows.
async fn finish_one(desktop: &str, seen: &str) -> String {
    let server = TestServer::start().await;
    server.set("/a.bin", Route::default());
    let change = |settings: &mut Settings| settings.done_window = true;
    let running = Running::start_on(desktop, free_port(), change).await;
    let task = sluice_core::NewTask::new(sluice_core::RequestSpec::new(server.url("/a.bin")));
    let reply = running.client.request(IpcCommand::Add { task }).await;
    assert!(matches!(reply, Ok(Reply::Task { .. })), "{reply:?}");
    running.wait_done(1).await;
    let deadline = Instant::now() + LIMIT;
    loop {
        let windows = fs::read_to_string(running.home.path().join("window.log"));
        let windows = windows.unwrap_or_default();
        let logs = fs::read_dir(running.home.path().join("logs"));
        let log: String = (logs.into_iter().flatten().flatten())
            .filter_map(|f| fs::read_to_string(f.path()).ok())
            .collect();
        if windows.contains(seen) || log.contains(seen) {
            return windows;
        }
        assert!(Instant::now() < deadline, "no {seen}: {windows:?}\n{log}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn the_finished_window_opens_when_asked_for() {
    finish_one(FREE_DESKTOP, "--done 1").await;
}

#[tokio::test]
async fn the_finished_window_stays_away_from_a_game() {
    let windows = finish_one(GAME, "finished window held back").await;
    assert!(!windows.contains("--done"), "{windows}");
}

#[tokio::test]
async fn the_finished_window_comes_after_the_game() {
    let folder = tempfile::tempdir().expect("folder");
    let desktop = folder.path().join("desktop");
    fs::write(&desktop, GAME).expect("game");
    let server = TestServer::start().await;
    server.set("/a.bin", Route::default());
    let change = |settings: &mut Settings| settings.done_window = true;
    let said = format!("@{}", desktop.display());
    let running = Running::start_on(&said, free_port(), change).await;
    let task = sluice_core::NewTask::new(sluice_core::RequestSpec::new(server.url("/a.bin")));
    let reply = running.client.request(IpcCommand::Add { task }).await;
    assert!(matches!(reply, Ok(Reply::Task { .. })), "{reply:?}");
    running.wait_done(1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let log = running.home.path().join("window.log");
    let opened = fs::read_to_string(log).unwrap_or_default();
    assert!(!opened.contains("--done"), "{opened}");
    fs::write(&desktop, FREE_DESKTOP).expect("free");
    windows(&running, "--done 1").await;
}

#[tokio::test]
async fn the_service_says_what_it_found_and_marks_a_wanted_end() {
    let mut running = Running::start(free_port(), |_| {}).await;
    let ask = async |command| running.client.request(command).await.expect("answer");
    let found = |reply| match reply {
        Reply::Surroundings { found } => found,
        other => panic!("unexpected: {other:?}"),
    };
    let first = found(ask(IpcCommand::Surroundings).await);
    // With a folder of its own it must leave the real registry alone.
    assert_eq!(first.startup, Startup::Unavailable);
    let change = IpcCommand::SetStartup { on: true };
    let refused = running.client.request(change).await;
    assert!(refused.is_err(), "{refused:?}");
    assert!(!first.extension);
    assert_eq!(first.extension_version, None);
    let expected_ext = running.home.path().join("extension");
    assert_eq!(first.extension_dir.as_deref(), Some(expected_ext.as_path()));

    // One-click unpack extracts the embedded bundle into SLUICE_HOME/extension.
    let unpacked = found(ask(IpcCommand::UnpackExtension).await);
    let own = env!("CARGO_PKG_VERSION");
    assert_eq!(unpacked.extension_version.as_deref(), Some(own));
    assert!(expected_ext.join("manifest.json").is_file());
    assert!(expected_ext.join("background.js").is_file());

    // Simulate an older unpacked extension on disk, then verify one-click update replaces it.
    fs::write(expected_ext.join("manifest.json"), r#"{"version":"0.1.0"}"#)
        .expect("downgrade manifest");
    fs::write(expected_ext.join("obsolete.js"), "old").expect("stale file");
    let downgraded = found(ask(IpcCommand::Surroundings).await);
    assert_eq!(downgraded.extension_version.as_deref(), Some("0.1.0"));

    let updated = found(ask(IpcCommand::UnpackExtension).await);
    assert_eq!(updated.extension_version.as_deref(), Some(own));
    assert!(!expected_ext.join("obsolete.js").exists());

    ask(IpcCommand::ExtensionHere).await;
    assert!(found(ask(IpcCommand::Surroundings).await).extension);

    let home = running.home.path().to_path_buf();
    assert!(!sluice_core::home::stopped(&home));
    assert_eq!(ask(IpcCommand::Quit).await, Reply::Ok);
    let deadline = Instant::now() + LIMIT;
    while running.child.try_wait().expect("wait").is_none() {
        assert!(Instant::now() < deadline, "still there");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(sluice_core::home::stopped(&home));
}

#[tokio::test]
async fn an_existing_outdated_extension_folder_syncs_offline_on_startup() {
    let home = tempfile::tempdir().expect("home");
    let ext = home.path().join("extension");
    fs::create_dir_all(&ext).expect("ext dir");
    fs::write(ext.join("manifest.json"), r#"{"version":"0.1.0"}"#).expect("old manifest");
    fs::write(ext.join("legacy.js"), "old").expect("legacy file");

    let pipe = format!(
        "sluice-ndm-extsync-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_sluice"))
        .args(["--no-tray", "--no-window"])
        .env("SLUICE_HOME", home.path())
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_NDM_PORT", free_port().to_string())
        .spawn()
        .expect("spawn daemon");
    let deadline = Instant::now() + LIMIT;
    let client = loop {
        match Client::connect(&pipe).await {
            Ok(client) => break client,
            Err(err) => assert!(Instant::now() < deadline, "no service: {err:?}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let own = env!("CARGO_PKG_VERSION");
    loop {
        if let Ok(Reply::Surroundings { found }) = client.request(IpcCommand::Surroundings).await
            && found.extension_version.as_deref() == Some(own)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "offline extension sync timed out"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(!ext.join("legacy.js").exists());
    assert!(ext.join("background.js").is_file());
    let _ = client.request(IpcCommand::Quit).await;
    let _ = child.wait();
}
