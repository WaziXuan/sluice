//! Target file names. Everything here is a pure function over untrusted text,
//! except [`safe_child`] which only validates a path shape.
//! Rules: docs/DESIGN.md section 3 item 6.

use sluice_core::{Category, TaskKind, names::without_tricks};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Longest file name we produce, counted in UTF-16 units like NTFS does.
/// Leaves room for ` (99)` and `.part` inside the 255-unit limit.
const MAX_NAME_UNITS: usize = 180;
const MAX_EXT_UNITS: usize = 20;
const FALLBACK_NAME: &str = "download";

const RESERVED: [&str; 30] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{00B9}",
    "COM\u{00B2}",
    "COM\u{00B3}",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{00B9}",
    "LPT\u{00B2}",
    "LPT\u{00B3}",
];

/// Cleans an untrusted name into one safe path component.
pub(crate) fn clean_file_name(input: &str) -> String {
    // Keep only the last segment so path prefixes and drive letters disappear.
    let segment = input.rsplit(['/', '\\']).next().unwrap_or("");
    let mut cleaned = String::with_capacity(segment.len());
    for ch in without_tricks(segment).chars() {
        match ch {
            ch if ch.is_control() => {}
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => cleaned.push('_'),
            ch => cleaned.push(ch),
        }
    }
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace());
    let mut name = trimmed.trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() {
        return FALLBACK_NAME.to_string();
    }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    if is_reserved(stem) {
        name = format!("_{name}");
    }
    limit_length(&name)
}

fn is_reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    RESERVED.iter().any(|r| *r == upper)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn truncate_utf16(text: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let units = ch.len_utf16();
        if used + units > max_units {
            break;
        }
        used += units;
        out.push(ch);
    }
    out
}

fn limit_length(name: &str) -> String {
    if utf16_len(name) <= MAX_NAME_UNITS {
        return name.to_string();
    }
    let (stem, ext) = split_extension(name);
    let ext = truncate_utf16(ext, MAX_EXT_UNITS);
    let ext = ext.trim_end_matches(['.', ' ']);
    let ext_units = if ext.is_empty() {
        0
    } else {
        utf16_len(ext) + 1
    };
    let budget = MAX_NAME_UNITS.saturating_sub(ext_units);
    let stem = truncate_utf16(stem, budget);
    let stem = stem.trim_end_matches([' ', '.']);
    let stem = if stem.is_empty() { FALLBACK_NAME } else { stem };
    if ext.is_empty() {
        stem.to_string()
    } else {
        format!("{stem}.{ext}")
    }
}

/// Splits "name.ext" into ("name", "ext"); no dot or a leading dot means no extension.
pub(crate) fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(idx) if idx > 0 && idx + 1 < name.len() => (&name[..idx], &name[idx + 1..]),
        _ => (name, ""),
    }
}

/// Lower-case extension without the dot, or `None`.
pub(crate) fn extension_of(name: &str) -> Option<String> {
    let cleaned = clean_file_name(name);
    let (_, ext) = split_extension(&cleaned);
    if ext.is_empty() {
        None
    } else {
        Some(ext.to_ascii_lowercase())
    }
}

/// Adds the probe's extension when the name has none; an existing extension wins.
/// In a page title only a well-known one counts.
pub(crate) fn with_probe_extension(base: &str, is_title: bool, probe_name: &str) -> String {
    let (_, base_ext) = split_extension(base);
    let has_extension = if is_title {
        Category::of(base, TaskKind::Http) != Category::Other
    } else {
        // "Lesson 1.5" and "v2.0 final" have a dot, but no extension.
        base_ext.bytes().all(|b| b.is_ascii_alphanumeric())
            && base_ext.bytes().any(|b| b.is_ascii_alphabetic())
    };
    if has_extension {
        return base.to_string();
    }
    let probe_cleaned = clean_file_name(probe_name);
    let (_, probe_ext) = split_extension(&probe_cleaned);
    if probe_ext.is_empty() || probe_ext.eq_ignore_ascii_case(base_ext) {
        return base.to_string();
    }
    let combined = format!("{base}.{probe_ext}");
    limit_length(&combined)
}

/// Name before checking for collisions: user name, else probe name, else URL, plus probe extension.
pub(crate) fn suggested_name(
    requested: Option<&str>,
    is_title: bool,
    probe_name: &str,
    url: &str,
) -> String {
    let requested = requested.filter(|r| !r.trim().is_empty());
    let base = if let Some(req) = requested {
        clean_file_name(req)
    } else if !probe_name.trim().is_empty() {
        clean_file_name(probe_name)
    } else {
        clean_file_name(&url_basename(url))
    };
    with_probe_extension(&base, is_title && requested.is_some(), probe_name)
}

/// The usual ending for sound; the engine gives the file another one when it has to.
pub(crate) fn sound_name(name: &str) -> String {
    let sounds = ["m4a", "mp3", "aac", "ogg", "opus", "flac", "wav", "mka"];
    match split_extension(name) {
        (_, ext) if sounds.contains(&ext.to_ascii_lowercase().as_str()) => name.to_string(),
        (stem, _) => format!("{stem}.m4a"),
    }
}

/// Last path segment of a URL without query or fragment; never decoded.
pub(crate) fn url_basename(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or("");
    let after_scheme = match without_query.find("://") {
        Some(idx) => &without_query[idx + 3..],
        None => without_query,
    };
    let path = match after_scheme.find('/') {
        Some(idx) => &after_scheme[idx..],
        None => "",
    };
    path.rsplit('/').next().unwrap_or("").to_string()
}

/// `name (n).ext` (or `name (n)` without an extension).
pub(crate) fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = split_extension(name);
    if ext.is_empty() {
        format!("{stem} ({n})")
    } else {
        format!("{stem} ({n}).{ext}")
    }
}

/// First name that is not taken: the base itself, then ` (2)`, ` (3)`...
pub(crate) fn choose_unique(base: &str, mut taken: impl FnMut(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    for n in 2u32..=100_000 {
        let candidate = numbered(base, n);
        if !taken(&candidate) {
            return candidate;
        }
    }
    base.to_string()
}

/// Joins `dir` and `file_name` only when `file_name` is one plain component.
/// Anything from disk is untrusted, so deletions and engine targets go through this.
pub(crate) fn safe_child(dir: &Path, file_name: &str) -> Option<PathBuf> {
    if file_name.is_empty()
        || file_name == "."
        || file_name == ".."
        || file_name.contains(['/', '\\', ':', '\0'])
    {
        return None;
    }
    let mut parts = Path::new(file_name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(part)), None) if part == OsStr::new(file_name) => {
            Some(dir.join(file_name))
        }
        _ => None,
    }
}

/// `<target>.part` path for a target inside `dir`. Empty names produce `None`
/// so cleanup can never target a bare `.part` directory.
pub(crate) fn part_path(dir: &Path, file_name: &str) -> Option<PathBuf> {
    if file_name.trim().is_empty() {
        return None;
    }
    safe_child(dir, &format!("{file_name}.part"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_file_name_table() {
        let table = [
            ("../../etc/passwd", "passwd"),
            ("..\\..\\Windows\\system32\\evil.exe", "evil.exe"),
            ("C:\\Users\\x\\report.pdf", "report.pdf"),
            ("C:report.pdf", "C_report.pdf"),
            ("..\\..\\CON.txt", "_CON.txt"),
            ("nul", "_nul"),
            ("LPT1.tar.gz", "_LPT1.tar.gz"),
            ("com9.log", "_com9.log"),
            ("COM0.txt", "COM0.txt"),
            ("aux .txt", "_aux .txt"),
            ("report.pdf...   ", "report.pdf"),
            ("  spaced name   ", "spaced name"),
            ("tab\there", "tabhere"),
            ("line\nbreak", "linebreak"),
            ("a<b>c:d\"e|f?g*h", "a_b_c_d_e_f_g_h"),
            ("...", "download"),
            ("   ", "download"),
            ("/", "download"),
            ("", "download"),
            ("file..name.txt", "file..name.txt"),
            (".hidden", ".hidden"),
            ("invoice\u{202E}fdp.exe", "invoicefdp.exe"),
            ("report.pdf                    .exe", "report.pdf .exe"),
            ("\u{200B}", "download"),
            ("视频 教程.mp4", "视频 教程.mp4"),
        ];
        for (input, want) in table {
            assert_eq!(clean_file_name(input), want, "input {input:?}");
        }
    }

    #[test]
    fn clean_file_name_bounds_length_and_keeps_extension() {
        let long = format!("{}.mp4", "a".repeat(300));
        let cleaned = clean_file_name(&long);
        assert_eq!(utf16_len(&cleaned), MAX_NAME_UNITS);
        assert!(cleaned.ends_with(".mp4"));

        // Each emoji is two UTF-16 units, so 200 units would overflow.
        let emoji = format!("{}.txt", "😀".repeat(100));
        let cleaned = clean_file_name(&emoji);
        assert!(utf16_len(&cleaned) <= MAX_NAME_UNITS);
        assert!(cleaned.ends_with(".txt"));
        assert!(cleaned.starts_with('😀'));

        // A ridiculously long "extension" must not eat the whole budget.
        let weird = format!("{}.{}", "b".repeat(50), "x".repeat(300));
        let cleaned = clean_file_name(&weird);
        assert!(utf16_len(&cleaned) <= MAX_NAME_UNITS);
        assert!(cleaned.len() > 20);
    }

    #[test]
    fn with_probe_extension_table() {
        let table = [
            ("video", "report.pdf", "video.pdf"),
            ("video.mkv", "report.pdf", "video.mkv"),
            ("archive.7z", "report.pdf", "archive.7z"),
            ("Lesson 1.5", "report.pdf", "Lesson 1.5.pdf"),
            ("v2.0 final", "report.pdf", "v2.0 final.pdf"),
            ("archive.7z.001", "x.001", "archive.7z.001"),
            ("video", "noext", "video"),
            ("video", "", "video"),
            ("video", ".hidden", "video"),
        ];
        for (base, probe, want) in table {
            assert_eq!(
                with_probe_extension(base, false, probe),
                want,
                "{base} + {probe}"
            );
        }
    }

    #[test]
    fn suggested_name_table() {
        assert_eq!(
            suggested_name(Some("my clip"), false, "real.mp4", "https://x.test/a"),
            "my clip.mp4"
        );
        assert_eq!(
            suggested_name(None, false, "real.mp4", "https://x.test/a"),
            "real.mp4"
        );
        assert_eq!(
            suggested_name(None, false, "", "https://x.test/a/b.bin?sig=1#frag"),
            "b.bin"
        );
        assert_eq!(
            suggested_name(Some("..\\evil\\CON"), false, "real.mp4", "https://x.test/a"),
            "_CON.mp4"
        );
        assert_eq!(
            suggested_name(Some("  "), false, "real.mp4", "https://x.test/a"),
            "real.mp4"
        );
        assert_eq!(
            suggested_name(None, false, "", "https://x.test/"),
            "download"
        );
    }

    #[test]
    fn numbered_table() {
        assert_eq!(numbered("report.pdf", 2), "report (2).pdf");
        assert_eq!(numbered("README", 2), "README (2)");
        assert_eq!(numbered("a.tar.gz", 3), "a.tar (3).gz");
        assert_eq!(numbered(".hidden", 2), ".hidden (2)");
    }

    #[test]
    fn choose_unique_skips_taken_names() {
        let taken = ["report.pdf", "report (2).pdf"];
        let chosen = choose_unique("report.pdf", |c| taken.contains(&c));
        assert_eq!(chosen, "report (3).pdf");
        assert_eq!(choose_unique("free.pdf", |_| false), "free.pdf");
    }

    #[test]
    fn extension_lookup_is_lower_case() {
        assert_eq!(extension_of("file.TXT"), Some("txt".to_string()));
        assert_eq!(extension_of("a.tar.gz"), Some("gz".to_string()));
        assert_eq!(extension_of("README"), None);
        assert_eq!(extension_of(".hidden"), None);
        assert_eq!(extension_of("browser.html"), Some("html".to_string()));
    }

    #[test]
    fn url_basename_strips_query_and_fragment() {
        assert_eq!(
            url_basename("https://x.test/a/b.mp4?token=secret#t=1"),
            "b.mp4"
        );
        assert_eq!(url_basename("https://x.test/"), "");
        assert_eq!(url_basename("https://x.test"), "");
    }

    #[test]
    fn safe_child_rejects_escapes() {
        let dir = Path::new("C:/downloads");
        assert_eq!(
            safe_child(dir, "file.bin"),
            Some(PathBuf::from("C:/downloads/file.bin"))
        );
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "C:x", "C:/x", "a\0b"] {
            assert_eq!(safe_child(dir, bad), None, "{bad:?}");
        }
        assert_eq!(
            part_path(dir, "file.bin"),
            Some(PathBuf::from("C:/downloads/file.bin.part"))
        );
        assert_eq!(part_path(dir, "../x"), None);
    }
}
