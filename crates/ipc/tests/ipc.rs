//! Behavior tests for the named pipe transport.
//! Every test uses its own random pipe name; nothing touches the user's files
//! or registry, and the pipe is local only.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sluice_core::protocol::{
    Command, Envelope, Event, MAX_LINE, PROTOCOL_VERSION, Reply, ServerMessage,
};
use sluice_core::{
    BoxFuture, CaptureMode, ErrorKind, ProbeInfo, RequestSpec, Settings, TaskId, TaskKind,
    TaskState, TaskView,
};
use sluice_ipc::{Client, Handler, serve};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ClientOptions;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_name(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let h = sluice_ipc_hash(format!("{prefix}|{pid}|{nanos}|{n}"));
    format!("sluice-test-{prefix}-{h}")
}

fn sluice_ipc_hash(s: String) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn sample_task(id: u64) -> TaskView {
    TaskView {
        id: TaskId(id),
        kind: TaskKind::Http,
        url: "https://example.test/file.bin".into(),
        dir: std::env::temp_dir(),
        file_name: "file.bin".into(),
        state: TaskState::Queued,
        total: Some(1024),
        done: 0,
        pieces_done: None,
        bytes_per_sec: 0,
        eta_secs: None,
        connections: 4,
        speed_limit: 0,
        resumable: true,
        pieces: Vec::new(),
        variants: Vec::new(),
        created_unix: 0,
        finished_unix: None,
        retry: None,
    }
}

/// Echo-style handler: replies carry what was asked so mix-ups are visible.
struct TestHandler {
    events_tx: broadcast::Sender<Event>,
}

impl TestHandler {
    fn new() -> (Arc<Self>, broadcast::Sender<Event>) {
        let (tx, _) = broadcast::channel(256);
        (
            Arc::new(Self {
                events_tx: tx.clone(),
            }),
            tx,
        )
    }
}

impl Handler for TestHandler {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        Box::pin(async move {
            match command {
                Command::Hello { .. } => Reply::Hello {
                    version: PROTOCOL_VERSION,
                    app_version: "0.1.0".into(),
                    capture: CaptureMode::Ask,
                    capture_min_bytes: 1024,
                    capture_skip_ext: vec!["tmp".into()],
                    features: Vec::new(),
                },
                Command::Probe { request } => Reply::Probe {
                    info: ProbeInfo {
                        kind: TaskKind::Http,
                        file_name: request.safe_url(),
                        total: Some(42),
                        resumable: true,
                        content_type: None,
                        etag: None,
                        last_modified: None,
                        variants: Vec::new(),
                    },
                },
                Command::List => Reply::Tasks {
                    tasks: vec![sample_task(1), sample_task(2)],
                },
                Command::Get { id } => Reply::Task {
                    task: Box::new(sample_task(id.0)),
                },
                Command::GetSettings => Reply::Settings {
                    settings: Settings::default(),
                },
                Command::Capture { .. } => Reply::Declined,
                Command::Add { .. }
                | Command::Confirm { .. }
                | Command::Pause { .. }
                | Command::Resume { .. }
                | Command::Relink { .. }
                | Command::Remove { .. }
                | Command::SetSettings { .. } => Reply::Ok,
                _ => Reply::Ok,
            }
        })
    }

    fn events(&self) -> broadcast::Receiver<Event> {
        self.events_tx.subscribe()
    }
}

/// A handler whose requests take `delay` before answering; hello stays fast.
struct SlowHandler {
    delay: Duration,
    events_tx: broadcast::Sender<Event>,
}

impl Handler for SlowHandler {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        let delay = self.delay;
        Box::pin(async move {
            if matches!(command, Command::Hello { .. }) {
                return Reply::Hello {
                    version: PROTOCOL_VERSION,
                    app_version: "0.1.0".into(),
                    capture: CaptureMode::Ask,
                    capture_min_bytes: 0,
                    capture_skip_ext: Vec::new(),
                    features: Vec::new(),
                };
            }
            tokio::time::sleep(delay).await;
            Reply::Ok
        })
    }
    fn events(&self) -> broadcast::Receiver<Event> {
        self.events_tx.subscribe()
    }
}

async fn start_with(
    name: &str,
    handler: Arc<dyn Handler>,
) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let stop = CancellationToken::new();
    let stop2 = stop.clone();
    let name = name.to_string();
    let join = tokio::spawn(async move {
        serve(&name, handler, stop2).await.expect("serve failed");
    });
    // Give the server a moment to create its first instance.
    tokio::time::sleep(Duration::from_millis(80)).await;
    (stop, join)
}

async fn start_server(name: &str) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let (handler, _tx) = TestHandler::new();
    start_with(name, handler).await
}

/// Raw pipe client used to send malformed bytes the typed `Client` would never emit.
async fn open_raw(name: &str) -> tokio::net::windows::named_pipe::NamedPipeClient {
    ClientOptions::new()
        .open(format!(r"\\.\pipe\{name}"))
        .unwrap()
}

async fn raw_send_and_read_to_eof(
    raw: &mut tokio::net::windows::named_pipe::NamedPipeClient,
    payload: &[u8],
) -> String {
    let _ = raw.write_all(payload).await;
    let mut buf = [0u8; 4096];
    let mut acc = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(3), raw.read(&mut buf)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => acc.extend_from_slice(&buf[..n]),
            Ok(Err(_)) => break,
        }
    }
    String::from_utf8_lossy(&acc).into_owned()
}

fn hello_line(seq: u64, version: u32) -> Vec<u8> {
    let env = Envelope {
        seq,
        body: Command::Hello { version },
    };
    let mut bytes = serde_json::to_vec(&env).unwrap();
    bytes.push(b'\n');
    bytes
}

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

async fn raw_hello(raw: &mut tokio::net::windows::named_pipe::NamedPipeClient) {
    tokio::time::timeout(
        Duration::from_secs(5),
        raw.write_all(&hello_line(0, PROTOCOL_VERSION)),
    )
    .await
    .expect("raw_hello write timed out")
    .unwrap();
    let mut buf = [0u8; 4096];
    let _ = tokio::time::timeout(Duration::from_secs(5), raw.read(&mut buf))
        .await
        .expect("raw_hello read timed out")
        .unwrap();
}

#[tokio::test]
async fn pipe_name_respects_env_override() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let name = random_name("env");
    let old = std::env::var_os("SLUICE_PIPE");
    // SAFETY: guarded by ENV_LOCK across all env tests in this binary.
    unsafe { std::env::set_var("SLUICE_PIPE", &name) };
    let got = sluice_ipc::pipe_name().unwrap();
    match old {
        Some(v) => unsafe { std::env::set_var("SLUICE_PIPE", v) },
        None => unsafe { std::env::remove_var("SLUICE_PIPE") },
    }
    assert_eq!(got, format!(r"\\.\pipe\{name}"));
}

#[tokio::test]
async fn pipe_name_without_env_has_default_prefix() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let old = std::env::var_os("SLUICE_PIPE");
    // SAFETY: guarded by ENV_LOCK across all env tests in this binary.
    unsafe { std::env::remove_var("SLUICE_PIPE") };
    let got = sluice_ipc::pipe_name();
    if let Some(v) = old {
        // SAFETY: restore.
        unsafe { std::env::set_var("SLUICE_PIPE", v) };
    }
    let got = got.unwrap();
    assert!(got.starts_with(r"\\.\pipe\sluice-"), "{got}");
    assert!(got.len() > r"\\.\pipe\sluice-".len());
}

#[tokio::test]
async fn connect_without_server_is_not_found() {
    let name = random_name("missing");
    let err = match Client::connect(&name).await {
        Ok(_) => panic!("must fail"),
        Err(e) => e,
    };
    assert_eq!(err.kind, ErrorKind::NotFound, "{err}");
}

#[tokio::test]
async fn duplicate_server_errors_at_once() {
    let name = random_name("dup");
    let (_stop, _join) = start_server(&name).await;
    let (handler, _tx) = TestHandler::new();
    let stop2 = CancellationToken::new();
    let err = tokio::time::timeout(Duration::from_secs(5), serve(&name, handler, stop2))
        .await
        .expect("duplicate serve timed out")
        .expect_err("must fail");
    assert!(
        err.message.contains("already owns"),
        "expected clear ownership error, got {err}"
    );
}

#[tokio::test]
async fn basic_request_and_hello() {
    let name = random_name("basic");
    let (stop, join) = start_server(&name).await;
    let client = Client::connect(&name).await.unwrap();
    match client
        .request(Command::Get { id: TaskId(7) })
        .await
        .unwrap()
    {
        Reply::Task { task } => assert_eq!(task.id, TaskId(7)),
        other => panic!("unexpected {other:?}"),
    }
    match client.request(Command::List).await.unwrap() {
        Reply::Tasks { tasks } => assert_eq!(tasks.len(), 2),
        other => panic!("unexpected {other:?}"),
    }
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn error_reply_becomes_err() {
    struct ErrHandler;
    impl Handler for ErrHandler {
        fn handle(&self, _command: Command) -> BoxFuture<'_, Reply> {
            Box::pin(async {
                Reply::Error {
                    error: sluice_core::Error::new(ErrorKind::NotFound, "no such task"),
                }
            })
        }
        fn events(&self) -> broadcast::Receiver<Event> {
            broadcast::channel(1).1
        }
    }
    let name = random_name("err");
    let (_stop, _join) = start_with(&name, Arc::new(ErrHandler)).await;
    let err = match Client::connect(&name).await {
        Ok(_) => panic!("hello must fail"),
        Err(e) => e,
    };
    assert_eq!(err.kind, ErrorKind::NotFound, "{err}");
}

/// 20 clients x 100 requests, each reply must match its own seq/body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twenty_clients_hundred_requests_no_mixups() {
    let name = random_name("concurrent");
    let (stop, join) = start_server(&name).await;
    let mut tasks = Vec::new();
    for c in 0..20u64 {
        let name = name.clone();
        tasks.push(tokio::spawn(async move {
            let client = Arc::new(Client::connect(&name).await.unwrap());
            let mut futs = Vec::new();
            for i in 0..100u64 {
                let id = c * 1000 + i;
                let expected = id;
                let cmd = Command::Get { id: TaskId(id) };
                let client = client.clone();
                futs.push(async move {
                    let reply = client.request(cmd).await.unwrap();
                    match reply {
                        Reply::Task { task } => assert_eq!(task.id, TaskId(expected)),
                        other => panic!("unexpected {other:?}"),
                    }
                });
            }
            futures_util::future::join_all(futs).await;
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    stop.cancel();
    join.await.unwrap();
}

/// Same load with requests actually in flight together on each connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_inflight_requests_on_one_connection() {
    let name = random_name("inflight");
    let (stop, join) = start_with(
        &name,
        Arc::new(SlowHandler {
            delay: Duration::from_millis(5),
            events_tx: broadcast::channel(16).0,
        }),
    )
    .await;
    let client = Arc::new(Client::connect(&name).await.unwrap());
    let started = std::time::Instant::now();
    let mut set = tokio::task::JoinSet::new();
    for i in 0..32u64 {
        let c = client.clone();
        set.spawn(async move {
            let reply = c.request(Command::Get { id: TaskId(i) }).await.unwrap();
            assert_eq!(reply, Reply::Ok);
        });
    }
    while let Some(r) = set.join_next().await {
        r.unwrap();
    }
    let elapsed = started.elapsed();
    // 32 requests of 5 ms each would be 160 ms serially; overlapped they finish fast.
    assert!(elapsed < Duration::from_millis(150), "took {elapsed:?}");
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn subscribe_receives_events_and_ends_on_server_exit() {
    let name = random_name("sub");
    let (handler, tx) = TestHandler::new();
    let (stop, join) = start_with(&name, handler).await;
    let client = Client::connect(&name).await.unwrap();
    let mut rx = client.subscribe().await.unwrap();
    let ev = Event::Removed { id: TaskId(9) };
    tx.send(ev.clone()).unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, ev);

    stop.cancel();
    join.await.unwrap();
    // The receiver closes once the connection ends.
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while rx.recv().await.is_some() {}
    })
    .await;
    assert!(closed.is_ok(), "event stream must close when server exits");
}

#[tokio::test]
async fn lagged_subscriber_gets_lagged_event_and_server_stays_responsive() {
    let name = random_name("lag");
    let (handler, tx) = TestHandler::new();
    let (stop, join) = start_with(&name, handler).await;
    let client = Client::connect(&name).await.unwrap();
    let mut rx = client.subscribe().await.unwrap();
    // Overflow the client-side mailbox without draining it.
    for i in 0..2000u64 {
        let _ = tx.send(Event::Removed { id: TaskId(i) });
    }
    // Now drain: at some point we must be told events were lost.
    let mut saw_lagged = false;
    let mut got = 0u64;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while got < 200 || !saw_lagged {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(Event::Lagged)) => saw_lagged = true,
            Ok(Some(_)) => got += 1,
            _ => break,
        }
        if saw_lagged && got > 0 {
            break;
        }
    }
    assert!(saw_lagged, "slow subscriber must be told it lagged");
    // The server still answers normal requests promptly.
    let reply = tokio::time::timeout(
        Duration::from_secs(3),
        client.request(Command::Get { id: TaskId(5) }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(reply, Reply::Task { .. }));
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn server_drops_events_instead_of_blocking_on_stalled_client() {
    let name = random_name("stall");
    let (handler, tx) = TestHandler::new();
    let (stop, join) = start_with(&name, handler).await;
    // Raw subscriber that never reads after subscribing.
    let mut raw = open_raw(&name).await;
    raw_hello(&mut raw).await;
    let sub = Envelope {
        seq: 1,
        body: Command::Subscribe,
    };
    let mut bytes = serde_json::to_vec(&sub).unwrap();
    bytes.push(b'\n');
    tokio::time::timeout(Duration::from_secs(5), raw.write_all(&bytes))
        .await
        .expect("subscribe write timed out")
        .unwrap();
    let mut buf = [0u8; 4096];
    let _ = tokio::time::timeout(Duration::from_secs(5), raw.read(&mut buf))
        .await
        .expect("subscribe reply timed out")
        .unwrap();
    // Flood events past buffers; the server must keep serving others.
    for i in 0..5000u64 {
        let _ = tx.send(Event::Removed { id: TaskId(i) });
    }
    let client = Client::connect(&name).await.unwrap();
    let r = tokio::time::timeout(
        Duration::from_secs(3),
        client.request(Command::Get { id: TaskId(3) }),
    )
    .await
    .expect("server must not be dragged down by the stalled subscriber")
    .unwrap();
    assert!(matches!(r, Reply::Task { .. }));
    drop(raw);
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn oversized_line_is_rejected_without_newline() {
    let name = random_name("long");
    let (stop, join) = start_server(&name).await;
    let mut raw = open_raw(&name).await;
    raw_hello(&mut raw).await;

    // MAX_LINE + 1 bytes with no newline: the server must answer and close now.
    // Write and read concurrently so neither side blocks the pipe.
    let big = vec![b'x'; MAX_LINE + 1];
    let mut buf = [0u8; 4096];
    let mut acc = Vec::new();
    {
        let (mut rd, mut wr) = tokio::io::split(raw);
        let writer = tokio::spawn(async move {
            let _ = wr.write_all(&big).await;
        });
        loop {
            match tokio::time::timeout(Duration::from_secs(20), rd.read(&mut buf)).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(n)) => acc.extend_from_slice(&buf[..n]),
                Ok(Err(_)) => break,
            }
        }
        writer.abort();
    }
    let msg = String::from_utf8_lossy(&acc);
    assert!(msg.contains("size limit"), "got {msg:?}");

    // Another client still works.
    let client = Client::connect(&name).await.unwrap();
    assert!(matches!(
        client.request(Command::List).await.unwrap(),
        Reply::Tasks { .. }
    ));
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn a_legacy_hello_keeps_list_and_pause_available_without_priority() {
    let name = random_name("legacy-hello");
    let (stop, join) = start_server(&name).await;
    let client = Client::connect(&name).await.unwrap();
    assert!(!client.supports("qprio"));
    assert!(!client.supports("corr"));
    assert!(!client.supports("track"));
    assert!(matches!(
        client.request(Command::List).await.unwrap(),
        Reply::Tasks { .. }
    ));
    assert_eq!(
        client
            .request(Command::Pause { id: TaskId(1) })
            .await
            .unwrap(),
        Reply::Ok
    );
    drop(client);
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn garbage_input_gets_error_and_disconnect() {
    let name = random_name("garbage");
    let (stop, join) = start_server(&name).await;

    let cases: [&[u8]; 3] = [
        b"\xff\xfe\xfd\n",
        b"not json at all\n",
        b"{\"seq\":3,\"cmd\":\"nope\"}\n",
    ];
    for payload in cases {
        let mut raw = open_raw(&name).await;
        raw_hello(&mut raw).await;
        let text = raw_send_and_read_to_eof(&mut raw, payload).await;
        assert!(
            text.contains("reply") && text.contains("error"),
            "expected an error reply for {payload:?}, got {text:?}"
        );
    }

    let client = Client::connect(&name).await.unwrap();
    assert!(matches!(
        client.request(Command::List).await.unwrap(),
        Reply::Tasks { .. }
    ));
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn first_message_must_be_hello() {
    let name = random_name("nohello");
    let (stop, join) = start_server(&name).await;
    let mut raw = open_raw(&name).await;
    let req = Envelope {
        seq: 5,
        body: Command::List,
    };
    let mut bytes = serde_json::to_vec(&req).unwrap();
    bytes.push(b'\n');
    let text = raw_send_and_read_to_eof(&mut raw, &bytes).await;
    assert!(text.contains("hello"), "got {text:?}");
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn wrong_protocol_version_gets_clear_error() {
    let name = random_name("version");
    let (stop, join) = start_server(&name).await;
    let mut raw = open_raw(&name).await;
    let text = raw_send_and_read_to_eof(&mut raw, &hello_line(0, 999)).await;
    assert!(text.contains("999"), "must name the version: {text:?}");
    assert!(text.contains(&PROTOCOL_VERSION.to_string()), "{text:?}");
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn server_exit_fails_inflight_requests() {
    let name = random_name("exit");
    let (handler, _tx) = TestHandler::new();
    let slow_handler = Arc::new(SlowHandler {
        delay: Duration::from_secs(10),
        events_tx: handler.events_tx.clone(),
    });
    let (stop, join) = start_with(&name, slow_handler).await;
    let client = Arc::new(Client::connect(&name).await.unwrap());
    let c2 = client.clone();
    let req = tokio::spawn(async move { c2.request(Command::GetSettings).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    stop.cancel();
    join.await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(3), req)
        .await
        .expect("waiter must not hang")
        .unwrap()
        .expect_err("in-flight request must fail on disconnect");
    assert!(
        err.kind == ErrorKind::Io || err.kind == ErrorKind::Cancelled,
        "{err}"
    );
}

#[tokio::test]
async fn connection_limit_is_thirty_two() {
    let name = random_name("limit");
    let (stop, join) = start_server(&name).await;
    let mut clients = Vec::new();
    for _ in 0..32 {
        clients.push(Client::connect(&name).await.unwrap());
    }
    // The 33rd waits for a free slot instead of failing.
    let name2 = name.clone();
    let extra = tokio::spawn(async move { Client::connect(&name2).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!extra.is_finished(), "33rd client must wait for a slot");
    drop(clients.pop());
    let got = tokio::time::timeout(Duration::from_secs(5), extra)
        .await
        .unwrap()
        .unwrap();
    assert!(got.is_ok(), "slot release must admit the waiting client");
    drop(clients);
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn probe_works_and_does_not_leak_query() {
    let name = random_name("probe");
    let (stop, join) = start_server(&name).await;
    let client = Client::connect(&name).await.unwrap();
    let reply = client
        .request(Command::Probe {
            request: RequestSpec::new("https://example.test/video.m3u8?token=secret"),
        })
        .await
        .unwrap();
    match reply {
        Reply::Probe { info } => {
            assert!(!format!("{info:?}").contains("secret"));
        }
        other => panic!("unexpected {other:?}"),
    }
    stop.cancel();
    join.await.unwrap();
}

#[tokio::test]
async fn wire_messages_are_single_lines() {
    let msg = ServerMessage::Event(Event::Lagged);
    let s = serde_json::to_string(&msg).unwrap();
    assert!(!s.contains('\n'));
    assert!(s.contains("lagged"), "{s}");
}

struct ManyTasks(broadcast::Sender<Event>);

impl Handler for ManyTasks {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        Box::pin(async move {
            match command {
                Command::Hello { .. } => Reply::Hello {
                    version: PROTOCOL_VERSION,
                    app_version: "0.1.0".into(),
                    capture: CaptureMode::Ask,
                    capture_min_bytes: 1024,
                    capture_skip_ext: Vec::new(),
                    features: Vec::new(),
                },
                Command::List => Reply::Tasks {
                    tasks: (1..=20_000).map(sample_task).collect(),
                },
                _ => Reply::Ok,
            }
        })
    }

    fn events(&self) -> broadcast::Receiver<Event> {
        self.0.subscribe()
    }
}

#[tokio::test]
async fn a_list_of_many_tasks_arrives() {
    let list = Reply::Tasks {
        tasks: (1..=20_000).map(sample_task).collect(),
    };
    assert!(serde_json::to_vec(&list).unwrap().len() > MAX_LINE);
    let name = random_name("many");
    let handler = Arc::new(ManyTasks(broadcast::channel(4).0));
    let (stop, join) = start_with(&name, handler).await;
    let client = Client::connect(&name).await.unwrap();
    for _ in 0..2 {
        assert_eq!(client.request(Command::List).await.unwrap(), list);
    }
    stop.cancel();
    join.await.unwrap();
}
