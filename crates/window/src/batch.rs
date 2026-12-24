//! Local batch preview. Sources are retained for the submission adapter;
//! only the projected host and sanitised names are rendered.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use url::Url;

const DEFAULT_TEMPLATE: &str = "{name}.{ext}";
const NAME_UNITS: usize = 180;
const MAX_LINK_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Invalid,
    Duplicate,
    NeedsLogin,
    UnknownSize,
    ProbeFailed,
    Ready,
}

impl Status {
    fn downloadable(self) -> bool {
        matches!(self, Self::UnknownSize | Self::ProbeFailed | Self::Ready)
    }
}

pub struct Row {
    pub number: usize,
    pub name: String,
    pub host: String,
    pub target: String,
    pub size: Option<u64>,
    pub status: Status,
    pub selected: bool,
    manual: Option<String>,
    source: Option<Url>,
    generation: Arc<()>,
}

impl Row {
    pub fn downloadable(&self) -> bool {
        self.status.downloadable() && !self.target.is_empty()
    }

    /// Nothing the user has to look at. Not knowing the size yet is normal.
    fn fine(&self) -> bool {
        matches!(self.status, Status::Ready | Status::UnknownSize) && !self.target.is_empty()
    }

    /// For the trusted adapter only. URL credentials and queries are sensitive.
    pub fn source(&self) -> Option<&Url> {
        self.source.as_ref()
    }
}

pub struct Preview {
    pub rows: Vec<Row>,
}

impl Preview {
    pub fn parse(input: &str) -> Self {
        let generation = Arc::new(());
        let mut seen = HashSet::new();
        let rows = input
            .lines()
            .map(|line| line.trim_matches(' '))
            .filter(|line| !line.trim().is_empty())
            .enumerate()
            .map(|(index, line)| {
                let source = parse_link(line);
                let (name, host, status) = match &source {
                    Some(url) => {
                        let name = url.path().rsplit('/').next().unwrap_or_default();
                        let host = url.host_str().unwrap_or_default().to_owned();
                        let unique = seen.insert(url.clone());
                        let status = if !unique {
                            Status::Duplicate
                        } else if !url.username().is_empty() || url.password().is_some() {
                            Status::NeedsLogin
                        } else {
                            Status::UnknownSize
                        };
                        (clean_name(&decode_segment(name)), host, status)
                    }
                    None => (String::new(), String::new(), Status::Invalid),
                };
                Row {
                    number: index + 1,
                    name,
                    host,
                    target: String::new(),
                    size: None,
                    status,
                    selected: status.downloadable(),
                    manual: None,
                    source,
                    generation: Arc::clone(&generation),
                }
            })
            .collect();
        let mut preview = Self { rows };
        preview.retarget(DEFAULT_TEMPLATE, &[]);
        preview
    }

    pub fn select_all(&mut self) {
        for row in &mut self.rows {
            row.selected = row.downloadable();
        }
    }

    /// Without these rows. The others move up, so what was asked about them is void.
    pub fn drop_rows(&mut self, numbers: &std::collections::BTreeSet<usize>) {
        self.rows.retain(|r| !numbers.contains(&r.number));
        for (i, row) in self.rows.iter_mut().enumerate() {
            row.number = i + 1;
        }
    }

    pub fn cancel_selection(&mut self) {
        for row in &mut self.rows {
            row.selected = false;
        }
    }

    pub fn visible(&self, problems_only: bool) -> impl Iterator<Item = &Row> {
        self.rows
            .iter()
            .filter(move |r| !problems_only || !r.fine())
    }

    pub fn summary(&self) -> (u64, usize) {
        self.rows
            .iter()
            .filter(|r| r.selected && r.downloadable())
            .fold((0u64, 0), |(known, unknown), row| match row.size {
                Some(size) => (known.saturating_add(size), unknown),
                None => (known, unknown + 1),
            })
    }

    /// The links to download, each with the name it must get. Unless the user chose one,
    /// by hand or with a template of their own, the server's name is the better one.
    pub fn chosen(&self, own_template: bool) -> Vec<(usize, String, Option<String>)> {
        self.rows
            .iter()
            .filter(|r| r.selected && r.downloadable())
            .filter_map(|r| {
                let named = own_template || r.manual.is_some();
                let name = named.then(|| match split_extension(&r.target) {
                    // The page that sends the file, not the kind of file it sends.
                    (stem, ext) if r.manual.is_none() && says_nothing(ext) => stem.to_owned(),
                    _ => r.target.clone(),
                });
                Some((r.number, r.source()?.to_string(), name))
            })
            .collect()
    }

    /// Reapplies the template, preserving manual names. Returns false on a bad
    /// template and leaves the prior targets in place.
    pub fn retarget(&mut self, template: &str, existing: &[String]) -> bool {
        self.retarget_with_budget(template, existing, NAME_UNITS - 1)
    }

    /// Budget for the complete target and its .part companion in this directory.
    pub fn retarget_in(&mut self, dir: &Path, template: &str, existing: &[String]) -> bool {
        self.retarget_with_budget(template, existing, target_budget(dir))
    }

    fn retarget_with_budget(&mut self, template: &str, existing: &[String], budget: usize) -> bool {
        let Some(parts) = template_parts(template) else {
            return false;
        };
        let mut occupied: HashSet<_> = existing.iter().map(|s| folded(s)).collect();
        let mut suffixes = HashMap::new();
        // Locked names win the unsuffixed slot over template-generated names.
        for manual_first in [true, false] {
            for row in &mut self.rows {
                if row.source.is_none() || row.manual.is_some() != manual_first {
                    continue;
                }
                let base = row.manual.as_ref().map_or_else(
                    || render_template(&parts, &row.name, row.number),
                    |name| clean_name(name),
                );
                row.target = if row.status == Status::Duplicate {
                    fit_candidate(&base, 1, budget)
                } else {
                    reserve(&base, &mut occupied, &mut suffixes, budget)
                }
                .unwrap_or_default();
                row.selected &= row.downloadable();
            }
        }
        true
    }
}

fn parse_link(input: &str) -> Option<Url> {
    if input.len() > MAX_LINK_BYTES
        || input
            .chars()
            .any(|ch| ch.is_whitespace() || unsafe_display(ch))
    {
        return None;
    }
    let (scheme, remainder) = input.split_once("://")?;
    if !["http", "https", "ftp"]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(scheme))
        || remainder.starts_with(['/', '\\'])
    {
        return None;
    }
    let mut url = Url::parse(input).ok()?;
    url.host_str()?;
    url.set_fragment(None);
    Some(url)
}

fn decode_segment(segment: &str) -> String {
    let mut output = Vec::with_capacity(segment.len());
    let mut bytes = segment.as_bytes();
    while let Some((&first, rest)) = bytes.split_first() {
        if first == b'%'
            && let Some(hex) = rest.get(..2)
            && let Ok(hex) = std::str::from_utf8(hex)
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(value) = u8::from_str_radix(hex, 16)
        {
            output.push(value);
            bytes = &rest[2..];
        } else {
            output.push(first);
            bytes = rest;
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn split_extension(name: &str) -> (&str, &str) {
    name.rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
        .unwrap_or((name, ""))
}

/// Extensions of links that say how a file is served and not what it is.
fn says_nothing(ext: &str) -> bool {
    ["php", "asp", "aspx", "jsp", "do", "cgi", "m3u8"]
        .iter()
        .any(|e| e.eq_ignore_ascii_case(ext))
}

fn truncate(text: &str, budget: usize) -> &str {
    let mut remaining = budget;
    let end = text
        .char_indices()
        .find_map(|(offset, ch)| match remaining.checked_sub(ch.len_utf16()) {
            Some(next) => {
                remaining = next;
                None
            }
            None => Some(offset),
        })
        .unwrap_or(text.len());
    &text[..end]
}

fn unsafe_display(ch: char) -> bool {
    ch.is_control()
        || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn clean_name(input: &str) -> String {
    let segment = input.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = segment
        .chars()
        .filter(|ch| !unsafe_display(*ch))
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let name = name.trim().trim_end_matches(['.', ' ']);
    let limited = if name.encode_utf16().count() > NAME_UNITS - 1 {
        let (stem, ext) = split_extension(name);
        let ext = truncate(ext, 20).trim_end_matches(['.', ' ']);
        let budget = NAME_UNITS - 1 - ext.encode_utf16().count() - usize::from(!ext.is_empty());
        let stem = truncate(stem, budget).trim_end_matches(['.', ' ']);
        join_extension(stem, ext)
    } else {
        name.to_owned()
    };
    let stem = limited
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    let serial = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"));
    if limited.eq_ignore_ascii_case(".part") {
        format!("download{limited}")
    } else if limited.is_empty() {
        "download".into()
    } else if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || serial.is_some_and(|n| {
        matches!(
            n,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
    }) {
        format!("_{limited}")
    } else {
        limited
    }
}

fn join_extension(stem: &str, ext: &str) -> String {
    if ext.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    }
}

fn folded(name: &str) -> String {
    name.trim_end_matches(['.', ' '])
        .to_lowercase()
        .to_uppercase()
}

/// Size policy matches the manager's conservative Windows path budget.
fn target_budget(dir: &Path) -> usize {
    let companion = dir.join(".part");
    #[cfg(windows)]
    let used = {
        use std::os::windows::ffi::OsStrExt;
        companion.as_os_str().encode_wide().count()
    };
    #[cfg(not(windows))]
    let used = companion.to_string_lossy().encode_utf16().count();
    259usize.saturating_sub(used).min(NAME_UNITS - 1)
}

fn fit_candidate(base: &str, index: usize, budget: usize) -> Option<String> {
    let (stem, ext) = split_extension(base);
    let suffix = if index == 1 {
        String::new()
    } else {
        format!(" ({index})")
    };
    let fixed = suffix.len() + ext.encode_utf16().count() + usize::from(!ext.is_empty());
    let available = budget.checked_sub(fixed)?;
    let stem = if stem.encode_utf16().count() <= available {
        stem
    } else {
        // Keep a unit for the device-name escape if shortening exposes one.
        truncate(stem, available.checked_sub(1)?).trim_end_matches(['.', ' '])
    };
    let stem = if stem.is_empty() { "_" } else { stem };
    let candidate = clean_name(&join_extension(&format!("{stem}{suffix}"), ext));
    (candidate.encode_utf16().count() <= budget).then_some(candidate)
}

fn reserve(
    base: &str,
    occupied: &mut HashSet<String>,
    suffixes: &mut HashMap<String, usize>,
    budget: usize,
) -> Option<String> {
    let next = suffixes.entry(folded(base)).or_insert(1);
    loop {
        let candidate = fit_candidate(base, *next, budget)?;
        *next += 1;
        let key = folded(&candidate);
        let part = format!("{key}.PART");
        if !occupied.contains(&part) && occupied.insert(key) {
            occupied.insert(part);
            return Some(candidate);
        }
    }
}
#[derive(Clone, Copy)]
enum Part<'a> {
    Text(&'a str),
    Name,
    Index,
    Extension,
}

fn template_parts(mut text: &str) -> Option<Vec<Part<'_>>> {
    if text.len() > 256
        || text.trim().is_empty()
        || text.contains(['/', '\\', ':'])
        || text.chars().any(unsafe_display)
    {
        return None;
    }
    let mut parts = Vec::new();
    while let Some((literal, tail)) = text.split_once('{') {
        if literal.contains('}') {
            return None;
        }
        parts.push(Part::Text(literal));
        let (token, rest) = tail.split_once('}')?;
        parts.push(match token {
            "name" => Part::Name,
            "index" => Part::Index,
            "ext" => Part::Extension,
            _ => return None,
        });
        text = rest;
    }
    if text.contains('}') {
        return None;
    }
    parts.push(Part::Text(text));
    Some(parts)
}

fn render_template(parts: &[Part<'_>], file: &str, index: usize) -> String {
    let (name, ext) = split_extension(file);
    let mut output = String::new();
    for part in parts {
        match part {
            Part::Text(text) => output.push_str(text),
            Part::Name => output.push_str(name),
            Part::Index => output.push_str(&format!("{index:02}")),
            Part::Extension => output.push_str(ext),
        }
    }
    clean_name(&output)
}

#[derive(Debug)]
pub enum ProbeResult {
    Size(u64),
    Unknown,
    NeedsLogin,
    Failed,
}

/// Scheduling only. The caller dispatches permits, applies timeout results and
/// cancels its active requests separately. Late completions are discarded.
pub struct Probes {
    generation: Option<Arc<()>>,
    pending: VecDeque<usize>,
    active: HashSet<usize>,
    limit: usize,
}

impl Probes {
    pub fn new(rows: &[Row], limit: usize) -> Self {
        Self {
            generation: rows.first().map(|r| Arc::clone(&r.generation)),
            pending: rows
                .iter()
                .filter(|r| r.selected && r.downloadable())
                .map(|r| r.number)
                .collect(),
            active: HashSet::new(),
            limit: limit.clamp(1, 8),
        }
    }

    pub fn take_ready(&mut self) -> Vec<usize> {
        let count = (self.limit - self.active.len()).min(self.pending.len());
        let ready: Vec<_> = self.pending.drain(..count).collect();
        self.active.extend(ready.iter().copied());
        ready
    }

    pub fn finish(&mut self, preview: &mut Preview, number: usize, result: ProbeResult) -> bool {
        let Some(row) = number.checked_sub(1).and_then(|i| preview.rows.get_mut(i)) else {
            return false;
        };
        if self
            .generation
            .as_ref()
            .is_none_or(|generation| !Arc::ptr_eq(generation, &row.generation))
            || !self.active.remove(&number)
        {
            return false;
        }
        (row.status, row.size) = match result {
            ProbeResult::Size(bytes) => (Status::Ready, Some(bytes)),
            ProbeResult::Unknown => (Status::UnknownSize, None),
            ProbeResult::NeedsLogin => (Status::NeedsLogin, None),
            ProbeResult::Failed => (Status::ProbeFailed, None),
        };
        row.selected &= row.downloadable();
        true
    }

    pub fn cancel(&mut self) {
        self.pending.clear();
        self.active.clear();
    }
}

impl fmt::Debug for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Row")
            .field("number", &self.number)
            .field("status", &self.status)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Preview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Preview")
            .field("row_count", &self.rows.len())
            .finish()
    }
}

impl fmt::Debug for Probes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Probes")
            .field("pending", &self.pending.len())
            .field("active", &self.active.len())
            .finish()
    }
}

macro_rules! display_as_debug {
    ($($ty:ty),+ $(,)?) => {$(
        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(self, f)
            }
        }
    )+};
}

display_as_debug!(Row, Preview, Status, ProbeResult, Probes, dialog::Dialog);
mod dialog;
pub(crate) use dialog::{Dialog, show};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn preview_budgets_directory_companion_and_numeric_suffix() {
        let long = "😀".repeat(130);
        let mut preview = Preview::parse(&format!(
            "http://127.0.0.1/{long}.pdf?v=1\nhttp://127.0.0.1/{long}.pdf?v=2",
        ));
        let dir = std::path::PathBuf::from(format!("C:\\{}", "d".repeat(220)));
        assert!(preview.retarget_in(&dir, "{name}.{ext}", &[]));
        for row in &preview.rows {
            assert!(row.target.ends_with(".pdf") && !row.target.contains('\u{fffd}'));
            assert!(
                dir.join(format!("{}.part", row.target))
                    .to_string_lossy()
                    .encode_utf16()
                    .count()
                    <= 259
            );
        }
        assert_ne!(preview.rows[0].target, preview.rows[1].target);
        let impossible = std::path::PathBuf::from(format!("C:\\{}", "d".repeat(255)));
        assert!(preview.retarget_in(&impossible, "{name}.{ext}", &[]));
        assert!(preview.rows.iter().all(|row| row.target.is_empty()));
        assert_eq!(preview.summary(), (0, 0));
    }

    #[test]
    fn preview_public_formats_redact_sensitive_input() {
        fn clean(value: &(impl std::fmt::Debug + std::fmt::Display)) {
            for text in [format!("{value:?}"), format!("{value}")] {
                assert!(!text.contains("private-marker") && !text.contains("https://"));
            }
        }
        let mut preview =
            Preview::parse("https://user:private-marker@127.0.0.1/a?token=private-marker");
        preview.rows[0].manual = Some("private-marker".into());
        clean(&preview.rows[0]);
        clean(&preview);
        clean(&preview.rows[0].status);
        clean(&Probes::new(&preview.rows, 4));
        for result in [
            ProbeResult::Size(4),
            ProbeResult::Unknown,
            ProbeResult::NeedsLogin,
            ProbeResult::Failed,
        ] {
            clean(&result);
        }
    }
    #[test]
    fn hostile_preview_windows_components() {
        for (raw, safe) in [
            (" tail.txt...  ", "tail.txt"),
            ("CON.txt", "_CON.txt"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("COM1", "_COM1"),
            ("LPT9.pdf", "_LPT9.pdf"),
            ("COM¹.dat", "_COM¹.dat"),
            ("a.txt:evil", "a.txt_evil"),
            ("a.txt::$DATA", "a.txt__$DATA"),
            (" ... ", "download"),
            (".part", "download.part"),
        ] {
            assert_eq!(clean_name(raw), safe);
        }
        let long = clean_name(&format!("{}.tar", "😀".repeat(130)));
        assert!(long.encode_utf16().count() <= 255);
        assert!(long.ends_with(".tar") && !long.contains('\u{fffd}'));
    }

    #[test]
    fn empty_template_components_never_claim_bare_part() {
        let mut preview = Preview::parse("http://127.0.0.1/");
        for (template, target) in [
            ("{name}", "download"),
            ("{ext}", "download"),
            ("{ext}.", "download"),
            ("{ext}.part", "download.part"),
        ] {
            assert!(preview.retarget(template, &[]));
            assert_eq!(preview.rows[0].target, target);
        }
    }

    #[test]
    fn conservative_unicode_collisions_preserve_distinct_spellings() {
        let mut preview = Preview::parse(
            "http://127.0.0.1/ß.txt\nhttp://127.0.0.1/ẞ.txt\nhttp://127.0.0.1/İ.txt\nhttp://127.0.0.1/i.txt\nhttp://127.0.0.1/K.txt\nhttp://127.0.0.1/K.txt\nhttp://127.0.0.1/é.txt\nhttp://127.0.0.1/e\u{301}.txt",
        );
        assert!(preview.retarget("{name}.{ext}", &[]));
        let targets: Vec<_> = preview.rows.iter().map(|r| r.target.as_str()).collect();
        assert_eq!(
            targets,
            [
                "ß.txt",
                "ẞ (2).txt",
                "İ.txt",
                "i.txt",
                "K.txt",
                "K (2).txt",
                "é.txt",
                "e\u{301}.txt"
            ]
        );
    }

    #[test]
    fn hostile_sources_normalize_without_disclosing_authority_or_query() {
        let input = format!(
            "https://user:private-marker@例え.test:444/file.pdf?q=private-marker#hidden\nHTTPS://EXAMPLE.test:443/a?x=1#first\nhttps://example.test/a?x=1#second\nhttps://example.test/a?x=2\nhttps://例え.test/a\nhttps://xn--r8jz45g.test/a\nftp://127.0.0.1/file\njavascript:alert(1)\nfile:///bad\ndata:text/plain,invalid\nhttps://127.0.0.1/a b\nhttps://127.0.0.1/a\tb\nhttps://127.0.0.1/a\u{202e}b\nhttps://127.0.0.1/{}",
            "x".repeat(8300)
        );
        let preview = Preview::parse(&input);
        let rows = &preview.rows;
        assert_eq!(rows.len(), 14);
        assert_eq!(rows[0].status, Status::NeedsLogin);
        assert_eq!(rows[0].host, "xn--r8jz45g.test");
        assert_eq!(rows[0].name, "file.pdf");
        assert_eq!(rows[1].host, "example.test");
        assert_eq!(rows[2].status, Status::Duplicate);
        assert_eq!(rows[3].status, Status::UnknownSize);
        assert_eq!(rows[5].status, Status::Duplicate);
        assert_eq!(rows[6].status, Status::UnknownSize);
        for row in &rows[7..] {
            assert_eq!(row.status, Status::Invalid, "row {}", row.number);
        }
    }
    #[test]
    fn mixed_hundred_rows() {
        let mut input = String::from(
            "\nhttps://127.0.0.1/课程.pdf?v=1\nhttps://127.0.0.1/课程.pdf?v=1\nhttps://127.0.0.1/课程.pdf?v=2\ninvalid\nftp://user:pass@127.0.0.1/CON.txt\n",
        );
        input.push_str(&format!("https://127.0.0.1/{}.pdf\n", "长".repeat(400)));
        for n in 0..94 {
            input.push_str(&format!("https://127.0.0.1/lesson-{n}.pdf\n"));
        }
        let mut p = Preview::parse(&input);
        assert_eq!(p.rows.len(), 100);
        assert_eq!(p.rows[0].name, "课程.pdf");
        assert_eq!(p.rows[0].host, "127.0.0.1");
        assert_eq!(p.rows[1].status, Status::Duplicate);
        assert_eq!(p.rows[2].status, Status::UnknownSize);
        assert_eq!(p.rows[3].status, Status::Invalid);
        assert_eq!(p.rows[4].status, Status::NeedsLogin);
        assert_eq!(p.rows[4].target, "_CON.txt");
        assert!(p.rows[5].target.encode_utf16().count() <= 180);
        p.select_all();
        assert_eq!(p.summary(), (0, 97));
        p.cancel_selection();
        assert_eq!(p.summary(), (0, 0));
    }

    #[test]
    fn template_lock_conflicts_and_windows_names() {
        let mut p = Preview::parse(
            "https://127.0.0.1/a.pdf\nhttps://127.0.0.1/A.pdf\nhttps://127.0.0.1/b.pdf",
        );
        assert_eq!(p.rows[1].target, "A (2).pdf");
        assert!(p.retarget("Lecture-{index}.{ext}", &["lecture-01.pdf.part".into()]));
        assert_eq!(p.rows[0].target, "Lecture-01 (2).pdf");
        assert_eq!(p.rows[1].target, "Lecture-02.pdf");
        p.rows[0].manual = Some("../LPT¹.txt. \u{0007}".into());
        assert!(p.retarget("{name}.{ext}", &[]));
        assert_eq!(p.rows[0].target, "_LPT¹.txt");
        assert!(!p.retarget("../{name}", &[]));
        assert!(!p.retarget("{index:script}", &[]));
        assert_eq!(p.rows[0].target, "_LPT¹.txt");
    }

    #[test]
    fn only_chosen_names_are_sent_along() {
        let mut p = Preview::parse(
            "http://127.0.0.1/download.php?id=1\nhttp://127.0.0.1/download.php?id=2\nbad\nhttp://127.0.0.1/c.pdf\nhttp://127.0.0.1/c.pdf",
        );
        p.rows[3].manual = Some("mine.pdf".into());
        assert!(p.retarget(DEFAULT_TEMPLATE, &[]));
        p.rows[1].selected = false;
        let link = |s: &str| format!("http://127.0.0.1/{s}");
        assert_eq!(
            p.chosen(false),
            [
                (1, link("download.php?id=1"), None),
                (4, link("c.pdf"), Some("mine.pdf".into())),
            ]
        );
        assert!(p.retarget("Lesson-{index}.{ext}", &[]));
        assert_eq!(p.chosen(true)[0].2.as_deref(), Some("Lesson-01"));
        // The problems are the broken link and the repeated one.
        let shown: Vec<_> = p.visible(true).map(|r| r.number).collect();
        assert_eq!(shown, [3, 5]);
        p.cancel_selection();
        assert!(p.chosen(true).is_empty());
    }

    #[test]
    fn thousand_rows_probe_limit_and_cancel() {
        let input: String = (0..1000)
            .map(|n| format!("http://127.0.0.1/report.pdf?v={n}\n"))
            .collect();
        for _ in 0..5 {
            let start = Instant::now();
            let mut p = Preview::parse(&input);
            let preview = start.elapsed();
            assert_eq!(p.rows.len(), 1000);
            assert_eq!(p.rows[999].target, "report (1000).pdf");
            let mut probes = Probes::new(&p.rows, 4);
            let first = probes.take_ready();
            assert_eq!(first, [1, 2, 3, 4]);
            assert!(probes.take_ready().is_empty());
            assert!(probes.finish(&mut p, 1, ProbeResult::Failed));
            assert_eq!(probes.take_ready(), [5]);
            assert!(probes.finish(&mut p, 2, ProbeResult::Size(25)));
            assert_eq!(p.summary(), (25, 999));
            let start = Instant::now();
            probes.cancel();
            p.cancel_selection();
            let cancel = start.elapsed();
            assert!(probes.take_ready().is_empty());
            assert!(!probes.finish(&mut p, 5, ProbeResult::NeedsLogin));
            assert!(preview < Duration::from_secs(2));
            assert!(cancel < Duration::from_millis(100));
            println!("1000-row preview: {preview:?}, cancel: {cancel:?}, peak: 4");
        }
    }
}
