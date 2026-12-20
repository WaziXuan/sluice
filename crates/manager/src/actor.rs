//! One actor task owns all queue state; engines run in their own tokio tasks
//! and report back through a channel. Every command is handled here in order.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use sluice_core::protocol::{Capture, Command, Event, Reply};
use sluice_core::{
    Error, ErrorKind, ProbeInfo, RateLimiter, RequestSpec, Result, Settings, TaskId, TaskRecord,
    TaskState, TaskView, Wish,
};
use sluice_store::Store;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::EngineFactory;
use crate::progress::{EventGate, SpeedWindow, eta_secs};
use crate::runner::{Engines, RunHandles, RunResult};
use crate::state::{self, Transition};

/// Duplicate `Capture` messages for the same link inside this window merge.
pub(crate) const CAPTURE_DEDUPE_WINDOW: Duration = Duration::from_secs(2);
/// How long `AwaitLink` waits for the browser.
pub(crate) const AWAIT_LINK: Duration = Duration::from_secs(600);
/// How often the actor samples engine progress.
const TICK: Duration = Duration::from_millis(100);
/// Shutdown budget, kept just under the public 5 s limit.
pub(crate) const SHUTDOWN_BUDGET: Duration = Duration::from_millis(4800);

pub(crate) enum Msg {
    Command {
        command: Box<Command>,
        reply: oneshot::Sender<Result<Reply>>,
    },
    ProbeDone {
        id: TaskId,
        epoch: u64,
        result: Result<ProbeInfo>,
    },
    RunDone {
        id: TaskId,
        epoch: u64,
        result: RunResult,
    },
    RelinkDone {
        id: TaskId,
        request: RequestSpec,
        old_probe: Box<Option<ProbeInfo>>,
        result: Result<ProbeInfo>,
        /// The browser download this link came from; it becomes a task of its own
        /// when the link turns out to be a different file.
        fallback: Option<Box<Capture>>,
        reply: oneshot::Sender<Result<Reply>>,
    },
    FreeProbeDone {
        epoch: u64,
        result: Result<ProbeInfo>,
    },
    CleanupDone {
        id: TaskId,
        result: Result<()>,
    },
    Shutdown(oneshot::Sender<()>),
}

pub(crate) struct ProbeSlot {
    pub(crate) epoch: u64,
    pub(crate) join: JoinHandle<()>,
}

pub(crate) struct RunSlot {
    pub(crate) epoch: u64,
    pub(crate) handles: RunHandles,
}

pub(crate) struct Task {
    pub(crate) id: TaskId,
    pub(crate) record: TaskRecord,
    /// `true` when `kind` was not given: HTTP first, HLS if the probe says so.
    pub(crate) auto_kind: bool,
    /// The user's name request, before probe extension and uniqueness.
    pub(crate) requested_name: Option<String>,
    /// `requested_name` is a page title, not a file name.
    pub(crate) name_is_title: bool,
    /// The folder came from the settings, so it may become a category folder.
    pub(crate) auto_dir: bool,
    /// The final name was chosen at least once.
    pub(crate) name_final: bool,
    /// Probe result kept while waiting for confirm, so `Confirm` does not re-probe.
    pub(crate) cached_probe: Option<ProbeInfo>,
    pub(crate) probe_slot: Option<ProbeSlot>,
    pub(crate) run_slot: Option<RunSlot>,
    pub(crate) checkpoint: Arc<Mutex<Option<Value>>>,
    /// Final path reported by the engine; only this path may be deleted.
    pub(crate) finished_path: Option<PathBuf>,
    /// Set while `Remove` waits for the engine to stop before cleaning up.
    pub(crate) removing: Option<bool>,
    pub(crate) relink_pending: bool,
    /// Last probe error, kept for an `AwaitingConfirm` task whose probe failed.
    pub(crate) last_probe_error: Option<Error>,
    pub(crate) gate: EventGate,
    pub(crate) speed: SpeedWindow,
}

impl Task {
    pub(crate) fn new(id: TaskId, record: TaskRecord, auto_kind: bool) -> Self {
        let checkpoint = Arc::new(Mutex::new(record.checkpoint.clone()));
        Self {
            id,
            record,
            auto_kind,
            requested_name: None,
            name_is_title: false,
            auto_dir: false,
            name_final: false,
            cached_probe: None,
            probe_slot: None,
            run_slot: None,
            checkpoint,
            finished_path: None,
            removing: None,
            relink_pending: false,
            last_probe_error: None,
            gate: EventGate::new(),
            speed: SpeedWindow::new(),
        }
    }

    pub(crate) fn state(&self) -> &TaskState {
        &self.record.view.state
    }

    /// The public view: URL without query, fresh speed/eta, no pieces unless active.
    pub(crate) fn view(&self, now: Instant) -> TaskView {
        let mut view = self.record.view.clone();
        view.url = self.record.request.safe_url();
        if matches!(self.state(), TaskState::Running | TaskState::Merging) {
            view.bytes_per_sec = self.speed.speed(now);
            view.eta_secs = eta_secs(view.done, view.total, view.bytes_per_sec);
        } else {
            view.bytes_per_sec = 0;
            view.eta_secs = None;
        }
        if !self.state().is_active() {
            view.pieces = Vec::new();
        }
        view
    }
}

pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn not_found(id: TaskId) -> Error {
    Error::new(
        ErrorKind::NotFound,
        format!("无法执行操作：找不到任务 {id}"),
    )
}

pub(crate) struct Actor {
    pub(crate) store: Arc<Store>,
    pub(crate) factory: EngineFactory,
    pub(crate) engines: Engines,
    pub(crate) settings: Settings,
    pub(crate) limiter: Arc<RateLimiter>,
    pub(crate) tx: mpsc::UnboundedSender<Msg>,
    pub(crate) events: broadcast::Sender<Event>,
    pub(crate) tasks: HashMap<TaskId, Task>,
    /// Task ids in creation order (created_unix, then id).
    pub(crate) order: Vec<TaskId>,
    pub(crate) next_epoch: u64,
    /// Recently captured links: url -> (task id it produced, when it was captured).
    pub(crate) recent_captures: HashMap<String, (TaskId, Instant)>,
    /// The task that takes the next browser link, and until when.
    pub(crate) awaiting_link: Option<(TaskId, Instant)>,
    /// `Remove` replies waiting for the cleanup thread.
    pub(crate) pending_removals: HashMap<TaskId, oneshot::Sender<Result<Reply>>>,
    /// `Probe` command replies waiting for the probe task.
    pub(crate) pending_probes: HashMap<u64, oneshot::Sender<Result<Reply>>>,
    pub(crate) shutting_down: bool,
    pub(crate) shutdown_done: Option<oneshot::Sender<()>>,
    pub(crate) shutdown_deadline: Option<Instant>,
    pub(crate) stop: bool,
}

impl Actor {
    pub(crate) fn new(
        store: Arc<Store>,
        factory: EngineFactory,
        settings: Settings,
        tx: mpsc::UnboundedSender<Msg>,
        events: broadcast::Sender<Event>,
    ) -> Result<Self> {
        let engines = Engines::from_list((factory)(&settings)?);
        let limiter = Arc::new(RateLimiter::new(settings.speed_limit));
        Ok(Self {
            store,
            factory,
            engines,
            limiter,
            settings,
            tx,
            events,
            tasks: HashMap::new(),
            order: Vec::new(),
            next_epoch: 1,
            recent_captures: HashMap::new(),
            awaiting_link: None,
            pending_removals: HashMap::new(),
            pending_probes: HashMap::new(),
            shutting_down: false,
            shutdown_done: None,
            shutdown_deadline: None,
            stop: false,
        })
    }

    /// Loads stored tasks, recovers their states and queues the runnable ones.
    pub(crate) fn load_stored(&mut self) -> Result<()> {
        let records = self.store.load_tasks()?;
        let settings_connections = self.settings.connections.clamp(1, 32);
        for mut record in records {
            let recovered = state::recovered_state(&record.view.state);
            let changed = recovered != record.view.state;
            record.view.state = recovered;
            record.view.bytes_per_sec = 0;
            record.view.eta_secs = None;
            record.view.pieces.clear();
            if changed {
                record.view.finished_unix = None;
            }
            if record.view.connections == 0 {
                record.view.connections = settings_connections;
            }
            let id = record.view.id;
            // Stored tasks already have their name and probe; a stored probe kind wins.
            let wish = std::mem::take(&mut record.wish);
            let auto_kind = wish.auto_kind && record.probe.is_none();
            let mut task = Task::new(id, record, auto_kind);
            task.requested_name = wish.name;
            task.name_is_title = wish.name_is_title;
            task.auto_dir = wish.auto_dir;
            task.name_final = !task.record.view.file_name.is_empty();
            let probe_kind = task.record.probe.as_ref().map(|p| p.kind);
            if let Some(kind) = probe_kind {
                task.record.view.kind = kind;
            }
            if changed {
                self.persist_task(&task);
            }
            let unseen = *task.state() == TaskState::AwaitingConfirm && task.record.probe.is_none();
            self.insert_task(task);
            if unseen {
                self.spawn_background_probe(id);
            }
        }
        self.dispatch();
        Ok(())
    }

    pub(crate) fn fresh_gen(&mut self) -> u64 {
        let epoch = self.next_epoch;
        self.next_epoch += 1;
        epoch
    }

    pub(crate) fn emit(&self, event: Event) {
        // No subscribers is fine: events are best effort.
        let _ = self.events.send(event);
    }

    pub(crate) fn insert_task(&mut self, task: Task) {
        let key = (task.record.view.created_unix, task.id.0);
        let pos = self
            .order
            .iter()
            .position(|other| {
                self.tasks
                    .get(other)
                    .map(|t| (t.record.view.created_unix, t.id.0) > key)
                    .unwrap_or(true)
            })
            .unwrap_or(self.order.len());
        self.order.insert(pos, task.id);
        self.tasks.insert(task.id, task);
    }

    pub(crate) fn remove_task_entry(&mut self, id: TaskId) {
        self.tasks.remove(&id);
        self.order.retain(|other| *other != id);
    }

    /// Persists the task view; `checkpoint` is left None so engines' stored
    /// checkpoints are never overwritten by the actor.
    pub(crate) fn persist_task_checked(&self, task: &Task) -> sluice_core::Result<()> {
        let mut record = task.record.clone();
        record.checkpoint = None;
        record.wish = Wish {
            auto_kind: task.auto_kind,
            auto_dir: task.auto_dir,
            name: task.requested_name.clone(),
            name_is_title: task.name_is_title,
        };
        self.store.save_task(&record)
    }

    pub(crate) fn persist_task(&self, task: &Task) {
        let _ = self.persist_task_checked(task);
    }

    pub(crate) fn persist(&self, id: TaskId) {
        if let Some(task) = self.tasks.get(&id) {
            self.persist_task(task);
        }
    }

    /// Offers the task's current view to its event gate and emits on change.
    pub(crate) fn push_view(&mut self, id: TaskId) {
        let now = Instant::now();
        let Some(task) = self.tasks.get_mut(&id) else {
            return;
        };
        let view = task.view(now);
        let emitted = task.gate.offer(now, view);
        if let Some(emitted) = emitted {
            self.emit(Event::Task {
                task: Box::new(emitted.into_view()),
            });
        }
    }

    /// Emits the view at once (probe data arrived, forced state update).
    pub(crate) fn force_view(&mut self, id: TaskId) {
        let now = Instant::now();
        let Some(task) = self.tasks.get_mut(&id) else {
            return;
        };
        let view = task.view(now);
        let emitted = task.gate.force(now, view);
        self.emit(Event::Task {
            task: Box::new(emitted.into_view()),
        });
    }

    /// Applies a transition and emits the new state immediately.
    pub(crate) fn apply_transition(&mut self, id: TaskId, transition: Transition) -> Result<()> {
        let Some(task) = self.tasks.get_mut(&id) else {
            return Err(not_found(id));
        };
        let next = state::apply(task.state(), &transition)?;
        let finished = matches!(next, TaskState::Done);
        task.record.view.state = next;
        if finished {
            task.record.view.finished_unix = Some(now_unix());
            task.record.view.pieces = Vec::new();
            task.record.view.pieces_done = None;
            task.record.view.bytes_per_sec = 0;
            task.record.view.eta_secs = None;
        }
        self.push_view(id);
        Ok(())
    }

    /// Puts a task in `Failed` and persists it. Also valid from `Queued`
    /// (a task can fail before it ever runs, e.g. its probe failed).
    pub(crate) fn fail_task(&mut self, id: TaskId, error: Error) -> Result<()> {
        let Some(task) = self.tasks.get_mut(&id) else {
            return Err(not_found(id));
        };
        if matches!(task.state(), TaskState::Queued) {
            task.record.view.state = TaskState::Probing;
        }
        task.speed = SpeedWindow::new();
        task.record.view.bytes_per_sec = 0;
        task.record.view.eta_secs = None;
        let failure = self.apply_transition(id, Transition::Fail { error });
        self.persist(id);
        failure
    }

    /// How many slots are in use: active tasks plus runs still winding down.
    pub(crate) fn busy_slots(&self) -> usize {
        self.tasks
            .values()
            .filter(|t| t.state().is_active() || t.run_slot.is_some())
            .count()
    }

    /// Oldest queued task that can start.
    pub(crate) fn next_queued(&self) -> Option<TaskId> {
        self.order.iter().copied().find(|id| {
            self.tasks.get(id).is_some_and(|t| {
                *t.state() == TaskState::Queued
                    && t.probe_slot.is_none()
                    && t.run_slot.is_none()
                    && t.removing.is_none()
            })
        })
    }

    /// Starts queued tasks (oldest first) while below `max_active`.
    pub(crate) fn dispatch(&mut self) {
        if self.shutting_down {
            return;
        }
        let max = usize::from(self.settings.max_active.max(1));
        while self.busy_slots() < max {
            let Some(id) = self.next_queued() else {
                break;
            };
            if let Err(error) = self.start_for(id) {
                let _ = self.fail_task(id, error);
            }
        }
    }

    pub(crate) fn cancel_runs(&mut self) {
        for task in self.tasks.values_mut() {
            if let Some(slot) = task.probe_slot.take() {
                slot.join.abort();
            }
            if let Some(slot) = task.run_slot.take() {
                slot.handles.cancel.cancel();
                slot.handles.join.abort();
            }
        }
    }
}

/// Runs the actor loop on the current task until shutdown completes or every
/// sender is gone.
pub(crate) async fn run_actor(mut actor: Actor, mut rx: mpsc::UnboundedReceiver<Msg>) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        let deadline = actor.shutdown_deadline;
        tokio::select! {
            biased;
            msg = rx.recv() => {
                let Some(msg) = msg else { break };
                actor.handle_msg(msg);
            }
            _ = tick.tick() => {
                actor.tick();
            }
            _ = sleep_until_opt(deadline) => {
                actor.finish_shutdown();
            }
        }
        if actor.stop {
            break;
        }
    }
    // Leaving the loop cancels whatever is still running so nothing is orphaned.
    actor.cancel_runs();
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

// Keeps [`RunResult`] referenced from this module for the actor's message types.
#[allow(dead_code)]
fn _run_result(_: RunResult) {}
