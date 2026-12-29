//! Keeps the browser extension in the program folder at the version of the programs.
//!
//! Chrome loads it from there and never updates it by itself. A release has it as one file:
//! a line of JSON with the names and sizes, then the files one after the other. The signed
//! list of the release holds its checksum. The extension reloads itself once it finds a
//! newer version in its folder.

use std::io::{Error, ErrorKind, Read, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flate2::read::GzDecoder;
use serde::Deserialize;

use crate::release::newer;
use crate::swap::rename;

pub const BUNDLE: &str = "extension.bundle";
const FOLDER: &str = "extension";
const MANIFEST: &str = "manifest.json";
const MAX_FILES: usize = 1000;
const EMBEDDED_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/extension.bundle.gz"));
/// Serializes staging (`extension.new` / `extension.old`) and manifest reads across IPC & startup tasks.
static EXT_LOCK: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
struct Entry {
    name: String,
    size: usize,
}

fn beside(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    // The install script uses the same names.
    let place = |name: &str| dir.join(name);
    (
        place(FOLDER),
        place("extension.new"),
        place("extension.old"),
    )
}

fn version(manifest: &[u8]) -> Option<String> {
    let manifest: serde_json::Value = serde_json::from_slice(manifest).ok()?;
    Some(manifest.get("version")?.as_str()?.to_string())
}

pub fn folder(dir: &Path) -> PathBuf {
    dir.join(FOLDER)
}

/// Parent directory holding `extension/`:
/// - Installed copies always use `%LOCALAPPDATA%\Programs\Sluice`.
/// - Portable copies with an `extension/` folder beside `sluice.exe` update it in place.
/// - Standalone binaries unpack into `%LOCALAPPDATA%\Sluice` so `exe_dir` stays clean.
pub fn root_dir(home: &Path, exe_dir: Option<&Path>, program_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = program_dir {
        return dir.to_path_buf();
    }
    if let Some(dir) = exe_dir
        && current_version(dir).is_some()
    {
        return dir.to_path_buf();
    }
    home.to_path_buf()
}

/// Version of the unpacked extension in `dir/extension/manifest.json`, if present.
pub fn current_version(dir: &Path) -> Option<String> {
    let _guard = EXT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::read(dir.join(FOLDER).join(MANIFEST))
        .ok()
        .and_then(|text| version(&text))
}

/// Decompresses the extension bundle compiled into this daemon binary.
pub fn embedded_bundle() -> Result<Vec<u8>> {
    let mut out = Vec::new();
    GzDecoder::new(EMBEDDED_GZ).read_to_end(&mut out)?;
    Ok(out)
}

/// Unpacks or updates `dir/extension` from the embedded bundle for `own`.
pub fn unpack_embedded(dir: &Path, own: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    settle(dir)?;
    let bundle = embedded_bundle()?;
    replace(dir, &bundle, own)
}

/// Whether there is an extension older than `own`. Where there is none, none is wanted.
pub fn outdated(dir: &Path, own: &str) -> bool {
    current_version(dir).is_some_and(|there| newer(own, &there))
}

/// Puts the old folder back when a change was cut short between its two renames.
pub fn settle(dir: &Path) -> Result<()> {
    let _guard = EXT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (place, _, old) = beside(dir);
    if !place.exists() && old.is_dir() {
        rename(&old, &place)?;
    }
    Ok(())
}

/// Plain names only, so that no name leads out of the folder.
fn harmless(name: &str) -> bool {
    name.len() <= 200
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

fn read(bundle: &[u8]) -> Option<Vec<(String, &[u8])>> {
    let end = bundle.iter().position(|b| *b == b'\n')?;
    let (list, mut rest) = (&bundle[..end], &bundle[end + 1..]);
    let list: Vec<Entry> = serde_json::from_slice(list).ok()?;
    if list.len() > MAX_FILES {
        return None;
    }
    let mut files = Vec::new();
    for entry in list {
        if !harmless(&entry.name) || entry.size > rest.len() {
            return None;
        }
        let (data, next) = rest.split_at(entry.size);
        files.push((entry.name, data));
        rest = next;
    }
    rest.is_empty().then_some(files)
}

/// Replaces the folder with the extension of version `own`, or leaves it as it was.
pub fn replace(dir: &Path, bundle: &[u8], own: &str) -> Result<()> {
    let strange = || Error::new(ErrorKind::InvalidData, "the extension is not as expected");
    let files = read(bundle).ok_or_else(strange)?;
    let manifest = files.iter().find(|(name, _)| name == MANIFEST);
    if manifest.and_then(|(_, data)| version(data)).as_deref() != Some(own) {
        return Err(strange());
    }
    let _guard = EXT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (place, new, old) = beside(dir);
    let drop = |folder: &Path| match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    drop(&new)?;
    for (name, data) in files {
        let file = new.join(name);
        std::fs::create_dir_all(file.parent().unwrap_or(&new))?;
        std::fs::write(&file, data)?;
        std::fs::File::options()
            .write(true)
            .open(&file)?
            .sync_all()?;
    }
    drop(&old)?;
    let had_old = if place.exists() {
        rename(&place, &old)?;
        true
    } else {
        false
    };
    if let Err(e) = rename(&new, &place) {
        if had_old {
            rename(&old, &place)?;
        }
        return Err(e);
    }
    if had_old {
        let _ = drop(&old);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn bundle(files: &[(&str, &str)]) -> Vec<u8> {
        let list: Vec<_> = files
            .iter()
            .map(|(name, text)| serde_json::json!({"name": name, "size": text.len()}))
            .collect();
        let mut out = serde_json::to_vec(&list).unwrap();
        out.push(b'\n');
        for (_, text) in files {
            out.extend_from_slice(text.as_bytes());
        }
        out
    }

    fn installed() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        let place = dir.path().join(FOLDER);
        fs::create_dir(&place).expect("folder");
        fs::write(place.join(MANIFEST), r#"{"version":"1.0.0"}"#).expect("manifest");
        fs::write(place.join("gone.js"), "old").expect("file");
        dir
    }

    const NEW: (&str, &str) = (MANIFEST, r#"{"version":"1.1.0"}"#);

    #[test]
    fn the_folder_becomes_the_new_extension() {
        let dir = installed();
        let dir = dir.path();
        assert!(outdated(dir, "1.1.0"));
        assert!(!outdated(dir, "1.0.0") && !outdated(dir, "0.9.0"));
        fs::create_dir_all(dir.join("extension.new/left")).expect("left over");
        fs::create_dir_all(dir.join("extension.old")).expect("left over");
        replace(
            dir,
            &bundle(&[NEW, ("lib/a.js", "a"), ("b.js", "")]),
            "1.1.0",
        )
        .expect("replace");
        assert!(!outdated(dir, "1.1.0"));
        let place = dir.join(FOLDER);
        assert_eq!(fs::read_to_string(place.join("lib/a.js")).unwrap(), "a");
        assert_eq!(fs::read_to_string(place.join("b.js")).unwrap(), "");
        assert!(!place.join("gone.js").exists());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1, "nothing is left");
    }

    #[test]
    fn a_strange_bundle_changes_nothing() {
        let good = bundle(&[NEW, ("a.js", "a")]);
        let mut long = good.clone();
        long.push(b'x');
        let mut all = vec![
            good[..good.len() - 1].to_vec(),
            long,
            b"".to_vec(),
            b"[]\n".to_vec(),
            bundle(&[(MANIFEST, r#"{"version":"1.2.0"}"#)]),
        ];
        for name in [
            "../a", "/a", "a//b", "a/../b", "c:a", "a\\b", ".", "a.", "", "a b", "é",
        ] {
            all.push(bundle(&[NEW, (name, "x")]));
        }
        for bad in all {
            let dir = installed();
            assert!(replace(dir.path(), &bad, "1.1.0").is_err());
            assert!(outdated(dir.path(), "1.1.0"));
            assert!(dir.path().join(FOLDER).join("gone.js").exists());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn a_change_cut_short_is_taken_back() {
        let dir = installed();
        let dir = dir.path();
        fs::rename(dir.join(FOLDER), dir.join("extension.old")).expect("aside");
        settle(dir).expect("settle");
        assert!(outdated(dir, "1.1.0"));
        settle(dir).expect("nothing to do");
    }

    #[test]
    fn nobody_gets_an_extension_who_has_none() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(!outdated(dir.path(), "1.0.0"));
        assert_eq!(current_version(dir.path()), None);
        settle(dir.path()).expect("nothing to do");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn unpack_embedded_installs_fresh_and_updates_existing_cleanly() {
        let own = env!("CARGO_PKG_VERSION");
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();

        // 1. Fresh unpack into a folder that had no extension/ yet.
        unpack_embedded(root, own).expect("fresh unpack");
        assert_eq!(current_version(root).as_deref(), Some(own));
        assert!(!outdated(root, own));
        let ext = folder(root);
        assert!(ext.join("background.js").is_file());
        assert!(ext.join("popup/popup.html").is_file());
        assert!(ext.join("lib/edition.js").is_file());
        assert!(
            !ext.join("test").exists(),
            "test/ must not ship in embedded bundle"
        );
        assert!(
            !ext.join("store").exists(),
            "store/ must not ship in embedded bundle"
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(ext.join(MANIFEST)).unwrap()).unwrap();
        assert!(
            manifest.get("key").and_then(|k| k.as_str()).is_some(),
            "GitHub edition fixed key must stay intact for consistent extension ID"
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);

        // 2. Downgrade manifest + add stale file, then update in place.
        fs::write(ext.join(MANIFEST), r#"{"version":"0.0.1"}"#).unwrap();
        fs::write(ext.join("stale.js"), "obsolete").unwrap();
        assert!(outdated(root, own));

        unpack_embedded(root, own).expect("update unpack");
        assert_eq!(current_version(root).as_deref(), Some(own));
        assert!(!outdated(root, own));
        assert!(!ext.join("stale.js").exists());
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }
}
