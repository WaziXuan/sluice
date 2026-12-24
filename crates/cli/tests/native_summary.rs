//! Integration tests for sluice-host read-only task summary and restricted task actions.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{read_frame_async, spawn_host, unique_pipe_name, write_frame_async};
use serde_json::{Value, json};
use sluice_core::protocol::{Command, Event, PROTOCOL_VERSION, Reply};
use sluice_core::{
    BoxFuture, CaptureMode, Error, ErrorKind, TaskId, TaskKind, TaskState, TaskView,
};
use sluice_ipc::{Handler, serve};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

fn ext_id() -> &'static str {
    sluice_cli::ids::EXTENSION_IDS[0]
}

struct FakeState {
    tasks: BTreeMap<u64, TaskView>,
    commands: Vec<Command>,
    confirm_count: usize,
    pause_count: usize,
    resume_count: usize,
    remove_calls: Vec<(TaskId, bool)>,
    complete_on_get: Option<u64>,
    events: broadcast::Sender<Event>,
}

impl FakeState {
    fn new() -> Self {
        let (events, _) = broadcast::channel(16);
        Self {
            tasks: BTreeMap::new(),
            commands: Vec::new(),
            confirm_count: 0,
            pause_count: 0,
            resume_count: 0,
            remove_calls: Vec::new(),
            complete_on_get: None,
            events,
        }
    }
}

struct SummaryDaemon {
    state: Arc<Mutex<FakeState>>,
}

impl SummaryDaemon {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState::new())),
        }
    }
}

impl Handler for SummaryDaemon {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut st = state.lock().unwrap();
            st.commands.push(command.clone());
            match command {
                Command::Hello { .. } => Reply::Hello {
                    version: PROTOCOL_VERSION,
                    app_version: "0.2.0".into(),
                    capture: CaptureMode::Ask,
                    capture_min_bytes: 0,
                    capture_skip_ext: vec![],
                    features: Vec::new(),
                },
                Command::Get { id } => {
                    if st.complete_on_get == Some(id.0) {
                        st.complete_on_get = None;
                        if let Some(t) = st.tasks.get_mut(&id.0) {
                            t.state = TaskState::Done;
                            t.done = t.total.unwrap_or(t.done);
                            t.bytes_per_sec = 0;
                            t.eta_secs = None;
                        }
                    }
                    match st.tasks.get(&id.0).cloned() {
                        Some(task) => Reply::Task {
                            task: Box::new(task),
                        },
                        None => Reply::Error {
                            error: Error::new(ErrorKind::NotFound, "missing"),
                        },
                    }
                }
                Command::Confirm { id, .. } => {
                    st.confirm_count += 1;
                    match st.tasks.get_mut(&id.0) {
                        Some(t) if t.state == TaskState::AwaitingConfirm => {
                            t.state = TaskState::Queued;
                            Reply::Task {
                                task: Box::new(t.clone()),
                            }
                        }
                        Some(_) => Reply::Error {
                            error: Error::new(ErrorKind::InvalidInput, "not awaiting"),
                        },
                        None => Reply::Error {
                            error: Error::new(ErrorKind::NotFound, "missing"),
                        },
                    }
                }
                Command::Pause { id } => {
                    st.pause_count += 1;
                    match st.tasks.get_mut(&id.0) {
                        Some(t) => {
                            t.state = TaskState::Paused;
                            t.bytes_per_sec = 0;
                            t.eta_secs = None;
                            Reply::Task {
                                task: Box::new(t.clone()),
                            }
                        }
                        None => Reply::Error {
                            error: Error::new(ErrorKind::NotFound, "missing"),
                        },
                    }
                }
                Command::Resume { id } => {
                    st.resume_count += 1;
                    match st.tasks.get_mut(&id.0) {
                        Some(t) => {
                            t.state = TaskState::Queued;
                            Reply::Task {
                                task: Box::new(t.clone()),
                            }
                        }
                        None => Reply::Error {
                            error: Error::new(ErrorKind::NotFound, "missing"),
                        },
                    }
                }
                Command::Remove { id, delete_file } => {
                    st.remove_calls.push((id, delete_file));
                    st.tasks.remove(&id.0);
                    Reply::Ok
                }
                _ => Reply::Error {
                    error: Error::new(ErrorKind::InvalidInput, "unsupported"),
                },
            }
        })
    }

    fn events(&self) -> broadcast::Receiver<Event> {
        self.state.lock().unwrap().events.subscribe()
    }
}

async fn start_summary_daemon(
    pipe: &str,
    daemon: Arc<SummaryDaemon>,
) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let stop = CancellationToken::new();
    let handler: Arc<dyn Handler> = daemon;
    let join = tokio::spawn({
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
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    (stop, join)
}

fn sample_task(id: u64, state: TaskState, file_name: &str) -> TaskView {
    TaskView {
        id: TaskId(id),
        kind: TaskKind::Http,
        url: "https://secret.example.test/private/file.bin?token=supersecret&cookie=abc".into(),
        dir: std::path::PathBuf::from(r"C:\Users\Alice\Downloads\private_folder"),
        file_name: file_name.into(),
        state,
        total: Some(1000),
        done: 250,
        pieces_done: None,
        bytes_per_sec: 125,
        eta_secs: Some(6),
        connections: 4,
        speed_limit: 0,
        resumable: true,
        pieces: vec![],
        variants: vec![],
        created_unix: 100,
        finished_unix: None,
        retry: None,
    }
}

async fn send_recv(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut tokio::process::ChildStdout,
    payload: &Value,
) -> Value {
    write_frame_async(stdin, payload.to_string().as_bytes())
        .await
        .unwrap();
    let body = read_frame_async(stdout).await.expect("reply frame");
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn summary_strips_url_path_and_headers_and_sanitizes_name() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-priv");
    let daemon = Arc::new(SummaryDaemon::new());
    let bad_name = format!(
        "C:\\Users\\Alice\\Downloads\\evil\\..\\report{}txt.pdf",
        '\u{202e}'
    );
    let task11 = sample_task(11, TaskState::Running, &bad_name);
    let ref11 = sluice_cli::native::derive_task_ref(&task11);
    daemon.state.lock().unwrap().tasks.insert(11, task11);
    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let reply = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 1, "cmd": "summary", "id": 11, "ref": ref11}),
    )
    .await;
    assert_eq!(reply["reply"], "summary", "{reply}");
    let raw = reply.to_string();
    assert!(!raw.contains("supersecret"), "leaked query: {raw}");
    assert!(!raw.contains("secret.example.test"), "leaked url: {raw}");
    assert!(!raw.contains("Alice"), "leaked path: {raw}");
    assert!(!raw.contains("private_folder"), "leaked dir: {raw}");
    assert!(!raw.contains("\"dir\""), "dir key present: {raw}");
    assert!(!raw.contains("\"url\""), "url key present: {raw}");
    assert!(!raw.contains("\"headers\""), "headers key present: {raw}");
    let s = &reply["summary"];
    assert_eq!(s["ref"], ref11);
    assert_eq!(s["state"], "running");
    assert_eq!(s["received"], 250);
    assert_eq!(s["total"], 1000);
    assert_eq!(s["speed"], 125);
    assert_eq!(s["eta"], 6);
    assert_eq!(s["actions"], json!(["pause"]));
    let name = s["name"].as_str().unwrap();
    assert!(
        !name.contains('\\') && !name.contains('/'),
        "path in name: {name}"
    );
    assert!(!name.contains('\u{202e}'), "bidi char in name: {name}");
    assert!(
        s.get("id").is_none(),
        "raw task id must not leak in summary"
    );

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}

#[tokio::test]
async fn summaries_batches_ten_tasks_in_one_frame_and_reports_missing() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-batch");
    let daemon = Arc::new(SummaryDaemon::new());
    {
        let mut st = daemon.state.lock().unwrap();
        for i in 1u64..=10 {
            st.tasks.insert(
                i,
                sample_task(i, TaskState::Running, &format!("item-{i}.zip")),
            );
        }
    }
    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    // Ignore the readiness probe handshake sent by start_summary_daemon.
    daemon.state.lock().unwrap().commands.clear();
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let mut items: Vec<Value> = (1u64..=10)
        .map(|i| {
            let t = sample_task(i, TaskState::Running, &format!("item-{i}.zip"));
            json!({"id": i, "ref": sluice_cli::native::derive_task_ref(&t)})
        })
        .collect();
    items.push(json!({"id": 999, "ref": format!("t_{:032x}", 999)}));

    let reply = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 1, "cmd": "summaries", "items": items}),
    )
    .await;
    assert_eq!(reply["reply"], "summaries", "{reply}");
    assert_eq!(reply["summaries"].as_array().unwrap().len(), 10);
    assert_eq!(reply["missing"], json!([format!("t_{:032x}", 999)]));
    let hellos = daemon
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .filter(|c| matches!(c, Command::Hello { .. }))
        .count();
    assert_eq!(hellos, 1);

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}

#[tokio::test]
async fn task_action_checks_state_enforces_whitelist_and_never_deletes_done() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-act");
    let daemon = Arc::new(SummaryDaemon::new());
    {
        let mut st = daemon.state.lock().unwrap();
        st.tasks
            .insert(1, sample_task(1, TaskState::AwaitingConfirm, "a.bin"));
        st.tasks
            .insert(2, sample_task(2, TaskState::Running, "b.bin"));
        st.tasks.insert(3, sample_task(3, TaskState::Done, "c.bin"));
        st.tasks
            .insert(4, sample_task(4, TaskState::Merging, "d.bin"));
        let mut t5 = sample_task(5, TaskState::Queued, "e.bin");
        t5.done = 0;
        st.tasks.insert(5, t5);
    }
    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let ref1 =
        sluice_cli::native::derive_task_ref(&sample_task(1, TaskState::AwaitingConfirm, "a.bin"));
    let ref2 = sluice_cli::native::derive_task_ref(&sample_task(2, TaskState::Running, "b.bin"));
    let ref3 = sluice_cli::native::derive_task_ref(&sample_task(3, TaskState::Done, "c.bin"));
    let ref4 = sluice_cli::native::derive_task_ref(&sample_task(4, TaskState::Merging, "d.bin"));
    let ref5 = sluice_cli::native::derive_task_ref(&sample_task(5, TaskState::Queued, "e.bin"));
    let r_ref = ref1.as_str();
    for bad in [
        json!({"seq": 1, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "locate"}),
        json!({"seq": 2, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "remove"}),
        json!({"seq": 3, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "quit"}),
        json!({"seq": 4, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "confirm", "delete_file": true}),
        json!({"seq": 5, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "confirm", "path": "C:\\x"}),
    ] {
        let r = send_recv(&mut stdin, &mut stdout, &bad).await;
        assert_eq!(r["reply"], "error", "{bad} -> {r}");
    }
    assert_eq!(daemon.state.lock().unwrap().confirm_count, 0);

    let r1 = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 6, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "confirm"}),
    )
    .await;
    assert_eq!(r1["reply"], "summary", "{r1}");
    assert_eq!(r1["outcome"], "ok");
    assert_eq!(r1["summary"]["state"], "queued");
    let r2 = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 7, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "confirm"}),
    )
    .await;
    assert_eq!(r2["reply"], "summary", "{r2}");
    assert_eq!(r2["outcome"], "stale");
    assert_eq!(daemon.state.lock().unwrap().confirm_count, 1);

    daemon.state.lock().unwrap().complete_on_get = Some(2);
    let rp = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 8, "cmd": "task_action", "id": 2, "ref": ref2, "action": "pause"}),
    )
    .await;
    assert_eq!(rp["reply"], "summary", "{rp}");
    assert_eq!(rp["outcome"], "already_done");
    assert_eq!(rp["summary"]["state"], "done");
    assert_eq!(daemon.state.lock().unwrap().pause_count, 0);

    let rc = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 9, "cmd": "task_action", "id": 3, "ref": ref3, "action": "cancel"}),
    )
    .await;
    assert_eq!(rc["reply"], "summary", "{rc}");
    assert_eq!(rc["outcome"], "already_done");
    assert!(daemon.state.lock().unwrap().remove_calls.is_empty());

    let rm = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 10, "cmd": "task_action", "id": 4, "ref": ref4, "action": "cancel"}),
    )
    .await;
    assert_eq!(rm["reply"], "summary", "{rm}");
    assert_eq!(rm["outcome"], "not_allowed");

    let rq = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 11, "cmd": "task_action", "id": 5, "ref": ref5, "action": "cancel"}),
    )
    .await;
    assert_eq!(rq["reply"], "task_action", "{rq}");
    assert_eq!(rq["outcome"], "canceled");
    assert_eq!(
        daemon.state.lock().unwrap().remove_calls,
        vec![(TaskId(5), false)]
    );

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}

#[tokio::test]
async fn task_action_rejects_mismatched_ref_with_stale_and_only_get() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-stale-ref");
    let daemon = Arc::new(SummaryDaemon::new());
    let mut original = sample_task(42, TaskState::AwaitingConfirm, "original.bin");
    original.created_unix = 1_700_000_001;
    let stale_ref = sluice_cli::native::derive_task_ref(&original);
    // Simulate task ID 42 being reused by a different task (or recreated after restart).
    let mut replacement = sample_task(42, TaskState::AwaitingConfirm, "replacement.bin");
    replacement.created_unix = 1_700_000_999;
    let replacement_ref = sluice_cli::native::derive_task_ref(&replacement);
    assert_eq!(stale_ref, "t_75660f147bb1ffaff595ad9e47332560");
    assert_eq!(replacement_ref, "t_d3ede4bc48657462805fba1ffa2cb988");
    assert_ne!(stale_ref, replacement_ref);
    assert!(!stale_ref.contains("42"));
    assert!(!stale_ref.contains("original"));
    daemon.state.lock().unwrap().tasks.insert(42, replacement);

    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    daemon.state.lock().unwrap().commands.clear();
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    for (seq, action) in [(1, "confirm"), (2, "pause"), (3, "resume"), (4, "cancel")] {
        let r = send_recv(
            &mut stdin,
            &mut stdout,
            &json!({
                "seq": seq,
                "cmd": "task_action",
                "id": 42,
                "ref": stale_ref,
                "action": action,
            }),
        )
        .await;
        assert_eq!(r["outcome"], "stale", "{action} -> {r}");
        assert!(
            !r.to_string().contains("replacement"),
            "stale reply must not leak unrelated task name: {r}"
        );
        assert!(
            !r.to_string().contains(&replacement_ref),
            "stale reply must not leak live task ref: {r}"
        );
    }
    // Fake daemon must have seen only Hello + Get (no Confirm/Pause/Resume/Remove).
    {
        let st = daemon.state.lock().unwrap();
        assert_eq!(st.confirm_count, 0);
        assert_eq!(st.pause_count, 0);
        assert_eq!(st.resume_count, 0);
        assert!(st.remove_calls.is_empty());
        assert!(
            st.commands
                .iter()
                .all(|c| matches!(c, Command::Hello { .. } | Command::Get { .. })),
            "unexpected commands: {:?}",
            st.commands
        );
    }

    // summary and summaries must also refuse mismatched refs without leaking replacement data.
    let rs = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 5, "cmd": "summary", "id": 42, "ref": stale_ref}),
    )
    .await;
    assert_eq!(rs["reply"], "error", "{rs}");
    assert!(!rs.to_string().contains("replacement"), "{rs}");

    let rss = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 6, "cmd": "summaries", "items": [{"id": 42, "ref": stale_ref}]}),
    )
    .await;
    assert_eq!(rss["reply"], "summaries", "{rss}");
    assert_eq!(rss["summaries"], json!([]));
    assert_eq!(rss["missing"], json!([stale_ref]));

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}

#[tokio::test]
async fn summaries_enforces_max_batch_dedupes_reports_missing_and_fits_frame_limit() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-limits");
    let daemon = Arc::new(SummaryDaemon::new());
    let long_name = "中".repeat(255);
    let mut all_refs = Vec::new();
    {
        let mut st = daemon.state.lock().unwrap();
        for i in 1u64..=50 {
            let mut t = sample_task(i, TaskState::Running, &long_name);
            t.created_unix = 1_700_000_000 + i;
            all_refs.push((i, sluice_cli::native::derive_task_ref(&t)));
            st.tasks.insert(i, t);
        }
    }
    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    daemon.state.lock().unwrap().commands.clear();
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    // MAX_BATCH + 1 rejected, and 50 items rejected in one frame (< 1 MiB).
    let over_batch: Vec<Value> = all_refs
        .iter()
        .take(sluice_cli::native::MAX_BATCH + 1)
        .map(|(i, r)| json!({"id": i, "ref": r}))
        .collect();
    let r_over = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 1, "cmd": "summaries", "items": over_batch}),
    )
    .await;
    assert_eq!(r_over["reply"], "error", "{r_over}");
    assert!(r_over.to_string().len() < sluice_cli::native::MAX_OUTGOING);

    let fifty_items: Vec<Value> = all_refs
        .iter()
        .map(|(i, r)| json!({"id": i, "ref": r}))
        .collect();
    let r_50 = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 2, "cmd": "summaries", "items": fifty_items}),
    )
    .await;
    assert_eq!(r_50["reply"], "error", "{r_50}");
    assert!(r_50.to_string().len() < sluice_cli::native::MAX_OUTGOING);

    // All 50 tasks with 255-char multibyte names fit comfortably under 1 MiB when chunked.
    let mut total_reply_bytes = 0usize;
    let mut got_count = 0usize;
    for (idx, chunk) in all_refs.chunks(sluice_cli::native::MAX_BATCH).enumerate() {
        let items: Vec<Value> = chunk
            .iter()
            .map(|(i, r)| json!({"id": i, "ref": r}))
            .collect();
        let reply = send_recv(
            &mut stdin,
            &mut stdout,
            &json!({"seq": 10 + idx as u64, "cmd": "summaries", "items": items}),
        )
        .await;
        assert_eq!(reply["reply"], "summaries", "{reply}");
        let len = serde_json::to_vec(&reply).unwrap().len();
        assert!(
            len < sluice_cli::native::MAX_OUTGOING,
            "frame >= 1 MiB: {len}"
        );
        total_reply_bytes += len;
        for s in reply["summaries"].as_array().unwrap() {
            assert!(s["name"].as_str().unwrap().chars().count() <= 160);
            got_count += 1;
        }
    }
    assert_eq!(got_count, 50);
    assert!(total_reply_bytes < sluice_cli::native::MAX_OUTGOING);

    // Duplicate (id, ref) deduped, duplicate id with wrong ref triggers only one Get,
    // and unknown id reports per-item missing.
    daemon.state.lock().unwrap().commands.clear();
    let (id1, ref1) = &all_refs[0];
    let wrong_ref = "t_deadbeefdeadbeefdeadbeefdeadbeef";
    let r_dup = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({
            "seq": 20,
            "cmd": "summaries",
            "items": [
                {"id": id1, "ref": ref1},
                {"id": id1, "ref": ref1},
                {"id": id1, "ref": wrong_ref},
                {"id": 9999, "ref": "t_0000000000000000000000000000270f"}
            ]
        }),
    )
    .await;
    assert_eq!(r_dup["reply"], "summaries", "{r_dup}");
    assert_eq!(r_dup["summaries"].as_array().unwrap().len(), 1);
    assert_eq!(r_dup["summaries"][0]["ref"], *ref1);
    let missing = r_dup["missing"].as_array().unwrap();
    assert_eq!(missing.len(), 2, "{r_dup}");
    let gets_for_id1 = daemon
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .filter(|c| matches!(c, Command::Get { id } if id.0 == *id1))
        .count();
    assert_eq!(gets_for_id1, 1, "duplicate id must only query daemon once");

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}

#[tokio::test]
async fn cancel_only_allows_unstarted_tasks_without_progress() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-cancel");
    let daemon = Arc::new(SummaryDaemon::new());
    let cases = [
        // (id, state, done, expected_cancel_outcome, expect_cancel_in_actions)
        (1u64, TaskState::AwaitingConfirm, 0u64, "canceled", true),
        (2, TaskState::Queued, 0, "canceled", true),
        (3, TaskState::AwaitingConfirm, 10, "not_allowed", false),
        (4, TaskState::Queued, 10, "not_allowed", false),
        (5, TaskState::Probing, 0, "not_allowed", false),
        (6, TaskState::Running, 0, "not_allowed", false),
        (7, TaskState::Running, 250, "not_allowed", false),
        (8, TaskState::Paused, 0, "not_allowed", false),
        (9, TaskState::Paused, 250, "not_allowed", false),
        (
            10,
            TaskState::Failed {
                error: Error::new(ErrorKind::Network, "boom"),
            },
            0,
            "not_allowed",
            false,
        ),
        (
            11,
            TaskState::Failed {
                error: Error::new(ErrorKind::Network, "boom"),
            },
            250,
            "not_allowed",
            false,
        ),
        (12, TaskState::Merging, 250, "not_allowed", false),
        (13, TaskState::Done, 1000, "already_done", false),
    ];
    let mut refs = Vec::new();
    {
        let mut st = daemon.state.lock().unwrap();
        for (id, state, done, expected, allow_cancel) in &cases {
            let mut t = sample_task(*id, state.clone(), &format!("f{id}.bin"));
            t.done = *done;
            t.created_unix = 1_700_001_000 + id;
            refs.push((
                *id,
                sluice_cli::native::derive_task_ref(&t),
                *expected,
                *allow_cancel,
            ));
            st.tasks.insert(*id, t);
        }
    }
    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    for (id, r_ref, expected, allow_cancel) in &refs {
        let s = send_recv(
            &mut stdin,
            &mut stdout,
            &json!({"seq": id * 10, "cmd": "summary", "id": id, "ref": r_ref}),
        )
        .await;
        assert_eq!(s["reply"], "summary", "{id} -> {s}");
        let actions = s["summary"]["actions"].as_array().unwrap();
        let has_cancel = actions.iter().any(|a| a == "cancel");
        assert_eq!(
            has_cancel, *allow_cancel,
            "task {id} actions mismatch: {actions:?}"
        );

        let r = send_recv(
            &mut stdin,
            &mut stdout,
            &json!({"seq": id * 10 + 1, "cmd": "task_action", "id": id, "ref": r_ref, "action": "cancel"}),
        )
        .await;
        if *expected == "canceled" {
            assert_eq!(r["reply"], "task_action", "{id} -> {r}");
        } else {
            assert_eq!(r["reply"], "summary", "{id} -> {r}");
        }
        assert_eq!(r["outcome"], *expected, "{id} -> {r}");
    }

    let removes = daemon.state.lock().unwrap().remove_calls.clone();
    assert_eq!(removes, vec![(TaskId(1), false), (TaskId(2), false)]);

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}

#[tokio::test]
async fn sanitize_strips_extra_schemes_and_errors_do_not_reflect_input() {
    for raw in [
        "ftp://user:pass@example.test/secret.bin",
        "blob:https://example.test/uuid-123",
        "data:text/plain;base64,c2VjcmV0",
        "javascript:alert(1)",
    ] {
        assert_eq!(sluice_cli::native::sanitize_name(raw), "download", "{raw}");
    }

    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-noreflect");
    let daemon = Arc::new(SummaryDaemon::new());
    daemon
        .state
        .lock()
        .unwrap()
        .tasks
        .insert(1, sample_task(1, TaskState::AwaitingConfirm, "a.bin"));
    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let r_ref = "t_00000000000000000000000000000001";
    let r_key = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 1, "cmd": "summary", "id": 1, "ref": r_ref, "token=supersecret": true}),
    )
    .await;
    assert_eq!(r_key["reply"], "error");
    assert!(
        !r_key.to_string().contains("supersecret"),
        "reflected key: {r_key}"
    );

    let r_act = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({"seq": 2, "cmd": "task_action", "id": 1, "ref": r_ref, "action": "cookie=abc123"}),
    )
    .await;
    assert_eq!(r_act["reply"], "error");
    assert!(
        !r_act.to_string().contains("abc123"),
        "reflected action: {r_act}"
    );

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}

#[tokio::test]
async fn summary_actions_offer_cancel_only_without_progress() {
    let home = tempfile::TempDir::new().unwrap();
    let pipe = unique_pipe_name("host-sum-actions");
    let daemon = Arc::new(SummaryDaemon::new());
    let cases: [(u64, TaskState, u64, &[&str]); 10] = [
        (1, TaskState::AwaitingConfirm, 0, &["confirm", "cancel"]),
        (2, TaskState::Queued, 0, &["pause", "cancel"]),
        (3, TaskState::AwaitingConfirm, 5, &["confirm"]),
        (4, TaskState::Queued, 5, &["pause"]),
        (5, TaskState::Probing, 0, &["pause"]),
        (6, TaskState::Running, 0, &["pause"]),
        (7, TaskState::Paused, 0, &["resume"]),
        (
            8,
            TaskState::Failed {
                error: Error::new(ErrorKind::Network, "boom"),
            },
            0,
            &["resume"],
        ),
        (9, TaskState::Merging, 250, &[]),
        (10, TaskState::Done, 1000, &[]),
    ];
    let mut refs = Vec::new();
    {
        let mut st = daemon.state.lock().unwrap();
        for (id, state, done, _) in &cases {
            let mut t = sample_task(*id, state.clone(), &format!("act{id}.bin"));
            t.done = *done;
            t.created_unix = 1_700_002_000 + id;
            refs.push((*id, sluice_cli::native::derive_task_ref(&t)));
            st.tasks.insert(*id, t);
        }
    }
    let (stop, join) = start_summary_daemon(&pipe, Arc::clone(&daemon)).await;
    let origin = format!("chrome-extension://{}/", ext_id());
    let mut child = spawn_host(&pipe, home.path(), &origin);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    for ((id, state, done, expected), (_, r_ref)) in cases.iter().zip(refs.iter()) {
        let s = send_recv(
            &mut stdin,
            &mut stdout,
            &json!({"seq": id, "cmd": "summary", "id": id, "ref": r_ref}),
        )
        .await;
        assert_eq!(s["reply"], "summary", "{id} {state:?} {done} -> {s}");
        assert_eq!(
            s["summary"]["actions"],
            json!(expected),
            "{id} {state:?} done={done}"
        );
    }

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    stop.cancel();
    let _ = join.await;
}
