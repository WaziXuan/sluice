//! File names taken from untrusted server input: cleaning, Content-Disposition,
//! URL path fallback and extension guessing from Content-Type.

use percent_encoding::percent_decode_str;
use url::Url;

const FALLBACK_NAME: &str = "download";
const MAX_NAME_CHARS: usize = 120;
const MAX_EXT_CHARS: usize = 16;

/// Cleans a file name taken from a response or URL so it can only ever land directly
/// inside the chosen folder. Never returns an empty string or a path.
///
/// Rules (docs/DESIGN.md, section 3): path separators, drive letters, `..`, control characters,
/// characters Windows forbids, trailing dots and spaces and reserved device names are
/// all removed or replaced; long names are shortened while keeping the extension.
pub fn clean_file_name(raw: &str) -> String {
    sanitize(raw).unwrap_or_else(|| FALLBACK_NAME.to_string())
}

/// Like `clean_file_name` but `None` when nothing usable is left, so callers can
/// fall back to the next source (Content-Disposition then URL then "download").
pub(crate) fn sanitize(raw: &str) -> Option<String> {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut name = String::with_capacity(last.len());
    for ch in last.chars() {
        let code = ch as u32;
        if code < 0x20 || code == 0x7f {
            continue;
        }
        let mapped = match ch {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            _ => ch,
        };
        name.push(mapped);
    }
    while name.contains("..") {
        name = name.replace("..", ".");
    }
    name = name.trim().to_string();
    name = name.trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() || name == "." {
        return None;
    }
    name = limit_len(&name);
    name = name.trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() || name == "." {
        return None;
    }
    if is_reserved(&name) {
        name = format!("_{name}");
    }
    Some(name)
}

fn limit_len(name: &str) -> String {
    if name.chars().count() <= MAX_NAME_CHARS {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(idx)
            if idx > 0
                && !name[idx + 1..].is_empty()
                && name[idx + 1..].chars().count() <= MAX_EXT_CHARS =>
        {
            (&name[..idx], &name[idx..])
        }
        _ => (name, ""),
    };
    let budget = MAX_NAME_CHARS.saturating_sub(ext.chars().count()).max(1);
    let truncated: String = stem.chars().take(budget).collect();
    format!("{truncated}{ext}")
}

/// Windows device names are reserved with or without an extension ("CON", "con.txt").
fn is_reserved(name: &str) -> bool {
    let stem = match name.split_once('.') {
        Some((stem, _)) => stem,
        None => name,
    };
    let stem = stem.trim_end_matches([' ', '.']).to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = stem.strip_prefix(prefix)
            && matches!(
                rest,
                "1" | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{00B9}"
                    | "\u{00B2}"
                    | "\u{00B3}"
            )
        {
            return true;
        }
    }
    false
}

/// `name (n).ext` for n >= 2; `name` itself for 1. Keeps the last extension.
pub(crate) fn numbered_name(name: &str, n: u64) -> String {
    let cleaned = clean_file_name(name);
    if n <= 1 {
        return cleaned;
    }
    let (stem, ext) = match cleaned.rfind('.') {
        Some(idx) if idx > 0 && !cleaned[idx + 1..].is_empty() => {
            (&cleaned[..idx], &cleaned[idx..])
        }
        _ => (cleaned.as_str(), ""),
    };
    let candidate = format!("{stem} ({n}){ext}");
    sanitize(&candidate).unwrap_or_else(|| format!("{FALLBACK_NAME} ({n})"))
}

/// Candidate names for a finished download: `name`, then `name (2).ext`, `name (3).ext`
/// and so on, so an existing file is never replaced.
pub(crate) fn numbered_names(base: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(base.to_string()).chain((2u64..100_000).map(|n| numbered_name(base, n)))
}

pub(crate) fn has_extension(name: &str) -> bool {
    match name.rfind('.') {
        Some(idx) if idx > 0 => !name[idx + 1..].is_empty(),
        _ => false,
    }
}

/// Picks the file name: Content-Disposition, then the final URL path, then "download".
/// A name without extension gets one guessed from the Content-Type.
pub(crate) fn choose_file_name(
    final_url: &Url,
    disposition: Option<&[u8]>,
    content_type: Option<&str>,
) -> String {
    let name = disposition
        .and_then(disposition_file_name)
        .and_then(|raw| sanitize(&raw))
        .or_else(|| url_file_name(final_url).and_then(|raw| sanitize(&raw)))
        .unwrap_or_else(|| FALLBACK_NAME.to_string());
    add_extension(name, content_type)
}

fn add_extension(name: String, content_type: Option<&str>) -> String {
    if has_extension(&name) {
        return name;
    }
    let Some(ct) = content_type else {
        return name;
    };
    let Some(ext) = extension_for_content_type(ct) else {
        return name;
    };
    let joined = format!("{name}.{ext}");
    sanitize(&joined).unwrap_or(name)
}

pub(crate) fn extension_for_content_type(content_type: &str) -> Option<&'static str> {
    let base = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ext = match base.as_str() {
        "video/mp4" | "application/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/mp2t" | "application/x-mpegts" => "ts",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/aac" => "aac",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/gzip" => "gz",
        "application/x-7z-compressed" => "7z",
        "application/x-rar-compressed" => "rar",
        "application/vnd.apple.mpegurl"
        | "application/x-mpegurl"
        | "audio/mpegurl"
        | "audio/x-mpegurl"
        | "application/mpegurl"
        | "video/mpegurl" => "m3u8",
        "text/plain" => "txt",
        "text/html" => "html",
        "application/json" => "json",
        "text/css" => "css",
        "application/javascript" | "text/javascript" => "js",
        _ => return None,
    };
    Some(ext)
}

pub(crate) fn is_m3u8_content_type(content_type: &str) -> bool {
    let base = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl"
            | "application/mpegurl"
            | "video/mpegurl"
    )
}

fn url_file_name(url: &Url) -> Option<String> {
    let last = url
        .path_segments()?
        .rev()
        .find(|segment| !segment.is_empty())?;
    let bytes: Vec<u8> = percent_decode_str(last).collect();
    Some(decode_header_bytes(&bytes))
}

/// Extracts the file name from a `Content-Disposition` header value.
/// `filename*` wins over `filename`; raw header bytes are decoded as UTF-8 when valid
/// (servers often send UTF-8 there) and as Latin-1 otherwise.
pub(crate) fn disposition_file_name(raw: &[u8]) -> Option<String> {
    let text = decode_header_bytes(raw);
    let params = split_params(&text);
    if let Some(value) = params
        .iter()
        .rev()
        .find(|(key, _)| key == "filename*")
        .map(|(_, value)| value.clone())
        && let Some(name) = decode_extended(&value)
        && !name.is_empty()
    {
        return Some(name);
    }
    params
        .iter()
        .rev()
        .find(|(key, _)| key == "filename")
        .map(|(_, value)| value.clone())
        .filter(|value| !value.is_empty())
}

fn decode_extended(value: &str) -> Option<String> {
    let mut parts = value.splitn(3, '\'');
    let charset = parts.next()?;
    let _language = parts.next()?;
    let encoded = parts.next()?;
    let bytes: Vec<u8> = percent_decode_str(encoded).collect();
    Some(decode_charset(charset, &bytes))
}

fn split_params(text: &str) -> Vec<(String, String)> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            '\\' if in_quotes => {
                current.push(ch);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            ';' if !in_quotes => parts.push(std::mem::take(&mut current)),
            _ => current.push(ch),
        }
    }
    parts.push(current);
    let mut out = Vec::new();
    for part in parts.into_iter().skip(1) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let value = value.trim();
        let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            unquote(&value[1..value.len() - 1])
        } else {
            value.to_string()
        };
        out.push((key, value));
    }
    out
}

fn unquote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn decode_header_bytes(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_string(),
        Err(_) => latin1(raw),
    }
}

fn decode_charset(charset: &str, bytes: &[u8]) -> String {
    let cs = charset.trim().to_ascii_lowercase();
    match cs.as_str() {
        "utf-8" | "utf8" => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => latin1(bytes),
        },
        "iso-8859-1" | "iso8859-1" | "latin1" | "latin-1" | "windows-1252" | "cp1252"
        | "us-ascii" | "ascii" => {
            // Servers often label UTF-8 bytes as Latin-1; when the bytes form valid
            // non-ASCII UTF-8, that is far more likely the intended text.
            if let Ok(text) = std::str::from_utf8(bytes)
                && !text.is_ascii()
            {
                return text.to_string();
            }
            latin1(bytes)
        }
        _ => decode_header_bytes(bytes),
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| byte as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_file_name_table() {
        let cases: &[(&str, &str)] = &[
            ("report.pdf", "report.pdf"),
            ("../../etc/passwd", "passwd"),
            ("C:\\Temp\\file.txt", "file.txt"),
            ("a/b/c.tar.gz", "c.tar.gz"),
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("COM1.log", "_COM1.log"),
            ("LPT9", "_LPT9"),
            ("COM10.log", "COM10.log"),
            ("file. ", "file"),
            ("file... ", "file"),
            ("  spaced name . ", "spaced name"),
            ("bad<name>|?.txt", "bad_name___.txt"),
            ("a\u{0007}b.txt", "ab.txt"),
            ("..", "download"),
            ("", "download"),
            ("/", "download"),
            ("...", "download"),
            ("a..b.txt", "a.b.txt"),
            ("中文 文件.mp4", "中文 文件.mp4"),
            ("trailing. ", "trailing"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                clean_file_name(input),
                *expected,
                "clean_file_name({input:?})"
            );
        }
    }

    #[test]
    fn clean_file_name_shortens_but_keeps_extension() {
        let long = format!("{}.mp4", "a".repeat(300));
        let cleaned = clean_file_name(&long);
        assert_eq!(cleaned.chars().count(), MAX_NAME_CHARS);
        assert!(cleaned.ends_with(".mp4"), "{cleaned}");
        let long_ext = format!("{}.{}", "b".repeat(300), "x".repeat(40));
        let cleaned = clean_file_name(&long_ext);
        assert!(cleaned.chars().count() <= MAX_NAME_CHARS);
    }

    #[test]
    fn content_disposition_table() {
        let cases: &[(&str, Option<&str>)] = &[
            ("attachment; filename=\"report.pdf\"", Some("report.pdf")),
            (
                "attachment; filename*=UTF-8''%E6%B5%8B%E8%AF%95.mp4; filename=\"fallback.mp4\"",
                Some("测试.mp4"),
            ),
            (
                "attachment; filename=\"fallback.mp4\"; filename*=utf-8''hello%20world.txt",
                Some("hello world.txt"),
            ),
            ("attachment; filename=plain.txt", Some("plain.txt")),
            ("attachment; filename=\"a%20b.txt\"", Some("a%20b.txt")),
            ("inline", None),
            ("attachment; filename=\"\"", None),
            (
                "attachment; filename*=iso-8859-1''%E6%B5%8B%E8%AF%95.txt",
                Some("测试.txt"),
            ),
            (
                "attachment; filename*=GBK''%E6%B5%8B%E8%AF%95.txt",
                Some("测试.txt"),
            ),
        ];
        for (header, expected) in cases {
            assert_eq!(
                disposition_file_name(header.as_bytes()).as_deref(),
                *expected,
                "header {header:?}"
            );
        }
    }

    #[test]
    fn content_disposition_raw_utf8_and_latin1_bytes() {
        let raw = "attachment; filename=\"测试.txt\"";
        assert_eq!(
            disposition_file_name(raw.as_bytes()).as_deref(),
            Some("测试.txt")
        );
        let latin = b"attachment; filename=\"caf\xe9.txt\"";
        assert_eq!(disposition_file_name(latin).as_deref(), Some("café.txt"));
    }

    #[test]
    fn numbered_name_table() {
        assert_eq!(numbered_name("a.mp4", 1), "a.mp4");
        assert_eq!(numbered_name("a.mp4", 2), "a (2).mp4");
        assert_eq!(numbered_name("a.tar.gz", 2), "a.tar (2).gz");
        assert_eq!(numbered_name("a", 3), "a (3)");
        assert_eq!(numbered_name("../../a.mp4", 2), "a (2).mp4");
    }

    #[test]
    fn extension_guessing() {
        assert_eq!(extension_for_content_type("video/mp4"), Some("mp4"));
        assert_eq!(
            extension_for_content_type("text/html; charset=utf-8"),
            Some("html")
        );
        assert_eq!(extension_for_content_type("application/octet-stream"), None);

        let url = Url::parse("http://127.0.0.1:9/path/noext").expect("url");
        assert_eq!(choose_file_name(&url, None, Some("video/mp4")), "noext.mp4");
        assert_eq!(
            choose_file_name(&url, None, Some("application/octet-stream")),
            "noext"
        );

        let url = Url::parse("http://127.0.0.1:9/").expect("url");
        assert_eq!(choose_file_name(&url, None, None), "download");
        assert_eq!(
            choose_file_name(&url, None, Some("application/pdf")),
            "download.pdf"
        );

        let url = Url::parse("http://127.0.0.1:9/dir/report.pdf?x=1").expect("url");
        assert_eq!(
            choose_file_name(&url, None, Some("text/html")),
            "report.pdf"
        );

        let url = Url::parse("http://127.0.0.1:9/dir/%E6%96%87%E4%BB%B6").expect("url");
        assert_eq!(choose_file_name(&url, None, Some("image/png")), "文件.png");

        let disposition = b"attachment; filename=\"chosen.bin\"";
        assert_eq!(
            choose_file_name(&url, Some(disposition), Some("video/mp4")),
            "chosen.bin"
        );

        let bad = b"attachment; filename=\"..\"";
        assert_eq!(choose_file_name(&url, Some(bad), None), "文件");
    }

    #[test]
    fn m3u8_content_types() {
        assert!(is_m3u8_content_type("application/vnd.apple.mpegurl"));
        assert!(is_m3u8_content_type("application/x-mpegURL; charset=utf-8"));
        assert!(!is_m3u8_content_type("text/plain"));
        assert!(!is_m3u8_content_type("video/mp4"));
    }
}
