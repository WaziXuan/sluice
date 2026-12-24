//! Optional indexes kept outside the legacy task list.

use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind as IoKind, Read};
use std::path::Path;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sluice_core::{Error, ErrorKind, Result, TaskId};

use crate::{Store, atomic, lock};

const CORRELATIONS: &str = "correlations.json";
const BATCH: &str = "batch-ledger.json";
const RELINK: &str = "relink-sessions.json";
const RELINK_MARKERS: &str = "relink-markers.json";
const MAX_INDEX_BYTES: usize = 4 * 1024 * 1024;
pub const CORRELATION_TTL_MS: u64 = 600_000;
pub const MAX_STORED_CORRELATIONS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrelationRecord {
    pub key: [u8; 32],
    pub request: [u8; 32],
    pub task: TaskId,
    pub disposition: CorrelationDisposition,
    pub created_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrelationDisposition {
    Accepted,
    PendingConfirm,
    Reused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchRowRecord {
    pub batch: [u8; 16],
    pub row: u32,
    pub outcome: BatchRowOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchRowOutcome {
    Created(TaskId),
    Reused(TaskId),
    Skipped,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelinkRecord {
    pub reference: [u8; 32],
    pub task: TaskId,
    pub identity: [u8; 32],
    pub created_ms: u64,
    pub deadline_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart_lost: bool,
}

#[derive(Serialize, Deserialize)]
struct RelinkMarker {
    task: TaskId,
    deadline_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct Index<T> {
    version: u64,
    rows: Vec<T>,
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<Vec<T>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == IoKind::NotFound => return Ok(Some(Vec::new())),
        Err(_) => return Err(Error::new(ErrorKind::Io, "无法打开辅助索引")),
    };
    let mut bytes = Vec::new();
    file.take(MAX_INDEX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::new(ErrorKind::Io, "无法读取辅助索引"))?;
    if bytes.len() > MAX_INDEX_BYTES {
        sluice_core::note("sluice-store: 辅助索引过大，已忽略索引内容");
        return Ok(None);
    }
    match serde_json::from_slice::<Index<T>>(&bytes) {
        Ok(Index { version: 1, rows }) => Ok(Some(rows)),
        _ => {
            // Avoid formatting deserialization errors: they can quote bad input.
            sluice_core::note("sluice-store: 无法读取辅助索引，已忽略索引内容");
            Ok(None)
        }
    }
}

fn write<T: Serialize>(path: &Path, rows: Vec<T>) -> Result<()> {
    let bytes = serde_json::to_vec(&Index { version: 1, rows })
        .map_err(|_| Error::new(ErrorKind::Internal, "无法编码辅助索引"))?;
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(Error::new(
            ErrorKind::Io,
            "无法保存辅助索引：已达到容量上限",
        ));
    }
    atomic::write_atomic(path, &bytes)
}

impl Store {
    fn prune_index(
        &self,
        rows: &mut Vec<CorrelationRecord>,
        now: u64,
        incoming: Option<[u8; 32]>,
    ) -> Result<()> {
        // Queued includes recovered in-flight tasks after a daemon restart.
        let mut live = HashMap::new();
        let mut protected = |id| {
            *live.entry(id).or_insert_with(|| {
                let Ok(Some(bytes)) = atomic::read_optional(&self.task_path(id)) else {
                    return false;
                };
                matches!(crate::doc::classify(&bytes), crate::doc::Doc::Current(doc)
                if matches!(doc.pointer("/view/state").and_then(serde_json::Value::as_str),
                    Some("queued" | "probing" | "running" | "merging")))
            })
        };
        rows.retain(|row| {
            now.saturating_sub(row.created_ms) < CORRELATION_TTL_MS || protected(row.task)
        });
        rows.sort_unstable_by_key(|row| (row.created_ms, row.key));
        let mut overflow = rows.len().saturating_sub(MAX_STORED_CORRELATIONS);
        if overflow > 0 {
            rows.retain(|row| {
                if overflow > 0 && incoming != Some(row.key) && !protected(row.task) {
                    overflow -= 1;
                    false
                } else {
                    true
                }
            });
        }
        if overflow > 0 && incoming.is_some() {
            return Err(Error::new(ErrorKind::Io, "无法保存接管回执：关联索引已满"));
        }
        Ok(())
    }

    pub fn correlations(&self, now: u64) -> Result<Vec<CorrelationRecord>> {
        let _guard = lock(&self.index_lock);
        let path = self.root.join(CORRELATIONS);
        let mut rows = read(&path)?.unwrap_or_default();
        let previous = rows.len();
        self.prune_index(&mut rows, now, None)?;
        // Persist expiration when first observed. A rollback must not revive it.
        if rows.len() != previous {
            write(&path, rows.clone())?;
        }
        Ok(rows)
    }

    /// Confirms that an actor receipt has reached disk, even when its task
    /// completed between the correlation lookup and receipt acknowledgment.
    pub fn has_correlation_receipt(&self, key: [u8; 32], task: TaskId) -> Result<bool> {
        let _guard = lock(&self.index_lock);
        Ok(read::<CorrelationRecord>(&self.root.join(CORRELATIONS))?
            .is_some_and(|rows| rows.iter().any(|row| row.key == key && row.task == task)))
    }

    pub fn put_correlation(&self, row: CorrelationRecord) -> Result<()> {
        let _guard = lock(&self.index_lock);
        let path = self.root.join(CORRELATIONS);
        let mut rows: Vec<CorrelationRecord> = read(&path)?.unwrap_or_default();
        rows.retain(|prior| prior.key != row.key);
        rows.push(row);
        self.prune_index(&mut rows, row.created_ms, Some(row.key))?;
        write(&path, rows)
    }

    pub fn prune_correlations(&self, now: u64, task_exists: impl Fn(TaskId) -> bool) -> Result<()> {
        let _guard = lock(&self.index_lock);
        let path = self.root.join(CORRELATIONS);
        if let Some(mut rows) = read::<CorrelationRecord>(&path)? {
            let previous = rows.len();
            rows.retain(|row| task_exists(row.task));
            self.prune_index(&mut rows, now, None)?;
            if previous != rows.len() {
                write(&path, rows)?;
            }
        }
        Ok(())
    }

    pub fn initialize_batch_rows(&self, legacy_tasks_exist: bool) -> Result<()> {
        let _guard = lock(&self.index_lock);
        let path = self.root.join(BATCH);
        if atomic::read_optional(&path)?.is_none() {
            // Row zero is reserved. An upgrade cannot infer which legacy rows
            // produced the existing tasks, so unknown batch ids are fenced.
            let rows: Vec<BatchRowRecord> = legacy_tasks_exist
                .then_some(BatchRowRecord {
                    batch: [0; 16],
                    row: 0,
                    outcome: BatchRowOutcome::Unavailable,
                })
                .into_iter()
                .collect();
            write(&path, rows)?;
        }
        Ok(())
    }

    /// A damaged ledger cannot answer whether an old row was submitted.
    pub fn batch_rows(&self) -> Result<Option<Vec<BatchRowRecord>>> {
        let _guard = lock(&self.index_lock);
        read(&self.root.join(BATCH))
    }

    pub fn put_batch_row(&self, row: BatchRowRecord) -> Result<()> {
        let _guard = lock(&self.index_lock);
        let path = self.root.join(BATCH);
        let mut rows: Vec<BatchRowRecord> = read(&path)?
            .ok_or_else(|| Error::new(ErrorKind::Io, "无法更新批次：提交索引不可用"))?;
        rows.retain(|prior| prior.batch != row.batch || prior.row != row.row);
        rows.push(row);
        write(&path, rows)
    }

    pub fn relink_sessions(&self) -> Result<Vec<RelinkRecord>> {
        let _guard = lock(&self.index_lock);
        Ok(read(&self.root.join(RELINK))?.unwrap_or_default())
    }

    pub fn save_relink_sessions(&self, rows: Vec<RelinkRecord>) -> Result<()> {
        let _guard = lock(&self.index_lock);
        write(&self.root.join(RELINK), rows)
    }
}

impl Store {
    pub fn save_relink_marker(&self, task: TaskId, deadline_ms: u64) -> Result<()> {
        self.update_relink_markers(task, Some(deadline_ms))
    }

    pub fn load_relink_markers(&self) -> Result<Vec<TaskId>> {
        let _guard = lock(&self.index_lock);
        Ok(read::<RelinkMarker>(&self.root.join(RELINK_MARKERS))?
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.task)
            .collect())
    }

    pub fn remove_relink_marker(&self, task: TaskId) -> Result<()> {
        self.update_relink_markers(task, None)
    }

    fn update_relink_markers(&self, task: TaskId, deadline_ms: Option<u64>) -> Result<()> {
        let _guard = lock(&self.index_lock);
        let path = self.root.join(RELINK_MARKERS);
        let mut rows: Vec<RelinkMarker> = read(&path)?.unwrap_or_default();
        rows.retain(|row| row.task != task);
        rows.extend(deadline_ms.map(|deadline_ms| RelinkMarker { task, deadline_ms }));
        write(&path, rows)
    }
}
