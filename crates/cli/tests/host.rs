//! sluice-host subprocess tests: native messaging framing, command whitelist,
//! extension ID check and forwarding to a fake daemon over the pipe.

mod common;

use std::process::Stdio;
use std::time::Duration;

use common::*;
use serde_json::{Value, json};
use sluice_core::Settings;
use sluice_core::protocol::Command;
use tokio::io::AsyncWriteExt;

fn id() -> &'static str {
    sluice_cli::ids::EXTENSION_IDS[0]
}

#[tokio::test]
async fn host_rejects_a_wrong_origin_without_reading_stdin() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-origin");
    for origin in [
        "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/".to_string(),
        "https://example.test".to_string(),
        String::new(),
        format!("{}/extra", id()),
    ] {
        let output = sluice_host(&pipe, home.path(), &origin)
            .stdin(Stdio::null())
            .output()
            .await
            .expect("run host");
        assert!(
            !output.status.success(),
            "origin {origin:?} must be rejected"
        );
        assert!(output.stdout.is_empty());
    }
}

#[tokio::test]
async fn host_accepts_both_origin_forms_and_exits_when_stdin_closes() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-origin-ok");
    for origin in [format!("chrome-extension://{}/", id()), id().to_string()] {
        let output = sluice_host(&pipe, home.path(), &origin)
            .stdin(Stdio::null())
            .output()
            .await
            .expect("run host");
        assert_eq!(output.status.code(), Some(0), "origin {origin:?}");
        assert!(output.stdout.is_empty());
    }
}

#[tokio::test]
async fn host_hello_is_checked_locally_and_whitelist_is_enforced() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-local");
    let settings = Settings {
        capture: sluice_core::CaptureMode::Off,
        capture_min_bytes: 2 * 1024 * 1024,
        capture_skip_ext: vec!["txt".into()],
        ..Settings::default()
    };
    let running = start_daemon(&pipe, settings).await;
    let origin = format!("chrome-extension://{}/", id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    // hello with the right version -> forwards real daemon settings.
    write_frame_async(&mut stdin, br#"{"seq":1,"cmd":"hello","version":1}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("hello reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 1);
    assert_eq!(value["reply"], "hello");
    assert_eq!(value["version"], 1);
    assert_eq!(value["capture"], "off");
    assert_eq!(value["capture_min_bytes"], 2 * 1024 * 1024);
    assert_eq!(value["capture_skip_ext"], json!(["txt"]));
    assert!(value["app_version"].is_string());

    // Wrong version -> error.
    write_frame_async(&mut stdin, br#"{"seq":2,"cmd":"hello","version":42}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("version error");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 2);
    assert_eq!(value["reply"], "error");

    // Commands outside the whitelist are refused locally.
    for (seq, cmd) in [
        (3, "quit"),
        (4, "add"),
        (5, "set_settings"),
        (6, "subscribe"),
        (7, "remove"),
        (8, "relink"),
    ] {
        let frame = format!(r#"{{"seq":{seq},"cmd":"{cmd}"}}"#);
        write_frame_async(&mut stdin, frame.as_bytes())
            .await
            .unwrap();
        let body = read_frame_async(&mut stdout).await.expect("rejection");
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["seq"], seq);
        assert_eq!(value["reply"], "error", "{cmd}");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("不支持"),
            "{cmd}"
        );
    }

    // Closing stdin makes the host exit promptly with 0.
    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("host did not exit on stdin close")
        .unwrap();
    assert_eq!(status.code(), Some(0));
    running.shutdown().await;
}

#[tokio::test]
async fn host_forwards_capture_get_and_show_window_to_the_daemon() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-forward");
    let running = start_daemon(&pipe, Settings::default()).await;
    {
        let mut state = lock(&running.daemon.state);
        state.tasks.insert(
            5,
            task_view(
                5,
                sluice_core::TaskState::Running,
                "https://example.test/a.bin?x=1",
            ),
        );
        state.next_id = 5;
    }
    let origin = format!("chrome-extension://{}/", id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    // extension's `host.js` sends `capture` without a prior `hello`
    let capture = json!({
        "seq": 1,
        "cmd": "capture",
        "capture": {
            "request": {
                "url": "https://example.test/file.bin?token=verysecret",
                "headers": [["Cookie", "sid=verysecret"], ["Referer", "https://example.test/"]]
            },
            "kind": "http",
            "file_name": "file.bin",
            "size": 100,
            "page_title": "A page",
            "explicit": false
        }
    });
    write_frame_async(&mut stdin, capture.to_string().as_bytes())
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("capture reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 1);
    assert_eq!(value["reply"], "task");
    assert_eq!(value["task"]["file_name"], "file.bin");
    assert!(!String::from_utf8_lossy(&body).contains("verysecret"));

    // The daemon saw the capture, with its request intact and behind a real Hello.
    {
        let state = lock(&running.daemon.state);
        let sent = state
            .commands
            .iter()
            .find_map(|c| match c {
                Command::Capture { capture } => Some(capture.clone()),
                _ => None,
            })
            .expect("capture forwarded");
        assert_eq!(
            sent.request.url,
            "https://example.test/file.bin?token=verysecret"
        );
        assert_eq!(sent.request.headers.len(), 2);
        assert_eq!(sent.file_name.as_deref(), Some("file.bin"));
        assert!(
            state
                .commands
                .iter()
                .any(|c| matches!(c, Command::Hello { .. }))
        );
    }

    // get forwards too, and the reply carries the id and reply tag.
    write_frame_async(&mut stdin, br#"{"seq":2,"cmd":"get","id":5}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("get reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 2);
    assert_eq!(value["reply"], "task");
    assert_eq!(value["task"]["id"], 5);

    // get for a missing task is an error reply, not a closed stream.
    write_frame_async(&mut stdin, br#"{"seq":3,"cmd":"get","id":999}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("get error");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 3);
    assert_eq!(value["reply"], "error");
    assert_eq!(value["error"]["kind"], "not_found");

    // show_window forwards and answers ok.
    write_frame_async(&mut stdin, br#"{"seq":4,"cmd":"show_window"}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("show reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 4);
    assert_eq!(value["reply"], "ok");
    assert!(lock(&running.daemon.state).show_window_received);

    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("host exit")
        .unwrap();
    assert_eq!(status.code(), Some(0));
    running.shutdown().await;
}

#[tokio::test]
async fn host_reports_error_reply_when_daemon_is_missing() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-none");
    let origin = format!("chrome-extension://{}/", id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    write_frame_async(&mut stdin, br#"{"seq":1,"cmd":"get","id":1}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("error reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 1);
    assert_eq!(value["reply"], "error");
    assert_eq!(value["error"]["kind"], "not_found");

    // A bad Capture payload is rejected the same way.
    write_frame_async(&mut stdin, br#"{"seq":2,"cmd":"capture","capture":{}}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.expect("error reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 2);
    assert_eq!(value["reply"], "error");

    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("host exit")
        .unwrap();
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn host_handles_split_frames_and_garbage_without_writing_stdout() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-framing");
    let running = start_daemon(&pipe, Settings::default()).await;
    let origin = format!("chrome-extension://{}/", id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    // Garbage JSON frame: no reply, host stays alive.
    write_frame_async(&mut stdin, b"\xff\xfenot json at all")
        .await
        .unwrap();
    // Wrong JSON shape: no reply either.
    write_frame_async(&mut stdin, b"[1,2,3]").await.unwrap();

    // Half a frame: send the 4-byte length and the first bytes, pause, then the rest.
    let payload = br#"{"seq":7,"cmd":"hello","version":1}"#;
    let header = (payload.len() as u32).to_ne_bytes();
    stdin.write_all(&header).await.unwrap();
    stdin.write_all(&payload[..5]).await.unwrap();
    stdin.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    stdin.write_all(&payload[5..]).await.unwrap();
    stdin.flush().await.unwrap();
    let body = tokio::time::timeout(Duration::from_secs(5), read_frame_async(&mut stdout))
        .await
        .expect("half frame reply timed out")
        .expect("half frame reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 7);
    assert_eq!(value["reply"], "hello");

    // Byte-at-a-time delivery of a `hello` frame also reassembles.
    for byte in header.iter().chain(payload.iter()) {
        stdin.write_all(&[*byte]).await.unwrap();
        stdin.flush().await.unwrap();
    }
    let body = tokio::time::timeout(Duration::from_secs(5), read_frame_async(&mut stdout))
        .await
        .expect("byte frame reply timed out")
        .expect("byte frame reply");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["reply"], "hello");

    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("host exit")
        .unwrap();
    assert_eq!(status.code(), Some(0));
    running.shutdown().await;
}

#[tokio::test]
async fn host_exits_quietly_on_oversized_truncated_or_empty_input() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-badframes");

    // A declared length above 4 MiB: refused immediately, no output, exit 0.
    {
        let origin = format!("chrome-extension://{}/", id());
        let mut child = spawn_host(&pipe, home.path(), &origin);
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let len = 4u32 * 1024 * 1024 + 1;
        stdin.write_all(&len.to_ne_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("oversized host exit")
            .unwrap();
        assert_eq!(status.code(), Some(0));
        assert!(read_frame_async(&mut stdout).await.is_none());
    }

    // A zero-length frame is refused the same way.
    {
        let origin = format!("chrome-extension://{}/", id());
        let mut child = spawn_host(&pipe, home.path(), &origin);
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&0u32.to_ne_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        drop(stdin);
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("zero host exit")
            .unwrap();
        assert_eq!(status.code(), Some(0));
    }

    // Truncated body (length 50, only 3 bytes) then EOF: quiet exit.
    {
        let origin = format!("chrome-extension://{}/", id());
        let mut child = spawn_host(&pipe, home.path(), &origin);
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        stdin.write_all(&50u32.to_ne_bytes()).await.unwrap();
        stdin.write_all(b"abc").await.unwrap();
        stdin.flush().await.unwrap();
        drop(stdin);
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("truncated host exit")
            .unwrap();
        assert_eq!(status.code(), Some(0));
        assert!(read_frame_async(&mut stdout).await.is_none());
    }

    // Truncated header (2 bytes) then EOF: quiet exit.
    {
        let origin = format!("chrome-extension://{}/", id());
        let mut child = spawn_host(&pipe, home.path(), &origin);
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&[1, 0]).await.unwrap();
        stdin.flush().await.unwrap();
        drop(stdin);
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("short header host exit")
            .unwrap();
        assert_eq!(status.code(), Some(0));
    }

    // stdin closed immediately: exits without output.
    {
        let origin = format!("chrome-extension://{}/", id());
        let output = sluice_host(&pipe, home.path(), &origin)
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
}

#[tokio::test]
async fn host_survives_daemon_disappearing_between_frames() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-restart");
    let running = start_daemon(&pipe, Settings::default()).await;
    {
        let mut state = lock(&running.daemon.state);
        state.tasks.insert(
            1,
            task_view(1, sluice_core::TaskState::Done, "https://example.test/a"),
        );
        state.next_id = 1;
    }
    let origin = format!("chrome-extension://{}/", id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    write_frame_async(&mut stdin, br#"{"seq":1,"cmd":"get","id":1}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["reply"],
        "task"
    );

    // Daemon goes away: the next frame gets an error reply, not a hang or crash.
    running.shutdown().await;
    write_frame_async(&mut stdin, br#"{"seq":2,"cmd":"get","id":1}"#)
        .await
        .unwrap();
    let body = tokio::time::timeout(Duration::from_secs(10), read_frame_async(&mut stdout))
        .await
        .expect("reply after daemon stop")
        .expect("frame");
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["seq"], 2);
    assert_eq!(value["reply"], "error");

    // With the daemon gone, `hello` reports not_found instead of stale local defaults.
    write_frame_async(&mut stdin, br#"{"seq":3,"cmd":"hello","version":1}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["reply"], "error");
    assert_eq!(value["error"]["kind"], "not_found");

    // Once the daemon is back, the same host reconnects and answers `hello`.
    let restarted = start_daemon(&pipe, Settings::default()).await;
    write_frame_async(&mut stdin, br#"{"seq":4,"cmd":"hello","version":1}"#)
        .await
        .unwrap();
    let body = read_frame_async(&mut stdout).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["reply"],
        "hello"
    );
    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(0));
    restarted.shutdown().await;
}
