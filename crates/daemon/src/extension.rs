//! Keeps the browser extension in the program folder at the version of the programs.
//!
//! Chrome loads it from there and never updates it by itself. A release has it as one file:
//! a line of JSON with the names and sizes, then the files one after the other. The signed
//! list of the release holds its checksum. The extension reloads itself once it finds a
//! newer version in its folder.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::release::newer;
use crate::swap::rename;

pub const BUNDLE: &str = "extension.bundle";
const FOLDER: &str = "extension";
const MANIFEST: &str = "manifest.json";
const MAX_FILES: usize = 1000;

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

/// Whether there is an extension older than `own`. Where there is none, none is wanted.
pub fn outdated(dir: &Path, own: &str) -> bool {
    std::fs::read(dir.join(FOLDER).join(MANIFEST))
        .ok()
        .and_then(|text| version(&text))
        .is_some_and(|there| newer(own, &there))
}

/// Puts the old folder back when a change was cut short between its two renames.
pub fn settle(dir: &Path) -> Result<()> {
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
    rename(&place, &old)?;
    if let Err(e) = rename(&new, &place) {
        rename(&old, &place)?;
        return Err(e);
    }
    let _ = drop(&old);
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
        settle(dir.path()).expect("nothing to do");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
