//! Small filesystem primitives: atomic replace, quarantine, tolerant reads.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use sluice_core::{Error, ErrorKind, Result};
use tempfile::NamedTempFile;

/// Writes `bytes` to a temp file in the same directory, flushes it to disk and
/// atomically replaces `path`. Readers see either the old file or the new one.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("无法写入文件：路径没有上级目录（{}）", path.display()),
        )
    })?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| {
        Error::new(
            ErrorKind::Io,
            format!("无法在 {} 创建临时文件：{e}", parent.display()),
        )
    })?;
    tmp.write_all(bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| {
            Error::new(
                ErrorKind::Io,
                format!("无法写入临时文件（{}）：{e}", parent.display()),
            )
        })?;
    // Concurrent Windows replacements may temporarily deny another rename.
    // Retry the already-flushed temp file without opening the live file for writes.
    for attempt in 0..=5 {
        match tmp.persist(path) {
            Ok(_) => return Ok(()),
            Err(error)
                if cfg!(windows)
                    && attempt < 5
                    && matches!(error.error.raw_os_error(), Some(5 | 32 | 33)) =>
            {
                tmp = error.file;
                std::thread::sleep(std::time::Duration::from_millis(2 << attempt));
            }
            Err(error) => {
                return Err(Error::new(
                    ErrorKind::Io,
                    format!("无法替换文件 {}：{}", path.display(), error.error),
                ));
            }
        }
    }
    Err(Error::new(ErrorKind::Io, "无法替换文件：重试次数已用完"))
}

/// Reads a file, returning `Ok(None)` when it does not exist.
pub(crate) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::new(
            ErrorKind::Io,
            format!("无法读取文件 {}：{e}", path.display()),
        )),
    }
}

/// `read_optional` that gives another program half a second to let go of the file. Access
/// is also denied for the moment in which a file is replaced.
pub(crate) fn read_patiently(path: &Path) -> Result<Option<Vec<u8>>> {
    for _ in 0..10 {
        match fs::read(path) {
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => break,
        }
    }
    read_optional(path)
}

/// Renames a damaged file to `<name>.bad`, or `<name>.bad.1`, `<name>.bad.2`...
/// when that name is taken. Never deletes anything.
pub(crate) fn quarantine(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                format!("无法处理文件：文件名无效（{}）", path.display()),
            )
        })?
        .to_owned();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));

    let mut n = 0u64;
    loop {
        let candidate_name = if n == 0 {
            format!("{name}.bad")
        } else {
            format!("{name}.bad.{n}")
        };
        let candidate = parent.join(candidate_name);
        if candidate.exists() {
            n += 1;
            continue;
        }
        match fs::rename(path, &candidate) {
            Ok(()) => {
                sluice_core::note(&format!("已损坏的文件改为 {}", candidate.display()));
                return Ok(candidate);
            }
            // Someone else created the candidate in the meantime; try the next number.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => {
                return Err(Error::new(
                    ErrorKind::Io,
                    format!("无法重命名损坏的文件 {}：{e}", path.display()),
                ));
            }
        }
    }
}
