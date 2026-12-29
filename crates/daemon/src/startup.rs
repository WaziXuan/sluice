//! Starting with Windows: the same `Run` value that `install.ps1` writes.

use std::path::Path;

use sluice_core::protocol::Startup;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Task Manager and Settings note what the user switched off there.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "Sluice";

/// A copy with its own data or pipe would not be the one that starts with Windows.
pub(crate) fn set_apart() -> bool {
    ["SLUICE_HOME", "SLUICE_PIPE"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

fn command_line(exe: &Path) -> String {
    format!("\"{}\" --background", exe.display())
}

/// `run`: the command that starts with Windows; `approved`: what Task Manager noted.
fn state(run: Option<&str>, approved: Option<&[u8]>, exe: &Path) -> Startup {
    let this = exe.display().to_string().to_lowercase();
    match run {
        Some(run) if run.to_lowercase().contains(&this) => {
            // An odd first byte: switched off.
            if approved.is_some_and(|b| b.first().is_some_and(|b| b % 2 == 1)) {
                Startup::Blocked
            } else {
                Startup::On
            }
        }
        _ => Startup::Off,
    }
}

#[cfg(windows)]
mod registry {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
        RegSetKeyValueW,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn read(root: HKEY, key: &str, name: &str, kind: u32) -> Option<Vec<u8>> {
        let (key, name) = (wide(key), wide(name));
        let mut data = vec![0u8; 4096];
        let mut size = data.len() as u32;
        // SAFETY: the names end with a zero, and `size` is the size of `data`.
        let result = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut size,
            )
        };
        data.truncate(size as usize);
        (result == ERROR_SUCCESS).then_some(data)
    }

    pub fn bytes(root: HKEY, key: &str, name: &str) -> Option<Vec<u8>> {
        read(root, key, name, RRF_RT_REG_BINARY)
    }

    pub fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
        let units: Vec<u16> = read(root, key, name, RRF_RT_REG_SZ)?
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .take_while(|unit| *unit != 0)
            .collect();
        Some(String::from_utf16_lossy(&units))
    }

    fn done(result: u32) -> std::io::Result<()> {
        if result == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(result as i32))
        }
    }

    pub fn write(root: HKEY, key: &str, name: &str, text: &str) -> std::io::Result<()> {
        let (key, name, text) = (wide(key), wide(name), wide(text));
        // SAFETY: all three end with a zero, and the size is that of `text` in bytes.
        done(unsafe {
            RegSetKeyValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                text.as_ptr().cast(),
                (text.len() * 2) as u32,
            )
        })
    }

    pub fn delete(root: HKEY, key: &str, name: &str) -> std::io::Result<()> {
        let (key, name) = (wide(key), wide(name));
        // SAFETY: both names end with a zero.
        match unsafe { RegDeleteKeyValueW(root, key.as_ptr(), name.as_ptr()) } {
            ERROR_FILE_NOT_FOUND => Ok(()),
            result => done(result),
        }
    }
}

#[cfg(windows)]
fn state_in(root: windows_sys::Win32::System::Registry::HKEY, exe: &Path) -> Startup {
    let run = registry::text(root, RUN, NAME);
    let approved = registry::bytes(root, APPROVED, NAME);
    state(run.as_deref(), approved.as_deref(), exe)
}

#[cfg(windows)]
fn set_in(
    root: windows_sys::Win32::System::Registry::HKEY,
    exe: &Path,
    on: bool,
) -> std::io::Result<()> {
    if !on {
        return registry::delete(root, RUN, NAME);
    }
    registry::write(root, RUN, NAME, &command_line(exe))?;
    // Asked for by the user just now, which is newer than what Task Manager noted.
    registry::delete(root, APPROVED, NAME)
}

pub fn now(exe: &Path) -> Startup {
    #[cfg(windows)]
    if !set_apart() {
        return state_in(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, exe);
    }
    let _ = exe;
    Startup::Unavailable
}

pub fn set(exe: &Path, on: bool) -> std::io::Result<()> {
    #[cfg(windows)]
    if !set_apart() {
        return set_in(
            windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
            exe,
            on,
        );
    }
    let _ = (exe, on);
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Writes the default `(Default)` string value of `HKCU\<key>` when not running isolated.
pub(crate) fn register_hkcu_default(key: &str, value: &str) -> std::io::Result<bool> {
    #[cfg(windows)]
    if !set_apart() {
        registry::write(
            windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
            key,
            "",
            value,
        )?;
        return Ok(true);
    }
    let _ = (key, value);
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\u\AppData\Local\Programs\Sluice\sluice.exe";

    #[test]
    fn the_state_is_what_windows_will_do() {
        let exe = Path::new(EXE);
        let run = command_line(exe);
        assert_eq!(run, format!("\"{EXE}\" --background"));
        let of = |run: Option<&str>, approved: Option<&[u8]>| state(run, approved, exe);
        assert_eq!(of(None, None), Startup::Off);
        assert_eq!(of(Some(&run), None), Startup::On);
        assert_eq!(of(Some(&run.to_uppercase()), None), Startup::On);
        assert_eq!(of(Some(&run), Some(&[2, 0, 0])), Startup::On);
        assert_eq!(of(Some(&run), Some(&[6, 0, 0])), Startup::On);
        assert_eq!(of(Some(&run), Some(&[3, 0, 0])), Startup::Blocked);
        assert_eq!(of(Some(&run), Some(&[7, 0, 0])), Startup::Blocked);
        assert_eq!(of(None, Some(&[3, 0, 0])), Startup::Off);
        // Another copy starts, not this one.
        assert_eq!(of(Some(r#""D:\old\sluice.exe""#), None), Startup::Off);
    }

    /// In a registry file of its own, which nothing else on this computer sees.
    #[cfg(windows)]
    #[test]
    fn switching_writes_and_removes_the_value_and_lifts_the_block() {
        use windows_sys::Win32::System::Registry::{
            HKEY, KEY_ALL_ACCESS, REG_BINARY, RegCloseKey, RegLoadAppKeyW, RegSetKeyValueW,
        };
        let wide = |t: &str| -> Vec<u16> { t.encode_utf16().chain(Some(0)).collect() };
        let dir = tempfile::tempdir().unwrap();
        let file = wide(&dir.path().join("own.hiv").display().to_string());
        let mut root: HKEY = std::ptr::null_mut();
        // SAFETY: the name ends with a zero and `root` is a valid out pointer.
        let loaded = unsafe { RegLoadAppKeyW(file.as_ptr(), &mut root, KEY_ALL_ACCESS, 0, 0) };
        assert_eq!(loaded, 0);
        let exe = Path::new(EXE);
        assert_eq!(state_in(root, exe), Startup::Off);
        set_in(root, exe, false).unwrap();
        set_in(root, exe, true).unwrap();
        assert_eq!(state_in(root, exe), Startup::On);
        let (key, name, off) = (wide(APPROVED), wide(NAME), [3u8; 12]);
        // SAFETY: the names end with a zero, the size is that of `off`.
        let noted = unsafe {
            RegSetKeyValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                REG_BINARY,
                off.as_ptr().cast(),
                off.len() as u32,
            )
        };
        assert_eq!(noted, 0);
        assert_eq!(state_in(root, exe), Startup::Blocked);
        set_in(root, exe, true).unwrap();
        assert_eq!(state_in(root, exe), Startup::On);
        set_in(root, exe, false).unwrap();
        assert_eq!(state_in(root, exe), Startup::Off);
        // SAFETY: opened above, closed once.
        unsafe { RegCloseKey(root) };
    }
}
