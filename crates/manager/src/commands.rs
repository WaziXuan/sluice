//! Command handling for the actor: user/daemon-facing operations on the queue.
//! Lifecycle work (probing, running, ticking, shutdown) lives in `lifecycle.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use sluice_core::protocol::{Capture, Command, Event, Reply};
use sluice_core::{
    Error, ErrorKind, NewTask, ProbeInfo, ProxySetting, RequestSpec, Result, Settings, TaskId,
    TaskKind, TaskRecord, TaskState, TaskView, Wish,
};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::actor::{
    AWAIT_LINK, Actor, CAPTURE_DEDUPE_WINDOW, Msg, ProbeSlot, Task, not_found, now_unix,
};
use crate::capture::{self, Decision};
use crate::cleanup::CleanupPlan;
use crate::progress::SpeedWindow;
use crate::relink;
use crate::runner;
use crate::state::Transition;

/// Everything needed to create a task row.
pub(crate) struct NewSpec {
    pub(crate) request: RequestSpec,
    pub(crate) kind: Option<TaskKind>,
    /// `None` = the download folder, or a category folder below it.
    pub(crate) dir: Option<PathBuf>,
    pub(crate) file_name: Option<String>,
    pub(crate) name_is_title: bool,
    pub(crate) connections: Option<u8>,
    pub(crate) variant: Option<String>,
    pub(crate) state: TaskState,
    pub(crate) total_hint: Option<u64>,
    pub(crate) speed_limit: u64,
    pub(crate) probe_in_background: bool,
}

/// The task fields; kept here so `actor.rs` stays the owner of state storage.
#[allow(clippy::too_many_arguments)]
pub(crate) fn task_view(
    id: TaskId,
    kind: TaskKind,
    url: &str,
    dir: PathBuf,
    state: TaskState,
    connections: u8,
    resumable: bool,
    total: Option<u64>,
) -> TaskView {
    TaskView {
        id,
        kind,
        url: RequestSpec::new(url).safe_url(),
        dir,
        file_name: String::new(),
        state,
        total,
        done: 0,
        pieces_done: None,
        bytes_per_sec: 0,
        eta_secs: None,
        connections,
        speed_limit: 0,
        resumable,
        pieces: Vec::new(),
        variants: Vec::new(),
        created_unix: now_unix(),
        finished_unix: None,
    }
}

impl Actor {
    pub(crate) fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Command { command, reply } => self.handle_command(*command, reply),
            Msg::ProbeDone { id, epoch, result } => self.on_probe_done(id, epoch, result),
            Msg::RunDone { id, epoch, result } => self.on_run_done(id, epoch, result),
            Msg::RelinkDone {
                id,
                request,
                old_probe,
                result,
                fallback,
                reply,
            } => self.on_relink_done(id, request, *old_probe, result, fallback, reply),
            Msg::FreeProbeDone { epoch, result } => {
                if let Some(reply) = self.pending_probes.remove(&epoch) {
                    let _ = reply.send(result.map(|info| Reply::Probe { info }));
                }
            }
            Msg::CleanupDone { id, result } => self.on_cleanup_done(id, result),
            Msg::Shutdown(reply) => {
                self.shutdown_done = Some(reply);
                self.begin_shutdown();
            }
        }
    }

    fn handle_command(&mut self, command: Command, reply: oneshot::Sender<Result<Reply>>) {
        match command {
            Command::Hello { .. } => {
                let _ = reply.send(Ok(Reply::Hello {
                    version: sluice_core::protocol::PROTOCOL_VERSION,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                    capture: self.settings.capture,
                    capture_min_bytes: self.settings.capture_min_bytes,
                    capture_skip_ext: self.settings.capture_skip_ext.clone(),
                }));
            }
            Command::Probe { request } => {
                if let Err(error) = capture::checked_url(&request) {
                    let _ = reply.send(Err(error));
                    return;
                }
                let epoch = self.fresh_gen();
                self.pending_probes.insert(epoch, reply);
                runner::spawn_free_probe(self.tx.clone(), self.engines.clone(), request, epoch);
            }
            Command::Add { task } => {
                let out = self.handle_add(task);
                let _ = reply.send(out);
            }
            Command::Capture { capture } => {
                self.handle_capture(capture, reply);
            }
            Command::Confirm {
                id,
                dir,
                file_name,
                connections,
                variant,
            } => {
                let out = self.handle_confirm(id, dir, file_name, connections, variant);
                let _ = reply.send(out);
            }
            Command::List => {
                let now = Instant::now();
                let tasks = self
                    .order
                    .iter()
                    .filter_map(|id| self.tasks.get(id))
                    .map(|task| task.view(now))
                    .collect();
                let _ = reply.send(Ok(Reply::Tasks { tasks }));
            }
            Command::Get { id } => {
                let out = self
                    .tasks
                    .get(&id)
                    .map(|task| task.view(Instant::now()))
                    .map(|task| Reply::Task {
                        task: Box::new(task),
                    })
                    .ok_or_else(|| not_found(id));
                let _ = reply.send(out);
            }
            Command::Pause { id } => {
                let out = self.handle_pause(id);
                let _ = reply.send(out);
            }
            Command::Resume { id } => {
                let out = self.handle_resume(id);
                let _ = reply.send(out);
            }
            // The reply arrives later from `on_relink_done`.
            Command::Again { id } => {
                let _ = reply.send(self.handle_again(id));
            }
            Command::Relink { id, request } => self.start_relink(id, request, None, reply),
            Command::AwaitLink { id, on } => {
                let _ = reply.send(self.handle_await_link(id, on));
            }
            Command::Tune {
                id,
                speed_limit,
                connections,
            } => {
                let _ = reply.send(self.handle_tune(id, speed_limit, connections));
            }
            Command::Remove { id, delete_file } => self.handle_remove(id, delete_file, reply),
            Command::GetSettings => {
                let _ = reply.send(Ok(Reply::Settings {
                    settings: self.settings.clone(),
                }));
            }
            Command::SetSettings { settings } => {
                let out = self.handle_set_settings(settings);
                let _ = reply.send(out);
            }
            // The daemon handles these before they reach the manager.
            Command::Subscribe
            | Command::BridgeStatus
            | Command::UpdateStatus
            | Command::CheckUpdate { .. }
            | Command::InstallUpdate
            | Command::Plugins
            | Command::InspectPlugin { .. }
            | Command::InstallPlugin { .. }
            | Command::ChangePlugin { .. }
            | Command::RemovePlugin { .. }
            | Command::Resolve { .. }
            | Command::ShowWindow
            | Command::Quit => {
                let _ = reply.send(Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法执行操作：这个命令由后台主程序处理",
                )));
            }
        }
    }

    pub(crate) fn reply_task(&self, id: TaskId) -> Result<Reply> {
        self.tasks
            .get(&id)
            .map(|task| task.view(Instant::now()))
            .map(|task| Reply::Task {
                task: Box::new(task),
            })
            .ok_or_else(|| not_found(id))
    }

    /// Adds the chosen User-Agent when the browser did not send one.
    fn with_user_agent(&self, mut request: RequestSpec) -> RequestSpec {
        let agent = self.settings.user_agent.trim();
        if !agent.is_empty()
            && !request
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
        {
            request
                .headers
                .push(("User-Agent".into(), agent.to_string()));
        }
        request
    }

    pub(crate) fn create_task(&mut self, spec: NewSpec) -> Result<Reply> {
        let id = self.store.next_id()?;
        let kind = spec.kind.unwrap_or(TaskKind::Http);
        let connections = match spec.connections {
            Some(c) if c > 0 => c.clamp(1, 32),
            _ => self.settings.connections.clamp(1, 32),
        };
        let auto_kind = spec.kind.is_none();
        let dir = spec.dir.filter(|dir| !dir.as_os_str().is_empty());
        let auto_dir = dir.is_none();
        let mut view = task_view(
            id,
            kind,
            &spec.request.url,
            dir.unwrap_or_else(|| self.settings.download_dir.clone()),
            spec.state.clone(),
            connections,
            auto_kind,
            spec.total_hint,
        );
        view.speed_limit = spec.speed_limit;
        let record = TaskRecord {
            view,
            request: self.with_user_agent(spec.request),
            probe: None,
            variant: spec.variant,
            checkpoint: None,
            wish: Wish::default(),
        };
        let mut task = Task::new(id, record, auto_kind);
        task.requested_name = spec.file_name;
        task.name_is_title = spec.name_is_title;
        task.auto_dir = auto_dir;
        // Durable persistence must succeed before we report the task as accepted
        // (crucial for browser capture, which cancels Chrome's download on Task reply).
        self.persist_task_checked(&task)?;
        self.insert_task(task);
        self.force_view(id);
        if spec.state == TaskState::Queued {
            self.dispatch();
        } else if spec.probe_in_background {
            // Ask-mode capture: probe now so the confirm window can show details.
            self.spawn_background_probe(id);
        }
        self.reply_task(id)
    }

    fn handle_add(&mut self, new: NewTask) -> Result<Reply> {
        capture::checked_url(&new.request)?;
        self.create_task(NewSpec {
            request: new.request,
            kind: new.kind,
            dir: new.dir,
            file_name: new.file_name,
            name_is_title: false,
            connections: new.connections,
            variant: new.variant,
            state: if new.paused {
                TaskState::Paused
            } else {
                TaskState::Queued
            },
            total_hint: None,
            speed_limit: new.speed_limit.unwrap_or(0),
            // A task that waits should still show its name and size.
            probe_in_background: new.paused,
        })
    }

    fn handle_again(&mut self, id: TaskId) -> Result<Reply> {
        let Some(task) = self.tasks.get(&id) else {
            return Err(not_found(id));
        };
        let view = &task.record.view;
        self.create_task(NewSpec {
            request: task.record.request.clone(),
            kind: (!task.auto_kind).then_some(view.kind),
            dir: Some(view.dir.clone()),
            file_name: (!view.file_name.is_empty()).then(|| view.file_name.clone()),
            name_is_title: false,
            connections: Some(view.connections),
            variant: task.record.variant.clone(),
            state: TaskState::Queued,
            total_hint: view.total,
            speed_limit: view.speed_limit,
            probe_in_background: false,
        })
    }

    fn handle_capture(&mut self, cap: Capture, reply: oneshot::Sender<Result<Reply>>) {
        let waiting = self
            .awaiting_link
            .filter(|(id, until)| {
                Instant::now() < *until
                    && self.tasks.get(id).is_some_and(|task| {
                        !task.relink_pending && relink::can_relink(task.state())
                    })
            })
            .map(|(id, _)| id);
        match waiting {
            Some(id) => {
                let request = cap.request.clone();
                self.start_relink(id, request, Some(Box::new(cap)), reply);
            }
            None => {
                let _ = reply.send(self.capture_task(cap));
            }
        }
    }

    fn handle_await_link(&mut self, id: TaskId, on: bool) -> Result<Reply> {
        if !on {
            self.awaiting_link = self.awaiting_link.filter(|(other, _)| *other != id);
            return Ok(Reply::Ok);
        }
        let Some(task) = self.tasks.get(&id) else {
            return Err(not_found(id));
        };
        if !relink::can_relink(task.state()) {
            return Err(relink::refused());
        }
        let page = task.record.request.page_url().map(str::to_string);
        self.awaiting_link = Some((id, Instant::now() + AWAIT_LINK));
        Ok(Reply::AwaitingLink { page })
    }

    fn handle_tune(
        &mut self,
        id: TaskId,
        speed_limit: Option<u64>,
        connections: Option<u8>,
    ) -> Result<Reply> {
        let Some(task) = self.tasks.get_mut(&id) else {
            return Err(not_found(id));
        };
        let run = task.run_slot.as_ref().map(|slot| &slot.handles);
        if let Some(limit) = speed_limit {
            task.record.view.speed_limit = limit;
            if let Some(run) = run {
                run.limiter.set(limit);
            }
        }
        if let Some(connections) = connections {
            let connections = connections.clamp(1, 32);
            task.record.view.connections = connections;
            if let Some(run) = run {
                run.connections.send_replace(connections);
            }
        }
        self.persist(id);
        self.force_view(id);
        self.reply_task(id)
    }

    fn capture_task(&mut self, cap: Capture) -> Result<Reply> {
        capture::checked_url(&cap.request)?;
        // Evaluate current policy BEFORE dedupe so switching to Off declines immediately.
        let facts = capture::CaptureFacts {
            size: cap.size,
            file_name: cap.file_name.as_deref(),
            explicit: cap.explicit,
        };
        let (state, probe_in_background) = match capture::decide(&facts, &self.settings) {
            Decision::Decline => return Ok(Reply::Declined),
            Decision::Ask => (TaskState::AwaitingConfirm, true),
            Decision::Direct => (TaskState::Queued, false),
        };
        let key = capture::dedupe_key(&cap.request).to_string();
        let now = Instant::now();
        if let Some((task_id, at)) = self.recent_captures.get(&key).copied() {
            let fresh = now.saturating_duration_since(at) <= CAPTURE_DEDUPE_WINDOW;
            if fresh && self.tasks.contains_key(&task_id) {
                return self.reply_task(task_id);
            }
            self.recent_captures.remove(&key);
        }
        let reply = self.create_task(NewSpec {
            request: cap.request,
            kind: cap.kind,
            dir: None,
            name_is_title: cap.file_name.is_some() && cap.file_name == cap.page_title,
            file_name: cap.file_name,
            connections: None,
            variant: None,
            state,
            total_hint: cap.size,
            speed_limit: 0,
            probe_in_background,
        })?;
        if let Reply::Task { task } = &reply {
            self.recent_captures.insert(key, (task.id, now));
        }
        Ok(reply)
    }

    /// Probes an `AwaitingConfirm` task without holding an active slot.
    pub(crate) fn spawn_background_probe(&mut self, id: TaskId) {
        let Some(task) = self.tasks.get(&id) else {
            return;
        };
        if task.probe_slot.is_some() {
            return;
        }
        let request = task.record.request.clone();
        let kind = if task.auto_kind {
            TaskKind::Http
        } else {
            task.record.view.kind
        };
        let allow_switch = task.auto_kind;
        let epoch = self.fresh_gen();
        let join = runner::spawn_probe(
            self.tx.clone(),
            self.engines.clone(),
            kind,
            request,
            id,
            epoch,
            allow_switch,
        );
        if let Some(task) = self.tasks.get_mut(&id) {
            task.probe_slot = Some(ProbeSlot { epoch, join });
        }
    }

    fn handle_confirm(
        &mut self,
        id: TaskId,
        dir: Option<PathBuf>,
        file_name: Option<String>,
        connections: Option<u8>,
        variant: Option<String>,
    ) -> Result<Reply> {
        let Some(task) = self.tasks.get(&id) else {
            return Err(not_found(id));
        };
        if *task.state() != TaskState::AwaitingConfirm {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法确认任务：任务不在等待确认状态",
            ));
        }
        if let Some(task) = self.tasks.get_mut(&id) {
            if let Some(dir) = dir.filter(|d| !d.as_os_str().is_empty()) {
                let dir_changed = task.record.view.dir != dir;
                task.record.view.dir = dir;
                if dir_changed {
                    task.auto_dir = false;
                    if task.requested_name.is_none() && !task.record.view.file_name.is_empty() {
                        task.requested_name = Some(task.record.view.file_name.clone());
                        task.name_is_title = false;
                    }
                    // Clear old file_name until a unique name is picked in the new dir,
                    // so removing while queued can never touch a foreign `.part`.
                    task.record.view.file_name.clear();
                    task.name_final = false;
                }
            }
            if let Some(name) = file_name {
                task.requested_name = Some(name);
                task.name_is_title = false;
                task.record.view.file_name.clear();
                task.name_final = false;
            }
            if let Some(connections) = connections {
                task.record.view.connections = connections.clamp(1, 32);
            }
            if let Some(variant) = variant {
                task.record.variant = Some(variant);
            }
        }
        self.apply_transition(id, Transition::Confirm)?;
        if let Some(task) = self.tasks.get_mut(&id) {
            task.last_probe_error = None;
        }
        self.persist(id);
        self.dispatch();
        self.reply_task(id)
    }

    fn handle_pause(&mut self, id: TaskId) -> Result<Reply> {
        let Some(task) = self.tasks.get(&id) else {
            return Err(not_found(id));
        };
        if crate::state::next_state(task.state(), &Transition::Pause).is_none() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法暂停任务：当前状态不允许这个操作",
            ));
        }
        self.apply_transition(id, Transition::Pause)?;
        if let Some(task) = self.tasks.get_mut(&id) {
            if let Some(slot) = &task.run_slot {
                slot.handles.cancel.cancel();
            }
            if let Some(slot) = task.probe_slot.take() {
                slot.join.abort();
            }
            task.speed = SpeedWindow::new();
            let view = &mut task.record.view;
            view.bytes_per_sec = 0;
            view.eta_secs = None;
            view.pieces.clear();
            view.pieces_done = None;
        }
        self.persist(id);
        self.dispatch();
        self.reply_task(id)
    }

    fn handle_resume(&mut self, id: TaskId) -> Result<Reply> {
        let Some(task) = self.tasks.get(&id) else {
            return Err(not_found(id));
        };
        let from_failed = matches!(task.state(), TaskState::Failed { .. });
        self.apply_transition(id, Transition::Resume)?;
        if let Some(task) = self.tasks.get_mut(&id) {
            task.record.view.finished_unix = None;
            task.record.view.bytes_per_sec = 0;
            task.record.view.eta_secs = None;
            task.speed = SpeedWindow::new();
            let has_progress = task.record.view.done > 0
                || task.record.checkpoint.is_some()
                || crate::runner::lock(&task.checkpoint).is_some();
            if from_failed && !has_progress {
                // Retry from a fresh probe; only drop saved probe when there is no
                // partial data to validate against.
                task.record.probe = None;
                task.cached_probe = None;
            }
        }
        self.persist(id);
        self.dispatch();
        self.reply_task(id)
    }

    fn start_relink(
        &mut self,
        id: TaskId,
        request: RequestSpec,
        fallback: Option<Box<Capture>>,
        reply: oneshot::Sender<Result<Reply>>,
    ) {
        let request = self.with_user_agent(request);
        if let Err(error) = capture::checked_url(&request) {
            let _ = reply.send(Err(error));
            return;
        }
        let Some(task) = self.tasks.get_mut(&id) else {
            let _ = reply.send(Err(not_found(id)));
            return;
        };
        if !relink::can_relink(task.state()) {
            let _ = reply.send(Err(relink::refused()));
            return;
        }
        if task.relink_pending {
            let _ = reply.send(Err(Error::new(
                ErrorKind::InvalidInput,
                "无法更换链接：正在核对新链接",
            )));
            return;
        }
        let old_probe = task.record.probe.clone();
        let kind = old_probe.as_ref().map_or(TaskKind::Http, |p| p.kind);
        task.relink_pending = true;
        runner::spawn_relink_probe(
            self.tx.clone(),
            self.engines.clone(),
            kind,
            id,
            request,
            old_probe,
            fallback,
            reply,
        );
    }

    fn on_relink_done(
        &mut self,
        id: TaskId,
        request: RequestSpec,
        old_probe: Option<ProbeInfo>,
        result: Result<ProbeInfo>,
        fallback: Option<Box<Capture>>,
        reply: oneshot::Sender<Result<Reply>>,
    ) {
        if let Some(task) = self.tasks.get_mut(&id) {
            task.relink_pending = false;
        }
        let mut outcome = self.apply_relink(id, request, old_probe, result);
        if outcome.is_ok() {
            self.awaiting_link = self.awaiting_link.filter(|(other, _)| *other != id);
        } else if let Some(capture) = fallback {
            // Another file than the one we wait for: treat it as any other download.
            outcome = self.capture_task(*capture);
        }
        let ok = outcome.is_ok();
        let _ = reply.send(outcome);
        if ok {
            self.dispatch();
        }
    }

    fn apply_relink(
        &mut self,
        id: TaskId,
        request: RequestSpec,
        old_probe: Option<ProbeInfo>,
        result: Result<ProbeInfo>,
    ) -> Result<Reply> {
        let Some(task) = self.tasks.get(&id) else {
            return Err(not_found(id));
        };
        if !relink::can_relink(task.state()) {
            return Err(relink::refused());
        }
        let new_probe = result?;
        let has_progress = {
            let Some(task) = self.tasks.get(&id) else {
                return Err(not_found(id));
            };
            task.record.view.done > 0 || crate::runner::lock(&task.checkpoint).is_some()
        };
        let keeps = relink::relink_allowed(old_probe.as_ref(), &new_probe, has_progress);
        if !keeps {
            return Err(Error::new(
                ErrorKind::RemoteChanged,
                "无法更换链接：服务器上的文件已经变化，已下载的部分不能继续使用",
            ));
        }
        let safe_url = request.safe_url();
        let settings_connections = self.settings.connections.clamp(1, 32);
        if let Some(task) = self.tasks.get_mut(&id) {
            task.record.request = request;
            task.record.probe = Some(new_probe.clone());
            let view = &mut task.record.view;
            view.url = safe_url;
            if task.auto_kind {
                view.kind = new_probe.kind;
            }
            view.total = new_probe.total;
            view.resumable = new_probe.resumable;
            view.variants = new_probe.variants.clone();
            view.bytes_per_sec = 0;
            view.eta_secs = None;
            if view.connections == 0 {
                view.connections = settings_connections;
            }
            task.cached_probe = None;
        }
        self.apply_transition(id, Transition::Relink)?;
        self.persist(id);
        self.reply_task(id)
    }

    fn handle_remove(
        &mut self,
        id: TaskId,
        delete_file: bool,
        reply: oneshot::Sender<Result<Reply>>,
    ) {
        let Some(task) = self.tasks.get(&id) else {
            let _ = reply.send(Err(not_found(id)));
            return;
        };
        if task.removing.is_some() {
            let _ = reply.send(Err(Error::new(
                ErrorKind::InvalidInput,
                "无法移除任务：任务正在移除",
            )));
            return;
        }
        if let Some(slot) = self.tasks.get_mut(&id).and_then(|t| t.probe_slot.take()) {
            slot.join.abort();
        }
        let mut has_run = false;
        if let Some(task) = self.tasks.get_mut(&id) {
            task.removing = Some(delete_file);
            if let Some(slot) = &task.run_slot {
                slot.handles.cancel.cancel();
                has_run = true;
            }
        }
        if has_run {
            // The engine must stop before its `.part` is deleted.
            self.pending_removals.insert(id, reply);
        } else {
            // No engine is running; clean up right away.
            self.start_cleanup(id, delete_file, reply);
        }
    }

    pub(crate) fn start_cleanup(
        &mut self,
        id: TaskId,
        delete_file: bool,
        reply: oneshot::Sender<Result<Reply>>,
    ) {
        let Some(task) = self.tasks.get(&id) else {
            let _ = reply.send(Err(not_found(id)));
            return;
        };
        let has_cp =
            task.record.checkpoint.is_some() || crate::runner::lock(&task.checkpoint).is_some();
        let plan = CleanupPlan::for_task(
            id,
            &task.record,
            task.finished_path.as_deref(),
            delete_file,
            has_cp,
        );
        self.pending_removals.insert(id, reply);
        let store = Arc::clone(&self.store);
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = crate::cleanup::run(&store, &plan);
            let _ = tx.send(Msg::CleanupDone { id, result });
        });
    }

    fn on_cleanup_done(&mut self, id: TaskId, result: Result<()>) {
        let reply = self.pending_removals.remove(&id);
        match result {
            Ok(()) => {
                self.remove_task_entry(id);
                self.recent_captures
                    .retain(|_, (task_id, _)| *task_id != id);
                self.emit(Event::Removed { id });
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(Reply::Ok));
                }
            }
            Err(error) => {
                if let Some(task) = self.tasks.get_mut(&id) {
                    task.removing = None;
                    if task.run_slot.is_none()
                        && task.probe_slot.is_none()
                        && task.record.view.state.is_active()
                    {
                        task.record.view.state = sluice_core::TaskState::Paused;
                    }
                }
                self.persist(id);
                self.push_view(id);
                if let Some(reply) = reply {
                    let _ = reply.send(Err(error));
                }
            }
        }
        self.dispatch();
    }

    /// Nothing may go around the proxy from now on, so what is downloading goes on from
    /// where it is with the new engines.
    fn reconnect_all(&mut self, old: &runner::Engines) {
        let looking: Vec<TaskId> = self
            .tasks
            .values_mut()
            .filter(|t| *t.state() != TaskState::Probing)
            .filter_map(|t| t.probe_slot.take().map(|slot| (t.id, slot)))
            .map(|(id, slot)| {
                slot.join.abort();
                id
            })
            .collect();
        for id in looking {
            self.spawn_background_probe(id);
        }
        let active: Vec<TaskId> = self
            .tasks
            .iter()
            .filter(|(_, t)| matches!(t.state(), TaskState::Running | TaskState::Probing))
            .map(|(id, _)| *id)
            .collect();
        for &id in &active {
            let _ = self.handle_pause(id);
        }
        for id in active {
            let _ = self.handle_resume(id);
        }
        // What is left belongs to a request that waits for its answer.
        old.stop_probes();
    }

    fn handle_set_settings(&mut self, mut settings: Settings) -> Result<Reply> {
        // Same bounds the store enforces, so behaviour does not depend on reload.
        settings.connections = settings.connections.clamp(1, 32);
        settings.max_active = settings.max_active.clamp(1, 16);
        if settings.download_dir.as_os_str().is_empty() {
            settings.download_dir = self.settings.download_dir.clone();
        }
        if settings.download_dir.as_os_str().is_empty() {
            settings.download_dir = self.store.load_settings()?.download_dir;
        }
        let proxy_changed = settings.proxy != self.settings.proxy
            || settings.proxy_fallback != self.settings.proxy_fallback;
        let new_engines = if proxy_changed {
            // Build before saving: a factory failure leaves the old settings intact.
            Some(runner::Engines::from_list((self.factory)(&settings)?))
        } else {
            None
        };
        self.store.save_settings(&settings)?;
        // Running tasks keep their old engine; new probes/runs use the new ones.
        let old_engines = new_engines.map(|new| std::mem::replace(&mut self.engines, new));
        self.limiter.set(settings.speed_limit);
        self.settings = settings;
        if let Some(old) = old_engines {
            if !self.settings.proxy_fallback
                && matches!(self.settings.proxy, ProxySetting::Manual { .. })
            {
                self.reconnect_all(&old);
            } else {
                self.engines.stop_with(&old);
            }
        }
        self.emit(Event::Settings {
            settings: self.settings.clone(),
        });
        // A smaller max_active never interrupts running tasks; this only starts work
        // when there is room.
        self.dispatch();
        Ok(Reply::Ok)
    }
}
