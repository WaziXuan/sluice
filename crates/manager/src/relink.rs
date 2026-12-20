//! Relink rule: keep existing progress only when the new link is provably the
//! same file as the old one (same size, and same ETag when the old probe had one).

use sluice_core::{Error, ErrorKind, ProbeInfo, TaskKind, TaskState};

/// Only a task that stands still can get a new link.
pub(crate) fn can_relink(state: &TaskState) -> bool {
    matches!(state, TaskState::Paused | TaskState::Failed { .. })
}

pub(crate) fn refused() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "无法更换链接：只有暂停或失败的任务可以更换链接",
    )
}

/// True when the bytes already downloaded can still be reused.
pub(crate) fn relink_keeps_progress(old: &ProbeInfo, new: &ProbeInfo) -> bool {
    if old.kind != new.kind {
        return false;
    }
    if old.total != new.total {
        return false;
    }
    if let Some(old_etag) = old.etag.as_deref() {
        // The old probe pinned a version: the new one must match it exactly.
        if new.etag.as_deref() != Some(old_etag) {
            return false;
        }
    }
    if let Some(old_lm) = old.last_modified.as_deref()
        && new.last_modified.as_deref() != Some(old_lm)
    {
        return false;
    }
    true
}

/// Whether a task must not go on because the file is another one now. Only saved HTTP
/// ranges can end up mixed: other HTTP downloads start from zero anyway, and the HLS
/// engine compares the playlist itself.
pub(crate) fn resume_refused(old: &ProbeInfo, new: &ProbeInfo) -> bool {
    old.kind != new.kind
        || (old.kind == TaskKind::Http && old.resumable && !relink_keeps_progress(old, new))
}

/// Relink rule with the old probe possibly missing (the task failed before it
/// was ever probed, or a stored task lost its probe). Without a baseline the
/// link can only be swapped when there is no progress to protect.
pub(crate) fn relink_allowed(old: Option<&ProbeInfo>, new: &ProbeInfo, has_progress: bool) -> bool {
    match old {
        Some(old) => relink_keeps_progress(old, new),
        None => !has_progress,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(kind: TaskKind, total: Option<u64>, etag: Option<&str>) -> ProbeInfo {
        ProbeInfo {
            kind,
            file_name: "file.bin".into(),
            total,
            resumable: true,
            content_type: None,
            etag: etag.map(str::to_string),
            last_modified: None,
            variants: Vec::new(),
        }
    }

    #[test]
    fn relink_keep_table() {
        use TaskKind::{Hls, Http};
        let table = [
            // old, new, expected
            (
                probe(Http, Some(1000), Some("\"a\"")),
                probe(Http, Some(1000), Some("\"a\"")),
                true,
            ),
            (
                probe(Http, Some(1000), Some("\"a\"")),
                probe(Http, Some(1000), Some("\"b\"")),
                false,
            ),
            (
                probe(Http, Some(1000), Some("\"a\"")),
                probe(Http, Some(1000), None),
                false,
            ),
            (
                probe(Http, Some(1000), Some("\"a\"")),
                probe(Http, Some(999), Some("\"a\"")),
                false,
            ),
            (
                probe(Http, Some(1000), None),
                probe(Http, Some(1000), Some("\"b\"")),
                true,
            ),
            (
                probe(Http, Some(1000), None),
                probe(Http, Some(1000), None),
                true,
            ),
            (
                probe(Http, Some(1000), None),
                probe(Http, Some(1001), None),
                false,
            ),
            (probe(Http, None, None), probe(Http, None, None), true),
            (probe(Http, None, None), probe(Http, Some(10), None), false),
            (
                probe(Http, Some(1000), Some("\"a\"")),
                probe(Hls, Some(1000), Some("\"a\"")),
                false,
            ),
            (
                probe(Hls, Some(1000), Some("\"a\"")),
                probe(Hls, Some(1000), Some("\"a\"")),
                true,
            ),
        ];
        for (i, (old, new, want)) in table.into_iter().enumerate() {
            assert_eq!(relink_keeps_progress(&old, &new), want, "case {i}");
        }
    }

    #[test]
    fn hls_tasks_keep_progress_when_identical() {
        assert!(relink_keeps_progress(
            &probe(TaskKind::Hls, None, None),
            &probe(TaskKind::Hls, None, None)
        ));
    }

    #[test]
    fn missing_old_probe_only_allows_relink_without_progress() {
        let new = probe(TaskKind::Http, Some(1000), Some("\"a\""));
        assert!(relink_allowed(None, &new, false));
        assert!(!relink_allowed(None, &new, true));
        assert!(relink_allowed(Some(&new), &new, true));
        let changed = probe(TaskKind::Http, Some(999), Some("\"a\""));
        assert!(!relink_allowed(Some(&new), &changed, true));

        let mut lm_old = probe(TaskKind::Http, Some(1000), None);
        lm_old.last_modified = Some("Mon, 01 Jan 2024 00:00:00 GMT".into());
        let mut lm_new = probe(TaskKind::Http, Some(1000), None);
        lm_new.last_modified = Some("Tue, 02 Jan 2024 00:00:00 GMT".into());
        assert!(!relink_keeps_progress(&lm_old, &lm_new));
        assert!(relink_keeps_progress(&lm_old, &lm_old));
    }
}
