//! Shared test support: a fake daemon on a private pipe and helpers to run
//! the real `sluicectl` / `sluice-host` binaries against it.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sluice_core::protocol::{Command, Event, PROTOCOL_VERSION, Reply};
use sluice_core::{
    BoxFuture, CaptureMode, Error, ErrorKind, ProbeInfo, Settings, TaskId, TaskKind, TaskState,
    TaskView,
};
use sluice_ipc::{Handler, serve};
use tokio::process::{Child, Command as TokioCommand};
use tokio_util::sync::CancellationToken;

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn unique_pipe_name(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("sluice-test-{prefix}-{}-{n}-{nanos}", std::process::id())
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A task view whose URL still carries a query, so tests can prove the CLI
/// strips it before printing.
pub fn task_view(id: u64, state: TaskState, url: &str) -> TaskView {
    TaskView {
        id: TaskId(id),
        kind: TaskKind::Http,
        url: url.to_string(),
        dir: PathBuf::from("C:/Users/test/Downloads"),
        file_name: "file.bin".to_string(),
        state,
        total: Some(1024),
        done: 512,
        pieces_done: None,
        bytes_per_sec: 4096,
        eta_secs: Some(3),
        connections: 4,
        speed_limit: 0,
        resumable: true,
        pieces: Vec::new(),
        variants: Vec::new(),
        created_unix: 1,
        finished_unix: None,
        retry: None,
    }
}

#[derive(Default)]
pub struct FakeState {
    pub tasks: HashMap<u64, TaskView>,
    pub next_id: u64,
    pub settings: Settings,
    /// Commands received, for assertions about what the CLI/MCP sent.
    pub commands: Vec<Command>,
    /// How many times each task was polled with `Get` in the queued state.
    pub polls: HashMap<u64, u32>,
    pub last_remove_delete_file: Option<bool>,
    pub quit_received: bool,
    pub show_window_received: bool,
    pub features: Vec<String>,
    pub surroundings: sluice_core::protocol::Surroundings,
}

pub struct FakeDaemon {
    pub state: Mutex<FakeState>,
    pub events: tokio::sync::broadcast::Sender<Event>,
}

impl FakeDaemon {
    pub fn new(settings: Settings) -> Arc<Self> {
        let (events, _) = tokio::sync::broadcast::channel(64);
        Arc::new(Self {
            state: Mutex::new(FakeState {
                settings,
                ..FakeState::default()
            }),
            events,
        })
    }
}

impl Handler for FakeDaemon {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        Box::pin(async move {
            let mut guard = lock(&self.state);
            let state = &mut *guard;
            state.commands.push(command.clone());
            let add_task = |state: &mut FakeState, url: &str, task_state: TaskState| {
                state.next_id += 1;
                let id = state.next_id;
                // Like the manager's TaskView, the URL never carries a query.
                let safe = url.split(['?', '#']).next().unwrap_or("");
                let view = task_view(id, task_state, safe);
                state.tasks.insert(id, view.clone());
                view
            };
            match command {
                Command::Hello { .. } => Reply::Hello {
                    version: PROTOCOL_VERSION,
                    app_version: "0.1.0".into(),
                    capture: state.settings.capture,
                    capture_min_bytes: state.settings.capture_min_bytes,
                    capture_skip_ext: state.settings.capture_skip_ext.clone(),
                    features: state.features.clone(),
                },
                Command::Add { task } => {
                    let view = add_task(state, &task.request.url, TaskState::Queued);
                    Reply::Task {
                        task: Box::new(view),
                    }
                }
                Command::Capture { capture } => {
                    if state.settings.capture == CaptureMode::Off && !capture.explicit {
                        Reply::Declined
                    } else {
                        let view = add_task(state, &capture.request.url, TaskState::Queued);
                        if capture.correlation.is_some() {
                            Reply::CaptureResult {
                                correlation: capture.correlation,
                                disposition: "accepted".into(),
                                task: Some(Box::new(view)),
                                reused: false,
                                possible_duplicate: false,
                                candidate: None,
                                reason: None,
                            }
                        } else {
                            Reply::Task {
                                task: Box::new(view),
                            }
                        }
                    }
                }
                Command::AwaitLink { on: true, .. }
                    if state.features.iter().any(|f| f == "relink") =>
                {
                    Reply::AwaitingLink {
                        page: Some("http://127.0.0.1/private".into()),
                        session: Some("session_12345678".into()),
                    }
                }
                Command::List => Reply::Tasks {
                    tasks: state.tasks.values().cloned().collect(),
                },
                Command::Get { id } => match state.tasks.get(&id.0).cloned() {
                    Some(mut task) => {
                        if task.state == TaskState::Queued {
                            let polls = state.polls.entry(id.0).or_insert(0);
                            *polls += 1;
                            if *polls >= 2 {
                                task.state = if task.url.contains("stopped") {
                                    TaskState::Paused
                                } else if task.url.contains("fail") {
                                    TaskState::Failed {
                                        error: Error::new(ErrorKind::Network, "network broke"),
                                    }
                                } else {
                                    TaskState::Done
                                };
                                state.tasks.insert(id.0, task.clone());
                            }
                        }
                        Reply::Task {
                            task: Box::new(task),
                        }
                    }
                    None => Reply::Error {
                        error: Error::new(
                            ErrorKind::NotFound,
                            format!("无法执行操作：找不到任务 {id}"),
                        ),
                    },
                },
                Command::Pause { id } => match state.tasks.get_mut(&id.0) {
                    Some(task) => {
                        task.state = TaskState::Paused;
                        Reply::Task {
                            task: Box::new(task.clone()),
                        }
                    }
                    None => Reply::Error {
                        error: Error::new(ErrorKind::NotFound, "无法执行操作：找不到任务"),
                    },
                },
                Command::Resume { id } => match state.tasks.get_mut(&id.0) {
                    Some(task) => {
                        task.state = TaskState::Running;
                        Reply::Task {
                            task: Box::new(task.clone()),
                        }
                    }
                    None => Reply::Error {
                        error: Error::new(ErrorKind::NotFound, "无法执行操作：找不到任务"),
                    },
                },
                Command::Relink { id, request } => match state.tasks.get_mut(&id.0) {
                    Some(task) => {
                        task.url = request.url;
                        task.state = TaskState::Queued;
                        Reply::Task {
                            task: Box::new(task.clone()),
                        }
                    }
                    None => Reply::Error {
                        error: Error::new(ErrorKind::NotFound, "无法执行操作：找不到任务"),
                    },
                },
                Command::Probe { .. } => Reply::Probe {
                    info: ProbeInfo {
                        kind: TaskKind::Http,
                        file_name: "found.bin".into(),
                        total: Some(2048),
                        resumable: true,
                        content_type: Some("application/zip".into()),
                        etag: None,
                        last_modified: None,
                        variants: Vec::new(),
                    },
                },
                Command::Remove { id, delete_file } => {
                    state.last_remove_delete_file = Some(delete_file);
                    state.tasks.remove(&id.0);
                    Reply::Ok
                }
                Command::GetSettings => Reply::Settings {
                    settings: state.settings.clone(),
                },
                Command::SetSettings { settings, .. } => {
                    state.settings = settings;
                    Reply::Ok
                }
                Command::ShowWindow => {
                    state.show_window_received = true;
                    Reply::Ok
                }
                Command::Surroundings => Reply::Surroundings {
                    found: state.surroundings.clone(),
                },
                Command::UnpackExtension => {
                    state.surroundings.extension_dir = Some(PathBuf::from(
                        "C:/Users/test/AppData/Local/Sluice/extension",
                    ));
                    state.surroundings.extension_version = Some(env!("CARGO_PKG_VERSION").into());
                    Reply::Surroundings {
                        found: state.surroundings.clone(),
                    }
                }
                Command::Quit => {
                    state.quit_received = true;
                    Reply::Ok
                }
                other => Reply::Error {
                    error: Error::new(
                        ErrorKind::InvalidInput,
                        format!("无法执行：假后台不支持这个命令 {other:?}"),
                    ),
                },
            }
        })
    }

    fn events(&self) -> tokio::sync::broadcast::Receiver<Event> {
        self.events.subscribe()
    }
}

/// A running fake daemon: pipe name, shared handler state and the stop token.
pub struct RunningDaemon {
    pub pipe: String,
    pub daemon: Arc<FakeDaemon>,
    stop: CancellationToken,
    join: tokio::task::JoinHandle<()>,
}

pub async fn start_daemon(pipe: &str, settings: Settings) -> RunningDaemon {
    let daemon = FakeDaemon::new(settings);
    let stop = CancellationToken::new();
    let join = tokio::spawn({
        let handler: Arc<dyn Handler> = daemon.clone();
        let stop = stop.clone();
        let pipe = pipe.to_string();
        async move {
            let _ = serve(&pipe, handler, stop).await;
        }
    });
    // Wait until the pipe accepts connections.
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
            "fake daemon did not start on {pipe}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    RunningDaemon {
        pipe: pipe.to_string(),
        daemon,
        stop,
        join,
    }
}

impl RunningDaemon {
    pub async fn shutdown(self) {
        self.stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.join).await;
    }
}

pub fn sluicectl(pipe: &str, home: &std::path::Path, args: &[&str]) -> TokioCommand {
    let mut command = TokioCommand::new(env!("CARGO_BIN_EXE_sluicectl"));
    command
        .args(args)
        .env("SLUICE_PIPE", pipe)
        .env("SLUICE_HOME", home)
        .env("SLUICE_NO_AUTOSTART", "1")
        .env("SLUICE_LANG", "zh")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

pub fn sluice_host(pipe: &str, home: &std::path::Path, origin: &str) -> TokioCommand {
    let mut command = TokioCommand::new(env!("CARGO_BIN_EXE_sluice-host"));
    command
        .arg(origin)
        .env("SLUICE_PIPE", pipe)
        .env("SLUICE_HOME", home)
        .env("SLUICE_NO_AUTOSTART", "1")
        .env("SLUICE_LANG", "zh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub async fn run_cli(pipe: &str, home: &std::path::Path, args: &[&str]) -> Output {
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        sluicectl(pipe, home, args).kill_on_drop(true).output(),
    )
    .await
    .expect("sluicectl timed out")
    .expect("run sluicectl");
    Output {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Reads one native-messaging frame from an async reader.
pub async fn read_frame_async<R: tokio::io::AsyncRead + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut header = [0u8; 4];
        reader.read_exact(&mut header).await.ok()?;
        let len = u32::from_ne_bytes(header) as usize;
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).await.ok()?;
        Some(body)
    })
    .await
    .ok()
    .flatten()
}

/// Writes one native-messaging frame to an async writer.
pub async fn write_frame_async<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    body: &[u8],
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    writer.write_all(&(body.len() as u32).to_ne_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await
}

pub fn spawn_host(pipe: &str, home: &std::path::Path, origin: &str) -> Child {
    sluice_host(pipe, home, origin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sluice-host")
}
