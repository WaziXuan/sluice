//! Mark of the Web (`Zone.Identifier` alternate data stream) for finished files,
//! so Windows' own security checks still apply to what Sluice downloads.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Stream name of the zone marker on NTFS.
pub const STREAM_NAME: &str = "Zone.Identifier";

/// The only content Sluice writes. No URL, host or referrer ever goes in.
pub const CONTENT: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// `<path>:Zone.Identifier`. Built as an OS string so non-UTF-8 names survive.
pub fn stream_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(":");
    os.push(STREAM_NAME);
    PathBuf::from(os)
}

/// Called before a finished file gets its name, so that it never stands there unmarked.
/// Writes the zone stream next to `path` (which must be a regular file).
/// Best effort: a filesystem without alternate streams (exFAT, some network
/// shares) returns an error the caller logs and ignores.
pub fn mark(path: &Path) -> io::Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    // Writing the stream would otherwise count as a change of the file itself.
    let date = std::fs::metadata(path).and_then(|m| m.modified());
    let mut stream = std::fs::File::create(stream_path(path))?;
    stream.write_all(CONTENT.as_bytes())?;
    stream.sync_all()?;
    if let Ok(date) = date {
        let _ = stream.set_modified(date);
    }
    Ok(())
}

/// Reads the zone stream back; `None` when it is not there.
pub fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(stream_path(path)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_path_appends_the_stream_name() {
        let p = stream_path(Path::new(r"C:\dir\file.bin"));
        assert_eq!(p, PathBuf::from(r"C:\dir\file.bin:Zone.Identifier"));
    }

    #[test]
    fn content_is_exactly_zone_transfer_zone_three() {
        assert_eq!(CONTENT, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert!(!CONTENT.contains("://"));
        assert!(!CONTENT.contains('?'));
    }

    #[test]
    fn mark_writes_the_stream_and_leaves_the_file_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("report.pdf");
        std::fs::write(&file, b"payload").expect("write");
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_445_412_480);
        let open = std::fs::File::options().write(true).open(&file);
        open.expect("open").set_modified(old).expect("date");
        mark(&file).expect("mark");
        assert_eq!(read(&file).as_deref(), Some(CONTENT));
        let meta = std::fs::metadata(&file).expect("meta");
        assert_eq!(meta.modified().expect("date"), old);
        assert_eq!(std::fs::read(&file).expect("read"), b"payload");
    }

    #[test]
    fn mark_ignores_missing_files_and_directories() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(mark(&dir.path().join("missing.bin")).is_ok());
        assert!(mark(dir.path()).is_ok());
        assert!(read(dir.path()).is_none());
    }
}
