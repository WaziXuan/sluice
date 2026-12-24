//! Integration tests for side-effect-free `diag` in `sluice-host` (Task 06 Batch 2).

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use serde_json::{Value, json};
use sluice_core::protocol::{BridgeStatus, Command, Event, PROTOCOL_VERSION, Reply};
use sluice_core::{BoxFuture, CaptureMode, Error, ErrorKind};
use sluice_ipc::{Handler, serve};
use tokio_util::sync::CancellationToken;

struct DiagFakeDaemon {
    app_version: String,
    capture: CaptureMode,
    bridge: Mutex<Option<Result<BridgeStatus, Error>>>,
    hello_error: Mutex<Option<Error>>,
    events: tokio::sync::broadcast::Sender<Event>,
}

impl DiagFakeDaemon {
    fn new(
        app_version: &str,
        capture: CaptureMode,
        bridge: Option<Result<BridgeStatus, Error>>,
    ) -> Arc<Self> {
        let (events, _) = tokio::sync::broadcast::channel(8);
        Arc::new(Self {
            app_version: app_version.to_string(),
            capture,
            bridge: Mutex::new(bridge),
            hello_error: Mutex::new(None),
            events,
        })
    }
}

impl Handler for DiagFakeDaemon {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        Box::pin(async move {
            match command {
                Command::Hello { version } => {
                    if let Some(err) = self.hello_error.lock().unwrap().clone() {
                        return Reply::Error { error: err };
                    }
                    Reply::Hello {
                        version,
                        app_version: self.app_version.clone(),
                        capture: self.capture,
                        capture_min_bytes: 2 * 1024 * 1024,
                        capture_skip_ext: vec!["txt".into()],
                        features: Vec::new(),
                    }
                }
                Command::BridgeStatus => match self.bridge.lock().unwrap().clone() {
                    Some(Ok(status)) => Reply::Bridge { status },
                    Some(Err(error)) => Reply::Error { error },
                    None => Reply::Error {
                        error: Error::new(ErrorKind::InvalidInput, "unsupported"),
                    },
                },
                _ => Reply::Error {
                    error: Error::new(ErrorKind::InvalidInput, "unsupported"),
                },
            }
        })
    }

    fn events(&self) -> tokio::sync::broadcast::Receiver<Event> {
        self.events.subscribe()
    }
}

async fn start_diag_daemon(
    pipe: &str,
    daemon: Arc<DiagFakeDaemon>,
) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let stop = CancellationToken::new();
    let join = tokio::spawn({
        let handler: Arc<dyn Handler> = daemon;
        let stop = stop.clone();
        let pipe = pipe.to_string();
        async move {
            let _ = serve(&pipe, handler, stop).await;
        }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(client) = tokio::time::timeout(
            Duration::from_millis(500),
            sluice_ipc::Client::connect(pipe),
        )
        .await
        .unwrap_or_else(|_| Err(Error::new(ErrorKind::Timeout, "probe")))
        {
            drop(client);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "fake daemon did not start"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    (stop, join)
}

fn host_origin() -> String {
    format!("chrome-extension://{}/", sluice_cli::ids::EXTENSION_IDS[0])
}

fn find_check<'a>(diag: &'a Value, id: &str) -> &'a Value {
    diag["checks"]
        .as_array()
        .expect("checks must be array")
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("missing check {id} in {diag}"))
}

#[tokio::test]
async fn host_hello_matches_batch1_bytes() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("diag-legacy");
    let daemon = DiagFakeDaemon::new("0.2.0", CaptureMode::Ask, None);
    let (stop, join) = start_diag_daemon(&pipe, daemon).await;
    let mut child = spawn_host(&pipe, home.path(), &host_origin());
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    write_frame_async(&mut stdin, br#"{"seq":1,"cmd":"hello","version":1}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    drop(stdin);
    assert!(child.wait().await.unwrap().success());
    stop.cancel();
    join.await.unwrap();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        include_str!("fixtures/batch1-hello.json").trim_end()
    );
}

#[tokio::test]
async fn host_diag_external_listener_cannot_establish_either_bridge() {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert_ne!(port, 10007);
    listener.set_nonblocking(true).unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("diag-ndm-only");
    let mut child = sluice_host(&pipe, home.path(), &host_origin())
        .env("SLUICE_NDM_PORT", port.to_string())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    write_frame_async(&mut stdin, br#"{"seq":1,"cmd":"diag","version":1}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    drop(stdin);
    assert!(child.wait().await.unwrap().success());
    let reply: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(reply["own_bridge"], "disconnected");
    assert_eq!(reply["ndm_bridge"], "unknown");
    assert!(reply.get("ndm_browsers").is_none());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn host_diag_reports_healthy_daemon_and_separates_ndm_bridge() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("diag-ok");
    let daemon = DiagFakeDaemon::new(
        "0.2.0",
        CaptureMode::Ask,
        Some(Ok(BridgeStatus::Listening { browsers: 0 })),
    );
    let (stop, join) = start_diag_daemon(&pipe, daemon.clone()).await;
    let mut child = spawn_host(&pipe, home.path(), &host_origin());
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let req = json!({
        "seq": 1,
        "cmd": "diag",
        "version": PROTOCOL_VERSION,
        "ext_version": "0.1.5",
    });
    write_frame_async(&mut stdin, req.to_string().as_bytes())
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("diag reply");
    let text = String::from_utf8(body.clone()).unwrap();
    let val: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(val["seq"], 1);
    assert_eq!(val["reply"], "diag");
    assert_eq!(val["protocol"], PROTOCOL_VERSION);
    assert_eq!(val["own_bridge"], "connected");
    assert_eq!(val["ndm_bridge"], "idle");
    assert_eq!(val["app_version"], "0.2.0");
    assert_eq!(val["ext_version"], "0.1.5");
    assert_eq!(val["capture"], "ask");
    assert!(
        val["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "diag"),
        "features must advertise diag"
    );

    let host_check = find_check(&val, "host_binary");
    assert_eq!(host_check["status"], "ok");
    assert_eq!(find_check(&val, "pipe_reachable")["status"], "ok");
    assert_eq!(find_check(&val, "daemon_answering")["status"], "ok");
    assert_eq!(find_check(&val, "protocol_compat")["status"], "ok");
    let ver_check = find_check(&val, "version_compare");
    assert_eq!(ver_check["status"], "fail");
    assert_eq!(ver_check["code"], "EXT_OUTDATED");
    assert!(val["ext_expected"].is_string());
    assert_eq!(find_check(&val, "ndm_bridge")["code"], "NDM_IDLE");

    // Busy NDM port is never reported as own bridge disconnected or failed.
    *daemon.bridge.lock().unwrap() = Some(Ok(BridgeStatus::Busy));
    write_frame_async(
        &mut stdin,
        br#"{"seq":2,"cmd":"diag","version":1,"ext_version":"99.0"}"#,
    )
    .await
    .unwrap();
    let body2 = read_frame_async(&mut stdout).await.unwrap();
    let val2: Value = serde_json::from_slice(&body2).unwrap();
    assert_eq!(val2["own_bridge"], "connected");
    assert_eq!(val2["ndm_bridge"], "busy");
    assert_eq!(
        find_check(&val2, "version_compare")["code"],
        "VERSION_DIFF_COMPAT"
    );

    // Off and connected NDM states stay distinct.
    *daemon.bridge.lock().unwrap() = Some(Ok(BridgeStatus::Off));
    write_frame_async(&mut stdin, br#"{"seq":3,"cmd":"diag","version":1}"#)
        .await
        .unwrap();
    let val3: Value =
        serde_json::from_slice(&read_frame_async(&mut stdout).await.unwrap()).unwrap();
    assert_eq!(val3["ndm_bridge"], "off");

    *daemon.bridge.lock().unwrap() = Some(Ok(BridgeStatus::Listening { browsers: 2 }));
    write_frame_async(&mut stdin, br#"{"seq":4,"cmd":"diag","version":1}"#)
        .await
        .unwrap();
    let val4: Value =
        serde_json::from_slice(&read_frame_async(&mut stdout).await.unwrap()).unwrap();
    assert_eq!(val4["ndm_bridge"], "connected");
    assert_eq!(val4["ndm_browsers"], 2);

    // Zero sensitive leakage: no pipe name, SLUICE_HOME, or local executable paths.
    assert!(!text.contains(&pipe), "pipe leaked: {text}");
    assert!(
        !text.contains(&home.path().to_string_lossy().to_string()),
        "home leaked: {text}"
    );
    assert!(!text.contains("\\"), "windows path leaked: {text}");
    assert!(!text.contains("/Users/"), "user path leaked: {text}");

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), join).await;
}

#[tokio::test]
async fn host_diag_missing_daemon_and_bad_protocol_return_safe_codes() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("diag-missing");
    let mut child = spawn_host(&pipe, home.path(), &host_origin());
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    // 1. Daemon not running (no autostart).
    write_frame_async(
        &mut stdin,
        br#"{"seq":1,"cmd":"diag","version":1,"ext_version":"0.1.5"}"#,
    )
    .await
    .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("diag reply");
    let text = String::from_utf8(body.clone()).unwrap();
    let val: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(val["reply"], "diag");
    assert_eq!(val["own_bridge"], "disconnected");
    assert_eq!(val["ndm_bridge"], "unknown");
    assert_eq!(find_check(&val, "pipe_reachable")["status"], "fail");
    assert_eq!(find_check(&val, "daemon_answering")["status"], "fail");
    assert!(!text.contains(&pipe), "pipe leaked: {text}");
    assert!(
        !text.contains(&home.path().to_string_lossy().to_string()),
        "home leaked: {text}"
    );

    // 2. Protocol mismatch.
    write_frame_async(&mut stdin, br#"{"seq":2,"cmd":"diag","version":99}"#)
        .await
        .unwrap();
    let val2: Value =
        serde_json::from_slice(&read_frame_async(&mut stdout).await.unwrap()).unwrap();
    assert_eq!(val2["reply"], "diag");
    assert_eq!(val2["own_bridge"], "incompatible");
    assert_eq!(find_check(&val2, "protocol_compat")["status"], "fail");
    assert_eq!(
        find_check(&val2, "protocol_compat")["code"],
        "PROTOCOL_MISMATCH"
    );

    // 3. Missing protocol version.
    write_frame_async(&mut stdin, br#"{"seq":3,"cmd":"diag"}"#)
        .await
        .unwrap();
    let val3: Value =
        serde_json::from_slice(&read_frame_async(&mut stdout).await.unwrap()).unwrap();
    assert_eq!(val3["reply"], "diag");
    assert_eq!(val3["own_bridge"], "incompatible");
    assert_eq!(
        find_check(&val3, "protocol_compat")["code"],
        "PROTOCOL_MISSING"
    );

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

#[tokio::test]
async fn host_diag_sanitizes_untrusted_ext_version_and_handles_old_daemon_without_bridge() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("diag-sanitize");
    let daemon = DiagFakeDaemon::new("0.2.0", CaptureMode::Direct, None);
    let (stop, join) = start_diag_daemon(&pipe, daemon).await;
    let mut child = spawn_host(&pipe, home.path(), &host_origin());
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let bad = json!({
        "seq": 1,
        "cmd": "diag",
        "version": PROTOCOL_VERSION,
        "ext_version": "../../C:/Users/secret?token=abc",
    });
    write_frame_async(&mut stdin, bad.to_string().as_bytes())
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    let text = String::from_utf8(body.clone()).unwrap();
    let val: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(val["reply"], "diag");
    assert_eq!(val["own_bridge"], "connected");
    assert_eq!(val["ndm_bridge"], "unknown");
    assert!(val["ext_version"].is_null());
    assert_eq!(
        find_check(&val, "version_compare")["code"],
        "EXT_VERSION_UNKNOWN"
    );
    assert!(!text.contains("secret"));
    assert!(!text.contains("token="));
    assert!(!text.contains("C:/Users"));

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), join).await;
}

#[tokio::test]
async fn host_diag_does_not_leak_sensitive_data_from_daemon_errors() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("diag-err-leak");
    let daemon = DiagFakeDaemon::new("0.2.0", CaptureMode::Ask, None);
    let (stop, join) = start_diag_daemon(&pipe, daemon.clone()).await;
    *daemon.hello_error.lock().unwrap() = Some(Error::new(
        ErrorKind::Io,
        "C:\\Users\\alice\\secret.txt?token=xyz999",
    ));
    let mut child = spawn_host(&pipe, home.path(), &host_origin());
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    write_frame_async(
        &mut stdin,
        br#"{"seq":1,"cmd":"diag","version":1,"ext_version":"0.1.5"}"#,
    )
    .await
    .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    let text = String::from_utf8(body.clone()).unwrap();
    let val: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(val["reply"], "diag");
    assert_eq!(val["own_bridge"], "disconnected");
    assert_eq!(find_check(&val, "daemon_answering")["status"], "fail");
    assert!(!text.contains("alice"));
    assert!(!text.contains("secret"));
    assert!(!text.contains("xyz999"));
    assert!(!text.contains(&pipe));
    assert!(!text.contains(&home.path().to_string_lossy().to_string()));

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), join).await;
}

#[tokio::test]
async fn host_diag_failure_frames_exclude_environment_and_daemon_canaries() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("diag-canary");
    let profile = std::env::var_os("USERPROFILE").unwrap();
    let username = std::path::Path::new(&profile)
        .file_name()
        .unwrap()
        .to_string_lossy();
    let query = "diag_nonce=cli_leak_canary";
    let home_text = home.path().to_string_lossy();
    let details = format!("{home_text} {pipe} {username} http://127.0.0.1/?{query}");
    let daemon = DiagFakeDaemon::new("0.2.0", CaptureMode::Ask, None);
    let (stop, join) = start_diag_daemon(&pipe, daemon.clone()).await;
    let mut child = sluice_host(&pipe, home.path(), &host_origin())
        .env("USERPROFILE", &profile)
        .env("SLUICE_DIAG_TEST_QUERY", query)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    for (seq, (kind, message, pipe_code, daemon_code)) in [
        (
            ErrorKind::Timeout,
            format!("the Sluice service is busy; try again: {details}"),
            "PIPE_BUSY",
            "DAEMON_TIMEOUT",
        ),
        (
            ErrorKind::Timeout,
            details.clone(),
            "PIPE_OK",
            "DAEMON_TIMEOUT",
        ),
        (
            ErrorKind::InvalidInput,
            format!("unexpected protocol version marker in {details}"),
            "PIPE_OK",
            "DAEMON_MALFORMED",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        *daemon.hello_error.lock().unwrap() = Some(Error::new(kind, message));
        let request = json!({"seq":seq,"cmd":"diag","version":1,"ext_version":details});
        write_frame_async(&mut stdin, request.to_string().as_bytes())
            .await
            .unwrap();
        let body = read_frame_async(&mut stdout).await.unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        let reply: Value = serde_json::from_slice(&body).unwrap();
        for (index, canary) in [home_text.as_ref(), &pipe, &username, query]
            .into_iter()
            .enumerate()
        {
            let escaped = serde_json::to_string(canary).unwrap();
            assert!(
                !text.contains(canary) && !text.contains(&escaped[1..escaped.len() - 1]),
                "case {seq}, canary {index}"
            );
        }
        assert_eq!(find_check(&reply, "pipe_reachable")["code"], pipe_code);
        assert_eq!(find_check(&reply, "daemon_answering")["code"], daemon_code);
    }
    stop.cancel();
    join.await.unwrap();
    let request = json!({"seq":4,"cmd":"diag","version":1,"ext_version":username});
    write_frame_async(&mut stdin, request.to_string().as_bytes())
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    drop(stdin);
    assert!(child.wait().await.unwrap().success());
    let text = std::str::from_utf8(&body).unwrap();
    for (index, canary) in [home_text.as_ref(), &pipe, &username, query]
        .into_iter()
        .enumerate()
    {
        let escaped = serde_json::to_string(canary).unwrap();
        assert!(
            !text.contains(canary) && !text.contains(&escaped[1..escaped.len() - 1]),
            "stopped, canary {index}"
        );
    }
    let reply: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        find_check(&reply, "daemon_answering")["code"],
        "DAEMON_NOT_RUNNING"
    );
}
