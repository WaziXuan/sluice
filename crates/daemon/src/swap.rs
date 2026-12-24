//! Replaces the program files with those of another version, and puts the old ones back.
//!
//! A running program can be renamed but not overwritten, so every old file is moved aside
//! first. A note beside them says what was moved where. With it a half-done change can
//! always be taken back, also after a power cut: `sluice.exe` is changed last, so whoever
//! finds the note while still being the old version knows that the change is not complete.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// All programs of a release. The service itself comes last.
pub const PROGRAMS: [&str; 4] = [
    "sluicectl.exe",
    "sluice-host.exe",
    "sluice-window.exe",
    "sluice.exe",
];

/// Written by the install script; only a folder that has it is updated.
pub const INSTALLED: &str = "com.wazixuan.sluice.json";

const NOTE: &str = "update.json";
/// Where new files wait, below the program folder: a rename needs the same drive.
const STAGE: &str = "update";
/// A virus scanner may hold a new file for a moment.
const PATIENCE: u32 = 40;
const PAUSE: Duration = Duration::from_millis(125);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    from: String,
    to: String,
    /// Installed without asking.
    automatic: bool,
    /// Program file and the name its old version was moved to.
    moved: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    Nothing,
    /// This is the first start of a new version.
    Updated {
        automatic: bool,
    },
    /// A change that was cut short has been taken back.
    TakenBack {
        to: String,
    },
}

pub fn stage_dir(dir: &Path, version: &str) -> PathBuf {
    dir.join(STAGE).join(version)
}

fn read_note(dir: &Path) -> Option<Note> {
    let text = std::fs::read(dir.join(NOTE)).ok()?;
    let note: Note = serde_json::from_slice(&text).ok()?;
    // Only names this module gives out; the rest of the disk is none of its business.
    let ours = note
        .moved
        .iter()
        .all(|(name, old)| PROGRAMS.contains(&name.as_str()) && is_old_name(old));
    ours.then_some(note)
}

fn drop_note(dir: &Path) -> Result<()> {
    match std::fs::remove_file(dir.join(NOTE)) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `sluice.old-123.exe` and the like.
fn old_name(program: &str, stamp: u128) -> String {
    let stem = program.trim_end_matches(".exe");
    format!("{stem}.old-{stamp}.exe")
}

fn is_old_name(name: &str) -> bool {
    PROGRAMS.iter().any(|program| {
        name.strip_prefix(program.trim_end_matches(".exe"))
            .and_then(|rest| rest.strip_prefix(".old-"))
            .and_then(|rest| rest.strip_suffix(".exe"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Makes sure the staged programs are on the disk itself. Windows can lose what it still
/// holds in memory in a power cut and keep the renames of the swap, and then the new
/// `sluice.exe` would be empty and could not take anything back.
pub fn sync(stage: &Path) -> Result<()> {
    for name in PROGRAMS {
        std::fs::File::options()
            .write(true)
            .open(stage.join(name))?
            .sync_all()?;
    }
    Ok(())
}

fn stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default()
}

pub fn rename(from: &Path, to: &Path) -> Result<()> {
    for _ in 0..PATIENCE {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) => {
                std::thread::sleep(PAUSE);
            }
            done => return done,
        }
    }
    std::fs::rename(from, to)
}

/// Puts all staged files in place, or leaves everything as it was.
pub fn swap(dir: &Path, stage: &Path, from: &str, to: &str, automatic: bool) -> Result<()> {
    for name in PROGRAMS {
        if !stage.join(name).is_file() || !dir.join(name).is_file() {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("{name} is missing"),
            ));
        }
    }
    let stamp = stamp();
    let note = Note {
        from: from.into(),
        to: to.into(),
        automatic,
        moved: PROGRAMS
            .iter()
            .map(|name| (name.to_string(), old_name(name, stamp)))
            .collect(),
    };
    let text = serde_json::to_vec(&note).map_err(Error::other)?;
    let file = dir.join(NOTE);
    std::fs::write(&file, text)?;
    std::fs::File::options()
        .write(true)
        .open(&file)?
        .sync_all()?;
    for (name, old) in &note.moved {
        let place = dir.join(name);
        let moved = rename(&place, &dir.join(old)).and_then(|()| rename(&stage.join(name), &place));
        if let Err(e) = moved {
            take_back(dir)?;
            return Err(e);
        }
    }
    Ok(())
}

/// Puts the old files back. Safe to repeat, and complete only once the note is gone.
pub fn take_back(dir: &Path) -> Result<()> {
    let Some(note) = read_note(dir) else {
        return Ok(());
    };
    // The service first: from then on the version that starts is the one that goes on
    // with this if it is cut short.
    for (name, old) in note.moved.iter().rev() {
        let (place, old) = (dir.join(name), dir.join(old));
        if !old.is_file() {
            continue;
        }
        if place.is_file() {
            rename(&place, &dir.join(old_name(name, stamp())))?;
        }
        rename(&old, &place)?;
    }
    drop_note(dir)
}

/// The change is good: nothing has to be taken back any more.
pub fn accept(dir: &Path) -> Result<()> {
    drop_note(dir)
}

/// At the start of the service: what became of the last change?
pub fn settle(dir: &Path, version: &str) -> Result<Settled> {
    match read_note(dir) {
        // One that makes no sense is of no use either.
        None => drop_note(dir).map(|()| Settled::Nothing),
        Some(note) if note.to == version => Ok(Settled::Updated {
            automatic: note.automatic,
        }),
        Some(note) if note.from == version => {
            take_back(dir)?;
            Ok(Settled::TakenBack { to: note.to })
        }
        // Somebody has installed another version since.
        Some(_) => {
            drop_note(dir)?;
            Ok(Settled::Nothing)
        }
    }
}

/// Removes old versions and staged files. One that still runs is left for the next time.
pub fn clean_up(dir: &Path) {
    if dir.join(NOTE).exists() {
        return;
    }
    let _ = std::fs::remove_dir_all(dir.join(STAGE));
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if is_old_name(&entry.file_name().to_string_lossy()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn installed() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("dir");
        let stage = stage_dir(dir.path(), "2.0.0");
        fs::create_dir_all(&stage).expect("stage");
        for name in PROGRAMS {
            fs::write(dir.path().join(name), format!("old {name}")).expect("old");
            fs::write(stage.join(name), format!("new {name}")).expect("new");
        }
        (dir, stage)
    }

    fn all_are(dir: &Path, what: &str) -> bool {
        PROGRAMS.iter().all(|name| {
            fs::read_to_string(dir.join(name)).is_ok_and(|s| s == format!("{what} {name}"))
        })
    }

    #[test]
    fn a_swap_replaces_every_program_and_can_be_taken_back() {
        let (dir, stage) = installed();
        let dir = dir.path();
        swap(dir, &stage, "1.0.0", "2.0.0", true).expect("swap");
        assert!(all_are(dir, "new"));
        assert_eq!(
            settle(dir, "2.0.0").expect("settle"),
            Settled::Updated { automatic: true }
        );
        take_back(dir).expect("back");
        assert!(all_are(dir, "old"));
        assert!(!dir.join(NOTE).exists());
    }

    #[test]
    fn accepted_files_stay_and_the_old_ones_go() {
        let (dir, stage) = installed();
        let dir = dir.path();
        swap(dir, &stage, "1.0.0", "2.0.0", false).expect("swap");
        clean_up(dir);
        let left = fs::read_dir(dir).expect("read").count();
        assert!(left > PROGRAMS.len() + 1, "the old files are still needed");
        accept(dir).expect("accept");
        clean_up(dir);
        assert!(all_are(dir, "new"));
        assert_eq!(fs::read_dir(dir).expect("read").count(), PROGRAMS.len());
        take_back(dir).expect("nothing to take back");
        assert!(all_are(dir, "new"));
    }

    /// Stops the change after every single rename, as a power cut would.
    #[test]
    fn a_change_cut_short_anywhere_is_taken_back() {
        for steps in 0..PROGRAMS.len() * 2 {
            let (dir, stage) = installed();
            let dir = dir.path();
            let moved: Vec<(String, String)> = PROGRAMS
                .iter()
                .map(|name| (name.to_string(), old_name(name, 7)))
                .collect();
            let note = Note {
                from: "1.0.0".into(),
                to: "2.0.0".into(),
                automatic: true,
                moved: moved.clone(),
            };
            fs::write(dir.join(NOTE), serde_json::to_vec(&note).unwrap()).expect("note");
            for step in 0..steps {
                let (name, old) = &moved[step / 2];
                if step % 2 == 0 {
                    fs::rename(dir.join(name), dir.join(old)).expect("aside");
                } else {
                    fs::rename(stage.join(name), dir.join(name)).expect("in");
                }
            }
            assert_eq!(
                settle(dir, "1.0.0").expect("settle"),
                Settled::TakenBack { to: "2.0.0".into() },
                "after {steps} steps"
            );
            assert!(all_are(dir, "old"), "after {steps} steps");
            assert_eq!(settle(dir, "1.0.0").expect("settle"), Settled::Nothing);
        }
    }

    #[test]
    fn a_missing_file_changes_nothing() {
        let (dir, stage) = installed();
        sync(&stage).expect("all there");
        fs::remove_file(stage.join("sluice-host.exe")).expect("remove");
        assert!(sync(&stage).is_err());
        assert!(swap(dir.path(), &stage, "1.0.0", "2.0.0", false).is_err());
        assert!(all_are(dir.path(), "old"));
        assert!(!dir.path().join(NOTE).exists());
    }

    #[test]
    fn a_version_installed_by_hand_is_left_alone() {
        let (dir, stage) = installed();
        swap(dir.path(), &stage, "1.0.0", "2.0.0", false).expect("swap");
        assert_eq!(settle(dir.path(), "3.0.0").unwrap(), Settled::Nothing);
        assert!(all_are(dir.path(), "new"));
    }

    #[test]
    fn a_strange_note_moves_no_files() {
        let (dir, _) = installed();
        let dir = dir.path();
        for moved in [
            r#"[["sluice.exe","..\\other.exe"]]"#,
            r#"[["..\\x.exe","sluice.old-1.exe"]]"#,
        ] {
            let text = format!(r#"{{"from":"1.0.0","to":"2","automatic":true,"moved":{moved}}}"#);
            fs::write(dir.join(NOTE), text).expect("note");
            assert_eq!(settle(dir, "1.0.0").expect("settle"), Settled::Nothing);
            assert!(all_are(dir, "old"));
        }
        assert!(!is_old_name("sluice.exe"));
        assert!(!is_old_name("sluice.old-.exe"));
        assert!(is_old_name("sluice-host.old-12.exe"));
    }
}
