//! Command handling for the actor: user/daemon-facing operations on the queue.
//! Lifecycle work (probing, running, ticking, shutdown) lives in `lifecycle.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use sluice_core::protocol::{
    Capture, CaptureReason, Command, Event, QueuePriorityEntry, QueueTier, Reply,
};
use sluice_core::{
    Error, ErrorKind, NewTask, ProbeInfo, ProxySetting, RequestSpec, Result, Settings, Sound,
    TaskId, TaskKind, TaskRecord, TaskState, TaskView, Wish,
};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::actor::{
    Actor, CAPTURE_DEDUPE_WINDOW, CORRELATION_TTL, CorrelationEntry, InFlightCorrelation,
    LOOK_LIMIT, MAX_CORRELATIONS, MAX_DISK_CHECK_ROUNDS, Msg, PendingDupCheck, PendingDupReply,
    ProbeSlot, Task, not_found, now_unix,
};
use crate::capture::{self, Decision};
use crate::choose::check_full_path;
use crate::cleanup::CleanupPlan;
use crate::identity::{
    self, CandidateAction, CaptureIntent, CaptureOutcome, CaptureRequest, CorrelationHit, Digest,
    DuplicateDecision, DuplicateOutcome, DuplicateRequest, PolicyOutcome, RevalidateResult,
    SourceIdentity,
};
use crate::name;
use crate::progress::SpeedWindow;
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
    /// What the first look at the file already found.
    pub(crate) looked: Option<ProbeInfo>,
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
        retry: None,
    }
}

impl Actor {
    pub(crate) fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Command { command, reply } => self.handle_command(*command, reply),
            Msg::CaptureChecked { request, reply } => {
                self.start_capture_checked(*request, PendingDupReply::Checked(reply));
            }
            Msg::CheckDuplicate { request, reply } => {
                self.start_capture_checked(*request, PendingDupReply::DryRun(reply));
            }
            Msg::RevalidateCandidate {
                id,
                expected_rev,
                action,
                reply,
            } => self.handle_revalidate(id, expected_rev, action, reply),
            Msg::TaskIdentity { id, reply } => {
                let out = self
                    .tasks
                    .get(&id)
                    .map(|t| (t.identity(), t.rev))
                    .ok_or_else(|| not_found(id));
                let _ = reply.send(out);
            }
            Msg::DupDiskCheckDone {
                pending,
                id,
                expected_rev,
                target_exists,
                target_size,
                part_exists,
                check_error,
            } => {
                self.on_dup_disk_check_done(
                    *pending,
                    id,
                    expected_rev,
                    target_exists,
                    target_size,
                    part_exists,
                    check_error,
                );
            }
            Msg::CaptureLooked { pending, info } => self.on_capture_looked(*pending, info),
            Msg::DupDiskCheckFailed { pending, error } => {
                let corr = pending.request.correlation.clone();
                let decision = Self::empty_decision(DuplicateOutcome::Declined);
                self.finish_dup_reply(
                    corr.as_deref(),
                    pending.reply,
                    CaptureOutcome::error(decision, error),
                );
            }
            Msg::RevalidateDiskDone {
                id,
                expected_rev,
                action,
                target_exists,
                reply,
            } => {
                let current = self.tasks.get(&id).map(|t| {
                    let exists = if t.rev == expected_rev {
                        Some(target_exists)
                    } else {
                        None
                    };
                    t.snapshot(Instant::now(), exists, None, None)
                });
                let res =
                    identity::revalidate_candidate_action(action, expected_rev, current.as_ref());
                let _ = reply.send(res);
            }
            Msg::QueuePriority {
                ids,
                prioritized,
                reply,
            } => {
                let _ = reply.send(self.set_queue_priority(ids, prioritized));
            }
            Msg::QueuePriorities(reply) => {
                let _ = reply.send(self.queue_priorities());
            }
            Msg::ProbeDone { id, epoch, result } => self.on_probe_done(id, epoch, result),
            Msg::RunDone { id, epoch, result } => self.on_run_done(id, epoch, result),
            Msg::RelinkDone {
                id,
                request,
                old_probe,
                result,
                reply,
            } => self.on_relink_done(id, request, *old_probe, result, reply),
            Msg::FreeProbeDone { epoch, result } => {
                if let Some(reply) = self.pending_probes.remove(&epoch) {
                    let _ = reply.send(result.map(|info| Reply::Probe { info }));
                }
            }
            Msg::CleanupDone { id, result } => self.on_cleanup_done(id, result),
            Msg::Shutdown(reply) => {
                self.drain_in_flight_correlations(Error::new(
                    ErrorKind::Internal,
                    "无法核对已有文件状态：后台正在关闭，请稍后重试",
                ));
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
                    features: sluice_core::protocol::CAPTURE_FEATURES
                        .iter()
                        .copied()
                        .chain(["batch_ledger"])
                        .map(str::to_owned)
                        .collect(),
                }));
            }
            Command::LookupBatchRow { batch, row } => {
                let _ = reply.send(self.lookup_batch_row(&batch, row));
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
            Command::GetQueuePriorities => {
                let entries = self
                    .queue_priorities()
                    .into_iter()
                    .map(|(id, tier)| {
                        let tier = match tier {
                            crate::QueuePriority::Normal => QueueTier::Normal,
                            crate::QueuePriority::Priority => QueueTier::Priority,
                        };
                        QueuePriorityEntry { id, tier }
                    })
                    .collect();
                let _ = reply.send(Ok(Reply::QueuePriorities { entries }));
            }
            Command::SetQueuePriority { ids, prioritized } => {
                let outcome = if ids.len() > 4096 {
                    Err(Error::new(
                        ErrorKind::InvalidInput,
                        "无法更改优先级：一次最多提交 4096 项任务",
                    ))
                } else {
                    self.set_queue_priority(ids, prioritized)
                        .map(|changed| Reply::QueuePrioritySet { changed })
                };
                let _ = reply.send(outcome);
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
            Command::SetSettings { settings, only } => {
                let settings = match only {
                    Some(only) => self.settings.with(&settings, &only),
                    None => Ok(settings),
                };
                let out = settings.and_then(|settings| self.handle_set_settings(settings));
                let _ = reply.send(out);
            }
            // The daemon handles these before they reach the manager.
            Command::Subscribe
            | Command::BridgeStatus
            | Command::Surroundings
            | Command::UnpackExtension
            | Command::SetStartup { .. }
            | Command::SetAfterAction { .. }
            | Command::RunAfterActionNow
            | Command::ExtensionHere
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
    pub(crate) fn with_user_agent(&self, mut request: RequestSpec) -> RequestSpec {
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
        if let Some(Sound::From(link)) = &mut request.sound {
            **link = self.with_user_agent((**link).clone());
        }
        request
    }

    pub(crate) fn create_task_with_identity(
        &mut self,
        spec: NewSpec,
        probe: Option<ProbeInfo>,
        track: Option<String>,
        playlist_digest: Option<Digest>,
    ) -> Result<Reply> {
        let id = self.store.next_id()?;
        let kind = probe
            .as_ref()
            .map(|p| p.kind)
            .or(spec.kind)
            .unwrap_or(TaskKind::Http);
        let connections = match spec.connections {
            Some(c) if c > 0 => c.clamp(1, 32),
            _ => self.settings.connections.clamp(1, 32),
        };
        let auto_kind = spec.kind.is_none() && probe.is_none();
        let dir = spec.dir.filter(|dir| !dir.as_os_str().is_empty());
        if let Some(dir) = &dir {
            check_full_path(dir)?;
        }
        let auto_dir = dir.is_none();
        let total_hint = probe.as_ref().and_then(|p| p.total).or(spec.total_hint);
        let resumable = probe.as_ref().map_or(auto_kind, |p| p.resumable);
        let mut view = task_view(
            id,
            kind,
            &spec.request.url,
            dir.unwrap_or_else(|| self.settings.download_dir.clone()),
            spec.state.clone(),
            connections,
            resumable,
            total_hint,
        );
        view.speed_limit = spec.speed_limit;
        if let Some(p) = &probe {
            view.variants = p.variants.clone();
        }
        let record = TaskRecord {
            view,
            request: self.with_user_agent(spec.request),
            probe,
            variant: spec.variant,
            checkpoint: None,
            wish: Wish::default(),
        };
        let mut task = Task::new(id, record, auto_kind);
        task.requested_name = spec.file_name;
        task.name_is_title = spec.name_is_title;
        task.auto_dir = auto_dir;
        task.track = track;
        task.playlist_digest = playlist_digest;
        // Durable persistence must succeed before we report the task as accepted
        // (crucial for browser capture, which cancels Chrome's download on Task reply).
        self.persist_task_checked(&task)?;
        self.insert_task(task);
        if let Some(info) = spec.looked
            && let Err(error) = self.apply_probe_result(id, info)
            && let Some(task) = self.tasks.get_mut(&id)
        {
            // A queued task finds out again when it starts.
            task.last_probe_error = Some(error);
        }
        self.force_view(id);
        if spec.state == TaskState::Queued {
            self.dispatch();
        } else if spec.probe_in_background {
            // Ask-mode capture: probe now so the confirm window can show details.
            self.spawn_background_probe(id);
        }
        self.reply_task(id)
    }

    pub(crate) fn create_task(&mut self, spec: NewSpec) -> Result<Reply> {
        self.create_task_with_identity(spec, None, None, None)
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
            looked: None,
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
            looked: None,
        })
    }

    fn handle_capture(&mut self, mut cap: Capture, reply: oneshot::Sender<Result<Reply>>) {
        if cap.relink.is_some() {
            self.start_bound_relink(cap, reply);
            return;
        }
        self.start_capture_checked(
            CaptureRequest {
                variant: cap.variant.take(),
                track: cap.track.take(),
                capture: cap,
                correlation: None,
                intent: CaptureIntent::Normal,
                probe: None,
                playlist_digest: None,
            },
            PendingDupReply::Command(reply),
        );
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
        task.bump_rev();
        self.relinks.on_revision_changed(id, task.rev);
        self.persist(id);
        self.force_view(id);
        self.reply_task(id)
    }

    fn prune_correlations(&mut self, now: Instant) {
        self.correlation_cache
            .retain(|_, entry| now.saturating_duration_since(entry.at) <= CORRELATION_TTL);
        while self.correlation_cache.len() >= MAX_CORRELATIONS {
            let oldest = self
                .correlation_cache
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.correlation_cache.remove(&k);
                }
                None => break,
            }
        }
    }

    pub(crate) fn drain_in_flight_correlations(&mut self, error: Error) {
        let entries: Vec<InFlightCorrelation> = self
            .in_flight_correlations
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        let decision = Self::empty_decision(DuplicateOutcome::Declined);
        for entry in entries {
            let outcome = CaptureOutcome::error(decision.clone(), error.clone());
            for waiter in entry.waiters {
                Self::send_dup_reply(waiter, outcome.clone());
            }
        }
    }

    fn record_correlation(
        &mut self,
        correlation: &str,
        request_digest: Digest,
        disposition: DuplicateOutcome,
        task_id: Option<TaskId>,
        reason: Option<sluice_core::protocol::CaptureReason>,
        now: Instant,
    ) {
        self.prune_correlations(now);
        if let Some(existing) = self.correlation_cache.get(correlation)
            && existing.request_digest != request_digest
        {
            return;
        }
        self.correlation_cache.insert(
            correlation.to_string(),
            CorrelationEntry {
                request_digest,
                disposition,
                task_id,
                reason,
                at: now,
            },
        );
    }

    fn incoming_identity(req: &CaptureRequest) -> SourceIdentity {
        let kind = req
            .probe
            .as_ref()
            .map(|p| p.kind)
            .or(req.capture.kind)
            .unwrap_or(TaskKind::Http);
        SourceIdentity::from_parts(
            &req.capture.request,
            kind,
            req.capture.file_name.as_deref(),
            req.capture.size,
            req.probe.as_ref(),
            req.variant.as_deref(),
            req.track.as_deref(),
            req.playlist_digest,
        )
    }

    fn candidate_snapshots(
        &self,
        now: Instant,
        checked: &[(TaskId, u64, bool, Option<u64>, bool)],
    ) -> Vec<identity::CandidateSnapshot> {
        self.order
            .iter()
            .filter_map(|id| self.tasks.get(id))
            .map(|task| {
                let disk = checked
                    .iter()
                    .find(|(cid, crev, _, _, _)| *cid == task.id && *crev == task.rev)
                    .map(|(_, _, target_exists, target_size, part_exists)| {
                        (*target_exists, *target_size, *part_exists)
                    });
                let (target_exists, target_size, part_exists) = match disk {
                    Some((t, s, p)) => (Some(t), s, Some(p)),
                    None => (None, None, None),
                };
                task.snapshot(now, target_exists, target_size, part_exists)
            })
            .collect()
    }

    fn send_dup_reply(target: PendingDupReply, outcome: CaptureOutcome) {
        match target {
            PendingDupReply::Checked(tx) => {
                let _ = tx.send(outcome);
            }
            PendingDupReply::DryRun(tx) => {
                let res = match outcome.error {
                    Some(err) => Err(err),
                    None => Ok(outcome.decision),
                };
                let _ = tx.send(res);
            }
            PendingDupReply::Command(tx) => {
                let res = if let Some(err) = outcome.error {
                    Err(err)
                } else if outcome.declined {
                    Ok(Reply::Declined)
                } else if (outcome.decision.swallows_click || outcome.decision.creates_task)
                    && let Some(task) = outcome.task
                {
                    Ok(Reply::Task { task })
                } else {
                    Ok(Reply::Declined)
                };
                let _ = tx.send(res);
            }
        }
    }

    fn finish_dup_reply(
        &mut self,
        correlation: Option<&str>,
        primary: PendingDupReply,
        outcome: CaptureOutcome,
    ) {
        Self::send_dup_reply(primary, outcome.clone());
        if let Some(corr) = correlation
            && let Some(entry) = self.in_flight_correlations.remove(corr)
        {
            for waiter in entry.waiters {
                Self::send_dup_reply(waiter, outcome.clone());
            }
        }
    }

    fn empty_decision(outcome: DuplicateOutcome) -> DuplicateDecision {
        DuplicateDecision {
            outcome,
            candidate_id: None,
            candidate_rev: None,
            evidence: identity::IdentityEvidence::None,
            reason: None,
            allowed_actions: &[],
            partial: None,
            completed: None,
            creates_task: false,
            swallows_click: false,
        }
    }

    fn valid_correlation(raw: Option<&str>) -> Result<()> {
        let Some(corr) = raw else {
            return Ok(());
        };
        if corr.is_empty() || corr.len() > 128 || corr.chars().any(char::is_control) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法执行操作：请求关联号格式不正确",
            ));
        }
        Ok(())
    }

    fn start_capture_checked(&mut self, req: CaptureRequest, reply: PendingDupReply) {
        let is_dry_run = matches!(reply, PendingDupReply::DryRun(_));
        if let Err(error) = capture::checked_url(&req.capture.request) {
            let decision = Self::empty_decision(DuplicateOutcome::Declined);
            Self::send_dup_reply(reply, CaptureOutcome::error(decision, error));
            return;
        }
        if let Err(error) = Self::valid_correlation(req.correlation.as_deref()) {
            let decision = Self::empty_decision(DuplicateOutcome::Declined);
            Self::send_dup_reply(reply, CaptureOutcome::error(decision, error));
            return;
        }
        if !is_dry_run
            && let Some(corr) = req.correlation.as_deref()
            && let Some(entry) = self.in_flight_correlations.get_mut(corr)
        {
            let incoming = Self::incoming_identity(&req);
            let digest = identity::request_fingerprint(&incoming, req.intent);
            if entry.request_digest != digest {
                let decision = Self::empty_decision(DuplicateOutcome::Declined);
                Self::send_dup_reply(
                    reply,
                    CaptureOutcome::error(
                        decision,
                        Error::new(
                            ErrorKind::InvalidInput,
                            "无法执行操作：请求关联号已被其他资源使用",
                        ),
                    ),
                );
                return;
            }
            entry.waiters.push(reply);
            return;
        }
        let pending = PendingDupCheck {
            request: req,
            checked: Vec::new(),
            round: 0,
            since: Instant::now(),
            looked: None,
            reply,
        };
        self.evaluate_dup_check(pending);
    }

    #[allow(clippy::too_many_arguments)]
    fn on_dup_disk_check_done(
        &mut self,
        mut pending: PendingDupCheck,
        id: TaskId,
        expected_rev: u64,
        target_exists: bool,
        target_size: Option<u64>,
        part_exists: bool,
        check_error: Option<Error>,
    ) {
        if let Some(err) = check_error {
            let corr = pending.request.correlation.clone();
            let decision = Self::empty_decision(DuplicateOutcome::Declined);
            self.finish_dup_reply(
                corr.as_deref(),
                pending.reply,
                CaptureOutcome::error(decision, err),
            );
            return;
        }
        pending.checked.retain(|(cid, _, _, _, _)| *cid != id);
        pending
            .checked
            .push((id, expected_rev, target_exists, target_size, part_exists));
        self.evaluate_dup_check(pending);
    }

    fn evaluate_dup_check(&mut self, mut pending: PendingDupCheck) {
        let now = Instant::now();
        self.prune_correlations(now);
        let is_dry_run = matches!(pending.reply, PendingDupReply::DryRun(_));
        let corr_owned = pending.request.correlation.clone();

        let incoming = Self::incoming_identity(&pending.request);
        let req_digest = identity::request_fingerprint(&incoming, pending.request.intent);

        // Step 1: evaluate current capture policy BEFORE dedupe.
        let (capture_decision, reason) =
            capture::decide_request(&pending.request.capture, &self.settings);
        let (policy, state, probe_in_background) = match capture_decision {
            Decision::Decline => (PolicyOutcome::Decline, TaskState::Queued, false),
            Decision::Ask => (PolicyOutcome::Allow, TaskState::AwaitingConfirm, true),
            Decision::Direct => (PolicyOutcome::Allow, TaskState::Queued, false),
        };
        if policy == PolicyOutcome::Decline {
            let decision = identity::decide_duplicate(&DuplicateRequest {
                policy,
                correlation_hit: None,
                short_cache_hit: None,
                intent: pending.request.intent,
                incoming: &incoming,
                candidates: &[],
            });
            let reply_reason = corr_owned
                .as_deref()
                .and_then(|corr| self.correlation_cache.get(corr))
                .filter(|entry| {
                    entry.disposition == DuplicateOutcome::Declined
                        && entry.request_digest == req_digest
                })
                .map_or(Some(reason), |entry| entry.reason);
            if !is_dry_run
                && let Some(corr) = corr_owned.as_deref()
                && !self.correlation_cache.contains_key(corr)
            {
                self.record_correlation(
                    corr,
                    req_digest,
                    DuplicateOutcome::Declined,
                    None,
                    Some(reason),
                    now,
                );
            }
            self.finish_dup_reply(
                corr_owned.as_deref(),
                pending.reply,
                CaptureOutcome {
                    decision,
                    task: None,
                    declined: true,
                    reason: reply_reason,
                    error: None,
                },
            );
            return;
        }

        // Step 2: check correlation idempotency cache (bound to request fingerprint).
        let cached_corr = corr_owned
            .as_deref()
            .and_then(|c| self.correlation_cache.get(c));
        if let Some(entry) = cached_corr {
            if entry.request_digest != req_digest {
                let decision = Self::empty_decision(DuplicateOutcome::Declined);
                self.finish_dup_reply(
                    corr_owned.as_deref(),
                    pending.reply,
                    CaptureOutcome::error(
                        decision,
                        Error::new(
                            ErrorKind::InvalidInput,
                            "无法执行操作：请求关联号已被其他资源使用",
                        ),
                    ),
                );
                return;
            }
            let hit = CorrelationHit {
                disposition: entry.disposition,
                task_id: entry.task_id,
            };
            let mut decision = identity::decide_duplicate(&DuplicateRequest {
                policy,
                correlation_hit: Some(&hit),
                short_cache_hit: None,
                intent: pending.request.intent,
                incoming: &incoming,
                candidates: &[],
            });
            if matches!(
                hit.disposition,
                DuplicateOutcome::PausedOrFailedMatch | DuplicateOutcome::CompletedExists
            ) {
                decision.swallows_click = false;
            }
            let task = hit
                .task_id
                .and_then(|id| self.tasks.get(&id).map(|t| Box::new(t.view(now))));
            let declined = matches!(hit.disposition, DuplicateOutcome::Declined);
            let reply_reason = if declined { entry.reason } else { Some(reason) };
            self.finish_dup_reply(
                corr_owned.as_deref(),
                pending.reply,
                CaptureOutcome {
                    decision,
                    task,
                    declined,
                    reason: reply_reason,
                    error: None,
                },
            );
            return;
        }

        // Step 3: short 2-second CAPTURE_DEDUPE_WINDOW (separate from strong identity).
        let incoming = Self::incoming_identity(&pending.request);
        let dedupe_key = capture::dedupe_key(&pending.request.capture.request).to_string();
        let short_cache_hit = match self.recent_captures.get(&dedupe_key).copied() {
            Some((task_id, at)) => {
                let fresh = now.saturating_duration_since(at) <= CAPTURE_DEDUPE_WINDOW;
                if fresh
                    && let Some(task) = self.tasks.get(&task_id)
                    && task.record.variant == pending.request.variant
                    && task.track == pending.request.track
                    && task.identity().sound == incoming.sound
                    && matches!(
                        task.state(),
                        TaskState::AwaitingConfirm
                            | TaskState::Queued
                            | TaskState::Probing
                            | TaskState::Running
                            | TaskState::Merging
                    )
                {
                    Some((task_id, task.rev))
                } else if !fresh {
                    if !is_dry_run {
                        self.recent_captures.remove(&dedupe_key);
                    }
                    None
                } else {
                    None
                }
            }
            None => None,
        };

        let candidates = self.candidate_snapshots(now, &pending.checked);

        // Step 4: check if any matching Done candidate needs an async disk check outside the actor.
        let has_higher_priority_strong = candidates.iter().any(|cand| {
            !matches!(cand.state, TaskState::Done)
                && identity::compare_sources(&cand.identity, &incoming).verdict
                    == identity::VersionMatch::SameVersion
        });
        if pending.request.intent != CaptureIntent::SaveAnyway
            && short_cache_hit.is_none()
            && !has_higher_priority_strong
            && pending.round < MAX_DISK_CHECK_ROUNDS
            && let Some((check_id, expected_rev)) =
                identity::completed_checks_needed(&candidates, &incoming)
                    .into_iter()
                    .next()
        {
            let paths = self.tasks.get(&check_id).map(|t| {
                let dir = t.record.view.dir.clone();
                let target = t
                    .finished_path
                    .clone()
                    .or_else(|| name::safe_child(&dir, &t.record.view.file_name));
                let part = name::part_path(&dir, &t.record.view.file_name);
                (target, part)
            });
            if let Some((target, part)) = paths {
                if !is_dry_run && let Some(corr) = corr_owned.as_deref() {
                    self.in_flight_correlations
                        .entry(corr.to_string())
                        .or_insert_with(|| InFlightCorrelation {
                            request_digest: req_digest,
                            waiters: Vec::new(),
                        });
                }
                pending.round += 1;
                let tx = self.tx.clone();
                tokio::task::spawn_blocking(move || {
                    struct DiskCheckGuard {
                        tx: tokio::sync::mpsc::UnboundedSender<Msg>,
                        pending: Option<Box<PendingDupCheck>>,
                    }
                    impl Drop for DiskCheckGuard {
                        fn drop(&mut self) {
                            if let Some(pending) = self.pending.take() {
                                let _ = self.tx.send(Msg::DupDiskCheckFailed {
                                    pending,
                                    error: Error::new(
                                        ErrorKind::Internal,
                                        "无法核对已有文件状态，请稍后重试",
                                    ),
                                });
                            }
                        }
                    }
                    let mut guard = DiskCheckGuard {
                        tx: tx.clone(),
                        pending: Some(Box::new(pending)),
                    };
                    let (target_exists, target_size, check_error) = match target {
                        None => (false, None, None),
                        Some(path) => match std::fs::metadata(&path) {
                            Ok(meta) if meta.is_file() => (true, Some(meta.len()), None),
                            Ok(_) => (false, None, None),
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                (false, None, None)
                            }
                            Err(err) => (
                                false,
                                None,
                                Some(Error::new(
                                    ErrorKind::Io,
                                    format!("无法检查已有文件：{err}"),
                                )),
                            ),
                        },
                    };
                    let part_exists = part.is_some_and(|p| p.exists());
                    if let Some(pending) = guard.pending.take() {
                        let _ = tx.send(Msg::DupDiskCheckDone {
                            pending,
                            id: check_id,
                            expected_rev,
                            target_exists,
                            target_size,
                            part_exists,
                            check_error,
                        });
                    }
                });
                return;
            }
        }

        // Step 5: run the pure decision table.
        let decision = identity::decide_duplicate(&DuplicateRequest {
            policy,
            correlation_hit: None,
            short_cache_hit,
            intent: pending.request.intent,
            incoming: &incoming,
            candidates: &candidates,
        });

        if is_dry_run {
            self.finish_dup_reply(
                None,
                pending.reply,
                CaptureOutcome {
                    decision,
                    task: None,
                    declined: false,
                    reason: Some(reason),
                    error: None,
                },
            );
            return;
        }

        if !decision.creates_task {
            let task = decision
                .candidate_id
                .and_then(|id| self.tasks.get(&id).map(|t| Box::new(t.view(now))));
            if let Some(corr) = corr_owned.as_deref() {
                self.record_correlation(
                    corr,
                    req_digest,
                    decision.outcome,
                    decision.candidate_id,
                    Some(reason),
                    now,
                );
            }
            self.finish_dup_reply(
                corr_owned.as_deref(),
                pending.reply,
                CaptureOutcome {
                    decision,
                    task,
                    declined: false,
                    reason: Some(reason),
                    error: None,
                },
            );
            return;
        }

        // Step 6: the browser gives up its own download when a task exists, so first see
        // whether the file can be had. The user's own choice always makes a task.
        if !pending.request.capture.explicit
            && pending.request.probe.is_none()
            && pending.looked.is_none()
        {
            if let Some(corr) = corr_owned {
                self.in_flight_correlations
                    .entry(corr)
                    .or_insert_with(|| InFlightCorrelation {
                        request_digest: req_digest,
                        waiters: Vec::new(),
                    });
            }
            let request = self.with_user_agent(pending.request.capture.request.clone());
            let limit = LOOK_LIMIT.saturating_sub(now - pending.since);
            let (tx, engines) = (self.tx.clone(), self.engines.clone());
            runner::spawn_look(tx, engines, Box::new(pending), request, limit);
            return;
        }

        // Step 7: create the new task atomically (persist BEFORE inserting or caching).
        let cap = pending.request.capture;
        let name_is_title = cap.file_name.is_some() && cap.file_name == cap.page_title;
        let created = self.create_task_with_identity(
            NewSpec {
                request: cap.request,
                kind: cap.kind,
                dir: None,
                file_name: cap.file_name,
                name_is_title,
                connections: None,
                variant: pending.request.variant,
                state,
                total_hint: cap.size,
                speed_limit: 0,
                probe_in_background: probe_in_background && pending.looked.is_none(),
                looked: pending.looked,
            },
            pending.request.probe,
            pending.request.track,
            pending.request.playlist_digest,
        );
        match created {
            Ok(Reply::Task { task }) => {
                if decision.outcome != DuplicateOutcome::CreateNewCopy {
                    self.recent_captures.insert(dedupe_key, (task.id, now));
                }
                if let Some(corr) = corr_owned.as_deref() {
                    self.record_correlation(
                        corr,
                        req_digest,
                        decision.outcome,
                        Some(task.id),
                        Some(reason),
                        now,
                    );
                }
                self.finish_dup_reply(
                    corr_owned.as_deref(),
                    pending.reply,
                    CaptureOutcome {
                        decision,
                        task: Some(task),
                        declined: false,
                        reason: Some(reason),
                        error: None,
                    },
                );
            }
            Ok(_) => {
                let err = Error::new(ErrorKind::Internal, "无法创建任务：后台返回了意外的回复");
                self.finish_dup_reply(
                    corr_owned.as_deref(),
                    pending.reply,
                    CaptureOutcome::error(decision, err),
                );
            }
            Err(err) => {
                self.finish_dup_reply(
                    corr_owned.as_deref(),
                    pending.reply,
                    CaptureOutcome::error(decision, err),
                );
            }
        }
    }

    /// The first look at a captured file is over. No task exists yet, so without a good
    /// answer nothing is left behind and the browser goes on with its own download.
    fn on_capture_looked(&mut self, mut pending: PendingDupCheck, info: Option<ProbeInfo>) {
        let corr = pending.request.correlation.clone();
        if self.shutting_down {
            let outcome = CaptureOutcome::error(
                Self::empty_decision(DuplicateOutcome::Declined),
                Error::new(ErrorKind::Internal, "无法下载：后台正在关闭，请稍后重试"),
            );
            return self.finish_dup_reply(corr.as_deref(), pending.reply, outcome);
        }
        let name = pending.request.capture.file_name.as_deref();
        if let Some(info) = info.filter(|info| !capture::unexpected_page(name, info)) {
            pending.looked = Some(info);
            // Settings and tasks may have changed in the meantime.
            return self.evaluate_dup_check(pending);
        }
        let reason = Some(CaptureReason::NotFetchable);
        if let Some(corr) = corr.as_deref() {
            let digest = identity::request_fingerprint(
                &Self::incoming_identity(&pending.request),
                pending.request.intent,
            );
            let declined = DuplicateOutcome::Declined;
            self.record_correlation(corr, digest, declined, None, reason, Instant::now());
        }
        let outcome = CaptureOutcome {
            decision: Self::empty_decision(DuplicateOutcome::Declined),
            task: None,
            declined: true,
            reason,
            error: None,
        };
        self.finish_dup_reply(corr.as_deref(), pending.reply, outcome);
    }

    fn handle_revalidate(
        &mut self,
        id: TaskId,
        expected_rev: u64,
        action: CandidateAction,
        reply: oneshot::Sender<RevalidateResult>,
    ) {
        let needs_disk = matches!(action, CandidateAction::Locate | CandidateAction::Open)
            && self
                .tasks
                .get(&id)
                .is_some_and(|t| matches!(t.state(), TaskState::Done));
        if needs_disk && let Some(task) = self.tasks.get(&id) {
            let dir = task.record.view.dir.clone();
            let target = task
                .finished_path
                .clone()
                .or_else(|| name::safe_child(&dir, &task.record.view.file_name));
            let tx = self.tx.clone();
            tokio::task::spawn_blocking(move || {
                let target_exists = target.is_some_and(|p| p.exists());
                let _ = tx.send(Msg::RevalidateDiskDone {
                    id,
                    expected_rev,
                    action,
                    target_exists,
                    reply,
                });
            });
            return;
        }
        let current = self
            .tasks
            .get(&id)
            .map(|t| t.snapshot(Instant::now(), None, None, None));
        let _ = reply.send(identity::revalidate_candidate_action(
            action,
            expected_rev,
            current.as_ref(),
        ));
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
        let dir = dir.filter(|d| !d.as_os_str().is_empty());
        if let Some(dir) = &dir {
            check_full_path(dir)?;
        }
        if let Some(task) = self.tasks.get_mut(&id) {
            if let Some(dir) = dir {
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
            task.bump_rev();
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
        if self.try_now(id) {
            return self.reply_task(id);
        }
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
        self.relinks.on_task_removed(id);
        self.clear_queue_preference(id);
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
        if let Some(rules) = settings.capture_site_rules.take() {
            let mut normalized = std::collections::BTreeMap::new();
            for (host, mode) in rules {
                let host = crate::site_policy::normalize_host(&host)
                    .filter(|host| !normalized.contains_key(host))
                    .ok_or_else(|| {
                        Error::new(ErrorKind::InvalidInput, "网站规则的主机名无效或重复")
                    })?;
                normalized.insert(host, mode);
            }
            settings.capture_site_rules = Some(normalized);
        } else {
            settings
                .capture_site_rules
                .clone_from(&self.settings.capture_site_rules);
        }
        let proxy_changed = settings.proxy != self.settings.proxy
            || settings.proxy_fallback != self.settings.proxy_fallback;
        let new_engines = if proxy_changed {
            // Build before saving: a factory failure leaves the old settings intact.
            Some(runner::Engines::from_list((self.factory)(&settings)?))
        } else {
            None
        };
        if settings.speed_limit == 0 && self.settings.speed_limit > 0 {
            // The tray menu offers it again.
            settings.last_limit = self.settings.speed_limit;
        }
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
            self.end_waits(true);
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

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::CaptureMode;
    use tokio::sync::{broadcast, mpsc};

    fn test_actor() -> (Actor, mpsc::UnboundedReceiver<Msg>, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(sluice_store::Store::open(dir.path().to_path_buf()).unwrap());
        let settings = Settings {
            capture: CaptureMode::Direct,
            capture_min_bytes: 0,
            download_dir: dir.path().join("dl"),
            ..Settings::default()
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(64);
        let factory: crate::EngineFactory = Box::new(|_| Ok(Vec::new()));
        let actor = Actor::new(store, factory, settings, tx, events).unwrap();
        (actor, rx, dir)
    }

    fn cap_req(url: &str, corr: &str) -> CaptureRequest {
        CaptureRequest {
            capture: Capture {
                request: RequestSpec::new(url),
                kind: None,
                file_name: Some("f.bin".into()),
                size: Some(1000),
                page_title: None,
                site: None,
                site_mode: None,
                quiet: false,
                relink: None,
                correlation: None,
                save_anyway: false,
                variant: None,
                track: None,
                explicit: false,
            },
            correlation: Some(corr.to_string()),
            intent: CaptureIntent::Normal,
            probe: Some(ProbeInfo {
                kind: TaskKind::Http,
                file_name: "f.bin".into(),
                total: Some(1000),
                resumable: true,
                content_type: None,
                etag: Some("\"v1\"".into()),
                last_modified: None,
                variants: Vec::new(),
            }),
            variant: None,
            track: None,
            playlist_digest: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn review2_in_flight_correlation_mismatch_refuses_without_leaking() {
        let (mut actor, _rx, _dir) = test_actor();
        let req_a = cap_req("https://cdn.test/a.bin?tok=SECRET_A", "c-race");
        let id_a = Actor::incoming_identity(&req_a);
        let dig_a = identity::request_fingerprint(&id_a, CaptureIntent::Normal);
        let (tx_w, rx_w) = oneshot::channel();
        actor.in_flight_correlations.insert(
            "c-race".into(),
            InFlightCorrelation {
                request_digest: dig_a,
                waiters: vec![PendingDupReply::Checked(tx_w)],
            },
        );

        let req_b = cap_req("https://other.test/b.bin?tok=SECRET_B", "c-race");
        let (tx_b, rx_b) = oneshot::channel();
        actor.start_capture_checked(req_b, PendingDupReply::Checked(tx_b));
        let out_b = rx_b.await.unwrap();
        assert!(out_b.task.is_none());
        let err = out_b.error.unwrap();
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(!err.message.contains("SECRET_A"));
        assert!(!err.message.contains("cdn.test"));

        // Original waiter stays intact until drained.
        actor.drain_in_flight_correlations(Error::new(ErrorKind::Internal, "done"));
        let out_w = rx_w.await.unwrap();
        assert!(out_w.error.is_some());
        assert!(actor.in_flight_correlations.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn review2_disk_check_error_and_failed_guard_drain_waiters() {
        let (mut actor, _rx, _dir) = test_actor();
        let req = cap_req("https://cdn.test/f.bin", "c-err");
        let dig =
            identity::request_fingerprint(&Actor::incoming_identity(&req), CaptureIntent::Normal);
        let (tx_w, rx_w) = oneshot::channel();
        let (tx_p, rx_p) = oneshot::channel();
        actor.in_flight_correlations.insert(
            "c-err".into(),
            InFlightCorrelation {
                request_digest: dig,
                waiters: vec![PendingDupReply::Checked(tx_w)],
            },
        );
        let pending = PendingDupCheck {
            request: req.clone(),
            checked: Vec::new(),
            round: 1,
            since: Instant::now(),
            looked: None,
            reply: PendingDupReply::Checked(tx_p),
        };
        actor.on_dup_disk_check_done(
            pending,
            TaskId(99),
            1,
            false,
            None,
            false,
            Some(Error::new(ErrorKind::Io, "disk denied")),
        );
        assert!(rx_p.await.unwrap().error.is_some());
        assert!(rx_w.await.unwrap().error.is_some());
        assert!(actor.in_flight_correlations.is_empty());
        assert!(!actor.correlation_cache.contains_key("c-err"));

        // DupDiskCheckFailed (DropGuard panic/abort path) also drains all waiters.
        let (tx_w2, rx_w2) = oneshot::channel();
        let (tx_p2, rx_p2) = oneshot::channel();
        actor.in_flight_correlations.insert(
            "c-err".into(),
            InFlightCorrelation {
                request_digest: dig,
                waiters: vec![PendingDupReply::Checked(tx_w2)],
            },
        );
        actor.handle_msg(Msg::DupDiskCheckFailed {
            pending: Box::new(PendingDupCheck {
                request: req,
                checked: Vec::new(),
                round: 1,
                since: Instant::now(),
                looked: None,
                reply: PendingDupReply::Checked(tx_p2),
            }),
            error: Error::new(ErrorKind::Internal, "guard failed"),
        });
        assert!(rx_p2.await.unwrap().error.is_some());
        assert!(rx_w2.await.unwrap().error.is_some());
        assert!(actor.in_flight_correlations.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn review2_removal_during_disk_check_and_shutdown_drain_waiters() {
        let (mut actor, _rx, _dir) = test_actor();
        let req = cap_req("https://cdn.test/gone.bin", "c-rm");
        let dig =
            identity::request_fingerprint(&Actor::incoming_identity(&req), CaptureIntent::Normal);
        let (tx_w, rx_w) = oneshot::channel();
        let (tx_p, rx_p) = oneshot::channel();
        actor.in_flight_correlations.insert(
            "c-rm".into(),
            InFlightCorrelation {
                request_digest: dig,
                waiters: vec![PendingDupReply::Checked(tx_w)],
            },
        );
        // Task 42 was removed while the disk check ran; actor still finishes cleanly and drains waiters.
        actor.on_dup_disk_check_done(
            PendingDupCheck {
                request: req,
                checked: Vec::new(),
                round: 1,
                since: Instant::now(),
                looked: None,
                reply: PendingDupReply::Checked(tx_p),
            },
            TaskId(42),
            1,
            true,
            Some(1000),
            false,
            None,
        );
        let out_p = rx_p.await.unwrap();
        let out_w = rx_w.await.unwrap();
        assert_eq!(
            out_p.task.as_ref().map(|t| t.id),
            out_w.task.as_ref().map(|t| t.id)
        );
        assert!(actor.in_flight_correlations.is_empty());

        // Shutdown drains any remaining waiters so none hang forever.
        let req_s = cap_req("https://cdn.test/sh.bin", "c-sh");
        let dig_s =
            identity::request_fingerprint(&Actor::incoming_identity(&req_s), CaptureIntent::Normal);
        let (tx_ws, rx_ws) = oneshot::channel();
        actor.in_flight_correlations.insert(
            "c-sh".into(),
            InFlightCorrelation {
                request_digest: dig_s,
                waiters: vec![PendingDupReply::Checked(tx_ws)],
            },
        );
        let (sd_tx, _sd_rx) = oneshot::channel();
        actor.handle_msg(Msg::Shutdown(sd_tx));
        assert!(rx_ws.await.unwrap().error.is_some());
        assert!(actor.in_flight_correlations.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn review2_correlation_cache_eviction_does_not_affect_in_flight() {
        let (mut actor, _rx, _dir) = test_actor();
        let req = cap_req("https://cdn.test/live.bin", "c-live");
        let dig =
            identity::request_fingerprint(&Actor::incoming_identity(&req), CaptureIntent::Normal);
        let (tx_w, rx_w) = oneshot::channel();
        actor.in_flight_correlations.insert(
            "c-live".into(),
            InFlightCorrelation {
                request_digest: dig,
                waiters: vec![PendingDupReply::Checked(tx_w)],
            },
        );
        let now = Instant::now();
        for i in 0..(MAX_CORRELATIONS + 20) {
            actor.record_correlation(
                &format!("evict-{i}"),
                dig,
                DuplicateOutcome::CreateNew,
                None,
                None,
                now,
            );
        }
        assert!(actor.correlation_cache.len() <= MAX_CORRELATIONS);
        assert!(actor.in_flight_correlations.contains_key("c-live"));
        actor.drain_in_flight_correlations(Error::new(ErrorKind::Internal, "end"));
        assert!(rx_w.await.unwrap().error.is_some());
    }
}
