//! Where the daemon keeps its data and finds its sibling programs.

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

/// Folder holding the running executable; sibling tools are looked up only here.
pub fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(Path::to_path_buf)
}

/// `dir/name` when it is an existing file. `dir` must be absolute so a lookup
/// can never fall back to the current directory.
pub fn file_in(dir: &Path, name: &str) -> Option<PathBuf> {
    if !dir.is_absolute() {
        return None;
    }
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, OsString)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn sluice_home_wins_over_localappdata() {
        let env = env_of(&[
            ("SLUICE_HOME", "/tmp/x"),
            ("LOCALAPPDATA", "C:/Users/u/AppData/Local"),
        ]);
        assert_eq!(home_dir(&env), PathBuf::from("/tmp/x"));
    }

    #[test]
    fn empty_sluice_home_is_ignored() {
        let env = env_of(&[
            ("SLUICE_HOME", "   "),
            ("LOCALAPPDATA", "C:/Users/u/AppData/Local"),
        ]);
        assert_eq!(
            home_dir(&env),
            PathBuf::from("C:/Users/u/AppData/Local").join("Sluice")
        );
    }

    #[test]
    fn falls_back_to_userprofile_then_temp() {
        let env = env_of(&[("USERPROFILE", "C:/Users/u")]);
        assert_eq!(
            home_dir(&env),
            PathBuf::from("C:/Users/u/AppData/Local/Sluice")
        );
        let empty = env_of(&[]);
        assert_eq!(home_dir(&empty), std::env::temp_dir().join("Sluice"));
    }

    #[test]
    fn relative_folders_are_never_searched() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("tool.exe"), b"x").expect("write");
        assert!(file_in(Path::new("relative-folder"), "tool.exe").is_none());
        assert!(file_in(Path::new("."), "tool.exe").is_none());
        let absolute = dir.path().canonicalize().expect("canonical");
        assert_eq!(
            file_in(&absolute, "tool.exe"),
            Some(absolute.join("tool.exe"))
        );
        assert!(file_in(&absolute, "missing.exe").is_none());
    }
}
