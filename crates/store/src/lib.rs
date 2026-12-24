//! Tasks and settings on disk. One JSON file per task, replaced atomically.

mod atomic;
mod doc;
mod dpapi;
mod indexes;
mod settings;
mod tasks;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use sluice_core::{CheckpointSink, Error, ErrorKind, Result, Settings, TaskId, TaskRecord, note};

pub use indexes::*;

use crate::doc::Doc;
use crate::tasks::{ExistingState, Loaded};

type TaskLock = Arc<Mutex<()>>;

pub struct Store {
    root: PathBuf,
    /// Next id to hand out; persisted in `next-id` on every allocation.
    next_id: Mutex<u64>,
    /// One lock per task id so `save` and `save_task` never interleave on the
    /// same file. Checkpoint and task saves may carry different fields, and a
    /// read-modify-write under this lock keeps both.
    locks: Mutex<HashMap<TaskId, TaskLock>>,
    settings_lock: Mutex<()>,
    index_lock: Mutex<()>,
}

/// Encrypts something for this Windows user, as text.
pub fn seal(plain: &[u8]) -> Result<String> {
    dpapi::protect(plain)
}

/// Reads what `seal` made.
pub fn unseal(sealed: &str) -> Result<Vec<u8>> {
    dpapi::unprotect(sealed)
}

impl Store {
    /// Creates the folders if missing. Never deletes a file it cannot read.
    pub fn open(root: PathBuf) -> Result<Self> {
        let tasks_dir = root.join("tasks");
        for dir in [&root, &tasks_dir, &root.join("logs")] {
            fs::create_dir_all(dir).map_err(|e| {
                Error::new(
                    ErrorKind::Io,
                    format!("无法创建存储目录 {}：{e}", dir.display()),
                )
            })?;
        }

        let counter = read_counter(&root.join("next-id"));
        let max_existing = highest_task_id(&tasks_dir)?;
        let from_existing = max_existing.map_or(1, |id| id.saturating_add(1)).max(1);
        let next = counter.unwrap_or(1).max(from_existing);
        let store = Self {
            root,
            next_id: Mutex::new(next),
            locks: Mutex::new(HashMap::new()),
            settings_lock: Mutex::new(()),
            index_lock: Mutex::new(()),
        };
        // A full or read-only drive must not keep the program from starting.
        if counter != Some(next) {
            store.persist_counter(next)?;
        }
        Ok(store)
    }

    /// Unused id, never handed out twice, also across restarts.
    pub fn next_id(&self) -> Result<TaskId> {
        let mut next = lock(&self.next_id);
        let id = *next;
        let after = id
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::Internal, "无法分配任务编号：编号已用尽"))?;
        self.persist_counter(after)?;
        *next = after;
        Ok(TaskId(id))
    }

    /// Damaged files are renamed to `.bad` and skipped. One that cannot be read stays as
    /// it is and is only left out until the next start.
    pub fn load_tasks(&self) -> Result<Vec<TaskRecord>> {
        let tasks_dir = self.root.join("tasks");
        let mut records = Vec::new();
        let mut skipped = 0;
        for (id, path) in task_files(&tasks_dir)? {
            // When something holds the whole folder, waiting for each file takes too long.
            let read = if skipped < 4 {
                atomic::read_patiently(&path)
            } else {
                atomic::read_optional(&path)
            };
            let bytes = match read {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(error) => {
                    skipped += 1;
                    note(&format!("task {id} is left out: {}", error.message));
                    continue;
                }
            };
            match tasks::decode(&bytes) {
                Loaded::Task(record) => {
                    let task_lock = self.task_lock(id);
                    let _guard = lock(&task_lock);
                    records.push(*record);
                }
                Loaded::Future(version) => doc::report_future(&path, version),
                Loaded::Damaged => {
                    let task_lock = self.task_lock(id);
                    let _guard = lock(&task_lock);
                    if let Err(error) = atomic::quarantine(&path) {
                        note(&format!("task {id} is left out: {}", error.message));
                    }
                }
            }
        }
        records.sort_by_key(|r| r.view.id);
        Ok(records)
    }

    /// Keeps the stored checkpoint when `record.checkpoint` is None.
    pub fn save_task(&self, record: &TaskRecord) -> Result<()> {
        self.save_task_with_priority(record, None)
    }

    /// Queue metadata is optional in the version-one task document.
    /// None keeps the existing tier, Some(false) removes it.
    pub fn save_task_with_priority(
        &self,
        record: &TaskRecord,
        priority: Option<bool>,
    ) -> Result<()> {
        let id = record.view.id;
        let task_lock = self.task_lock(id);
        let _guard = lock(&task_lock);
        let path = self.task_path(id);

        match tasks::existing_state(&path)? {
            ExistingState::Future(version) => {
                return Err(tasks::future_error(&path, version));
            }
            ExistingState::Damaged => {
                // Move the unreadable file aside instead of silently overwriting it.
                atomic::quarantine(&path)?;
            }
            ExistingState::Missing | ExistingState::Current => {}
        }

        let mut stored = record.clone();
        if stored.checkpoint.is_none() {
            stored.checkpoint = tasks::stored_checkpoint(&path)?;
        }
        let priority = priority.unwrap_or_else(|| tasks::stored_priority(&path));
        let bytes = tasks::encode(&stored, priority)?;
        atomic::write_atomic(&path, &bytes)?;

        if id.0 >= *lock(&self.next_id) {
            self.reserve_id_above(id.0)?;
        }
        Ok(())
    }

    pub fn queue_priority(&self, id: TaskId) -> bool {
        let task_lock = self.task_lock(id);
        let _guard = lock(&task_lock);
        tasks::stored_priority(&self.task_path(id))
    }

    pub fn remove_task(&self, id: TaskId) -> Result<()> {
        let task_lock = self.task_lock(id);
        let _guard = lock(&task_lock);
        let path = self.task_path(id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::new(
                ErrorKind::Io,
                format!("无法删除任务文件 {}：{e}", path.display()),
            )),
        }
    }

    pub fn load_settings(&self) -> Result<Settings> {
        let _guard = lock(&self.settings_lock);
        settings::load(&self.root.join("settings.json"))
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let _guard = lock(&self.settings_lock);
        settings::save(&self.root.join("settings.json"), settings)
    }

    fn task_path(&self, id: TaskId) -> PathBuf {
        self.root.join("tasks").join(format!("{id}.json"))
    }

    fn task_lock(&self, id: TaskId) -> Arc<Mutex<()>> {
        let mut locks = lock(&self.locks);
        Arc::clone(locks.entry(id).or_insert_with(|| Arc::new(Mutex::new(()))))
    }
}

impl CheckpointSink for Store {
    fn save(&self, id: TaskId, data: serde_json::Value) -> Result<()> {
        let task_lock = self.task_lock(id);
        let _guard = lock(&task_lock);
        let path = self.task_path(id);
        let Some(bytes) = atomic::read_optional(&path)? else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("无法保存检查点：找不到任务 {id}"),
            ));
        };
        match doc::classify(&bytes) {
            Doc::Future(version) => Err(tasks::future_error(&path, version)),
            Doc::Damaged => Err(Error::new(
                ErrorKind::Internal,
                format!("无法保存检查点：任务文件已损坏（{}）", path.display()),
            )),
            Doc::Current(_) => {
                let updated = tasks::with_checkpoint(&bytes, &data)?;
                atomic::write_atomic(&path, &updated)
            }
        }
    }
}

impl Store {
    fn persist_counter(&self, value: u64) -> Result<()> {
        atomic::write_atomic(&self.root.join("next-id"), value.to_string().as_bytes())
    }

    fn reserve_id_above(&self, id: u64) -> Result<()> {
        let mut next = lock(&self.next_id);
        let wanted = id.saturating_add(1);
        if wanted > *next {
            self.persist_counter(wanted)?;
            *next = wanted;
        }
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_counter(path: &Path) -> Option<u64> {
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    text.trim().parse::<u64>().ok()
}

/// Lists `<digits>.json` files with their numeric ids, sorted by id.
fn task_files(tasks_dir: &Path) -> Result<Vec<(TaskId, PathBuf)>> {
    let entries = match fs::read_dir(tasks_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(Error::new(
                ErrorKind::Io,
                format!("无法读取任务目录 {}：{e}", tasks_dir.display()),
            ));
        }
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            Error::new(
                ErrorKind::Io,
                format!("无法读取任务目录 {}：{e}", tasks_dir.display()),
            )
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(id) = stem.parse::<u64>() else {
            continue;
        };
        files.push((TaskId(id), path));
    }
    files.sort_by_key(|(id, _)| *id);
    Ok(files)
}

fn highest_task_id(tasks_dir: &Path) -> Result<Option<u64>> {
    Ok(task_files(tasks_dir)?.last().map(|(id, _)| id.0))
}
