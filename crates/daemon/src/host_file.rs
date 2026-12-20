//! Keeps the file that tells Chrome who may start `sluice-host.exe` up to date.
//!
//! The install script writes it, but an update only replaces programs. Without this, a
//! copy that updated itself would turn away an extension ID added since.

use std::io::{Error, Result};
use std::path::Path;

use serde_json::Value;

use crate::swap::INSTALLED;

const ORIGINS: &str = "allowed_origins";

/// Adds missing extension IDs. True when the file was changed. A file that is not there
/// or not from the install script is left alone.
pub fn refresh(dir: &Path) -> Result<bool> {
    let path = dir.join(INSTALLED);
    let Ok(text) = std::fs::read(&path) else {
        return Ok(false);
    };
    let Ok(mut file) = serde_json::from_slice::<Value>(&text) else {
        return Ok(false);
    };
    if file["name"] != "com.wazixuan.sluice" {
        return Ok(false);
    }
    let Some(origins) = file.get_mut(ORIGINS).and_then(Value::as_array_mut) else {
        return Ok(false);
    };
    let before = origins.len();
    for id in sluice_core::EXTENSION_IDS {
        let origin = Value::from(format!("chrome-extension://{id}/"));
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    if origins.len() == before {
        return Ok(false);
    }
    let text = serde_json::to_vec_pretty(&file).map_err(Error::other)?;
    // Chrome may read at any moment: it sees the old file or the new one.
    let fresh = dir.join(format!("{INSTALLED}.new"));
    std::fs::write(&fresh, text)?;
    std::fs::rename(&fresh, &path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(text: &str) -> (tempfile::TempDir, Result<bool>, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(INSTALLED), text).unwrap();
        let changed = refresh(dir.path());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let text = std::fs::read_to_string(dir.path().join(INSTALLED)).unwrap();
        (dir, changed, text)
    }

    #[test]
    fn an_older_file_learns_the_new_id_once() {
        let first = sluice_core::EXTENSION_IDS[0];
        let old = format!(
            r#"{{"name":"com.wazixuan.sluice","path":"C:\\a b\\sluice-host.exe","type":"stdio",
                "allowed_origins":["chrome-extension://{first}/"]}}"#
        );
        let (dir, changed, text) = with(&old);
        assert!(changed.unwrap());
        let file: Value = serde_json::from_str(&text).unwrap();
        let all = sluice_core::EXTENSION_IDS.map(|id| format!("chrome-extension://{id}/"));
        assert_eq!(file[ORIGINS], serde_json::json!(all));
        assert_eq!(file["path"], "C:\\a b\\sluice-host.exe");
        assert!(!refresh(dir.path()).unwrap());
    }

    #[test]
    fn other_files_are_left_alone() {
        for other in ["{}", "not json", r#"{"name":"x","allowed_origins":[]}"#] {
            let (_dir, changed, text) = with(other);
            assert!(!changed.unwrap());
            assert_eq!(text, other);
        }
        assert!(!refresh(tempfile::tempdir().unwrap().path()).unwrap());
    }
}
