//! Local HTTP server that misbehaves on request. Tests only.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use bytes::Bytes;
use tokio::sync::oneshot;

mod http;
mod pattern;
mod reply;

pub use pattern::pattern;

/// How one path behaves. Defaults: 200, ranges honoured, full speed.
#[derive(Debug, Clone)]
pub struct Route {
    pub body: Bytes,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// false: ignores Range and answers 200 with the whole body.
    pub ranges: bool,
    /// false: no Content-Length; chunked body.
    pub send_length: bool,
    /// Closes the connection after this many body bytes, for the first `drop_times` responses.
    pub drop_after: Option<u64>,
    pub drop_times: u32,
    /// Answers the first n requests with `fail_status`.
    pub fail_first: u32,
    pub fail_status: u16,
    /// Per connection.
    pub bytes_per_sec: Option<u64>,
    /// Sends headers, then nothing for this long.
    pub stall: Option<Duration>,
    pub redirect_to: Option<String>,
    /// Requests without this header value get 403.
    pub require_header: Option<(String, String)>,
    /// More simultaneous requests than this get `busy_status`.
    pub max_parallel: Option<u32>,
    pub busy_status: u16,
    /// true: answers POST like GET. Otherwise POST gets 405.
    pub accept_post: bool,
}

impl Default for Route {
    fn default() -> Self {
        Self {
            body: Bytes::new(),
            status: 200,
            headers: Vec::new(),
            ranges: true,
            send_length: true,
            drop_after: None,
            drop_times: 0,
            fail_first: 0,
            fail_status: 503,
            bytes_per_sec: None,
            stall: None,
            redirect_to: None,
            require_header: None,
            max_parallel: None,
            busy_status: 503,
            accept_post: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub method: String,
    pub path: String,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    /// What a POST sent, when it came with a Content-Length.
    pub body: Vec<u8>,
}

/// Listens on 127.0.0.1 with a free port; stops when dropped.
pub struct TestServer {
    inner: Arc<Inner>,
    shutdown: Mutex<Option<Shutdown>>,
}

struct Shutdown {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

pub(crate) struct Inner {
    pub(crate) addr: SocketAddr,
    routes: Mutex<HashMap<String, Arc<RouteState>>>,
    seen: Mutex<Vec<Seen>>,
}

impl Inner {
    pub(crate) fn route(&self, target: &str) -> Option<Arc<RouteState>> {
        let routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = routes.get(target) {
            return Some(Arc::clone(state));
        }
        // Routes are set on the bare path; requests may carry a query string.
        if let Some((path, _)) = target.split_once('?') {
            return routes.get(path).map(Arc::clone);
        }
        None
    }

    pub(crate) fn push_seen(&self, seen: Seen) {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(seen);
    }
}

/// One route's configuration plus the counters and statistics that `set` resets by
/// replacing the whole state.
pub(crate) struct RouteState {
    pub(crate) route: Route,
    fail_left: AtomicU32,
    drop_left: AtomicU32,
    active: AtomicU32,
    sending: AtomicU32,
    peak: AtomicU32,
}

impl RouteState {
    fn new(route: Route) -> Self {
        let fail_left = route.fail_first;
        let drop_left = route.drop_times;
        Self {
            route,
            fail_left: AtomicU32::new(fail_left),
            drop_left: AtomicU32::new(drop_left),
            active: AtomicU32::new(0),
            sending: AtomicU32::new(0),
            peak: AtomicU32::new(0),
        }
    }

    /// Consumes one `fail_first` slot; true when this request must fail.
    pub(crate) fn take_fail(&self) -> bool {
        self.fail_left
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
    }

    /// Consumes one `drop_times` slot; true when this response must drop.
    pub(crate) fn take_drop(&self) -> bool {
        self.drop_left
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
    }

    /// Takes one of the `max` parallel slots, or None when all are busy.
    pub(crate) fn try_enter(self: &Arc<Self>, max: u32) -> Option<ActiveGuard> {
        let mut current = self.active.load(Ordering::Acquire);
        loop {
            if current >= max {
                return None;
            }
            match self.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(ActiveGuard {
                        state: Arc::clone(self),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    /// Marks the body of a response as being sent and records the new peak.
    pub(crate) fn enter_sending(self: &Arc<Self>) -> SendingGuard {
        let current = self.sending.fetch_add(1, Ordering::AcqRel) + 1;
        self.peak.fetch_max(current, Ordering::AcqRel);
        SendingGuard {
            state: Arc::clone(self),
        }
    }

    fn peak(&self) -> u32 {
        self.peak.load(Ordering::Acquire)
    }
}

pub(crate) struct ActiveGuard {
    state: Arc<RouteState>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.state.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) struct SendingGuard {
    state: Arc<RouteState>,
}

impl Drop for SendingGuard {
    fn drop(&mut self) {
        self.state.sending.fetch_sub(1, Ordering::AcqRel);
    }
}

impl TestServer {
    pub async fn start() -> Self {
        let std_listener = match std::net::TcpListener::bind(("127.0.0.1", 0)) {
            Ok(listener) => listener,
            Err(err) => panic!("cannot bind test server: {err}"),
        };
        if let Err(err) = std_listener.set_nonblocking(true) {
            panic!("cannot configure test server listener: {err}");
        }
        let addr = match std_listener.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("cannot read test server address: {err}"),
        };
        let inner = Arc::new(Inner {
            addr,
            routes: Mutex::new(HashMap::new()),
            seen: Mutex::new(Vec::new()),
        });
        let (stop_tx, stop_rx) = oneshot::channel();
        let thread_inner = Arc::clone(&inner);
        let thread = match std::thread::Builder::new()
            .name("sluice-testserver".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(_) => return,
                };
                runtime.block_on(async move {
                    let listener = match tokio::net::TcpListener::from_std(std_listener) {
                        Ok(listener) => listener,
                        Err(_) => return,
                    };
                    http::accept_loop(listener, thread_inner, stop_rx).await;
                });
                // Dropping the runtime aborts every connection task still alive.
                drop(runtime);
            }) {
            Ok(thread) => thread,
            Err(err) => panic!("cannot start test server thread: {err}"),
        };
        Self {
            inner,
            shutdown: Mutex::new(Some(Shutdown {
                stop: Some(stop_tx),
                thread: Some(thread),
            })),
        }
    }

    /// `path` starts with '/'. Replaces an existing route and resets its counters.
    pub fn set(&self, path: &str, route: Route) {
        let mut routes = self.inner.routes.lock().unwrap_or_else(|e| e.into_inner());
        routes.insert(path.to_string(), Arc::new(RouteState::new(route)));
    }

    pub fn url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("http://{}{}", self.inner.addr, path)
        } else {
            format!("http://{}/{}", self.inner.addr, path)
        }
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.inner
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn peak_parallel(&self, path: &str) -> u32 {
        let routes = self.inner.routes.lock().unwrap_or_else(|e| e.into_inner());
        routes.get(path).map_or(0, |state| state.peak())
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let mut guard = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut shutdown) = guard.take() {
            if let Some(stop) = shutdown.stop.take() {
                let _ = stop.send(());
            }
            if let Some(thread) = shutdown.thread.take() {
                // Joining guarantees the listener and every connection socket are closed.
                let _ = thread.join();
            }
        }
    }
}
