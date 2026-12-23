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
    if old.resumable && !new.resumable {
        return false;
    }
    if is_html_content_type(new.content_type.as_deref())
        && !is_html_content_type(old.content_type.as_deref())
    {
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

fn is_html_content_type(ct: Option<&str>) -> bool {
    let Some(raw) = ct else {
        return false;
    };
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base == "text/html" || base == "application/xhtml+xml"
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
        Some(old) => {
            if !relink_keeps_progress(old, new) {
                return false;
            }
            if has_progress && old.kind == TaskKind::Http {
                let strong_old = crate::recovery::is_strong_etag(old.etag.as_deref());
                let strong_new = crate::recovery::is_strong_etag(new.etag.as_deref());
                if strong_old && strong_new {
                    return old.etag.as_deref().map(str::trim)
                        == new.etag.as_deref().map(str::trim);
                }
                if old.etag.is_some() || new.etag.is_some() {
                    return false;
                }
                return old
                    .last_modified
                    .as_deref()
                    .is_some_and(|lm| !lm.trim().is_empty())
                    && old.total.is_some();
            }
            true
        }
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

    #[test]
    fn relink_rejects_range_becoming_200() {
        let old = probe(TaskKind::Http, Some(1000), Some("\"a\""));
        let mut new = probe(TaskKind::Http, Some(1000), Some("\"a\""));
        new.resumable = false;
        assert!(!relink_keeps_progress(&old, &new));
        assert!(resume_refused(&old, &new));
    }

    #[test]
    fn relink_rejects_login_page_content_type() {
        let mut old = probe(TaskKind::Http, Some(1000), Some("\"a\""));
        old.content_type = Some("application/zip".into());
        let mut new = probe(TaskKind::Http, Some(1000), Some("\"a\""));
        new.content_type = Some("text/html; charset=utf-8".into());
        assert!(!relink_keeps_progress(&old, &new));
        assert!(resume_refused(&old, &new));
    }

    #[test]
    fn relink_rejects_weak_etag_as_proof() {
        let old = probe(TaskKind::Http, Some(1000), Some("W/\"a\""));
        let new = probe(TaskKind::Http, Some(1000), Some("W/\"a\""));
        assert!(!relink_allowed(Some(&old), &new, true));
    }

    #[test]
    fn relink_allowed_rejects_missing_validators_with_progress() {
        let old = probe(TaskKind::Http, Some(1000), None);
        let new = probe(TaskKind::Http, Some(1000), None);
        assert!(!relink_allowed(Some(&old), &new, true));
        assert!(relink_allowed(Some(&old), &new, false));
    }
}
