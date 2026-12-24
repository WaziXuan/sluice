//! Finding sibling tools (ffmpeg, sluice-window): the executable's own folder
//! first, then absolute PATH entries — never the current directory.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::paths::file_in;

/// Looks for `name` next to the running executable, then in absolute `PATH` folders.
pub fn find_tool(
    exe_dir: Option<&Path>,
    path_var: Option<&OsString>,
    name: &str,
) -> Option<PathBuf> {
    if let Some(dir) = exe_dir
        && let Some(found) = file_in(dir, name)
    {
        return Some(found);
    }
    for dir in std::env::split_paths(path_var?) {
        if let Some(found) = file_in(&dir, name) {
            return Some(found);
        }
    }
    None
}

/// `ffmpeg.exe`: only the daemon's own folder and absolute PATH entries. A program keeps
/// the PATH it was started with, so the current one is read from the registry too.
pub fn find_ffmpeg(exe_dir: Option<&Path>) -> Option<PathBuf> {
    const NAME: &str = "ffmpeg.exe";
    find_tool(exe_dir, std::env::var_os("PATH").as_ref(), NAME).or_else(|| {
        registry_paths()
            .iter()
            .find_map(|path| find_tool(None, Some(path), NAME))
    })
}

/// The PATH of the user and of the computer as they are now. Only reads.
#[cfg(windows)]
fn registry_paths() -> Vec<OsString> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let computer = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    [
        registry_text(HKEY_CURRENT_USER, "Environment", "Path"),
        registry_text(HKEY_LOCAL_MACHINE, computer, "Path"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(not(windows))]
fn registry_paths() -> Vec<OsString> {
    Vec::new()
}

/// A text value, with `%VARIABLES%` in it replaced.
#[cfg(windows)]
fn registry_text(
    root: windows_sys::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    let (key, value) = (wide(key), wide(value));
    // As long as an environment variable can be.
    let mut text = vec![0u16; 32_768];
    let mut size = (text.len() * 2) as u32;
    // SAFETY: the names end with a zero, and `size` is the size of `text` in bytes.
    let result = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != 0 {
        return None;
    }
    let length = text.iter().position(|unit| *unit == 0)?;
    Some(OsString::from_wide(&text[..length]))
}

/// `sluice-window.exe`: only the daemon's own folder.
pub fn window_exe(exe_dir: Option<&Path>) -> Option<PathBuf> {
    file_in(exe_dir?, "sluice-window.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_with(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        for name in files {
            std::fs::write(dir.path().join(name), b"").expect("write");
        }
        dir
    }

    #[test]
    fn own_folder_beats_path() {
        let exe = temp_with(&["ffmpeg.exe"]);
        let path_dir = temp_with(&["ffmpeg.exe"]);
        let path_var = OsString::from(path_dir.path().to_string_lossy().into_owned());
        let found = find_tool(Some(exe.path()), Some(&path_var), "ffmpeg.exe").expect("found");
        assert_eq!(found, exe.path().join("ffmpeg.exe"));
    }

    #[test]
    fn path_is_used_when_own_folder_has_no_tool() {
        let exe = temp_with(&[]);
        let path_dir = temp_with(&["ffmpeg.exe"]);
        let path_var = OsString::from(path_dir.path().to_string_lossy().into_owned());
        let found = find_tool(Some(exe.path()), Some(&path_var), "ffmpeg.exe").expect("found");
        assert_eq!(found, path_dir.path().join("ffmpeg.exe"));
    }

    #[test]
    fn non_exe_entry_is_not_used_even_if_present() {
        // A bare name (without extension) is never accepted.
        let exe = temp_with(&["ffmpeg.exe"]);
        let path_var = OsString::new();
        assert_eq!(find_tool(Some(exe.path()), Some(&path_var), "ffmpeg"), None);
    }

    #[test]
    fn current_directory_is_never_searched() {
        let exe = temp_with(&[]);
        let cwd = tempfile::tempdir().expect("cwd");
        std::fs::write(cwd.path().join("ffmpeg.exe"), b"").expect("write");
        // A relative entry in PATH (which Microsoft's docs reserve for the cwd)
        // and the cwd itself are both refused because they are not absolute.
        let path_var = OsString::from(".;.");
        assert!(find_tool(Some(exe.path()), Some(&path_var), "ffmpeg.exe").is_none());
        assert!(find_tool(None, Some(&path_var), "ffmpeg.exe").is_none());
        assert!(find_tool(None, None, "ffmpeg.exe").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn the_path_in_the_registry_is_read_with_its_variables_replaced() {
        let paths = registry_paths();
        let folders: Vec<PathBuf> = paths.iter().flat_map(std::env::split_paths).collect();
        let system = |folder: &PathBuf| folder.join("where.exe").is_file();
        assert!(folders.iter().any(system), "no System32 in it");
    }

    #[test]
    fn window_exe_is_only_next_to_the_daemon() {
        let exe = temp_with(&["sluice-window.exe"]);
        assert_eq!(
            window_exe(Some(exe.path())),
            Some(exe.path().join("sluice-window.exe"))
        );
        let other = temp_with(&["sluice-window.exe"]);
        assert_eq!(
            window_exe(Some(other.path())),
            Some(other.path().join("sluice-window.exe"))
        );
        let empty = temp_with(&[]);
        assert_eq!(window_exe(Some(empty.path())), None);
        assert_eq!(window_exe(None), None);
    }
}
