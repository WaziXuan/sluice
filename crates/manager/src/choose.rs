//! Picking a free target name in a folder: avoids existing files, their
//! `.part` siblings, and names other unfinished tasks already hold.

use std::fs;
use std::path::Path;

use crate::name;

/// Whether `dir` already contains `candidate` or `candidate.part`.
fn on_disk(dir: &Path, candidate: &str) -> bool {
    dir.join(candidate).exists() || dir.join(format!("{candidate}.part")).exists()
}

/// Chooses a unique name. `reserved_lower` holds lower-cased names of other
/// unfinished tasks in the same folder; comparison is case-insensitive
/// because Windows treats `File.txt` and `file.txt` as the same file.
pub(crate) fn unique_name(dir: &Path, base: &str, reserved_lower: &[String]) -> String {
    name::choose_unique(base, |candidate| {
        let lower = candidate.to_lowercase();
        reserved_lower.contains(&lower) || on_disk(dir, candidate)
    })
}

/// Lists names in `dir` matching `candidate` in any case? Not needed: `exists`
/// is already case-insensitive on Windows; on other platforms the reserved
/// list covers our own tasks, which is what matters for tests.
pub(crate) fn ensure_dir(dir: &Path) -> sluice_core::Result<()> {
    fs::create_dir_all(dir).map_err(|e| {
        sluice_core::Error::new(
            sluice_core::ErrorKind::Io,
            format!("无法创建下载文件夹 {}：{e}", dir.display()),
        )
    })
}

/// A relative folder would mean one below wherever this program happens to run.
pub(crate) fn check_full_path(dir: &Path) -> sluice_core::Result<()> {
    if dir.is_absolute() {
        return Ok(());
    }
    Err(sluice_core::Error::new(
        sluice_core::ErrorKind::InvalidInput,
        format!("无法使用下载文件夹 {}：请写完整路径", dir.display()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn avoids_existing_files_and_part_files() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        let reserved: Vec<String> = Vec::new();
        assert_eq!(unique_name(path, "file.bin", &reserved), "file.bin");

        fs::write(path.join("file.bin"), b"x").unwrap();
        assert_eq!(unique_name(path, "file.bin", &reserved), "file (2).bin");

        fs::write(path.join("file (2).bin.part"), b"x").unwrap();
        assert_eq!(unique_name(path, "file.bin", &reserved), "file (3).bin");

        fs::write(path.join("file (3).bin"), b"x").unwrap();
        assert_eq!(unique_name(path, "file.bin", &reserved), "file (4).bin");
    }

    #[test]
    fn avoids_names_reserved_by_unfinished_tasks() {
        let dir = TempDir::new().unwrap();
        let reserved = vec!["report.pdf".to_string(), "report (2).pdf".to_string()];
        assert_eq!(
            unique_name(dir.path(), "Report.PDF", &reserved),
            "Report (3).PDF"
        );
    }

    #[test]
    fn ensure_dir_reports_failure() {
        let dir = TempDir::new().unwrap();
        // A file where the folder should be: creating the folder must fail cleanly.
        let file = dir.path().join("not-a-dir");
        fs::write(&file, b"x").unwrap();
        let err = ensure_dir(&file).unwrap_err();
        assert_eq!(err.kind, sluice_core::ErrorKind::Io);
        assert!(err.message.starts_with("无法"), "{}", err.message);
    }
}
