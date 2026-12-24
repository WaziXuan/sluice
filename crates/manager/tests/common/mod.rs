//! Shared fake engine and harness for the manager integration tests.
//! Everything is in-memory and time is virtual (`start_paused`).

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use sluice_core::engine::Progress;
use sluice_core::protocol::{Command, Event, Reply};
use sluice_core::{
    BoxFuture, Engine, Error, ErrorKind, Job, JobContext, NewTask, Outcome, ProbeInfo, RateLimiter,
    RequestSpec, Result, Settings, TaskId, TaskKind, TaskRecord, TaskState, TaskView,
};
use sluice_manager::{EngineFactory, Manager};
use sluice_store::Store;
use tempfile::TempDir;
use tokio::sync::{Notify, broadcast};
use tokio::time::Instant;

pub const WAIT_LIMIT: usize = 4000;

/// Default probe info for a fake engine of `kind`.
pub fn probe_info(kind: TaskKind) -> ProbeInfo {
    ProbeInfo {
        kind,
        file_name: "file.bin".to_string(),
        total: Some(1000),
        resumable: true,
        content_type: Some("application/octet-stream".to_string()),
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        variants: Vec::new(),
    }
}

pub fn hls_probe(file_name: &str, total: Option<u64>) -> ProbeInfo {
    ProbeInfo {
        kind: TaskKind::Hls,
        file_name: file_name.to_string(),
        total,
        resumable: false,
        content_type: Some("application/vnd.apple.mpegurl".to_string()),
        etag: None,
        last_modified: None,
        variants: Vec::new(),
    }
}

pub fn http_probe_marks_hls() -> ProbeInfo {
    ProbeInfo {
        kind: TaskKind::Hls,
        file_name: "index.m3u8".to_string(),
        total: None,
        resumable: false,
        content_type: Some("application/vnd.apple.mpegurl".to_string()),
        etag: None,
        last_modified: None,
        variants: Vec::new(),
    }
}

#[derive(Clone)]
pub enum ProbeScript {
    Info(ProbeInfo),
    Fail(ErrorKind),
    Panic,
    /// Waits for the notify before returning the info.
    Gate(Arc<Notify>, ProbeInfo),
}

#[derive(Clone)]
pub enum RunScript {
    /// Report all bytes and succeed.
    Complete,
    /// Report `done`, wait for cancel, save `checkpoint`, return `Cancelled`.
    HoldWithProgress {
        done: u64,
        checkpoint: serde_json::Value,
    },
    /// Wait for cancel, save a checkpoint and return `Cancelled`.
    Hold,
    /// Ignore cancel forever.
    Hang,
    Panic,
    Fail(ErrorKind),
    /// The server answers with this status.
    Status(u16),
    /// Publish each `done` value 10 ms apart, then succeed.
    Steps(Vec<u64>),
    /// Like `Steps` but one value every `interval_ms` milliseconds.
    SlowSteps {
        values: Vec<u64>,
        interval_ms: u64,
    },
}

pub struct FakeShared {
    pub kind: TaskKind,
    state: Mutex<FakeState>,
}

struct FakeState {
    probe_script: Option<ProbeScript>,
    probe_queue: VecDeque<ProbeScript>,
    probe_calls: Vec<(TaskKind, String)>,
    run_script: RunScript,
    run_queue: VecDeque<RunScript>,
    jobs: Vec<Job>,
    cancelled: Vec<TaskId>,
    limiter: Option<Arc<RateLimiter>>,
    connections: Option<tokio::sync::watch::Receiver<u8>>,
}

impl FakeShared {
    pub fn new(kind: TaskKind) -> Arc<Self> {
        Arc::new(Self {
            kind,
            state: Mutex::new(FakeState {
                probe_script: None,
                probe_queue: VecDeque::new(),
                probe_calls: Vec::new(),
                run_script: RunScript::Complete,
                run_queue: VecDeque::new(),
                jobs: Vec::new(),
                cancelled: Vec::new(),
                limiter: None,
                connections: None,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_probe(&self, script: ProbeScript) {
        self.lock().probe_script = Some(script);
    }

    pub fn set_run(&self, script: RunScript) {
        self.lock().run_script = script;
    }

    pub fn push_run(&self, script: RunScript) {
        self.lock().run_queue.push_back(script);
    }

    pub fn probe_calls(&self) -> Vec<(TaskKind, String)> {
        self.lock().probe_calls.clone()
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.lock().jobs.clone()
    }

    pub fn cancelled(&self) -> Vec<TaskId> {
        self.lock().cancelled.clone()
    }

    /// The connection count the last run is asked to use right now.
    pub fn connections(&self) -> Option<u8> {
        self.lock().connections.as_ref().map(|rx| *rx.borrow())
    }

    pub fn limiter(&self) -> Option<Arc<RateLimiter>> {
        self.lock().limiter.clone()
    }
}

pub struct FakeEngine {
    pub shared: Arc<FakeShared>,
}

impl Engine for FakeEngine {
    fn kind(&self) -> TaskKind {
        self.shared.kind
    }

    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>> {
        let shared = self.shared.clone();
        let url = request.url.clone();
        Box::pin(async move {
            let script = {
                let mut st = shared.lock();
                st.probe_calls.push((shared.kind, url));
                st.probe_queue
                    .pop_front()
                    .or_else(|| st.probe_script.clone())
            };
            match script.unwrap_or_else(|| ProbeScript::Info(probe_info(shared.kind))) {
                ProbeScript::Info(info) => Ok(info),
                ProbeScript::Fail(kind) => Err(Error::new(kind, "fake probe failure")),
                ProbeScript::Panic => panic!("fake probe panic"),
                ProbeScript::Gate(gate, info) => {
                    gate.notified().await;
                    Ok(info)
                }
            }
        })
    }

    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>> {
        let shared = self.shared.clone();
        Box::pin(async move {
            let script = {
                let mut st = shared.lock();
                st.jobs.push(job.clone());
                st.limiter = Some(ctx.limiter.clone());
                st.connections = Some(ctx.connections.clone());
                st.run_queue
                    .pop_front()
                    .unwrap_or_else(|| st.run_script.clone())
            };
            let total = job.probe.total.unwrap_or(1000);
            let path = job.target.clone();
            match script {
                RunScript::Complete => {
                    let _ = ctx.progress.send(Progress {
                        done: total,
                        total: Some(total),
                        ..Default::default()
                    });
                    Ok(Outcome { path, bytes: total })
                }
                RunScript::HoldWithProgress { done, checkpoint } => {
                    let _ = ctx.progress.send(Progress {
                        done,
                        total: Some(total),
                        ..Default::default()
                    });
                    ctx.cancel.cancelled().await;
                    let _ = ctx.checkpoints.save(job.id, checkpoint);
                    shared.lock().cancelled.push(job.id);
                    Err(Error::new(ErrorKind::Cancelled, "cancelled"))
                }
                RunScript::Hold => {
                    ctx.cancel.cancelled().await;
                    let _ = ctx
                        .checkpoints
                        .save(job.id, serde_json::json!({"stopped": true}));
                    shared.lock().cancelled.push(job.id);
                    Err(Error::new(ErrorKind::Cancelled, "cancelled"))
                }
                RunScript::Hang => {
                    std::future::pending::<()>().await;
                    unreachable!("pending never resolves")
                }
                RunScript::Panic => panic!("fake engine panic"),
                RunScript::Fail(kind) => Err(Error::new(kind, "fake engine failure")),
                RunScript::Status(status) => {
                    Err(Error::new(ErrorKind::HttpStatus, "fake status").with_status(status))
                }
                RunScript::Steps(values) => {
                    for value in values {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        let _ = ctx.progress.send(Progress {
                            done: value,
                            total: Some(total),
                            ..Default::default()
                        });
                    }
                    Ok(Outcome { path, bytes: total })
                }
                RunScript::SlowSteps {
                    values,
                    interval_ms,
                } => {
                    for value in values {
                        tokio::time::sleep(Duration::from_millis(interval_ms)).await;
                        let _ = ctx.progress.send(Progress {
                            done: value,
                            total: Some(total),
                            ..Default::default()
                        });
                    }
                    Ok(Outcome { path, bytes: total })
                }
            }
        })
    }
}

#[derive(Clone)]
pub struct FakePair {
    pub http: Arc<FakeShared>,
    pub hls: Arc<FakeShared>,
}

pub fn factory(pairs: Arc<Mutex<Vec<FakePair>>>, calls: Arc<AtomicUsize>) -> EngineFactory {
    Box::new(move |_settings: &Settings| {
        calls.fetch_add(1, Ordering::SeqCst);
        let pair = FakePair {
            http: FakeShared::new(TaskKind::Http),
            hls: FakeShared::new(TaskKind::Hls),
        };
        let engines: Vec<Arc<dyn Engine>> = vec![
            Arc::new(FakeEngine {
                shared: pair.http.clone(),
            }),
            Arc::new(FakeEngine {
                shared: pair.hls.clone(),
            }),
        ];
        pairs.lock().unwrap().push(pair);
        Ok(engines)
    })
}

pub struct Started {
    pub store: Arc<Store>,
    pub manager: Manager,
    pub pairs: Arc<Mutex<Vec<FakePair>>>,
    pub factory_calls: Arc<AtomicUsize>,
}

/// Opens the store at `root` and starts a manager with fake engines.
pub async fn start_on(root: &Path, settings: &Settings) -> Started {
    let store = Arc::new(Store::open(root.to_path_buf()).unwrap());
    store.save_settings(settings).unwrap();
    let pairs = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let manager = Manager::start(store.clone(), factory(pairs.clone(), calls.clone()))
        .await
        .unwrap();
    Started {
        store,
        manager,
        pairs,
        factory_calls: calls,
    }
}

pub struct Harness {
    pub home: TempDir,
    pub downloads: PathBuf,
    pub store: Arc<Store>,
    pub manager: Manager,
    pub pairs: Arc<Mutex<Vec<FakePair>>>,
    pub factory_calls: Arc<AtomicUsize>,
    pub events: broadcast::Receiver<Event>,
}

impl Harness {
    pub async fn new(settings: Settings) -> Self {
        Self::new_with(settings, |_| {}).await
    }

    /// `setup` runs after the download folder exists and before the manager starts.
    pub async fn new_with(settings: Settings, setup: impl FnOnce(&Path)) -> Self {
        let home = TempDir::new().unwrap();
        let mut settings = settings;
        if settings.download_dir.as_os_str().is_empty() {
            settings.download_dir = home.path().join("downloads");
        }
        let downloads = settings.download_dir.clone();
        std::fs::create_dir_all(&downloads).unwrap();
        setup(&downloads);
        let Started {
            store,
            manager,
            pairs,
            factory_calls,
        } = start_on(home.path(), &settings).await;
        let events = manager.events();
        Self {
            home,
            downloads,
            store,
            manager,
            pairs,
            factory_calls,
            events,
        }
    }

    pub fn http(&self) -> Arc<FakeShared> {
        self.current().http
    }

    pub fn hls(&self) -> Arc<FakeShared> {
        self.current().hls
    }

    pub fn first_http(&self) -> Arc<FakeShared> {
        let pairs = self.pairs.lock().unwrap();
        pairs[0].http.clone()
    }

    pub fn current(&self) -> FakePair {
        let pairs = self.pairs.lock().unwrap();
        pairs.last().expect("factory not called").clone()
    }

    pub async fn cmd(&self, command: Command) -> Reply {
        self.manager.handle(command).await
    }

    pub async fn add(&self, url: &str) -> TaskId {
        self.add_with(NewTask {
            request: RequestSpec::new(url),
            kind: None,
            dir: None,
            file_name: None,
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await
    }

    pub async fn add_with(&self, task: NewTask) -> TaskId {
        match self.cmd(Command::Add { task }).await {
            Reply::Task { task } => task.id,
            other => panic!("Add failed: {other:?}"),
        }
    }

    pub async fn get(&self, id: TaskId) -> std::result::Result<TaskView, Error> {
        get_from(&self.manager, id).await
    }

    pub async fn wait_view(&self, id: TaskId, pred: impl Fn(&TaskView) -> bool) -> TaskView {
        wait_view(&self.manager, id, pred).await
    }

    pub async fn wait_state(&self, id: TaskId, pred: impl Fn(&TaskState) -> bool) -> TaskView {
        wait_view(&self.manager, id, |view| pred(&view.state)).await
    }

    pub async fn list(&self) -> Vec<TaskView> {
        match self.cmd(Command::List).await {
            Reply::Tasks { tasks } => tasks,
            other => panic!("List failed: {other:?}"),
        }
    }

    pub async fn set_settings(&self, settings: Settings) -> Reply {
        self.cmd(Command::SetSettings {
            only: None,
            settings,
        })
        .await
    }

    pub async fn wait_until_probe_calls(&self, count: usize) {
        wait_until(|| self.http().probe_calls().len() >= count).await;
    }

    /// Drains events queued so far on the subscription.
    pub fn drain_events(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => out.push(event),
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
        out
    }
}

pub async fn get_from(manager: &Manager, id: TaskId) -> std::result::Result<TaskView, Error> {
    match manager.handle(Command::Get { id }).await {
        Reply::Task { task } => Ok(*task),
        Reply::Error { error } => Err(error),
        other => panic!("unexpected Get reply: {other:?}"),
    }
}

/// Polls `Get` until `pred` holds; panics with the last seen state otherwise.
pub async fn wait_view(
    manager: &Manager,
    id: TaskId,
    pred: impl Fn(&TaskView) -> bool,
) -> TaskView {
    let mut last = None;
    for i in 0..WAIT_LIMIT {
        match get_from(manager, id).await {
            Ok(view) => {
                if pred(&view) {
                    return view;
                }
                last = Some(format!("{:?}", view.state));
            }
            Err(_) => last = None,
        }
        if i % 4 == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        } else {
            tokio::task::yield_now().await;
        }
    }
    panic!("condition on task {id} not reached; last state = {last:?}");
}

/// Polls a plain condition while letting the runtime run.
pub async fn wait_until(mut cond: impl FnMut() -> bool) {
    for i in 0..WAIT_LIMIT {
        if cond() {
            return;
        }
        if i % 8 == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        } else {
            tokio::task::yield_now().await;
        }
    }
    panic!("condition not reached");
}

/// Waiting for an async condition (e.g. a reply) with a virtual-time cap.
pub async fn within<F: std::future::Future>(limit: Duration, future: F) -> F::Output {
    match tokio::time::timeout(limit, future).await {
        Ok(value) => value,
        Err(_) => panic!("timed out after {limit:?} of virtual time"),
    }
}

/// Probes a never-confirmed task with the manager's engine factory.
pub async fn free_probe(manager: &Manager, url: &str) -> Reply {
    manager
        .handle(Command::Probe {
            request: RequestSpec::new(url),
        })
        .await
}

/// Builds a stored task record for restart tests.
pub fn stored_record(
    id: u64,
    state: TaskState,
    dir: &Path,
    url: &str,
    file_name: &str,
    checkpoint: Option<serde_json::Value>,
) -> TaskRecord {
    TaskRecord {
        view: TaskView {
            id: TaskId(id),
            kind: TaskKind::Http,
            url: url.to_string(),
            dir: dir.to_path_buf(),
            file_name: file_name.to_string(),
            state,
            total: Some(1000),
            done: 0,
            pieces_done: None,
            bytes_per_sec: 0,
            eta_secs: None,
            connections: 4,
            speed_limit: 0,
            resumable: true,
            pieces: Vec::new(),
            variants: Vec::new(),
            created_unix: 1_700_000_000 + id,
            finished_unix: None,
            retry: None,
        },
        request: RequestSpec::new(url),
        probe: Some(probe_info(TaskKind::Http)),
        variant: None,
        checkpoint,
        wish: Default::default(),
    }
}

/// Extracts the `TaskView`s of events for one task.
pub fn task_views(events: &[Event], id: TaskId) -> Vec<TaskView> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Task { task } if task.id == id => Some((**task).clone()),
            _ => None,
        })
        .collect()
}

pub fn now() -> Instant {
    Instant::now()
}
