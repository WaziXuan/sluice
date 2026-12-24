//! Batch submission over the future manager adapter. The caller owns the
//! trusted target directory and serializes access to a batch across reconnects.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use url::Url;

use crate::name::{clean_file_name, safe_child, split_extension};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    pub batch: u128,
    pub row: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Priority {
    #[default]
    Normal,
    Next,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Row {
    number: u32,
    source: String,
    name: String,
    priority: Priority,
}

impl Row {
    pub fn new(number: u32, source: &str, name: &str) -> Self {
        Self {
            number,
            source: source.into(),
            name: name.into(),
            priority: Priority::Normal,
        }
    }

    pub fn with_priority(mut self, priority: Priority) -> Self {
        self.priority = priority;
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Created(u64),
    Reused(u64),
    Skipped,
    Failed,
    /// A commit may have happened. Only lookup is safe until resolved.
    Uncertain,
}

#[derive(Debug)]
pub enum Lookup {
    Found(Outcome),
    /// Authoritative absence, including any outstanding commit for this key.
    Absent,
    Unavailable,
}

#[derive(Debug)]
pub enum Decision {
    New,
    Reuse(u64),
    Skip,
    Failed,
}

#[derive(Debug)]
pub enum Claim {
    Created(u64),
    Reused(u64),
    Replay(Outcome),
    Taken,
    Failed,
    Uncertain,
}

/// Manager-only adapter. Use an authenticated, immutable submission snapshot
/// and an application-issued batch ID. Never forward these calls from a page.
pub trait BatchSink {
    /// If correlation history was lost, return Unavailable for old keys.
    fn lookup(&mut self, key: Key) -> Lookup;

    /// 04: only a strong match with a reusable task can return Reuse.
    /// Record a Reuse or Skip receipt for this key before returning it.
    fn duplicate(&mut self, key: Key, source: &Url) -> Decision;

    /// 08: atomically check the correlation, revalidate the duplicate decision
    /// and reserve both name and name.part using the destination's comparison
    /// rules. Enqueue with the requested priority and record the receipt before
    /// returning Created. Taken and Failed imply no task or dangling claim.
    /// If the effect is unknown, return Uncertain and reconcile via lookup.
    /// Final publication must still be no-replace against external writers.
    fn claim_and_enqueue(
        &mut self,
        key: Key,
        source: &Url,
        dir: &Path,
        name: &str,
        priority: Priority,
    ) -> Claim;
}

struct Receipt {
    row: Row,
    dir: PathBuf,
    outcome: Outcome,
    name: Option<String>,
}

/// Retain one instance per batch. The actor or another single owner must
/// serialize all submissions and aborts, including from different UI callers.
pub struct Batch {
    id: u128,
    ledger: HashMap<u32, Receipt>,
    aborted: bool,
}

impl fmt::Debug for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Row")
            .field("number", &self.number)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Batch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Batch")
            .field("id", &self.id)
            .field("receipts", &self.ledger.len())
            .field("aborted", &self.aborted)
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

display_as_debug!(Key, Priority, Row, Outcome, Lookup, Decision, Claim, Batch);
impl Batch {
    pub fn new(id: u128) -> Self {
        Self {
            id,
            ledger: HashMap::new(),
            aborted: false,
        }
    }

    pub fn abort(&mut self) {
        self.aborted = true;
    }

    pub fn claimed_name(&self, row: u32) -> Option<&str> {
        self.ledger.get(&row)?.name.as_deref()
    }

    pub fn submit(
        &mut self,
        sink: &mut impl BatchSink,
        dir: &Path,
        row: &Row,
        retry_failed: bool,
    ) -> Outcome {
        if self.id == 0 || row.number == 0 {
            return Outcome::Skipped;
        }
        let previous = self.ledger.get(&row.number);
        if let Some(receipt) = previous {
            if receipt.row != *row || receipt.dir != dir {
                return Outcome::Skipped;
            }
            match receipt.outcome {
                Outcome::Uncertain => {}
                Outcome::Failed if retry_failed && !self.aborted => {}
                outcome => return outcome,
            }
        }

        let key = Key {
            batch: self.id,
            row: row.number,
        };
        let (outcome, name) = match sink.lookup(key) {
            Lookup::Found(Outcome::Failed) if retry_failed && !self.aborted => {
                Self::enqueue(sink, key, dir, row)
            }
            Lookup::Found(outcome) => (outcome, None),
            Lookup::Unavailable => (Outcome::Uncertain, None),
            Lookup::Absent if previous.is_some_and(|r| r.outcome == Outcome::Uncertain) => {
                (Outcome::Failed, None)
            }
            Lookup::Absent if retry_failed && previous.is_none() => return Outcome::Skipped,
            Lookup::Absent if self.aborted => (Outcome::Skipped, None),
            Lookup::Absent => Self::enqueue(sink, key, dir, row),
        };
        self.ledger.insert(
            row.number,
            Receipt {
                row: row.clone(),
                dir: dir.to_owned(),
                outcome,
                name,
            },
        );
        outcome
    }

    fn enqueue(
        sink: &mut impl BatchSink,
        key: Key,
        dir: &Path,
        row: &Row,
    ) -> (Outcome, Option<String>) {
        let Some(source) = valid_source(&row.source) else {
            return (Outcome::Skipped, None);
        };
        match sink.duplicate(key, &source) {
            Decision::Reuse(id) => return (Outcome::Reused(id), None),
            Decision::Skip => return (Outcome::Skipped, None),
            Decision::Failed => return (Outcome::Failed, None),
            Decision::New => {}
        }
        if row.name.len() > 8192 {
            return (Outcome::Skipped, None);
        }
        let display_safe: String = row.name.chars().filter(|ch| {
            !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }).collect();
        let mut base = clean_file_name(&display_safe);
        if base.eq_ignore_ascii_case(".part") {
            base.insert_str(0, "download");
        }
        let budget = target_budget(dir);
        for index in 1..=10_000 {
            let Some(name) = fit_candidate(&base, index, budget) else {
                return (Outcome::Failed, None);
            };
            if safe_child(dir, &name).is_none() {
                return (Outcome::Failed, None);
            }
            match sink.claim_and_enqueue(key, &source, dir, &name, row.priority) {
                Claim::Created(id) => return (Outcome::Created(id), Some(name)),
                Claim::Reused(id) => return (Outcome::Reused(id), None),
                Claim::Replay(outcome) => return (outcome, None),
                Claim::Taken => {}
                Claim::Failed => return (Outcome::Failed, None),
                Claim::Uncertain => return (Outcome::Uncertain, None),
            }
        }
        (Outcome::Failed, None)
    }
}

/// Legacy Windows paths have room for 259 UTF-16 units before the NUL.
fn target_budget(dir: &Path) -> usize {
    let companion = dir.join(".part");
    #[cfg(windows)]
    let used = {
        use std::os::windows::ffi::OsStrExt;
        companion.as_os_str().encode_wide().count()
    };
    #[cfg(not(windows))]
    let used = companion.to_string_lossy().encode_utf16().count();
    259usize.saturating_sub(used).min(180)
}

fn fit_candidate(base: &str, index: u32, budget: usize) -> Option<String> {
    let (stem, ext) = split_extension(base);
    let suffix = if index == 1 {
        String::new()
    } else {
        format!(" ({index})")
    };
    let extension = if ext.is_empty() {
        String::new()
    } else {
        format!(".{ext}")
    };
    let available = budget.checked_sub(suffix.len() + extension.encode_utf16().count())?;
    let cropped = if stem.encode_utf16().count() <= available {
        stem
    } else {
        // Reserve one unit in case cropping exposes a Windows device name.
        let mut remaining = available.checked_sub(1)?;
        let end = stem
            .char_indices()
            .find_map(|(offset, ch)| match remaining.checked_sub(ch.len_utf16()) {
                Some(next) => {
                    remaining = next;
                    None
                }
                None => Some(offset),
            })
            .unwrap_or(stem.len());
        stem[..end].trim_end_matches(['.', ' '])
    };
    let cropped = if cropped.is_empty() { "_" } else { cropped };
    let candidate = clean_file_name(&format!("{cropped}{suffix}{extension}"));
    (candidate.encode_utf16().count() <= budget).then_some(candidate)
}

fn unsafe_source_char(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
fn valid_source(input: &str) -> Option<Url> {
    let input = input.trim_matches(' ');
    if input.len() > 8192 || input.chars().any(unsafe_source_char) {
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
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}
impl Key {
    fn stored(self, outcome: sluice_store::BatchRowOutcome) -> sluice_store::BatchRowRecord {
        sluice_store::BatchRowRecord {
            batch: self.batch.to_be_bytes(),
            row: self.row,
            outcome,
        }
    }
}

impl crate::actor::Actor {
    pub(crate) fn lookup_batch_row(
        &self,
        batch: &str,
        row: u32,
    ) -> sluice_core::Result<sluice_core::protocol::Reply> {
        use sluice_core::protocol::{BatchRowStatus as Status, Reply};
        use sluice_core::{Error, ErrorKind, TaskId};

        let invalid = || Error::new(ErrorKind::InvalidInput, "无法查询批次：批次号或行号无效");
        if batch.len() != 32 || !batch.bytes().all(|byte| byte.is_ascii_hexdigit()) || row == 0 {
            return Err(invalid());
        }
        let batch = u128::from_str_radix(batch, 16).map_err(|_| invalid())?;
        if batch == 0 {
            return Err(invalid());
        }
        let (status, task) = match self.batch_lookup(Key { batch, row }) {
            Lookup::Found(Outcome::Created(id)) => (Status::Created, Some(TaskId(id))),
            Lookup::Found(Outcome::Reused(id)) => (Status::Reused, Some(TaskId(id))),
            Lookup::Found(Outcome::Skipped) => (Status::Skipped, None),
            Lookup::Found(Outcome::Failed) => (Status::Failed, None),
            Lookup::Found(Outcome::Uncertain) | Lookup::Unavailable => (Status::Unavailable, None),
            Lookup::Absent => (Status::Absent, None),
        };
        Ok(Reply::BatchRow { status, task })
    }

    pub(crate) fn batch_lookup(&self, key: Key) -> Lookup {
        use sluice_store::BatchRowOutcome;
        let Ok(Some(rows)) = self.store.batch_rows() else {
            return Lookup::Unavailable;
        };
        let batch = key.batch.to_be_bytes();
        let legacy = rows.iter().any(|row| row.batch == [0; 16] && row.row == 0);
        let registered = rows.iter().any(|row| row.batch == batch);
        let live = |id: sluice_core::TaskId| {
            self.tasks
                .get(&id)
                .is_some_and(|task| task.removing.is_none())
        };
        match rows
            .into_iter()
            .find(|row| row.batch == key.batch.to_be_bytes() && row.row == key.row)
            .map(|row| row.outcome)
        {
            Some(BatchRowOutcome::Created(id)) if live(id) => Lookup::Found(Outcome::Created(id.0)),
            Some(BatchRowOutcome::Reused(id)) if live(id) => Lookup::Found(Outcome::Reused(id.0)),
            Some(BatchRowOutcome::Skipped) => Lookup::Found(Outcome::Skipped),
            Some(_) => Lookup::Unavailable,
            None if legacy && !registered => Lookup::Unavailable,
            None => Lookup::Absent,
        }
    }

    pub(crate) fn fresh_batch(&mut self) -> sluice_core::Result<Batch> {
        let token = crate::recovery::mint_session_ref();
        let digest = crate::identity::Digest::from_bytes(token.as_bytes()).into_array();
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&digest[..16]);
        let key = Key {
            batch: u128::from_be_bytes(bytes),
            row: 0,
        };
        self.store
            .put_batch_row(key.stored(sluice_store::BatchRowOutcome::Skipped))?;
        Ok(Batch::new(key.batch))
    }

    pub(crate) fn batch_duplicate_receipt(&mut self, key: Key, decision: Decision) -> Decision {
        use sluice_core::TaskId;
        use sluice_store::BatchRowOutcome;
        match self.batch_lookup(key) {
            Lookup::Found(Outcome::Created(id) | Outcome::Reused(id)) => {
                return Decision::Reuse(id);
            }
            Lookup::Found(Outcome::Skipped) => return Decision::Skip,
            Lookup::Found(_) | Lookup::Unavailable => return Decision::Failed,
            Lookup::Absent => {}
        }
        let outcome = match decision {
            Decision::Reuse(id)
                if self
                    .tasks
                    .get(&TaskId(id))
                    .is_some_and(|task| task.removing.is_none()) =>
            {
                BatchRowOutcome::Reused(TaskId(id))
            }
            Decision::Reuse(_) => return Decision::Failed,
            Decision::Skip => BatchRowOutcome::Skipped,
            other => return other,
        };
        match self.store.put_batch_row(key.stored(outcome)) {
            Ok(()) => decision,
            Err(_) => Decision::Failed,
        }
    }

    pub(crate) fn enqueue_batch(
        &mut self,
        key: Key,
        request: sluice_core::RequestSpec,
        dir: PathBuf,
        name: String,
        priority: Priority,
    ) -> Claim {
        use crate::commands::NewSpec;
        use sluice_core::{TaskState, protocol::Reply};
        match self.batch_lookup(key) {
            Lookup::Found(outcome) => return Claim::Replay(outcome),
            Lookup::Unavailable => return Claim::Uncertain,
            Lookup::Absent => {}
        }
        if crate::capture::checked_url(&request).is_err() {
            return Claim::Failed;
        }
        self.batch_write = Some((key, priority));
        let result = self.create_task(NewSpec {
            request,
            kind: None,
            dir: Some(dir),
            file_name: Some(name),
            name_is_title: false,
            connections: None,
            variant: None,
            state: TaskState::Queued,
            total_hint: None,
            speed_limit: 0,
            probe_in_background: false,
            looked: None,
        });
        self.batch_write = None;
        match result {
            Ok(Reply::Task { task }) => Claim::Created(task.id.0),
            _ if matches!(self.batch_lookup(key), Lookup::Absent) => Claim::Failed,
            _ => Claim::Uncertain,
        }
    }

    pub(crate) fn reserve_batch(&self, id: sluice_core::TaskId) -> sluice_core::Result<()> {
        if !self.tasks.contains_key(&id)
            && let Some((key, _)) = self.batch_write
        {
            self.store
                .put_batch_row(key.stored(sluice_store::BatchRowOutcome::Created(id)))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submission_public_formats_redact_sensitive_input() {
        fn clean(value: &(impl std::fmt::Debug + std::fmt::Display)) {
            for text in [format!("{value:?}"), format!("{value}")] {
                assert!(!text.contains("private-marker") && !text.contains("https://"));
            }
        }
        let mut batch = Batch::new(27);
        let row = Row::new(
            1,
            "https://127.0.0.1/file?token=private-marker",
            "private-marker.pdf",
        );
        let dir = Path::new("private-marker");
        let mut sink = Fake::default();
        let outcome = batch.submit(&mut sink, dir, &row, false);
        clean(&Key { batch: 27, row: 1 });
        clean(&Priority::Next);
        clean(&row);
        clean(&batch);
        for outcome in [
            outcome,
            Outcome::Reused(1),
            Outcome::Skipped,
            Outcome::Failed,
            Outcome::Uncertain,
        ] {
            clean(&outcome);
        }
        for lookup in [Lookup::Found(outcome), Lookup::Absent, Lookup::Unavailable] {
            clean(&lookup);
        }
        for decision in [
            Decision::New,
            Decision::Reuse(1),
            Decision::Skip,
            Decision::Failed,
        ] {
            clean(&decision);
        }
        for claim in [
            Claim::Created(1),
            Claim::Reused(1),
            Claim::Replay(outcome),
            Claim::Taken,
            Claim::Failed,
            Claim::Uncertain,
        ] {
            clean(&claim);
        }
    }

    #[test]
    fn claim_uses_injected_unicode_name_comparison() {
        let mut batch = Batch::new(28);
        let mut sink = Fake::default();
        let dir = Path::new("chosen");
        for (index, (name, claimed)) in [
            ("ß.txt", "ß.txt"),
            ("ẞ.txt", "ẞ (2).txt"),
            ("İ.txt", "İ.txt"),
            ("i.txt", "i.txt"),
            ("K.txt", "K.txt"),
            ("K.txt", "K (2).txt"),
            ("é.txt", "é.txt"),
            ("e\u{301}.txt", "e\u{301}.txt"),
        ]
        .into_iter()
        .enumerate()
        {
            let n = index as u32 + 1;
            let row = Row::new(n, "http://127.0.0.1/file", name);
            assert_eq!(
                batch.submit(&mut sink, dir, &row, false),
                Outcome::Created(u64::from(n))
            );
            assert_eq!(batch.claimed_name(n), Some(claimed));
        }
    }
    #[test]
    fn hostile_claim_windows_components() {
        let mut sink = Fake::default();
        let mut batch = Batch::new(21);
        let dir = Path::new("chosen");
        for (index, (raw, safe)) in [
            (" tail.txt...  ", "tail.txt"),
            ("CON.txt", "_CON.txt"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("COM1", "_COM1"),
            ("LPT9.pdf", "_LPT9.pdf"),
            ("COM¹.dat", "_COM¹.dat"),
            ("a.txt:evil", "a.txt_evil"),
            ("a.txt::$DATA", "a.txt__$DATA"),
            (" ... ", "download"),
            // The dots-only row already owns download and its companion.
            (".part", "download (2).part"),
        ]
        .into_iter()
        .enumerate()
        {
            let number = index as u32 + 1;
            let row = Row::new(number, "https://127.0.0.1/a", raw);
            assert_eq!(
                batch.submit(&mut sink, dir, &row, false),
                Outcome::Created(u64::from(number))
            );
            assert_eq!(batch.claimed_name(number), Some(safe));
        }
    }

    #[test]
    fn claim_budgets_directory_part_suffix_and_complete_utf16_characters() {
        let mut sink = Fake::default();
        let mut batch = Batch::new(22);
        let dir = PathBuf::from(format!("C:\\{}", "d".repeat(220)));
        let name = format!("{}.pdf", "😀".repeat(130));
        for number in 1..=2 {
            let row = Row::new(number, "https://127.0.0.1/a", &name);
            assert_eq!(
                batch.submit(&mut sink, &dir, &row, false),
                Outcome::Created(u64::from(number))
            );
            let target = batch.claimed_name(number).unwrap();
            assert!(target.ends_with(".pdf") && !target.contains('\u{fffd}'));
            let part = dir.join(format!("{target}.part"));
            assert!(part.to_string_lossy().encode_utf16().count() <= 259);
        }
        let impossible = PathBuf::from(format!("C:\\{}", "d".repeat(255)));
        let row = Row::new(3, "https://127.0.0.1/a", "file.pdf");
        assert_eq!(
            batch.submit(&mut sink, &impossible, &row, false),
            Outcome::Failed
        );
        assert_eq!(sink.created, 2);
    }

    #[test]
    fn hostile_claim_sources_match_preview_protocol_rules() {
        let mut sink = Fake::default();
        let mut batch = Batch::new(23);
        let dir = Path::new("chosen");
        for (index, source) in [
            "javascript:alert(1)".to_owned(),
            "file:///bad".into(),
            "data:text/plain,bad".into(),
            "https://name:private-marker@127.0.0.1/a".into(),
            "https://127.0.0.1/a b".into(),
            "https://127.0.0.1/a\tb".into(),
            "https://127.0.0.1/a\u{202e}b".into(),
            format!("https://127.0.0.1/{}", "x".repeat(8300)),
        ]
        .into_iter()
        .enumerate()
        {
            let row = Row::new(index as u32 + 1, &source, "safe.pdf");
            assert_eq!(batch.submit(&mut sink, dir, &row, false), Outcome::Skipped);
        }
        let ftp = Row::new(9, "ftp://127.0.0.1/file", "safe.pdf");
        assert_eq!(
            batch.submit(&mut sink, dir, &ftp, false),
            Outcome::Created(1)
        );
    }

    #[test]
    fn correlation_rejects_changed_payload_and_directory_after_abort() {
        let mut batch = Batch::new(24);
        let mut sink = Fake::default();
        let dir = Path::new("chosen");
        let row = Row::new(1, "https://127.0.0.1/a", "file");
        let altered = Row::new(1, "https://127.0.0.1/b", "other");
        assert_eq!(
            batch.submit(&mut sink, dir, &row, false),
            Outcome::Created(1)
        );
        batch.abort();
        assert_eq!(
            batch.submit(&mut sink, dir, &altered, false),
            Outcome::Skipped
        );
        assert_eq!(
            batch.submit(&mut sink, Path::new("other"), &row, false),
            Outcome::Skipped
        );
        assert_eq!(
            batch.submit(&mut sink, dir, &row, false),
            Outcome::Created(1)
        );
        assert_eq!(sink.created, 1);
    }

    #[test]
    fn uncertain_absent_requires_explicit_retry_and_found_remains_idempotent() {
        let mut batch = Batch::new(25);
        let mut sink = Fake {
            drop_commit: true,
            ..Fake::default()
        };
        let dir = Path::new("chosen");
        let row = Row::new(1, "https://127.0.0.1/a", "file");
        assert_eq!(
            batch.submit(&mut sink, dir, &row, false),
            Outcome::Uncertain
        );
        assert_eq!(batch.submit(&mut sink, dir, &row, true), Outcome::Failed);
        assert_eq!(batch.submit(&mut sink, dir, &row, false), Outcome::Failed);
        assert_eq!(sink.created, 0);
        assert_eq!(
            batch.submit(&mut sink, dir, &row, true),
            Outcome::Created(1)
        );
        let mut reconnected = Batch::new(25);
        assert_eq!(
            reconnected.submit(&mut sink, dir, &row, true),
            Outcome::Created(1)
        );
        assert_eq!(sink.created, 1);
    }

    #[test]
    fn concurrent_double_click_replays_one_task() {
        use std::sync::{Barrier, Mutex};
        let gate = Barrier::new(2);
        let session = Mutex::new((Batch::new(26), Fake::default()));
        std::thread::scope(|scope| {
            let submit = || {
                let row = Row::new(1, "https://127.0.0.1/a", "file");
                gate.wait();
                let (batch, sink) = &mut *session.lock().unwrap();
                batch.submit(sink, Path::new("chosen"), &row, false)
            };
            let left = scope.spawn(submit);
            let right = scope.spawn(submit);
            assert_eq!(left.join().unwrap(), Outcome::Created(1));
            assert_eq!(right.join().unwrap(), Outcome::Created(1));
        });
        assert_eq!(session.into_inner().unwrap().1.created, 1);
    }
    #[test]
    fn commit_claims_namespace_and_reconciles_lost_receipt() {
        let mut sink = Fake::default();
        sink.paths.extend(["report.pdf.part".into()]);
        sink.lose_reply = true;
        sink.racing_file = Some("report (2).pdf".into());
        let mut batch = Batch::new(9);
        let first = Row::new(1, "https://127.0.0.1/a", "../Report.pdf");
        let second = Row::new(2, "https://127.0.0.1/b", "report.pdf");
        let dir = Path::new("chosen");
        assert_eq!(
            batch.submit(&mut sink, dir, &first, false),
            Outcome::Uncertain
        );
        assert_eq!(
            batch.submit(&mut sink, dir, &first, false),
            Outcome::Created(1)
        );
        assert_eq!(
            batch.submit(&mut sink, dir, &second, false),
            Outcome::Created(2)
        );
        assert!(sink.paths.contains("report (3).pdf"));
        assert!(sink.paths.contains("report (4).pdf"));
        assert_eq!(sink.created, 2);
        let mut restarted = Batch::new(9);
        assert_eq!(
            restarted.submit(&mut sink, dir, &first, true),
            Outcome::Created(1)
        );
        assert_eq!(sink.created, 2);
    }

    #[test]
    fn retry_only_failed_and_abort_only_unsubmitted() {
        let mut batch = Batch::new(3);
        let mut sink = Fake {
            fail_next: true,
            ..Fake::default()
        };
        let dir = Path::new("chosen");
        let first = Row::new(1, "https://127.0.0.1/a", "a");
        let second = Row::new(2, "https://127.0.0.1/b", "b");
        let bad = Row::new(3, "file:///no", "c");
        assert_eq!(batch.submit(&mut sink, dir, &first, false), Outcome::Failed);
        assert_eq!(batch.submit(&mut sink, dir, &first, false), Outcome::Failed);
        assert_eq!(
            batch.submit(&mut sink, dir, &first, true),
            Outcome::Created(1)
        );
        assert_eq!(batch.submit(&mut sink, dir, &bad, false), Outcome::Skipped);
        batch.abort();
        assert_eq!(
            batch.submit(&mut sink, dir, &first, true),
            Outcome::Created(1)
        );
        assert_eq!(
            batch.submit(&mut sink, dir, &second, false),
            Outcome::Skipped
        );
        assert_eq!(sink.created, 1);
    }

    #[test]
    fn retry_does_not_consume_an_unsubmitted_row() {
        let mut batch = Batch::new(11);
        let mut sink = Fake::default();
        let row = Row::new(1, "https://127.0.0.1/a", "file");
        let dir = Path::new("chosen");
        assert_eq!(batch.submit(&mut sink, dir, &row, true), Outcome::Skipped);
        assert_eq!(
            batch.submit(&mut sink, dir, &row, false),
            Outcome::Created(1)
        );
    }

    #[test]
    fn forged_row_cannot_change_payload_and_filename_cannot_spoof_extension() {
        let mut batch = Batch::new(12);
        let mut sink = Fake::default();
        let dir = Path::new("chosen");
        let first = Row::new(1, "https://127.0.0.1/a", "../run\u{202e}fdp.exe");
        let changed = Row::new(1, "https://127.0.0.1/b", "other.exe");
        assert_eq!(
            batch.submit(&mut sink, dir, &first, false),
            Outcome::Created(1)
        );
        assert_eq!(batch.claimed_name(1), Some("runfdp.exe"));
        assert_eq!(
            batch.submit(&mut sink, dir, &changed, true),
            Outcome::Skipped
        );
        assert_eq!(sink.created, 1);
    }
    #[test]
    fn hundred_correlations_reconcile_outcomes() {
        let mut sink = Fake::default();
        let mut batch = Batch::new(13);
        let dir = Path::new("chosen");
        let mut counts = [0; 4];
        for number in 1..=100 {
            let source = match number {
                1 => "https://127.0.0.1/reuse".to_owned(),
                2 => "invalid".to_owned(),
                _ => format!("https://127.0.0.1/document?v={number}"),
            };
            sink.fail_next = number == 3;
            let row = Row::new(number, &source, &format!("document-{number}"));
            let result = batch.submit(&mut sink, dir, &row, false);
            counts[match result {
                Outcome::Created(_) => 0,
                Outcome::Reused(_) => 1,
                Outcome::Skipped => 2,
                Outcome::Failed => 3,
                Outcome::Uncertain => panic!("unexpected uncertain receipt"),
            }] += 1;
            assert_eq!(batch.submit(&mut sink, dir, &row, false), result);
        }
        assert_eq!(counts, [97, 1, 1, 1]);
        let mut restarted = Batch::new(13);
        let reused = Row::new(1, "https://127.0.0.1/reuse", "document-1");
        assert_eq!(
            restarted.submit(&mut sink, dir, &reused, true),
            Outcome::Reused(500)
        );
        let failed = Row::new(3, "https://127.0.0.1/document?v=3", "document-3");
        assert_eq!(
            restarted.submit(&mut sink, dir, &failed, true),
            Outcome::Created(98)
        );
        assert_eq!(sink.created, 98);
    }

    #[test]
    fn restart_with_unavailable_history_does_not_enqueue() {
        let mut sink = Fake {
            unavailable: true,
            ..Fake::default()
        };
        let mut batch = Batch::new(14);
        let row = Row::new(1, "https://127.0.0.1/a", "file.pdf");
        let dir = Path::new("chosen");
        assert_eq!(
            batch.submit(&mut sink, dir, &row, false),
            Outcome::Uncertain
        );
        assert_eq!(batch.submit(&mut sink, dir, &row, true), Outcome::Uncertain);
        assert_eq!(sink.created, 0);
    }
    #[derive(Default)]
    struct Fake {
        paths: std::collections::HashSet<String>,
        receipts: HashMap<Key, Outcome>,
        created: u64,
        fail_next: bool,
        lose_reply: bool,
        drop_commit: bool,
        racing_file: Option<String>,
        unavailable: bool,
    }

    impl BatchSink for Fake {
        fn lookup(&mut self, key: Key) -> Lookup {
            if self.unavailable {
                return Lookup::Unavailable;
            }
            self.receipts
                .get(&key)
                .cloned()
                .map_or(Lookup::Absent, Lookup::Found)
        }

        fn duplicate(&mut self, key: Key, url: &Url) -> Decision {
            if url.path() == "/reuse" {
                self.receipts.insert(key, Outcome::Reused(500));
                return Decision::Reuse(500);
            }
            Decision::New
        }

        fn claim_and_enqueue(
            &mut self,
            key: Key,
            _: &Url,
            _: &Path,
            name: &str,
            _: Priority,
        ) -> Claim {
            if let Some(&outcome) = self.receipts.get(&key)
                && outcome != Outcome::Failed
            {
                return Claim::Replay(outcome);
            }
            if std::mem::take(&mut self.fail_next) {
                self.receipts.insert(key, Outcome::Failed);
                return Claim::Failed;
            }
            if std::mem::take(&mut self.drop_commit) {
                return Claim::Uncertain;
            }
            let name = name.to_lowercase().to_uppercase().to_lowercase();
            let part = format!("{name}.part");
            if self.racing_file.as_deref() == Some(&name) {
                self.paths.insert(self.racing_file.take().unwrap());
            }
            if self.paths.contains(&name) || self.paths.contains(&part) {
                return Claim::Taken;
            }
            self.paths.extend([name, part]);
            self.created += 1;
            self.receipts.insert(key, Outcome::Created(self.created));
            if std::mem::take(&mut self.lose_reply) {
                return Claim::Uncertain;
            }
            Claim::Created(self.created)
        }
    }
}
