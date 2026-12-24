//! Engine lifecycle for the actor: probing, starting runs, progress ticks,
//! finishing runs and shutdown. Command-level operations are in `commands.rs`.

use std::sync::Arc;

use sluice_core::{
    Category, Error, ErrorKind, Job, ProbeInfo, RateLimiter, Result, TaskId, TaskKind, TaskState,
};
use tokio::time::Instant;

use crate::actor::{Actor, CAPTURE_DEDUPE_WINDOW, ProbeSlot, RunSlot, SHUTDOWN_BUDGET, not_found};
use crate::choose;
use crate::name;
use crate::progress::SpeedWindow;
use crate::runner::{self, RunResult};
use crate::state::Transition;

impl Actor {
    pub(crate) fn start_for(&mut self, id: TaskId) -> Result<()> {
        self.apply_transition(id, Transition::Start)?;
        let cached = self.tasks.get_mut(&id).and_then(|t| t.cached_probe.take());
        if let Some(info) = cached {
            return self.apply_probe_result(id, info);
        }
        let (has_probe_slot, has_progress, probe, needs_name, request, kind, allow_switch) = {
            let Some(task) = self.tasks.get(&id) else {
                return Ok(());
            };
            let kind = if task.auto_kind {
                TaskKind::Http
            } else {
                task.record.view.kind
            };
            (
                task.probe_slot.is_some(),
                task.record.view.done > 0
                    || task.record.checkpoint.is_some()
                    || runner::lock(&task.checkpoint).is_some(),
                task.record.probe.clone(),
                !task.name_final,
                task.record.request.clone(),
                kind,
                task.auto_kind,
            )
        };
        if has_probe_slot {
            // A background probe is already in flight; it will report back to `Probing`.
            return Ok(());
        }
        // Only reuse a saved probe when there is no partial data on disk yet;
        // resuming partial data must re-probe to catch remote file changes.
        if let Some(info) = probe
            && !has_progress
        {
            if needs_name {
                return self.apply_probe_result(id, info);
            }
            self.apply_transition(id, Transition::Probed)?;
            self.spawn_run_for(id)?;
            self.persist(id);
            return Ok(());
        }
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
        Ok(())
    }

    pub(crate) fn on_probe_done(&mut self, id: TaskId, epoch: u64, result: Result<ProbeInfo>) {
        let matched = self
            .tasks
            .get_mut(&id)
            .map(|task| {
                let hit = task
                    .probe_slot
                    .as_ref()
                    .is_some_and(|slot| slot.epoch == epoch);
                if hit {
                    task.probe_slot = None;
                }
                hit
            })
            .unwrap_or(false);
        if !matched || self.shutting_down {
            return;
        }
        match result {
            Ok(info) => {
                if let Err(error) = self.apply_probe_result(id, info) {
                    let awaiting = self
                        .tasks
                        .get(&id)
                        .is_some_and(|t| *t.state() == TaskState::AwaitingConfirm);
                    if awaiting {
                        // Keep the confirm window; it can retry with another folder.
                        if let Some(task) = self.tasks.get_mut(&id) {
                            task.last_probe_error = Some(error);
                        }
                        self.persist(id);
                    } else {
                        let _ = self.fail_task(id, error);
                    }
                }
            }
            Err(error) => self.probe_failed(id, error),
        }
        self.dispatch();
        self.check_shutdown_finished();
    }

    /// Applies probe details to a task. If the task is starting (`Probing`),
    /// the name is finalized and the run is spawned; `AwaitingConfirm` and
    /// `Queued` tasks keep the probe for when they start.
    pub(crate) fn apply_probe_result(&mut self, id: TaskId, info: ProbeInfo) -> Result<()> {
        let (
            dir,
            auto_dir,
            state,
            needs_name,
            requested,
            is_title,
            url,
            sound_only,
            old_probe,
            has_progress,
        ) = {
            let Some(task) = self.tasks.get(&id) else {
                return Err(not_found(id));
            };
            (
                task.record.view.dir.clone(),
                task.auto_dir,
                task.state().clone(),
                !task.name_final,
                task.requested_name.clone(),
                task.name_is_title,
                task.record.request.url.clone(),
                task.record.request.sound_only(),
                task.record.probe.clone(),
                task.record.view.done > 0
                    || task.record.checkpoint.is_some()
                    || runner::lock(&task.checkpoint).is_some(),
            )
        };
        // Re-probing a task with partial data must reject changed remote files
        // without overwriting the saved probe or touching `.part`.
        if has_progress
            && let Some(old) = &old_probe
            && crate::relink::resume_refused(old, &info)
        {
            return Err(Error::new(
                ErrorKind::RemoteChanged,
                "无法续传：服务器上的文件已发生变化，请重新下载",
            ));
        }
        let chosen = if needs_name {
            let mut base =
                name::suggested_name(requested.as_deref(), is_title, &info.file_name, &url);
            if sound_only {
                base = name::sound_name(&base);
            }
            let dir = if auto_dir {
                self.auto_dir(&base, info.kind)
            } else {
                dir
            };
            choose::ensure_dir(&dir)?;
            let reserved = self.reserved_names(id, &dir);
            Some((choose::unique_name(&dir, &base, &reserved), dir))
        } else {
            None
        };
        let settings_connections = self.settings.connections.clamp(1, 32);
        {
            let Some(task) = self.tasks.get_mut(&id) else {
                return Err(not_found(id));
            };
            task.record.probe = Some(info.clone());
            task.bump_rev();
            self.relinks.on_revision_changed(id, task.rev);
            if task.auto_kind {
                task.record.view.kind = info.kind;
            }
            task.record.view.total = info.total;
            task.record.view.resumable = info.resumable;
            task.record.view.variants = info.variants.clone();
            if let Some((name, dir)) = chosen {
                task.record.view.file_name = name;
                task.record.view.dir = dir;
                task.name_final = true;
            }
            if task.record.view.connections == 0 {
                task.record.view.connections = settings_connections;
            }
            task.last_probe_error = None;
        }
        match state {
            TaskState::AwaitingConfirm => {
                if let Some(task) = self.tasks.get_mut(&id) {
                    task.cached_probe = Some(info);
                }
                self.persist(id);
                self.force_view(id);
            }
            TaskState::Queued | TaskState::Paused => {
                if let Some(task) = self.tasks.get_mut(&id) {
                    task.cached_probe = Some(info);
                }
                self.persist(id);
                self.push_view(id);
            }
            TaskState::Probing => {
                self.apply_transition(id, Transition::Probed)?;
                self.spawn_run_for(id)?;
                self.persist(id);
            }
            _ => {}
        }
        Ok(())
    }

    fn probe_failed(&mut self, id: TaskId, error: Error) {
        let Some(task) = self.tasks.get(&id) else {
            return;
        };
        match task.state() {
            TaskState::AwaitingConfirm => {
                // The confirm window can still retry; keep the task.
                if let Some(task) = self.tasks.get_mut(&id) {
                    task.last_probe_error = Some(error);
                }
                self.persist(id);
            }
            TaskState::Queued | TaskState::Paused => {
                // A background probe for an unconfirmed task should not kill the
                // queued task; its own probe when it starts reports the error.
                self.persist(id);
            }
            _ => {
                let _ = self.fail_task(id, error);
            }
        }
    }

    pub(crate) fn spawn_run_for(&mut self, id: TaskId) -> Result<()> {
        let (target, probe, request, variant, connections, limit, remux, checkpoint, kind, done) = {
            let Some(task) = self.tasks.get(&id) else {
                return Err(not_found(id));
            };
            let target = name::safe_child(&task.record.view.dir, &task.record.view.file_name)
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "无法开始任务：文件名无效"))?;
            let probe = task
                .record
                .probe
                .clone()
                .ok_or_else(|| Error::new(ErrorKind::Internal, "无法开始任务：缺少探测结果"))?;
            let connections = if task.record.view.connections == 0 {
                self.settings.connections.clamp(1, 32)
            } else {
                task.record.view.connections
            };
            (
                target,
                probe,
                task.record.request.clone(),
                task.record.variant.clone(),
                connections,
                task.record.view.speed_limit,
                self.settings.remux_mp4,
                Arc::clone(&task.checkpoint),
                task.record.view.kind,
                task.record.view.done,
            )
        };
        let job = Job {
            id,
            request,
            probe,
            variant,
            target,
            connections,
            checkpoint: None,
            remux_mp4: remux,
        };
        let epoch = self.fresh_gen();
        let handles = runner::spawn_run(
            self.tx.clone(),
            &self.engines,
            kind,
            job,
            done,
            Arc::new(RateLimiter::child(Arc::clone(&self.limiter), limit)),
            Arc::clone(&self.store),
            checkpoint,
            id,
            epoch,
        )?;
        if let Some(task) = self.tasks.get_mut(&id) {
            task.run_slot = Some(RunSlot { epoch, handles });
            task.speed = SpeedWindow::new();
            let view = &mut task.record.view;
            view.pieces.clear();
            view.pieces_done = None;
            view.bytes_per_sec = 0;
            view.eta_secs = None;
        }
        Ok(())
    }

    pub(crate) fn on_run_done(&mut self, id: TaskId, epoch: u64, result: RunResult) {
        let matched = self
            .tasks
            .get(&id)
            .and_then(|task| task.run_slot.as_ref())
            .is_some_and(|slot| slot.epoch == epoch);
        if !matched {
            return;
        }
        let Some(slot) = self.tasks.get_mut(&id).and_then(|t| t.run_slot.take()) else {
            return;
        };
        // Fold the final reported progress into the view before deciding.
        {
            let progress = slot.handles.progress.borrow().clone();
            if let Some(task) = self.tasks.get_mut(&id) {
                let view = &mut task.record.view;
                view.done = progress.done;
                if progress.total.is_some() {
                    view.total = progress.total;
                }
                if progress.pieces_done.is_some() {
                    view.pieces_done = progress.pieces_done;
                }
                if !progress.pieces.is_empty() {
                    view.pieces = progress.pieces.clone();
                }
            }
        }
        // If the engine actually produced the complete file before we processed
        // a racing Pause/Resume, settle it as Done rather than discarding the file.
        if !self.shutting_down
            && !matches!(result, RunResult::Done(_))
            && self.tasks.get(&id).is_some_and(|t| t.removing.is_none())
        {
            match self.tasks.get(&id).map(|t| t.state().clone()) {
                Some(TaskState::Paused) | Some(TaskState::Queued) => {
                    self.persist(id);
                    self.push_view(id);
                    self.dispatch();
                    return;
                }
                None => {
                    self.dispatch();
                    return;
                }
                Some(_) => {}
            }
        }
        let removing = self.tasks.get(&id).and_then(|t| t.removing);
        if let Some(delete_file) = removing {
            if let RunResult::Done(outcome) = result {
                if let Some(task) = self.tasks.get_mut(&id) {
                    let view = &mut task.record.view;
                    view.state = TaskState::Done;
                    view.done = outcome.bytes;
                    view.total = Some(outcome.bytes);
                    if let Some(name) = outcome.path.file_name().and_then(|n| n.to_str()) {
                        view.file_name = name.to_string();
                    }
                    task.finished_path = Some(outcome.path.clone());
                }
                self.persist(id);
            }
            if let Some(reply) = self.pending_removals.remove(&id) {
                self.start_cleanup(id, delete_file, reply);
            }
            return;
        }
        if self.shutting_down {
            if let RunResult::Done(outcome) = result {
                self.settle_done(id, outcome);
            }
            self.check_shutdown_finished();
            return;
        }
        match result {
            RunResult::Done(outcome) => {
                self.settle_done(id, outcome);
            }
            RunResult::Failed(error) => {
                let _ = self.fail_task(id, error);
            }
            RunResult::Panicked => {
                let error = Error::new(ErrorKind::Internal, "无法下载：下载引擎内部错误");
                let _ = self.fail_task(id, error);
            }
        }
        self.dispatch();
    }

    pub(crate) fn tick(&mut self) {
        if self.shutting_down {
            return;
        }
        self.end_waits(false);
        self.save_again();
        let now = Instant::now();
        // Forget capture dedupe entries whose window has passed.
        self.recent_captures
            .retain(|_, (_, at)| now.saturating_duration_since(*at) <= CAPTURE_DEDUPE_WINDOW);
        let ids: Vec<TaskId> = self
            .tasks
            .values()
            .filter(|t| t.run_slot.is_some())
            .map(|t| t.id)
            .collect();
        for id in ids {
            let progress = match self.tasks.get(&id).and_then(|t| t.run_slot.as_ref()) {
                Some(slot) => slot.handles.progress.borrow().clone(),
                None => continue,
            };
            let mut merging = false;
            if let Some(task) = self.tasks.get_mut(&id) {
                {
                    let view = &mut task.record.view;
                    // It also goes back, when the engine had to start over.
                    view.done = progress.done;
                    if progress.total.is_some() {
                        view.total = progress.total;
                    }
                    if progress.pieces_done.is_some() {
                        view.pieces_done = progress.pieces_done;
                    }
                    if !progress.pieces.is_empty() {
                        view.pieces = progress.pieces.clone();
                    }
                }
                let done = task.record.view.done;
                if *task.state() == TaskState::Running {
                    task.speed.push(now, done);
                    if progress.merging {
                        merging = true;
                    }
                }
            }
            if merging {
                let _ = self.apply_transition(id, Transition::Merge);
            }
            self.push_view(id);
        }
    }

    /// Where a download without a chosen folder goes.
    fn auto_dir(&self, file_name: &str, kind: TaskKind) -> std::path::PathBuf {
        let base = &self.settings.download_dir;
        if self.settings.category_folders {
            let english = self.settings.language == "en";
            base.join(Category::of(file_name, kind).folder(english))
        } else {
            base.clone()
        }
    }

    /// Names used in `dir` by other unfinished tasks (lower-cased for Windows).
    pub(crate) fn reserved_names(&self, except: TaskId, dir: &std::path::Path) -> Vec<String> {
        self.tasks
            .values()
            .filter(|t| {
                t.id != except
                    && t.record.view.dir == dir
                    && !matches!(t.record.view.state, TaskState::Done)
                    && !t.record.view.file_name.is_empty()
            })
            .map(|t| t.record.view.file_name.to_lowercase())
            .collect()
    }

    pub(crate) fn begin_shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        let _ = self.relinks.on_restart();
        self.shutdown_deadline = Some(Instant::now() + SHUTDOWN_BUDGET);
        let ids = self.order.clone();
        for id in ids {
            if let Some(slot) = self.tasks.get_mut(&id).and_then(|t| t.probe_slot.take()) {
                slot.join.abort();
            }
            let progress = self
                .tasks
                .get(&id)
                .and_then(|t| t.run_slot.as_ref())
                .map(|slot| slot.handles.progress.borrow().clone());
            let mut changed = false;
            let mut had_progress = false;
            if let Some(task) = self.tasks.get_mut(&id) {
                if let Some(progress) = progress {
                    let view = &mut task.record.view;
                    if progress.done != view.done {
                        view.done = progress.done;
                        had_progress = true;
                    }
                }
                if task.state().is_active() {
                    // Active tasks come back as queued on the next start.
                    let view = &mut task.record.view;
                    view.state = TaskState::Queued;
                    view.bytes_per_sec = 0;
                    view.eta_secs = None;
                    view.pieces.clear();
                    view.pieces_done = None;
                    changed = true;
                }
                if let Some(slot) = &task.run_slot {
                    // Engines save their checkpoint and return `Cancelled`.
                    slot.handles.cancel.cancel();
                }
            }
            if changed {
                self.force_view(id);
                self.persist(id);
            } else if had_progress {
                self.persist(id);
            }
        }
        self.check_shutdown_finished();
    }

    fn settle_done(&mut self, id: TaskId, outcome: sluice_core::Outcome) {
        let raced = if let Some(task) = self.tasks.get_mut(&id) {
            let view = &mut task.record.view;
            let finished_name = match (
                outcome.path.parent(),
                outcome.path.file_name().and_then(|n| n.to_str()),
            ) {
                (Some(parent), Some(file_name))
                    if parent == view.dir.as_path()
                        && name::safe_child(parent, file_name).is_some() =>
                {
                    Some(file_name.to_string())
                }
                _ => None,
            };
            if let Some(name) = finished_name {
                view.file_name = name;
            }
            view.done = outcome.bytes;
            view.total = Some(outcome.bytes);
            task.finished_path = Some(outcome.path.clone());
            // Files put together here have no date of their own on the server.
            if self.settings.server_date
                && view.kind == TaskKind::Http
                && task.record.request.sound.is_none()
                && let Some(date) = task
                    .record
                    .probe
                    .as_ref()
                    .and_then(|p| p.last_modified.as_deref())
            {
                crate::date::apply(&outcome.path, date);
            }
            task.speed = SpeedWindow::new();
            // Even if Pause/Shutdown raced ahead of completion, the file is complete on disk.
            if matches!(
                task.state(),
                TaskState::Paused | TaskState::Queued | TaskState::Probing
            ) {
                task.record.view.state = TaskState::Done;
                task.record.view.bytes_per_sec = 0;
                task.record.view.eta_secs = None;
                task.record.view.pieces.clear();
                task.record.view.finished_unix = Some(crate::actor::now_unix());
                true
            } else {
                false
            }
        } else {
            return;
        };
        if raced {
            self.clear_queue_preference(id);
            self.force_view(id);
            self.persist(id);
            return;
        }
        match self.apply_transition(id, Transition::Complete) {
            Ok(()) => self.persist(id),
            Err(error) => {
                let _ = self.fail_task(id, error);
            }
        }
    }

    pub(crate) fn check_shutdown_finished(&mut self) {
        if !self.shutting_down || self.shutdown_done.is_none() {
            return;
        }
        let running = self.tasks.values().any(|t| t.run_slot.is_some());
        if !running {
            self.finish_shutdown();
        }
    }

    pub(crate) fn finish_shutdown(&mut self) {
        if self.stop {
            return;
        }
        self.stop = true;
        self.save_now();
        // Anything that ignored cancellation is abandoned; its checkpoint on disk
        // is the last one it saved, so the next start resumes from there.
        for task in self.tasks.values_mut() {
            if let Some(slot) = task.probe_slot.take() {
                slot.join.abort();
            }
            if let Some(slot) = task.run_slot.take() {
                slot.handles.cancel.cancel();
                slot.handles.join.abort();
            }
        }
        if let Some(reply) = self.shutdown_done.take() {
            let _ = reply.send(());
        }
    }
}
