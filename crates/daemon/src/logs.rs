//! Size-rotated log files under `<home>/logs/`, 5 MB in total. Every line is
//! scrubbed before it is written so cookies, Authorization values and URL query
//! strings never reach the disk.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Total budget for all log files.
pub const TOTAL_BUDGET: u64 = 5 * 1024 * 1024;
/// Files kept: `sluice.log` plus three rotated ones, a quarter of the budget each.
pub const FILES: usize = 4;
/// Target size of one file before it rotates.
pub const FILE_LIMIT: u64 = TOTAL_BUDGET / FILES as u64;

pub struct Log {
    dir: PathBuf,
    state: Mutex<State>,
    /// Set once a panic or a write failure has been logged, to avoid a loop.
    broken: AtomicBool,
}

struct State {
    written: u64,
}

impl Log {
    /// Creates `<dir>/logs` and opens the first file.
    pub fn open(dir: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            state: Mutex::new(State { written: 0 }),
            broken: AtomicBool::new(false),
        })
    }

    /// Writes one line with a local timestamp. Never panics, even if the disk
    /// is full or the folder disappeared.
    pub fn line(&self, level: &str, message: &str) {
        let clean = sanitize(message);
        let stamp = timestamp_now();
        let line = format!("{stamp} [{level}] {clean}\n");
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Err(err) = self.write_line(&mut state, line.as_bytes()) {
            // A failing log must never take the download manager down.
            let _ = err;
            self.broken.store(true, Ordering::Relaxed);
        }
    }

    pub fn info(&self, message: &str) {
        self.line("info", message);
    }

    pub fn warn(&self, message: &str) {
        self.line("warn", message);
    }

    pub fn error(&self, message: &str) {
        self.line("error", message);
    }

    /// Records a panic, including its location and payload.
    pub fn panic(&self, location: Option<&str>, payload: &str) {
        let where_ = location.unwrap_or("unknown");
        self.line("panic", &format!("panic at {where_}: {payload}"));
    }

    fn write_line(&self, state: &mut State, bytes: &[u8]) -> std::io::Result<()> {
        let path = self.current_path();
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let rolled = if size + bytes.len() as u64 > FILE_LIMIT {
            rotate(&self.dir)?;
            0
        } else {
            size
        };
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        file.write_all(bytes)?;
        file.flush()?;
        state.written = rolled + bytes.len() as u64;
        Ok(())
    }

    fn current_path(&self) -> PathBuf {
        self.dir.join("sluice.log")
    }
}

/// `sluice.log` -> `sluice.1.log` -> `sluice.2.log` -> `sluice.3.log`; the oldest
/// is dropped so the folder never grows past the budget.
fn rotate(dir: &Path) -> std::io::Result<()> {
    let oldest = dir.join("sluice.3.log");
    if oldest.exists() {
        let _ = fs::remove_file(&oldest);
    }
    for index in (1..FILES).rev() {
        let from = dir.join(format!("sluice.{index}.log"));
        let to = dir.join(format!("sluice.{}.log", index + 1));
        if from.exists() {
            let _ = fs::rename(&from, &to);
        }
    }
    let current = dir.join("sluice.log");
    if current.exists() {
        fs::rename(&current, dir.join("sluice.1.log"))?;
    }
    Ok(())
}

/// Total bytes currently stored in the log folder.
#[cfg(test)]
pub fn total_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

/// Removes anything that looks like a credential or a query string.
pub fn sanitize(input: &str) -> String {
    let mut text = redact_headers(input);
    text = redact_queries(&text);
    text.replace(['\r', '\n'], " ")
}

/// Replaces the value part of `Cookie: ...`, `Authorization: ...` and
/// `Set-Cookie: ...` up to the end of the line.
fn redact_headers(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let lower = rest.to_ascii_lowercase();
        let next = [
            "cookie:",
            "authorization:",
            "set-cookie:",
            "proxy-authorization:",
        ]
        .iter()
        .filter_map(|name| lower.find(name).map(|at| (at, name.len())))
        .min();
        let Some((at, len)) = next else {
            out.push_str(rest);
            break;
        };
        // Keep the header name, drop the value up to the line end.
        out.push_str(&rest[..at + len]);
        out.push_str(" <redacted>");
        let value_start = at + len;
        let tail = &rest[value_start..];
        match tail.find('\n') {
            Some(end) => rest = &tail[end..],
            None => break,
        }
    }
    out
}

/// Replaces the query and fragment of any URL-looking token.
fn redact_queries(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut token = String::new();
    for ch in input.chars() {
        if ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | ')' | '(') {
            out.push_str(&scrub_token(&token));
            token.clear();
            out.push(ch);
        } else {
            token.push(ch);
        }
    }
    out.push_str(&scrub_token(&token));
    out
}

fn scrub_token(token: &str) -> String {
    if let Some(cut) = token.find(['?', '#']) {
        // Only URL-like tokens (with a scheme) are cut, so "what?" stays readable.
        if token.contains("://") {
            return format!("{}?<redacted>", &token[..cut]);
        }
    }
    // Key=value pairs with a credential-looking name are masked wherever they
    // appear, so a stray "token=..." in a message or error cannot leak either.
    if !token.contains('=') {
        return token.to_string();
    }
    let mut out = String::with_capacity(token.len());
    for (index, part) in token.split('&').enumerate() {
        if index > 0 {
            out.push('&');
        }
        match part.split_once('=') {
            Some((key, value)) => {
                // `name=value` can follow a `?`, `#` or `;` inside the same token;
                // only the trailing identifier names the value.
                let name = key.rsplit(['?', '#', ';']).next().unwrap_or(key);
                let prefix = &key[..key.len() - name.len()];
                if is_sensitive_key(name) {
                    out.push_str(prefix);
                    out.push_str(name);
                    out.push_str("=<redacted>");
                } else {
                    out.push_str(key);
                    out.push('=');
                    out.push_str(value);
                }
            }
            None => out.push_str(part),
        }
    }
    out
}

fn is_sensitive_key(key: &str) -> bool {
    let name = key
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "token"
            | "sig"
            | "signature"
            | "key"
            | "apikey"
            | "api_key"
            | "auth"
            | "authorization"
            | "cookie"
            | "session"
            | "sid"
            | "password"
            | "expires"
            | "policy"
            | "x-amz-signature"
            | "x-amz-credential"
            | "x-amz-security-token"
    ) || name.starts_with("token")
        || name.ends_with("_token")
        || name.ends_with("_key")
}

/// UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` without pulling in a date library.
fn timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, month, day, hour, minute, second) = civil_from_unix(secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_unix(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as u32;
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, rem / 3_600, (rem % 3_600) / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_in(dir: &Path) -> Log {
        Log::open(dir.to_path_buf()).expect("open log")
    }

    #[test]
    fn sanitize_removes_cookies_authorization_and_queries() {
        let raw =
            "GET https://host.test/file.mp4?sig=SECRET&token=abc HTTP/1.1 Cookie: sid=hunter2; a=b";
        let clean = sanitize(raw);
        assert!(!clean.contains("SECRET"), "{clean}");
        assert!(!clean.contains("hunter2"), "{clean}");
        assert!(!clean.contains("token=abc"), "{clean}");
        assert!(clean.contains("https://host.test/file.mp4"), "{clean}");
        assert!(clean.contains("Cookie: <redacted>"), "{clean}");

        let auth = sanitize("Authorization: Bearer topsecret\nnext line");
        assert!(!auth.contains("topsecret"), "{auth}");
        assert!(auth.contains("next line"), "{auth}");
    }

    #[test]
    fn sanitize_leaves_plain_text_alone() {
        assert_eq!(sanitize("下载完成：movie.mp4"), "下载完成：movie.mp4");
        assert_eq!(sanitize("question?"), "question?");
        assert_eq!(sanitize("a=b"), "a=b");
        assert!(!sanitize("a\nb").contains('\n'));
    }

    #[test]
    fn sensitive_key_value_pairs_are_masked_anywhere() {
        let clean = sanitize("failed: token=SECRET&x=1 sig=SECRET2 cookie=SECRET3");
        assert!(!clean.contains("SECRET"), "{clean}");
        assert!(clean.contains("token=<redacted>"), "{clean}");
        assert!(clean.contains("x=1"), "{clean}");
        let embedded = sanitize("simulated panic?token=SECRET");
        assert!(!embedded.contains("SECRET"), "{embedded}");
        assert!(embedded.contains("token=<redacted>"), "{embedded}");
    }

    #[test]
    fn lines_land_in_sluice_log() {
        let dir = tempfile::tempdir().expect("dir");
        let log = log_in(&dir.path().join("logs"));
        log.info("started");
        log.error("failed https://host.test/a?key=SECRET");
        let text = fs::read_to_string(dir.path().join("logs").join("sluice.log")).expect("read");
        assert!(text.contains("started"));
        assert!(text.contains("failed"));
        assert!(!text.contains("SECRET"));
        assert!(text.contains("[error]"));
    }

    #[test]
    fn rotation_keeps_the_total_under_the_budget() {
        let dir = tempfile::tempdir().expect("dir");
        let logs = dir.path().join("logs");
        let log = log_in(&logs);
        // Write several times the budget in small lines; the folder must stay bounded.
        let line = "x".repeat(1000);
        for _ in 0..8_000 {
            log.info(&line);
        }
        let total = total_bytes(&logs);
        assert!(
            total <= TOTAL_BUDGET,
            "logs grew to {total} bytes, budget {TOTAL_BUDGET}"
        );
        assert!(logs.join("sluice.log").exists());
        assert!(logs.join("sluice.1.log").exists());
        let mut names: Vec<String> = fs::read_dir(&logs)
            .expect("list")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "sluice.1.log".to_string(),
                "sluice.2.log".to_string(),
                "sluice.3.log".to_string(),
                "sluice.log".to_string()
            ]
        );
    }

    #[test]
    fn panic_is_recorded() {
        let dir = tempfile::tempdir().expect("dir");
        let log = log_in(&dir.path().join("logs"));
        log.panic(
            Some("src/main.rs:10:5"),
            "boom with https://host.test/a?token=SECRET",
        );
        let text = fs::read_to_string(dir.path().join("logs").join("sluice.log")).expect("read");
        assert!(text.contains("[panic]"), "{text}");
        assert!(text.contains("src/main.rs:10:5"), "{text}");
        assert!(!text.contains("SECRET"), "{text}");
    }

    #[test]
    fn timestamp_layout_is_stable() {
        assert_eq!(civil_from_unix(0), (1970, 1, 1, 0, 0, 0), "unix epoch");
        assert_eq!(civil_from_unix(1_700_000_000).0, 2023);
        let stamp = timestamp_now();
        assert_eq!(stamp.len(), 20, "{stamp}");
        assert!(stamp.ends_with('Z'));
    }
}
