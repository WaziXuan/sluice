//! Actor-owned write-ahead receipts. A reservation is usable only if the
//! corresponding task document exists. Task ids are never recycled.

use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

use sluice_core::protocol::{Command, Reply};
use sluice_core::{Error, ErrorKind, RequestSpec, Result, TaskId, TaskKind, TaskState};
use sluice_store::{CorrelationDisposition, CorrelationRecord, RelinkRecord};
use tokio::time::Instant;

use super::{Actor, CorrelationEntry, MAX_CORRELATIONS, Msg};
use crate::identity::{
    CaptureRequest, Digest, DuplicateOutcome, SourceIdentity, request_fingerprint,
};

use crate::recovery::{Candidate, SessionStatus, mint_session_ref, sanitize_origin};

pub(super) struct CaptureWrite {
    key: [u8; 32],
    request: Digest,
    created_ms: u64,
    reserved: Cell<Option<TaskId>>,
}

pub(super) fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            elapsed.as_millis().try_into().unwrap_or(u64::MAX)
        })
}

fn fingerprint(req: &CaptureRequest) -> Digest {
    let kind = req
        .probe
        .as_ref()
        .map(|p| p.kind)
        .or(req.capture.kind)
        .unwrap_or(TaskKind::Http);
    let identity = SourceIdentity::from_parts(
        &req.capture.request,
        kind,
        req.capture.file_name.as_deref(),
        req.capture.size,
        req.probe.as_ref(),
        req.variant.as_deref(),
        req.track.as_deref(),
        req.playlist_digest,
    );
    request_fingerprint(&identity, req.intent)
}

impl Actor {
    pub(super) fn handle_persistent_msg(&mut self, mut msg: Msg) {
        if let Msg::RelinkDone { id, result, .. } = &mut msg
            && let Some((rev, deadline)) = self.relink_attempts.remove(id)
            && (wall_ms() >= deadline
                || !self
                    .tasks
                    .get(id)
                    .is_some_and(|task| task.rev == rev && task.removing.is_none()))
        {
            *result = Err(Error::new(
                ErrorKind::InvalidInput,
                "无法更换链接：原任务或会话已变更",
            ));
        }
        let (request, record) = match &msg {
            Msg::CaptureChecked { request, .. } => (request.as_ref(), true),
            Msg::CheckDuplicate { request, .. } => (request.as_ref(), false),
            Msg::DupDiskCheckDone { pending, .. } | Msg::CaptureLooked { pending, .. } => {
                (&pending.request, true)
            }
            _ => {
                self.handle_msg(msg);
                return;
            }
        };
        let Some(raw) = request.correlation.as_deref().filter(|key| {
            !key.is_empty() && key.len() <= 128 && !key.chars().any(char::is_control)
        }) else {
            self.handle_msg(msg);
            return;
        };
        let raw = raw.to_owned();
        let key = Digest::from_bytes(raw.as_bytes()).into_array();
        let created_ms = wall_ms();
        if !self.correlation_cache.get(&raw).is_some_and(|entry| {
            entry
                .task_id
                .is_none_or(|id| self.tasks.get(&id).is_some_and(|t| t.removing.is_none()))
        }) {
            self.correlation_cache.remove(&raw);
        }
        let stored = self
            .store
            .correlations(created_ms)
            .unwrap_or_default()
            .into_iter()
            .find(|row| {
                row.key == key
                    && self
                        .tasks
                        .get(&row.task)
                        .is_some_and(|t| t.removing.is_none())
            });
        if let Some(row) = stored {
            // The decision table reserves one slot before looking up a key.
            if self.correlation_cache.len() >= MAX_CORRELATIONS - 1
                && let Some(oldest) = self
                    .correlation_cache
                    .iter()
                    .min_by_key(|(_, e)| e.at)
                    .map(|(k, _)| k.clone())
            {
                self.correlation_cache.remove(&oldest);
            }
            self.correlation_cache.insert(
                raw.clone(),
                CorrelationEntry {
                    request_digest: Digest::from_array(row.request),
                    disposition: DuplicateOutcome::ReplayCorrelation,
                    task_id: Some(row.task),
                    reason: None,
                    at: Instant::now(),
                },
            );
        }
        if stored.is_none()
            && self
                .correlation_cache
                .get(&raw)
                .is_some_and(|entry| entry.task_id.is_some())
        {
            self.correlation_cache.remove(&raw);
        }
        if record {
            self.capture_write = Some(CaptureWrite {
                key,
                request: fingerprint(request),
                created_ms,
                reserved: Cell::new(None),
            });
        }

        self.handle_msg(msg);

        if let Some(write) = self.capture_write.take()
            && write.reserved.get().is_none()
            && stored.is_none()
            && let Some(entry) = self.correlation_cache.get(&raw)
            && entry.request_digest == write.request
            && let Some(task) = entry.task_id
            && self.tasks.contains_key(&task)
            && self
                .store
                .put_correlation(write.row(task, CorrelationDisposition::Reused))
                .is_err()
        {
            sluice_core::note("无法保存复用回执");
        }
    }

    pub(super) fn reserve_capture(&self, id: TaskId, state: &TaskState) -> Result<()> {
        if !self.tasks.contains_key(&id)
            && let Some(write) = &self.capture_write
        {
            let disposition = if *state == TaskState::AwaitingConfirm {
                CorrelationDisposition::PendingConfirm
            } else {
                CorrelationDisposition::Accepted
            };
            self.store.put_correlation(write.row(id, disposition))?;
            write.reserved.set(Some(id));
        }
        Ok(())
    }
}

impl CaptureWrite {
    fn row(&self, task: TaskId, disposition: CorrelationDisposition) -> CorrelationRecord {
        CorrelationRecord {
            key: self.key,
            request: self.request.into_array(),
            task,
            disposition,
            created_ms: self.created_ms,
        }
    }
}

pub(crate) type LocalOperation = Box<dyn FnOnce(&mut Actor) + Send>;

impl crate::Manager {
    pub(crate) async fn with_persistence<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Actor) -> T + Send + 'static,
    ) -> Result<T> {
        let (send, receive) = tokio::sync::oneshot::channel();
        self.persistence
            .send(Box::new(move |actor| {
                let _ = send.send((!actor.shutting_down).then(|| operation(actor)));
            }))
            .map_err(|_| persistence_stopped())?;
        receive.await.ok().flatten().ok_or_else(persistence_stopped)
    }
}

fn persistence_stopped() -> sluice_core::Error {
    sluice_core::Error::new(sluice_core::ErrorKind::Internal, "后台已停止")
}

fn relink_identity(task: &super::Task) -> Option<[u8; 32]> {
    if !crate::relink::can_relink(task.state()) || task.removing.is_some() {
        return None;
    }
    // Only the digest is written. The fingerprint includes the saved baseline
    // so reusing an id with a different link or validator cannot revive a wait.
    let bytes = serde_json::to_vec(&(
        &task.record.request,
        &task.record.probe,
        &task.record.variant,
        task.record.view.done,
        task.record.view.kind,
    ))
    .ok()?;
    Some(Digest::from_bytes(&bytes).into_array())
}

fn origin_hash(value: &str) -> Option<[u8; 32]> {
    sanitize_origin(value).map(|value| Digest::from_bytes(value.as_bytes()).into_array())
}

fn relink_expired(row: &RelinkRecord, now: u64) -> bool {
    row.created_ms > now || row.deadline_ms <= now
}

impl Actor {
    pub(super) fn restore_relink_sessions(&mut self) {
        let rows = match self.store.relink_sessions() {
            Ok(rows) => rows,
            Err(_) => {
                sluice_core::note("无法恢复换链会话");
                return;
            }
        };
        let now = wall_ms();
        self.relink_sessions = rows
            .iter()
            .copied()
            .filter(|row| !relink_expired(row, now))
            .map(|mut row| {
                row.restart_lost |=
                    self.tasks.get(&row.task).and_then(relink_identity) != Some(row.identity);
                row
            })
            .take(crate::recovery::MAX_SESSIONS)
            .collect();
        if self.relink_sessions != rows
            && self
                .store
                .save_relink_sessions(self.relink_sessions.clone())
                .is_err()
        {
            sluice_core::note("无法更新已恢复的换链会话");
        }
    }

    fn start_saved_relink(&mut self, id: TaskId, tab: Option<i64>) -> Result<String> {
        let task = self.tasks.get(&id).ok_or_else(|| super::not_found(id))?;
        let identity = relink_identity(task).ok_or_else(crate::relink::refused)?;
        let request = &task.record.request;
        let origin = request
            .page_url()
            .and_then(origin_hash)
            .or_else(|| origin_hash(&request.url));
        let reference = mint_session_ref();
        let now = wall_ms();
        let mut rows = self.relink_sessions.clone();
        rows.retain(|row| row.task != id && !relink_expired(row, now));
        if rows.len() >= crate::recovery::MAX_SESSIONS {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法建立换链会话：等待中的会话已满",
            ));
        }
        rows.push(RelinkRecord {
            reference: Digest::from_bytes(reference.as_bytes()).into_array(),
            task: id,
            identity,
            created_ms: now,
            deadline_ms: now.saturating_add(super::AWAIT_LINK.as_millis() as u64),
            origin,
            tab,
            restart_lost: false,
        });
        self.store.save_relink_sessions(rows.clone())?;
        self.relink_sessions = rows;
        Ok(reference)
    }

    fn relink_status(&self, row: &RelinkRecord) -> SessionStatus {
        if relink_expired(row, wall_ms()) {
            SessionStatus::Expired
        } else if row.restart_lost
            || self.tasks.get(&row.task).and_then(relink_identity) != Some(row.identity)
        {
            SessionStatus::RestartLost
        } else {
            SessionStatus::Waiting
        }
    }

    fn consume_relink_candidate(&mut self, candidate: Candidate) -> Result<TaskId> {
        let rejected = || {
            Error::new(
                ErrorKind::InvalidInput,
                "无法更换链接：候选与等待中的会话不匹配",
            )
        };
        let reference = candidate
            .session_ref
            .as_deref()
            .map(|key| Digest::from_bytes(key.as_bytes()).into_array())
            .ok_or_else(rejected)?;
        let row = self
            .relink_sessions
            .iter()
            .find(|row| row.reference == reference)
            .ok_or_else(rejected)?;
        if self.relink_status(row) != SessionStatus::Waiting
            || row.tab.is_some_and(|tab| candidate.tab_id != Some(tab))
            || row.origin.is_some_and(|origin| {
                candidate.source_site.as_deref().and_then(origin_hash) != Some(origin)
            })
        {
            return Err(rejected());
        }
        let id = row.task;
        let task = self.tasks.get(&id).ok_or_else(rejected)?;
        if task.relink_pending {
            return Err(rejected());
        }
        let proof = (task.rev, row.deadline_ms);
        let mut remaining = self.relink_sessions.clone();
        remaining.retain(|row| row.reference != reference);
        self.store.save_relink_sessions(remaining.clone())?;
        self.relink_sessions = remaining;
        self.relink_attempts.insert(id, proof);
        Ok(id)
    }
}

impl crate::Manager {
    /// Opens a persisted, explicit candidate session for a paused or failed task.
    /// Callers must obtain browser origin and tab identity from trusted metadata.
    pub async fn start_relink_session(&self, task: TaskId, tab: Option<i64>) -> Result<String> {
        self.with_persistence(move |actor| actor.start_saved_relink(task, tab))
            .await?
    }

    /// Resolves a session reference retained by its initiating client.
    pub async fn relink_session_status(&self, reference: &str) -> Result<Option<SessionStatus>> {
        let reference = Digest::from_bytes(reference.as_bytes()).into_array();
        self.with_persistence(move |actor| {
            actor
                .relink_sessions
                .iter()
                .find(|row| row.reference == reference)
                .map(|row| actor.relink_status(row))
        })
        .await
    }

    /// Consumes an explicit candidate binding before invoking the normal relink
    /// probe. A failed candidate can be retried after opening a fresh session.
    pub async fn submit_relink_candidate(
        &self,
        candidate: Candidate,
        request: RequestSpec,
    ) -> Result<Reply> {
        let receiver = self
            .with_persistence(move |actor| {
                crate::capture::checked_url(&request)?;
                let id = actor.consume_relink_candidate(candidate)?;
                let (reply, receiver) = tokio::sync::oneshot::channel();
                actor.handle_msg(Msg::Command {
                    command: Box::new(Command::Relink { id, request }),
                    reply,
                });
                Ok::<_, Error>(receiver)
            })
            .await??;
        receiver.await.map_err(|_| persistence_stopped())?
    }
}

impl crate::Manager {
    pub(crate) async fn verify_capture_receipt(
        &self,
        correlation: Option<String>,
        outcome: crate::identity::CaptureOutcome,
    ) -> crate::identity::CaptureOutcome {
        let (Some(correlation), Some(task)) = (correlation, &outcome.task) else {
            return outcome;
        };
        let key = Digest::from_bytes(correlation.as_bytes()).into_array();
        let id = task.id;
        // The actor answers the inner request before returning from its turn.
        // This operation runs after the turn has finished saving any alias.
        let saved = self
            .with_persistence(move |actor| actor.store.has_correlation_receipt(key, id))
            .await;
        if matches!(saved, Ok(Ok(true))) {
            return outcome;
        }
        crate::identity::CaptureOutcome::error(
            outcome.decision,
            Error::new(ErrorKind::Io, "无法确认已保存的接管回执"),
        )
    }
}

/// Store-backed restart markers for recovery's SessionPersist seam.
pub struct StoreSessionPersist {
    store: std::sync::Arc<sluice_store::Store>,
}

impl StoreSessionPersist {
    pub fn new(store: std::sync::Arc<sluice_store::Store>) -> Self {
        Self { store }
    }

    pub fn save(&mut self, id: TaskId, deadline_ms: u64) -> Result<()> {
        self.store.save_relink_marker(id, deadline_ms)
    }

    pub fn load(&self) -> Result<Vec<TaskId>> {
        self.store.load_relink_markers()
    }

    pub fn remove(&mut self, id: TaskId) -> Result<()> {
        self.store.remove_relink_marker(id)
    }
}

impl crate::recovery::SessionPersist for StoreSessionPersist {
    fn save(&mut self, id: TaskId, deadline_ms: u64) -> Result<()> {
        StoreSessionPersist::save(self, id, deadline_ms)
    }

    fn load(&self) -> Result<Vec<TaskId>> {
        StoreSessionPersist::load(self)
    }

    fn remove(&mut self, id: TaskId) -> Result<()> {
        StoreSessionPersist::remove(self, id)
    }
}
