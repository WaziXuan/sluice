//! Where Sluice keeps its data, and what its programs tell each other there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// `%LOCALAPPDATA%\Sluice`, replaced by `SLUICE_HOME` (see docs/DESIGN.md 7).
pub fn home_dir_from_env() -> PathBuf {
    home_dir(&|name| std::env::var_os(name))
}

pub fn home_dir(env: &dyn Fn(&str) -> Option<OsString>) -> PathBuf {
    if let Some(value) = env("SLUICE_HOME")
        && !value.to_string_lossy().trim().is_empty()
    {
        return PathBuf::from(value);
    }
    if let Some(value) = env("LOCALAPPDATA")
        && !value.to_string_lossy().trim().is_empty()
    {
        return PathBuf::from(value).join("Sluice");
    }
    if let Some(value) = env("USERPROFILE")
        && !value.to_string_lossy().trim().is_empty()
    {
        return PathBuf::from(value)
            .join("AppData")
            .join("Local")
            .join("Sluice");
    }
    std::env::temp_dir().join("Sluice")
}

/// There while Sluice was ended on purpose: by the user, an update or the installer. A
/// download in the browser then does not start it again; the user does.
fn mark(home: &Path) -> PathBuf {
    home.join("stopped")
}

pub fn set_stopped(home: &Path, yes: bool) -> std::io::Result<()> {
    if yes {
        return std::fs::write(mark(home), b"");
    }
    match std::fs::remove_file(mark(home)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn stopped(home: &Path) -> bool {
    mark(home).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_comes_and_goes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!stopped(dir.path()));
        for yes in [true, true, false, false] {
            set_stopped(dir.path(), yes).unwrap();
            assert_eq!(stopped(dir.path()), yes);
        }
    }
}
