//! Filesystem cleanup for `Remove`: runs on a blocking thread so the actor
//! never waits on disk, and only touches paths this task is allowed to delete.

use std::fs;
use std::path::{Path, PathBuf};

use sluice_core::{Error, ErrorKind, Result, TaskId, TaskRecord, TaskState};
use sluice_store::Store;

use crate::name;

/// Paths a task owns. Built from the stored view; anything that is not a
/// plain child of the task's folder is dropped rather than deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanupPlan {
    pub id: TaskId,
    /// `<dir>/<file_name>.part` (a file for HTTP, a folder for HLS).
    pub part: Option<PathBuf>,
    /// The finished file, only when `delete_file` was set and the task is done.
    pub finished: Option<PathBuf>,
    /// True when the task has persisted or in-memory ownership of its `.part` file.
    pub has_file_ownership: bool,
}

impl CleanupPlan {
    pub(crate) fn for_task(
        id: TaskId,
        record: &TaskRecord,
        result_path: Option<&Path>,
        delete_file: bool,
        has_checkpoint: bool,
    ) -> Self {
        let dir = record.view.dir.as_path();
        let has_file_ownership = has_checkpoint || record.view.done > 0;
        let part = if matches!(record.view.state, TaskState::Done)
            || record.view.file_name.trim().is_empty()
        {
            None
        } else {
            name::part_path(dir, &record.view.file_name)
        };
        let finished = if delete_file && matches!(record.view.state, TaskState::Done) {
            let candidate = result_path
                .map(Path::to_path_buf)
                .or_else(|| name::safe_child(dir, &record.view.file_name));
            candidate.filter(|path| owns(dir, path))
        } else {
            None
        };
        Self {
            id,
            part,
            finished,
            has_file_ownership,
        }
    }
}

/// True when `path` is a direct child of `dir` with a plain file name.
fn owns(dir: &Path, path: &Path) -> bool {
    if path.parent() != Some(dir) {
        return false;
    }
    match path.file_name().and_then(|n| n.to_str()) {
        Some(file_name) => name::safe_child(dir, file_name).as_deref() == Some(path),
        None => false,
    }
}

/// Deletes the planned paths, then the task file. Stops at the first error.
pub(crate) fn run(store: &Store, plan: &CleanupPlan) -> Result<()> {
    if let Some(part) = &plan.part {
        remove_owned_part(part, plan.id, plan.has_file_ownership)?;
    }
    if let Some(finished) = &plan.finished {
        remove_file(finished)?;
    }
    store.remove_task(plan.id)
}

/// Removes a `.part` file or HLS `.part\` directory only when this task owns it.
/// Foreign files or directories created after name selection are left untouched.
fn remove_owned_part(path: &Path, id: TaskId, has_file_ownership: bool) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_error(path, &e)),
    };
    let result = if meta.is_dir() {
        let owner_file = path.join(".sluice-owner");
        let owner = fs::read_to_string(&owner_file).ok();
        if owner.as_deref().map(str::trim) != Some(id.0.to_string().as_str()) {
            return Ok(());
        }
        fs::remove_dir_all(path)
    } else {
        if !has_file_ownership {
            return Ok(());
        }
        fs::remove_file(path)
    };
    match result {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(path, &e)),
    }
}

/// Removes a single finished file; never recurses into a directory.
fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(path, &e)),
    }
}

fn io_error(path: &Path, e: &std::io::Error) -> Error {
    Error::new(ErrorKind::Io, format!("无法删除 {}：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::{RequestSpec, TaskView};
    use std::path::PathBuf;

    fn record(dir: &Path, name: &str, state: TaskState) -> TaskRecord {
        TaskRecord {
            view: TaskView {
                id: TaskId(1),
                kind: sluice_core::TaskKind::Http,
                url: "https://x.test/f".into(),
                dir: dir.to_path_buf(),
                file_name: name.into(),
                state,
                total: None,
                done: 0,
                pieces_done: None,
                bytes_per_sec: 0,
                eta_secs: None,
                connections: 1,
                speed_limit: 0,
                resumable: false,
                pieces: Vec::new(),
                variants: Vec::new(),
                created_unix: 0,
                finished_unix: None,
                retry: None,
            },
            request: RequestSpec::new("https://x.test/f"),
            probe: None,
            variant: None,
            checkpoint: None,
            wish: Default::default(),
        }
    }

    #[test]
    fn plan_only_owns_plain_children() {
        let dir = Path::new("C:/downloads");
        let rec = record(dir, "file.bin", TaskState::Done);

        // Done tasks never blindly delete a same-named `.part` they may not own.
        let plan = CleanupPlan::for_task(TaskId(1), &rec, None, true, true);
        assert_eq!(plan.part, None);
        assert_eq!(plan.finished, Some(PathBuf::from("C:/downloads/file.bin")));

        // delete_file=false keeps the finished file.
        let plan = CleanupPlan::for_task(TaskId(1), &rec, None, false, true);
        assert_eq!(plan.part, None);
        assert_eq!(plan.finished, None);

        // Unfinished tasks clean their own `.part` but never touch the target path.
        let paused = record(dir, "file.bin", TaskState::Paused);
        let plan = CleanupPlan::for_task(TaskId(1), &paused, None, true, true);
        assert_eq!(plan.part, Some(PathBuf::from("C:/downloads/file.bin.part")));
        assert!(plan.has_file_ownership);
        assert_eq!(plan.finished, None);

        // Without ownership marker or progress, HTTP `.part` files are left alone.
        let plan = CleanupPlan::for_task(TaskId(1), &paused, None, true, false);
        assert!(!plan.has_file_ownership);

        // Empty file names must never produce a bare `.part` cleanup path.
        let unnamed = record(dir, "", TaskState::Queued);
        let plan = CleanupPlan::for_task(TaskId(1), &unnamed, None, true, false);
        assert_eq!(plan.part, None);
        assert_eq!(plan.finished, None);

        // A tampered file name yields no path at all.
        let evil = record(dir, "../victim.txt", TaskState::Done);
        let plan = CleanupPlan::for_task(TaskId(1), &evil, None, true, false);
        assert_eq!(plan.part, None);
        assert_eq!(plan.finished, None);

        // A result path outside the folder is refused.
        let outside = Path::new("C:/other/file.bin");
        let plan = CleanupPlan::for_task(TaskId(1), &rec, Some(outside), true, false);
        assert_eq!(plan.finished, None);

        // A result path inside the folder is used (HLS may end as .ts).
        let inner = Path::new("C:/downloads/file.ts");
        let plan = CleanupPlan::for_task(TaskId(1), &rec, Some(inner), true, false);
        assert_eq!(plan.finished, Some(PathBuf::from("C:/downloads/file.ts")));
    }
}
