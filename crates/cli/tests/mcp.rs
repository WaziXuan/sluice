//! sluicectl mcp: protocol over stdio against a fake daemon.

mod common;

use common::*;
use serde_json::{Value, json};
use sluice_core::protocol::Command;
use sluice_core::{Settings, TaskState};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;

struct McpSession {
    child: Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    stderr: tokio::process::ChildStderr,
}

async fn start_mcp(pipe: &str, home: &std::path::Path) -> McpSession {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_sluicectl"));
    command
        .args(["mcp"])
        .env("SLUICE_PIPE", pipe)
        .env("SLUICE_HOME", home)
        .env("SLUICE_NO_AUTOSTART", "1")
        .env("SLUICE_LANG", "zh")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("spawn sluicectl mcp");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let stderr = child.stderr.take().unwrap();
    McpSession {
        child,
        stdin,
        stdout,
        stderr,
    }
}

impl McpSession {
    async fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_string(message).unwrap();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn send_raw(&mut self, text: &str) {
        self.stdin.write_all(text.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn recv(&mut self) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.stdout.read_line(&mut line),
        )
        .await
        .expect("mcp reply timed out")
        .expect("read mcp stdout");
        assert!(n > 0, "mcp closed stdout");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad json ({e}): {line:?}"))
    }

    async fn handshake(&mut self) {
        self.send(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}
        }))
        .await;
        let response = self.recv().await;
        assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
    }

    /// Calls one tool and gives its text, and whether it is an error.
    async fn call(&mut self, name: &str, arguments: Value) -> (String, bool) {
        self.send(&json!({
            "jsonrpc": "2.0", "id": 99, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .await;
        let response = self.recv().await;
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        (text.to_string(), result["isError"] == true)
    }

    async fn finish(mut self) -> (i32, String) {
        drop(self.stdin);
        let status = tokio::time::timeout(std::time::Duration::from_secs(10), self.child.wait())
            .await
            .expect("mcp did not exit after stdin closed")
            .expect("wait mcp");
        let mut stderr = String::new();
        use tokio::io::AsyncReadExt;
        let mut stderr_file = self.stderr;
        let _ = stderr_file.read_to_string(&mut stderr).await;
        (status.code().unwrap_or(-1), stderr)
    }
}

#[tokio::test]
async fn mcp_initialize_list_and_tool_calls_against_fake_daemon() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("mcp-basic");
    let downloads = home.path().join("dl");
    let settings = Settings {
        download_dir: downloads.clone(),
        ..Settings::default()
    };
    let running = start_daemon(&pipe, settings).await;
    {
        let mut state = lock(&running.daemon.state);
        state.tasks.insert(
            7,
            task_view(
                7,
                TaskState::Running,
                "https://example.test/a.bin?token=topsecret",
            ),
        );
        state.next_id = 7;
    }

    let mut mcp = start_mcp(&pipe, home.path()).await;
    mcp.handshake().await;

    // tools/list
    mcp.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .await;
    let listed = mcp.recv().await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "add_download",
            "list_downloads",
            "get_download",
            "wait_download",
            "probe_link",
            "pause_download",
            "resume_download",
            "pause_all_downloads",
            "resume_all_downloads",
            "tune_download",
            "set_speed_limit",
            "replace_link",
            "remove_download"
        ]
    );
    let remove = tools
        .iter()
        .find(|t| t["name"] == "remove_download")
        .unwrap();
    assert_eq!(
        remove["inputSchema"]["properties"]["delete_file"]["default"],
        false
    );

    // ping
    mcp.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}))
        .await;
    assert_eq!(mcp.recv().await["result"], json!({}));

    // add_download with options
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "add_download", "arguments": {
            "url": "https://example.test/new.bin?token=topsecret",
            "dir": downloads.join("sub"),
            "name": "renamed.bin",
            "connections": 5,
            "audio_url": "https://example.test/sound.m4a?token=topsecret"
        }}
    }))
    .await;
    let added = mcp.recv().await;
    assert_eq!(added["result"]["isError"], Value::Null);
    let text = added["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("topsecret"), "query leaked: {text}");
    let task: Value = serde_json::from_str(text).unwrap();
    assert_eq!(task["id"], 8);
    assert_eq!(task["url"], "https://example.test/new.bin");
    {
        let state = lock(&running.daemon.state);
        let sent = state
            .commands
            .iter()
            .find_map(|c| match c {
                Command::Add { task } => Some(task.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(sent.file_name.as_deref(), Some("renamed.bin"));
        assert_eq!(sent.connections, Some(5));
        assert_eq!(
            sent.request.sound_link().unwrap().url,
            "https://example.test/sound.m4a?token=topsecret"
        );
        assert_eq!(sent.dir.as_deref(), Some(downloads.join("sub").as_path()));
    }

    // list_downloads never exposes the query string
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": {"name": "list_downloads", "arguments": {}}
    }))
    .await;
    let listed = mcp.recv().await;
    let text = listed["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("topsecret"));
    let tasks: Value = serde_json::from_str(text).unwrap();
    assert_eq!(tasks.as_array().unwrap().len(), 2);

    // get_download
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 6, "method": "tools/call",
        "params": {"name": "get_download", "arguments": {"id": 7}}
    }))
    .await;
    let got = mcp.recv().await;
    let text = got["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("topsecret"));
    let task: Value = serde_json::from_str(text).unwrap();
    assert_eq!(task["id"], 7);
    assert_eq!(task["state"], "running");

    // pause_download / resume_download
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "pause_download", "arguments": {"id": 7}}
    }))
    .await;
    let paused = mcp.recv().await;
    let task: Value =
        serde_json::from_str(paused["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(task["state"], "paused");

    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 8, "method": "tools/call",
        "params": {"name": "resume_download", "arguments": {"id": 7}}
    }))
    .await;
    let resumed = mcp.recv().await;
    let task: Value =
        serde_json::from_str(resumed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(task["state"], "running");

    // remove_download: default keeps the file
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {"name": "remove_download", "arguments": {"id": 7}}
    }))
    .await;
    let removed = mcp.recv().await;
    let body: Value =
        serde_json::from_str(removed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["removed"], true);
    assert_eq!(body["delete_file"], false);
    assert_eq!(
        lock(&running.daemon.state).last_remove_delete_file,
        Some(false)
    );

    // remove_download with delete_file: true
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 10, "method": "tools/call",
        "params": {"name": "remove_download", "arguments": {"id": 8, "delete_file": true}}
    }))
    .await;
    let removed = mcp.recv().await;
    let body: Value =
        serde_json::from_str(removed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["delete_file"], true);
    assert_eq!(
        lock(&running.daemon.state).last_remove_delete_file,
        Some(true)
    );

    // Unknown tool -> JSON-RPC error; bad arguments -> tool error with isError.
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 11, "method": "tools/call",
        "params": {"name": "quit", "arguments": {}}
    }))
    .await;
    let unknown = mcp.recv().await;
    assert!(unknown["error"]["code"].is_i64());

    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 12, "method": "tools/call",
        "params": {"name": "get_download", "arguments": {"id": "abc"}}
    }))
    .await;
    let bad = mcp.recv().await;
    assert_eq!(bad["result"]["isError"], true);

    // Daemon error (missing task) becomes a tool error, not a protocol error.
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 13, "method": "tools/call",
        "params": {"name": "get_download", "arguments": {"id": 12345}}
    }))
    .await;
    let missing = mcp.recv().await;
    assert_eq!(missing["result"]["isError"], true);
    assert!(
        missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("找不到")
    );

    let (code, stderr) = mcp.finish().await;
    assert_eq!(code, 0, "stderr: {stderr}");
    running.shutdown().await;
}

#[tokio::test]
async fn mcp_protocol_errors_and_stdin_eof() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("mcp-proto");
    let running = start_daemon(&pipe, Settings::default()).await;
    let mut mcp = start_mcp(&pipe, home.path()).await;

    // Before initialize, tools/list is refused with the not-initialized code.
    mcp.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .await;
    let blocked = mcp.recv().await;
    assert_eq!(blocked["error"]["code"], -32002);

    // Malformed JSON gets a parse error with a null id.
    mcp.send_raw("{bad json\n").await;
    let parse = mcp.recv().await;
    assert_eq!(parse["error"]["code"], -32700);
    assert_eq!(parse["id"], Value::Null);

    mcp.handshake().await;

    // Unknown method.
    mcp.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}))
        .await;
    let unknown = mcp.recv().await;
    assert_eq!(unknown["error"]["code"], -32601);

    // Invalid params for tools/call.
    mcp.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {}}))
        .await;
    assert_eq!(mcp.recv().await["error"]["code"], -32602);

    // Notifications produce no output; the next request's reply is the very next line.
    mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled"}))
        .await;
    mcp.send(&json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}))
        .await;
    let pong = mcp.recv().await;
    assert_eq!(pong["id"], 4);
    assert_eq!(pong["result"], json!({}));

    // Only protocol JSON on stdout: every line already parsed above; now EOF exits 0.
    let (code, _stderr) = mcp.finish().await;
    assert_eq!(code, 0);
    running.shutdown().await;
}

#[tokio::test]
async fn mcp_tool_error_when_daemon_is_missing() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("mcp-none");
    let mut mcp = start_mcp(&pipe, home.path()).await;
    mcp.handshake().await;
    mcp.send(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "list_downloads", "arguments": {}}
    }))
    .await;
    let response = mcp.recv().await;
    assert_eq!(response["result"]["isError"], true);
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("后台"), "{text}");
    let (code, _stderr) = mcp.finish().await;
    assert_eq!(code, 0);
}

#[tokio::test]
async fn mcp_saves_only_in_the_download_folder_or_below() {
    let home = tempfile::TempDir::new().unwrap();
    let downloads = home.path().join("dl");
    let outside = home.path().join("Startup");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let junction = downloads.join("link");
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([&junction, &outside])
        .output()
        .unwrap();
    assert!(made.status.success());

    let pipe = unique_pipe_name("mcp-folder");
    let settings = Settings {
        download_dir: downloads.clone(),
        ..Settings::default()
    };
    let running = start_daemon(&pipe, settings).await;
    let mut mcp = start_mcp(&pipe, home.path()).await;
    mcp.handshake().await;

    let inside = |path: &str| downloads.join(path).display().to_string();
    for dir in [
        outside.display().to_string(),
        inside("..\\Startup"),
        inside("sub\\..\\..\\Startup"),
        inside("link"),
        inside("link\\new"),
        inside("a:stream"),
        format!("{}2", downloads.display()),
        format!("\\\\?\\{}", outside.display()),
        "\\\\127.0.0.1\\share".into(),
        "//127.0.0.1/share".into(),
        "sub".into(),
        ".".into(),
        "C:sub".into(),
        "\\sub".into(),
    ] {
        let (text, error) = mcp
            .call(
                "add_download",
                json!({"url": "https://example.test/run.bat", "dir": dir}),
            )
            .await;
        assert!(error, "{dir} was accepted: {text}");
    }
    assert!(
        !lock(&running.daemon.state)
            .commands
            .iter()
            .any(|c| matches!(c, Command::Add { .. }))
    );

    for dir in [
        downloads.display().to_string(),
        inside("new\\deeper"),
        inside("new\\..\\other"),
        downloads.display().to_string().to_uppercase(),
    ] {
        let (text, error) = mcp
            .call(
                "add_download",
                json!({"url": "https://example.test/a.bin", "dir": dir}),
            )
            .await;
        assert!(!error, "{dir}: {text}");
    }
    let _ = std::fs::remove_dir(&junction);
    mcp.finish().await;
    running.shutdown().await;
}

#[tokio::test]
async fn mcp_refuses_what_it_does_not_understand() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("mcp-args");
    let running = start_daemon(&pipe, Settings::default()).await;
    let mut mcp = start_mcp(&pipe, home.path()).await;
    mcp.handshake().await;
    let url = "https://example.test/a.bin";
    for (tool, arguments, named) in [
        (
            "add_download",
            json!({"url": url, "directory": "C:/x"}),
            "directory",
        ),
        ("list_downloads", json!({"state": "done"}), "state"),
        (
            "remove_download",
            json!({"id": 1, "deleteFile": true}),
            "deleteFile",
        ),
        ("tune_download", json!({"id": 1}), "speed_limit"),
        ("tune_download", json!({"id": 1, "limit": "1M"}), "limit"),
        (
            "wait_download",
            json!({"id": 1, "timeout_secs": 61}),
            "timeout_secs",
        ),
        (
            "wait_download",
            json!({"id": 1, "timeout_secs": 0}),
            "timeout_secs",
        ),
        ("set_speed_limit", json!({}), "speed_limit"),
        (
            "replace_link",
            json!({"id": 1, "url": "file:///c:/a"}),
            "http",
        ),
        ("probe_link", json!({"url": "file:///c:/a"}), "http"),
    ] {
        let (text, error) = mcp.call(tool, arguments).await;
        assert!(error && text.contains(named), "{tool}: {text}");
    }
    // The names that do exist are in the answer, so the next try can be right.
    let (text, _) = mcp
        .call("add_download", json!({"url": url, "folder": "C:/x"}))
        .await;
    assert!(
        text.contains("dir") && text.contains("audio_only"),
        "{text}"
    );
    let changed = lock(&running.daemon.state)
        .commands
        .iter()
        .any(|c| !matches!(c, Command::Hello { .. }));
    assert!(!changed);
    mcp.finish().await;
    running.shutdown().await;
}

#[tokio::test]
async fn mcp_waits_probes_relinks_and_changes_all() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("mcp-more");
    let running = start_daemon(&pipe, Settings::default()).await;
    let mut mcp = start_mcp(&pipe, home.path()).await;
    mcp.handshake().await;
    let read = |(text, error): (String, bool)| -> Value {
        assert!(!error, "{text}");
        assert!(!text.contains("secret"), "{text}");
        serde_json::from_str(&text).unwrap()
    };
    {
        let mut state = lock(&running.daemon.state);
        for (id, task, url) in [
            (1, TaskState::Queued, "https://example.test/a"),
            (2, TaskState::Queued, "https://example.test/stopped"),
            (3, TaskState::Running, "https://example.test/c"),
        ] {
            state.tasks.insert(id, task_view(id, task, url));
        }
    }
    let done = read(mcp.call("wait_download", json!({"id": 1})).await);
    assert_eq!(done["state"], "done");
    let paused = read(mcp.call("wait_download", json!({"id": 2})).await);
    assert_eq!(paused["state"], "paused");
    let start = std::time::Instant::now();
    let still = json!({"id": 3, "timeout_secs": 1});
    let still = read(mcp.call("wait_download", still).await);
    assert_eq!(still["state"], "running");
    assert!((1..5).contains(&start.elapsed().as_secs()));

    let link = "https://example.test/new?token=secret";
    let found = read(mcp.call("probe_link", json!({"url": link})).await);
    assert_eq!(found["file_name"], "found.bin");
    let moved = read(
        mcp.call("replace_link", json!({"id": 2, "url": link}))
            .await,
    );
    assert_eq!(moved["state"], "queued");
    assert_eq!(lock(&running.daemon.state).tasks[&2].url, link);

    let all = read(mcp.call("pause_all_downloads", json!({})).await);
    assert_eq!(all, json!({"changed": [2, 3], "failed": []}));
    let all = read(mcp.call("resume_all_downloads", json!({})).await);
    assert_eq!(all, json!({"changed": [2, 3], "failed": []}));

    let limit = read(
        mcp.call("set_speed_limit", json!({"speed_limit": "2M"}))
            .await,
    );
    assert_eq!(limit["speed_limit"], 2 * 1024 * 1024);
    let settings = lock(&running.daemon.state).settings.clone();
    assert_eq!(settings.speed_limit, 2 * 1024 * 1024);
    assert_eq!(settings.connections, Settings::default().connections);
    mcp.finish().await;
    running.shutdown().await;
}
