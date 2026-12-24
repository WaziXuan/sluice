//! Shared helpers for the integration tests: a probe/run driver, a recording
//! checkpoint sink and a temp target directory. No network beyond 127.0.0.1.

#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use sluice_core::ProxySetting;
use sluice_core::engine::Progress;
use sluice_core::{
    CheckpointSink, Engine, Error, ErrorKind, Job, JobContext, Outcome, ProbeInfo, RateLimiter,
    RequestSpec, Result, TaskId,
};
use sluice_http::{HttpEngine, build_file_client};
use sluice_testserver::TestServer;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Records every checkpoint handed to `CheckpointSink::save`.
#[derive(Clone, Default)]
pub struct RecordingSink {
    saves: Arc<Mutex<Vec<serde_json::Value>>>,
    /// Which calls fail, counted from 1, as when another program holds the file.
    pub held: Arc<Mutex<std::collections::HashSet<usize>>>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl RecordingSink {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn saves(&self) -> Vec<serde_json::Value> {
        self.saves.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn last(&self) -> Option<serde_json::Value> {
        self.saves().last().cloned()
    }
    pub fn count(&self) -> usize {
        self.saves.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

impl CheckpointSink for RecordingSink {
    fn save(&self, _id: TaskId, data: serde_json::Value) -> Result<()> {
        let call = 1 + self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&call)
        {
            return Err(Error::new(ErrorKind::Io, "held by another program"));
        }
        self.saves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(data);
        Ok(())
    }
}

pub fn engine() -> HttpEngine {
    let client = build_file_client(&ProxySetting::None, true).expect("build client");
    HttpEngine::new(client)
}

pub async fn probe(engine: &HttpEngine, url: &str) -> Result<ProbeInfo> {
    engine.probe(&RequestSpec::new(url)).await
}

pub async fn probe_with(engine: &HttpEngine, request: &RequestSpec) -> Result<ProbeInfo> {
    engine.probe(request).await
}

pub fn job(url: &str, probe: &ProbeInfo, target: &Path, connections: u8) -> Job {
    Job {
        id: TaskId(1),
        request: RequestSpec::new(url),
        probe: probe.clone(),
        variant: None,
        target: target.to_path_buf(),
        connections,
        checkpoint: None,
        remux_mp4: false,
    }
}

pub struct RunHarness {
    pub cancel: CancellationToken,
    pub progress: watch::Sender<Progress>,
    pub limiter: Arc<RateLimiter>,
    /// Wanted connections; 0 = whatever the job says.
    pub connections: watch::Sender<u8>,
    pub sink: RecordingSink,
}

impl RunHarness {
    pub fn new() -> Self {
        let (progress, _rx) = watch::channel(Progress::default());
        Self {
            cancel: CancellationToken::new(),
            progress,
            limiter: Arc::new(RateLimiter::new(0)),
            connections: watch::channel(0).0,
            sink: RecordingSink::new(),
        }
    }

    pub fn with_rate(bytes_per_sec: u64) -> Self {
        let harness = Self::new();
        Self {
            limiter: Arc::new(RateLimiter::new(bytes_per_sec)),
            ..harness
        }
    }

    pub fn context(&self) -> JobContext {
        JobContext {
            cancel: self.cancel.clone(),
            progress: self.progress.clone(),
            limiter: Arc::clone(&self.limiter),
            connections: self.connections.subscribe(),
            checkpoints: Arc::new(self.sink.clone()),
        }
    }

    pub fn receiver(&self) -> watch::Receiver<Progress> {
        self.progress.subscribe()
    }

    pub async fn run(&self, engine: &HttpEngine, job: Job) -> Result<Outcome> {
        engine.run(job, self.context()).await
    }
}

pub fn read_all(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

pub fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

pub async fn start_server() -> TestServer {
    TestServer::start().await
}

pub async fn wait_until<F: Fn() -> bool>(timeout: Duration, check: F) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if check() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub fn assert_kind(result: Result<Outcome>, kind: ErrorKind) -> Error {
    match result {
        Ok(outcome) => panic!("expected {kind:?}, got Ok({outcome:?})"),
        Err(error) => {
            assert_eq!(error.kind, kind, "unexpected error: {error:?}");
            error
        }
    }
}

pub fn assert_probe_kind(result: Result<ProbeInfo>, kind: ErrorKind) -> Error {
    match result {
        Ok(info) => panic!("expected {kind:?}, got Ok({info:?})"),
        Err(error) => {
            assert_eq!(error.kind, kind, "unexpected error: {error:?}");
            error
        }
    }
}

/// Paths in the directory other than the given name, sorted, for "no stray files" checks.
pub fn other_files(dir: &Path, allowed: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !allowed.contains(&name.as_ref()) {
            out.push(entry.path());
        }
    }
    out.sort();
    out
}

pub fn host_url(server: &TestServer, path: &str, host: &str) -> String {
    let url = server.url(path);
    url.replacen("127.0.0.1", host, 1)
}

/// Runs the engine with a default `ProbeInfo` built from a real probe of `url`.
pub async fn probe_and_job(
    engine: &HttpEngine,
    server: &TestServer,
    url: &str,
    target: &Path,
    connections: u8,
) -> (ProbeInfo, Job) {
    let info = probe(engine, url).await.expect("probe");
    let _ = server;
    let job = job(url, &info, target, connections);
    (info, job)
}
