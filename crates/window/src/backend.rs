//! Background link to the Sluice daemon. All pipe traffic happens on a worker
//! thread with one tokio runtime; the UI only reads the mirror and posts requests.
//! The UI thread never blocks on the pipe.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use sluice_core::protocol::{Command, Event, QueuePriorityEntry, Reply};
use sluice_core::{Error, ErrorKind, Settings, TaskId, TaskView};
use sluice_ipc::Client;
use tokio::sync::mpsc as tokio_mpsc;

use crate::i18n::Lang;

/// One request sent to the worker. `seq` is echoed back so replies match.
#[derive(Clone, Debug)]
pub struct Request {
    pub seq: u64,
    pub command: Command,
}

/// What the worker tells the UI.
pub enum Incoming {
    Connected,
    Disconnected(Trouble),
    Tasks {
        tasks: Vec<TaskView>,
    },
    Task {
        task: Box<TaskView>,
    },
    Removed {
        id: TaskId,
    },
    Settings {
        settings: Settings,
    },
    QueuePriorities(Option<Vec<QueuePriorityEntry>>),
    /// A reply to a request the UI sent.
    Reply {
        seq: u64,
        result: Result<Reply, ReplyError>,
    },
    /// A probe reply, matched by the request seq.
    Probe {
        seq: u64,
        result: Result<sluice_core::ProbeInfo, ReplyError>,
    },
    Lagged,
}

/// Why there is no service. Its own words are kept for whoever looks into it; an English
/// window leaves them out when they are Chinese.
pub enum Trouble {
    /// It is not running, or said goodbye.
    Away,
    Lost,
    Thread(String),
    Pipe(String),
    Connect(String),
    Load(String),
}

impl Trouble {
    /// Empty when there is nothing to add to "not running".
    pub fn text(&self, lang: Lang) -> String {
        let (what, detail) = match self {
            Trouble::Away => return String::new(),
            Trouble::Lost => return lang.err_service_lost().into(),
            Trouble::Thread(e) => (lang.err_service_thread(), e),
            Trouble::Pipe(e) => (lang.err_service_pipe(), e),
            Trouble::Connect(e) => (lang.err_service_connect(), e),
            Trouble::Load(e) => (lang.err_service_load(), e),
        };
        if detail.is_empty() || (lang == Lang::En && !detail.is_ascii()) {
            return what.into();
        }
        lang.because(what, detail)
    }
}

/// Plain error mirror so the UI does not depend on tokio types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyError {
    pub kind: ErrorKind,
    pub message: String,
}

impl From<Error> for ReplyError {
    fn from(e: Error) -> Self {
        ReplyError {
            kind: e.kind,
            message: e.message,
        }
    }
}

impl ReplyError {
    pub fn to_error(&self) -> Error {
        Error::new(self.kind, self.message.clone())
    }
    pub fn ui_text(&self, lang: Lang) -> String {
        crate::model::error_text(lang, &self.to_error())
    }
}

/// Sends an `Incoming` and wakes the UI thread so the window repaints once.
#[derive(Clone)]
struct Wake {
    tx: Sender<Incoming>,
    ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl Wake {
    fn send(&self, msg: Incoming) {
        if self.tx.send(msg).is_ok()
            && let Ok(guard) = self.ctx.lock()
            && let Some(ctx) = guard.as_ref()
        {
            ctx.request_repaint();
        }
    }
}

/// Handle owned by the app. Dropping it stops the worker.
pub struct Backend {
    pub tx: Sender<WorkerMsg>,
    pub rx: std::sync::mpsc::Receiver<Incoming>,
    ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl Backend {
    /// Give the worker a way to wake this egui context when something arrives.
    pub fn attach_ctx(&self, ctx: egui::Context) {
        if let Ok(mut guard) = self.ctx.lock() {
            *guard = Some(ctx);
        }
    }

    pub fn send(&self, msg: WorkerMsg) {
        let _ = self.tx.send(msg);
    }

    pub fn request(&self, req: Request) {
        let _ = self.tx.send(WorkerMsg::Request(Box::new(req)));
    }
}

pub enum WorkerMsg {
    Request(Box<Request>),
    StartDaemon,
}

/// A backend that only writes down what it is asked.
#[cfg(test)]
pub fn silent() -> (Backend, std::sync::mpsc::Receiver<WorkerMsg>) {
    let (tx, asked) = channel();
    let backend = Backend {
        tx,
        rx: channel().1,
        ctx: Arc::default(),
    };
    (backend, asked)
}

/// Create the worker thread and its channels.
pub fn start() -> Backend {
    let (cmd_tx, cmd_rx) = channel::<WorkerMsg>();
    let (ev_tx, ev_rx) = channel::<Incoming>();
    let ctx: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let wake = Wake {
        tx: ev_tx,
        ctx: Arc::clone(&ctx),
    };
    let _ = std::thread::Builder::new()
        .name("sluice-ipc".into())
        .spawn(move || worker(cmd_rx, wake));
    Backend {
        tx: cmd_tx,
        rx: ev_rx,
        ctx,
    }
}

fn worker(cmd_rx: std::sync::mpsc::Receiver<WorkerMsg>, wake: Wake) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            wake.send(Incoming::Disconnected(Trouble::Thread(e.to_string())));
            return;
        }
    };
    rt.block_on(async move { worker_loop(cmd_rx, wake).await });
}

async fn worker_loop(cmd_rx: std::sync::mpsc::Receiver<WorkerMsg>, wake: Wake) {
    // Bridge the std channel (written from the UI thread) into async.
    let (bridge_tx, mut bridge_rx) = tokio_mpsc::unbounded_channel::<WorkerMsg>();
    std::thread::spawn(move || {
        while let Ok(m) = cmd_rx.recv() {
            if bridge_tx.send(m).is_err() {
                break;
            }
        }
    });

    // Requests that arrived while disconnected wait here, in order.
    let mut queued: VecDeque<WorkerMsg> = VecDeque::new();

    loop {
        let name = match sluice_ipc::pipe_name() {
            Ok(n) => n,
            Err(e) => {
                wake.send(Incoming::Disconnected(Trouble::Pipe(e.message)));
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        let client = match Client::connect(&name).await {
            Ok(c) => Arc::new(c),
            Err(e) => {
                wake.send(Incoming::Disconnected(match e.kind {
                    ErrorKind::NotFound => Trouble::Away,
                    _ => Trouble::Connect(e.message),
                }));
                // Wait for StartDaemon or the retry timer; requests queue up meanwhile.
                let deadline = tokio::time::sleep(Duration::from_millis(1200));
                tokio::pin!(deadline);
                loop {
                    tokio::select! {
                        _ = &mut deadline => break,
                        m = bridge_rx.recv() => match m {
                            Some(WorkerMsg::StartDaemon) => {
                                let _ = crate::win::spawn_daemon();
                                // Give the daemon a moment to create the pipe.
                                tokio::time::sleep(Duration::from_millis(400)).await;
                                break;
                            }
                            Some(WorkerMsg::Request(r)) => queued.push_back(WorkerMsg::Request(r)),
                            None => return,
                        }
                    }
                }
                continue;
            }
        };

        wake.send(Incoming::Connected);
        let reason = run_session(client, &mut bridge_rx, &wake, &mut queued).await;
        wake.send(Incoming::Disconnected(reason));
        queued.clear();
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

/// One connection: fetch the list and settings, subscribe, then serve until it drops.
/// Returns why it ended.
async fn run_session(
    client: Arc<Client>,
    bridge_rx: &mut tokio_mpsc::UnboundedReceiver<WorkerMsg>,
    wake: &Wake,
    queued: &mut VecDeque<WorkerMsg>,
) -> Trouble {
    // Subscribe BEFORE listing so no event published between List and Subscribe is lost.
    let mut events = match client.subscribe().await {
        Ok(rx) => rx,
        Err(e) => return Trouble::Load(e.message),
    };
    let mut states = HashMap::new();
    match client.request(Command::List).await {
        Ok(Reply::Tasks { tasks }) => {
            states.extend(tasks.iter().map(|task| (task.id, task.state.clone())));
            wake.send(Incoming::Tasks { tasks });
        }
        Ok(_) => {}
        Err(e) => return Trouble::Load(e.message),
    }
    match client.request(Command::GetSettings).await {
        Ok(Reply::Settings { settings }) => wake.send(Incoming::Settings { settings }),
        Ok(_) => {}
        Err(e) => return Trouble::Load(e.message),
    }

    // Commands other than Probe run one at a time in arrival order on this
    // task, so a Confirm always follows the SetSettings sent before it.
    let (order_tx, mut order_rx) = tokio_mpsc::unbounded_channel::<Request>();
    let (refresh, refresh_rx) = tokio::sync::watch::channel(0u64);
    {
        let c = Arc::clone(&client);
        let w = wake.clone();
        let refresh = refresh.clone();
        tokio::spawn(async move {
            while let Some(req) = order_rx.recv().await {
                let reply = c.request(req.command).await;
                if matches!(reply, Ok(Reply::QueuePrioritySet { .. })) {
                    refresh.send_modify(|generation| *generation += 1);
                }
                w.send(reply_to_incoming(req.seq, reply));
            }
        });
    }

    let mut pending = std::mem::take(queued);
    let priorities = refresh_priorities(&client, wake, refresh_rx);
    tokio::pin!(priorities);
    loop {
        let msg = if let Some(m) = pending.pop_front() {
            m
        } else {
            tokio::select! {
                never = &mut priorities => match never {},
                m = bridge_rx.recv() => match m {
                    Some(m) => m,
                    None => return Trouble::Away,
                },
                ev = events.recv() => {
                    match ev {
                        Some(Event::Lagged) => {
                            // Events were dropped: re-fetch tasks and settings right away.
                            match client.request(Command::List).await {
                                Ok(Reply::Tasks { tasks }) => {
                                    states = tasks.iter().map(|task| (task.id, task.state.clone())).collect();
                                    wake.send(Incoming::Tasks { tasks });
                                    refresh.send_modify(|generation| *generation += 1);
                                }
                                Ok(_) => {}
                                Err(e) => return Trouble::Load(e.message),
                            }
                            match client.request(Command::GetSettings).await {
                                Ok(Reply::Settings { settings }) => {
                                    wake.send(Incoming::Settings { settings })
                                }
                                Ok(_) => {}
                                Err(e) => return Trouble::Load(e.message),
                            }
                            continue;
                        }
                        Some(ev) => {
                            let changed = match &ev {
                                Event::Task { task } => states.insert(task.id, task.state.clone()).as_ref() != Some(&task.state),
                                Event::Removed { id } => states.remove(id).is_some(),
                                _ => false,
                            };
                            if changed {
                                refresh.send_modify(|generation| *generation += 1);
                            }
                            forward_event(ev, wake);
                            continue;
                        }
                        None => return Trouble::Lost,
                    }
                }
            }
        };
        match msg {
            WorkerMsg::StartDaemon => {
                let _ = crate::win::spawn_daemon();
            }
            WorkerMsg::Request(req) => {
                if matches!(req.command, Command::Probe { .. } | Command::Relink { .. }) {
                    // Both ask the server first (up to 60 s): run them beside the queue.
                    let c = Arc::clone(&client);
                    let w = wake.clone();
                    tokio::spawn(async move {
                        let reply = c.request(req.command).await;
                        w.send(reply_to_incoming(req.seq, reply));
                    });
                } else {
                    let _ = order_tx.send(*req);
                }
            }
        }
    }
}

async fn refresh_priorities(
    client: &Client,
    wake: &Wake,
    mut refresh: tokio::sync::watch::Receiver<u64>,
) -> std::convert::Infallible {
    // An older server closes the connection on an unrecognized command.
    if client.supports("qprio") {
        loop {
            let generation = *refresh.borrow_and_update();
            let Ok(Reply::QueuePriorities { entries }) =
                client.request(Command::GetQueuePriorities).await
            else {
                wake.send(Incoming::QueuePriorities(None));
                break;
            };
            if *refresh.borrow() == generation {
                wake.send(Incoming::QueuePriorities(Some(entries)));
            }
            if refresh.changed().await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }
    std::future::pending().await
}

fn forward_event(ev: Event, wake: &Wake) {
    match ev {
        Event::Task { task } => wake.send(Incoming::Task { task }),
        Event::Removed { id } => wake.send(Incoming::Removed { id }),
        Event::Settings { settings } => wake.send(Incoming::Settings { settings }),
        Event::Lagged => wake.send(Incoming::Lagged),
    }
}

fn reply_to_incoming(seq: u64, reply: Result<Reply, Error>) -> Incoming {
    match reply {
        Ok(Reply::Probe { info }) => Incoming::Probe {
            seq,
            result: Ok(info),
        },
        Ok(other) => Incoming::Reply {
            seq,
            result: Ok(other),
        },
        Err(e) => Incoming::Reply {
            seq,
            result: Err(e.into()),
        },
    }
}

#[cfg(test)]
mod trouble_tests {
    use super::*;

    #[test]
    fn why_there_is_no_service_is_said_in_the_chosen_language() {
        let why = |e: &str| Trouble::Connect(e.into());
        assert_eq!(why("拒绝访问").text(Lang::Zh), "无法连接后台：拒绝访问");
        let plain = "Couldn't connect to the service";
        assert_eq!(why("拒绝访问").text(Lang::En), plain);
        let more = "Couldn't connect to the service: os error 5";
        assert_eq!(why("os error 5").text(Lang::En), more);
        assert!(Trouble::Lost.text(Lang::En).is_ascii());
        assert!(Trouble::Away.text(Lang::Zh).is_empty());
    }
}

/// Helper for the app: a request with a fresh seq.
pub struct Sequencer {
    next: u64,
}

impl Sequencer {
    pub fn new() -> Self {
        Self { next: 1 }
    }
    pub fn make(&mut self, command: Command) -> Request {
        let seq = self.next;
        self.next += 1;
        Request { seq, command }
    }
}

impl Default for Sequencer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequencer_increments() {
        let mut s = Sequencer::new();
        assert_eq!(s.make(Command::List).seq, 1);
        assert_eq!(s.make(Command::List).seq, 2);
    }

    #[test]
    fn error_mirror_round_trips() {
        let e = Error::new(ErrorKind::LinkExpired, "expired");
        let r: ReplyError = e.clone().into();
        assert_eq!(r.to_error(), e);
        assert!(r.ui_text(Lang::Zh).starts_with("无法"));
    }
}
