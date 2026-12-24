//! Integration and decision-table tests for task 04 (duplicate identity).

mod common;

use std::time::Duration;

use common::*;
use sluice_core::protocol::{Capture, Command, Reply};
use sluice_core::{
    CaptureMode, ErrorKind, ProbeInfo, RequestSpec, Settings, TaskId, TaskKind, TaskState,
};
use sluice_manager::identity::{
    CandidateAction, CandidateSnapshot, CaptureIntent, CaptureRequest, CorrelationHit, Digest,
    DuplicateOutcome, DuplicateRequest, EtagStrength, IdentityEvidence, PolicyOutcome,
    RevalidateResult, SourceIdentity, UncertaintyReason, VersionMatch, compare_content_for_relink,
    compare_sources, decide_duplicate, parse_etag, revalidate_candidate_action,
};

fn fast_settings(capture: CaptureMode) -> Settings {
    Settings {
        capture,
        capture_min_bytes: 0,
        connections: 4,
        max_active: 3,
        ..Settings::default()
    }
}

fn http_probe(
    file_name: &str,
    total: Option<u64>,
    etag: Option<&str>,
    lm: Option<&str>,
) -> ProbeInfo {
    ProbeInfo {
        kind: TaskKind::Http,
        file_name: file_name.to_string(),
        total,
        resumable: true,
        content_type: Some("application/octet-stream".to_string()),
        etag: etag.map(str::to_string),
        last_modified: lm.map(str::to_string),
        variants: Vec::new(),
    }
}

fn hls_probe_info(file_name: &str) -> ProbeInfo {
    ProbeInfo {
        kind: TaskKind::Hls,
        file_name: file_name.to_string(),
        total: None,
        resumable: false,
        content_type: Some("application/vnd.apple.mpegurl".to_string()),
        etag: None,
        last_modified: None,
        variants: Vec::new(),
    }
}

fn capture_req(
    url: &str,
    file_name: Option<&str>,
    size: Option<u64>,
    explicit: bool,
    correlation: Option<&str>,
    intent: CaptureIntent,
    probe: Option<ProbeInfo>,
) -> CaptureRequest {
    CaptureRequest {
        capture: Capture {
            request: RequestSpec::new(url),
            kind: None,
            file_name: file_name.map(str::to_string),
            size,
            page_title: None,
            site: None,
            site_mode: None,
            quiet: false,
            relink: None,
            correlation: None,
            save_anyway: false,
            variant: None,
            track: None,
            explicit,
        },
        correlation: correlation.map(str::to_string),
        intent,
        probe,
        variant: None,
        track: None,
        playlist_digest: None,
    }
}

fn snap(
    id: u64,
    rev: u64,
    state: TaskState,
    identity: SourceIdentity,
    done: u64,
    target_exists: Option<bool>,
    file_name: &str,
) -> CandidateSnapshot {
    let total = identity.total;
    CandidateSnapshot {
        id: TaskId(id),
        rev,
        state,
        identity,
        done,
        total,
        bytes_per_sec: 0,
        finished_unix: Some(1_700_000_010),
        file_name: file_name.to_string(),
        target_exists,
        target_size: None,
        part_exists: Some(done > 0),
    }
}

#[test]
fn etag_parser_distinguishes_strong_and_weak() {
    assert_eq!(
        parse_etag("\"abc123\""),
        Some(EtagStrength::Strong("\"abc123\"".to_string()))
    );
    assert_eq!(
        parse_etag("W/\"abc123\""),
        Some(EtagStrength::Weak("W/\"abc123\"".to_string()))
    );
    assert_eq!(
        parse_etag("w/\"abc123\""),
        Some(EtagStrength::Weak("w/\"abc123\"".to_string()))
    );
    assert_eq!(
        parse_etag("unquoted"),
        Some(EtagStrength::Weak("unquoted".to_string()))
    );
    assert_eq!(parse_etag("\"\""), None);
    assert_eq!(parse_etag("   "), None);
}

#[test]
fn decision_table_policy_first_and_correlation_replay() {
    let req_spec = RequestSpec::new("https://cdn.test/a.bin?sig=1");
    let probe = http_probe("a.bin", Some(100), Some("\"v1\""), None);
    let id_a = SourceIdentity::from_parts(
        &req_spec,
        TaskKind::Http,
        Some("a.bin"),
        Some(100),
        Some(&probe),
        None,
        None,
        None,
    );
    let active = snap(1, 3, TaskState::Running, id_a.clone(), 40, None, "a.bin");
    let corr = CorrelationHit {
        disposition: DuplicateOutcome::ReusedActive,
        task_id: Some(TaskId(1)),
    };

    // Policy Decline always wins over correlation, short cache, and strong match.
    let declined = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Decline,
        correlation_hit: Some(&corr),
        short_cache_hit: Some((TaskId(1), 3)),
        intent: CaptureIntent::Normal,
        incoming: &id_a,
        candidates: std::slice::from_ref(&active),
    });
    assert_eq!(declined.outcome, DuplicateOutcome::Declined);
    assert!(!declined.creates_task);
    assert!(!declined.swallows_click);

    // Same correlation id replays original disposition without creating a task.
    let replay = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: Some(&corr),
        short_cache_hit: None,
        intent: CaptureIntent::SaveAnyway,
        incoming: &id_a,
        candidates: &[],
    });
    assert_eq!(replay.outcome, DuplicateOutcome::ReplayCorrelation);
    assert_eq!(replay.candidate_id, Some(TaskId(1)));
    assert_eq!(replay.evidence, IdentityEvidence::SameCorrelation);
    assert!(!replay.creates_task);
    assert!(replay.swallows_click);

    // Declined correlation replay must still not swallow the click.
    let declined_replay = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: Some(&CorrelationHit {
            disposition: DuplicateOutcome::Declined,
            task_id: None,
        }),
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_a,
        candidates: std::slice::from_ref(&active),
    });
    assert_eq!(declined_replay.outcome, DuplicateOutcome::ReplayCorrelation);
    assert!(!declined_replay.creates_task);
    assert!(!declined_replay.swallows_click);

    // Explicit SaveAnyway with a new correlation creates exactly one new copy.
    let copy = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: Some((TaskId(1), 3)),
        intent: CaptureIntent::SaveAnyway,
        incoming: &id_a,
        candidates: std::slice::from_ref(&active),
    });
    assert_eq!(copy.outcome, DuplicateOutcome::CreateNewCopy);
    assert!(copy.creates_task);
    assert!(!copy.swallows_click);
}

#[test]
fn decision_table_weak_evidence_never_swallows_click() {
    let url_a = RequestSpec::new("https://cdn.test/file.bin?sig=ALPHA_SECRET");
    let url_b = RequestSpec::new("https://cdn.test/file.bin?sig=BETA_SECRET");
    let url_other = RequestSpec::new("https://other.test/file.bin");
    let strong_v1 = http_probe("file.bin", Some(5000), Some("\"v1\""), None);
    let strong_v2 = http_probe("file.bin", Some(5000), Some("\"v2\""), None);
    let weak_etag = http_probe("file.bin", Some(5000), Some("W/\"same\""), None);
    let no_val = http_probe("file.bin", Some(5000), None, None);

    let id_a = SourceIdentity::from_parts(
        &url_a,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&strong_v1),
        None,
        None,
        None,
    );
    let id_b = SourceIdentity::from_parts(
        &url_b,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&strong_v1),
        None,
        None,
        None,
    );
    let id_v2 = SourceIdentity::from_parts(
        &url_a,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&strong_v2),
        None,
        None,
        None,
    );
    let id_other = SourceIdentity::from_parts(
        &url_other,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&strong_v1),
        None,
        None,
        None,
    );
    let id_weak = SourceIdentity::from_parts(
        &url_a,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&weak_etag),
        None,
        None,
        None,
    );
    let id_noval = SourceIdentity::from_parts(
        &url_a,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&no_val),
        None,
        None,
        None,
    );

    // Debug output must never leak URL queries or auth secrets.
    let dbg = format!("{id_a:?}");
    assert!(!dbg.contains("ALPHA_SECRET"));

    let mut req_auth_1 = url_a.clone();
    req_auth_1
        .headers
        .push(("Cookie".into(), "sid=USER1_COOKIE".into()));
    let mut req_auth_2 = url_a.clone();
    req_auth_2
        .headers
        .push(("Cookie".into(), "sid=USER2_COOKIE".into()));
    let id_u1 = SourceIdentity::from_parts(
        &req_auth_1,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&strong_v1),
        None,
        None,
        None,
    );
    let id_u2 = SourceIdentity::from_parts(
        &req_auth_2,
        TaskKind::Http,
        Some("file.bin"),
        Some(5000),
        Some(&strong_v1),
        None,
        None,
        None,
    );
    assert!(!format!("{id_u1:?}").contains("USER1_COOKIE"));

    // Rotating signed URLs never swallow.
    let cmp_rot = compare_sources(&id_a, &id_b);
    assert_eq!(cmp_rot.verdict, VersionMatch::Unknown);
    assert_eq!(cmp_rot.reason, Some(UncertaintyReason::RotatingSignedUrl));

    let dec_rot = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_b,
        candidates: &[snap(
            1,
            1,
            TaskState::Running,
            id_a.clone(),
            10,
            None,
            "file.bin",
        )],
    });
    assert_eq!(dec_rot.outcome, DuplicateOutcome::PossibleDuplicate);
    assert!(!dec_rot.swallows_click);
    assert!(dec_rot.creates_task);

    // Relink comparison ignores rotating query string and still validates strong ETag.
    let relink_cmp = compare_content_for_relink(&id_a, &id_b);
    assert_eq!(relink_cmp.verdict, VersionMatch::SameVersion);
    assert_eq!(
        compare_content_for_relink(&id_a, &id_v2).verdict,
        VersionMatch::DifferentVersion
    );

    // Same path, different strong ETag -> DifferentVersion, never swallowed.
    let cmp_v2 = compare_sources(&id_a, &id_v2);
    assert_eq!(cmp_v2.verdict, VersionMatch::DifferentVersion);
    assert_eq!(cmp_v2.reason, Some(UncertaintyReason::EtagMismatch));
    let dec_v2 = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_v2,
        candidates: &[snap(
            1,
            1,
            TaskState::Running,
            id_a.clone(),
            10,
            None,
            "file.bin",
        )],
    });
    assert!(!dec_v2.swallows_click);
    assert!(dec_v2.creates_task);

    // Same name, different host -> PossibleDuplicate, never swallowed.
    let dec_name = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_other,
        candidates: &[snap(
            1,
            1,
            TaskState::Running,
            id_a.clone(),
            10,
            None,
            "file.bin",
        )],
    });
    assert_eq!(dec_name.outcome, DuplicateOutcome::PossibleDuplicate);
    assert_eq!(dec_name.evidence, IdentityEvidence::WeakSameName);
    assert!(!dec_name.swallows_click);

    // Weak ETag never proves sameness even when identical.
    let cmp_weak = compare_sources(&id_weak, &id_weak);
    assert_eq!(cmp_weak.verdict, VersionMatch::Unknown);
    assert_eq!(cmp_weak.reason, Some(UncertaintyReason::WeakEtag));
    let dec_weak = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_weak,
        candidates: &[snap(
            1,
            1,
            TaskState::Running,
            id_weak.clone(),
            10,
            None,
            "file.bin",
        )],
    });
    assert_eq!(dec_weak.outcome, DuplicateOutcome::PossibleDuplicate);
    assert!(!dec_weak.swallows_click);

    // Same size with missing validators never swallows.
    let dec_size = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_noval,
        candidates: &[snap(
            1,
            1,
            TaskState::Running,
            id_noval.clone(),
            10,
            None,
            "file.bin",
        )],
    });
    assert_eq!(dec_size.outcome, DuplicateOutcome::PossibleDuplicate);
    assert!(!dec_size.swallows_click);

    // Different account cookies never merge.
    let cmp_acc = compare_sources(&id_u1, &id_u2);
    assert_eq!(cmp_acc.verdict, VersionMatch::DifferentVersion);
    assert_eq!(cmp_acc.reason, Some(UncertaintyReason::DifferentAccount));
    let dec_acc = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_u2,
        candidates: &[snap(1, 1, TaskState::Running, id_u1, 10, None, "file.bin")],
    });
    assert!(!dec_acc.swallows_click);
    assert!(dec_acc.creates_task);

    // HLS: different variant/track or missing playlist identity never swallows.
    let hls_url = RequestSpec::new("https://cdn.test/video/master.m3u8");
    let hls_p = hls_probe_info("video.mp4");
    let d1 = Digest::from_bytes(b"playlist-v1");
    let hls_720 = SourceIdentity::from_parts(
        &hls_url,
        TaskKind::Hls,
        Some("video.mp4"),
        None,
        Some(&hls_p),
        Some("720p"),
        Some("en"),
        Some(d1),
    );
    let hls_1080 = SourceIdentity::from_parts(
        &hls_url,
        TaskKind::Hls,
        Some("video.mp4"),
        None,
        Some(&hls_p),
        Some("1080p"),
        Some("en"),
        Some(d1),
    );
    let hls_jp = SourceIdentity::from_parts(
        &hls_url,
        TaskKind::Hls,
        Some("video.mp4"),
        None,
        Some(&hls_p),
        Some("720p"),
        Some("ja"),
        Some(d1),
    );
    let hls_nodig = SourceIdentity::from_parts(
        &hls_url,
        TaskKind::Hls,
        Some("video.mp4"),
        None,
        Some(&hls_p),
        Some("720p"),
        Some("en"),
        None,
    );

    assert_eq!(
        compare_sources(&hls_720, &hls_720).verdict,
        VersionMatch::SameVersion
    );
    assert_eq!(
        compare_sources(&hls_720, &hls_1080).reason,
        Some(UncertaintyReason::DifferentVariant)
    );
    assert_eq!(
        compare_sources(&hls_720, &hls_jp).reason,
        Some(UncertaintyReason::DifferentTrack)
    );
    assert_eq!(
        compare_sources(&hls_720, &hls_nodig).verdict,
        VersionMatch::Unknown
    );
    let dec_hls_diff = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &hls_1080,
        candidates: &[snap(
            1,
            1,
            TaskState::Running,
            hls_720,
            10,
            None,
            "video.mp4",
        )],
    });
    assert!(!dec_hls_diff.swallows_click);
}

#[test]
fn revalidate_candidate_refuses_completed_and_removed_tasks() {
    let req_spec = RequestSpec::new("https://cdn.test/a.bin");
    let probe = http_probe("a.bin", Some(100), Some("\"v1\""), None);
    let id_a = SourceIdentity::from_parts(
        &req_spec,
        TaskKind::Http,
        Some("a.bin"),
        Some(100),
        Some(&probe),
        None,
        None,
        None,
    );

    let done_exists = snap(
        1,
        5,
        TaskState::Done,
        id_a.clone(),
        100,
        Some(true),
        "a.bin",
    );
    let done_missing = snap(
        1,
        5,
        TaskState::Done,
        id_a.clone(),
        100,
        Some(false),
        "a.bin",
    );
    let paused = snap(1, 4, TaskState::Paused, id_a, 50, None, "a.bin");

    assert_eq!(
        revalidate_candidate_action(CandidateAction::Resume, 4, Some(&done_exists)),
        RevalidateResult::AlreadyDone
    );
    assert_eq!(
        revalidate_candidate_action(CandidateAction::Relink, 4, Some(&done_exists)),
        RevalidateResult::AlreadyDone
    );
    assert_eq!(
        revalidate_candidate_action(CandidateAction::SaveAnyway, 4, Some(&done_exists)),
        RevalidateResult::Allowed
    );
    assert_eq!(
        revalidate_candidate_action(CandidateAction::Redownload, 4, Some(&done_exists)),
        RevalidateResult::Allowed
    );
    assert_eq!(
        revalidate_candidate_action(CandidateAction::Locate, 5, Some(&done_missing)),
        RevalidateResult::FileMissing
    );
    assert_eq!(
        revalidate_candidate_action(CandidateAction::Resume, 4, None),
        RevalidateResult::TaskRemoved
    );
    assert_eq!(
        revalidate_candidate_action(CandidateAction::Resume, 3, Some(&paused)),
        RevalidateResult::StaleRevision { current_rev: 4 }
    );
    assert_eq!(
        revalidate_candidate_action(CandidateAction::Resume, 4, Some(&paused)),
        RevalidateResult::Allowed
    );
}

#[tokio::test(start_paused = true)]
async fn manager_04a_correlation_replay_strong_active_and_save_anyway() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("setup.exe", Some(10_000), Some("\"etag-1\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().set_run(RunScript::Hold);

    let r1 = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/setup.exe?v=1",
            Some("setup.exe"),
            Some(10_000),
            false,
            Some("corr-1"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert!(r1.error.is_none());
    let t1 = r1.task.expect("first task created").id;
    h.wait_state(t1, |s| matches!(s, TaskState::Running)).await;

    // Same correlation id past 2s window replays original task without creating another.
    tokio::time::advance(Duration::from_secs(5)).await;
    let r_replay = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/setup.exe?v=1",
            Some("setup.exe"),
            Some(10_000),
            false,
            Some("corr-1"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert_eq!(
        r_replay.decision.outcome,
        DuplicateOutcome::ReplayCorrelation
    );
    assert_eq!(r_replay.task.as_ref().map(|t| t.id), Some(t1));
    assert_eq!(h.list().await.len(), 1);

    // New correlation id with strong-evidence match to active task reuses existing.
    let r_reuse = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/setup.exe?v=1",
            Some("setup.exe"),
            Some(10_000),
            false,
            Some("corr-2"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert_eq!(r_reuse.decision.outcome, DuplicateOutcome::ReusedActive);
    assert_eq!(r_reuse.task.as_ref().map(|t| t.id), Some(t1));
    assert_eq!(h.list().await.len(), 1);

    // Explicit SaveAnyway creates exactly one new task with a unique safe name.
    let r_copy = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/setup.exe?v=1",
            Some("setup.exe"),
            Some(10_000),
            true,
            Some("corr-3"),
            CaptureIntent::SaveAnyway,
            Some(probe),
        ))
        .await;
    assert_eq!(r_copy.decision.outcome, DuplicateOutcome::CreateNewCopy);
    let t2 = r_copy.task.expect("copy created").id;
    assert_ne!(t1, t2);
    h.wait_state(t2, |s| matches!(s, TaskState::Running)).await;
    let v1 = h.get(t1).await.unwrap();
    let v2 = h.get(t2).await.unwrap();
    assert_ne!(v1.file_name, v2.file_name);
    assert_eq!(h.list().await.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn manager_04a_concurrent_same_correlation_and_strong_active() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("iso.bin", Some(20_000), Some("\"iso-1\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().set_run(RunScript::Hold);

    let m1 = h.manager.clone();
    let m2 = h.manager.clone();
    let p1 = probe.clone();
    let p2 = probe.clone();
    let (a, b) = tokio::join!(
        m1.capture_checked(capture_req(
            "https://cdn.test/iso.bin",
            Some("iso.bin"),
            Some(20_000),
            false,
            Some("same-corr"),
            CaptureIntent::Normal,
            Some(p1),
        )),
        m2.capture_checked(capture_req(
            "https://cdn.test/iso.bin",
            Some("iso.bin"),
            Some(20_000),
            false,
            Some("same-corr"),
            CaptureIntent::Normal,
            Some(p2),
        ))
    );
    assert_eq!(a.task.as_ref().map(|t| t.id), b.task.as_ref().map(|t| t.id));
    assert_eq!(h.list().await.len(), 1);

    // Two concurrent distinct correlations with same strong identity also reuse one active task.
    let m3 = h.manager.clone();
    let m4 = h.manager.clone();
    let (c, d) = tokio::join!(
        m3.capture_checked(capture_req(
            "https://cdn.test/iso.bin",
            Some("iso.bin"),
            Some(20_000),
            false,
            Some("tab-a"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        )),
        m4.capture_checked(capture_req(
            "https://cdn.test/iso.bin",
            Some("iso.bin"),
            Some(20_000),
            false,
            Some("tab-b"),
            CaptureIntent::Normal,
            Some(probe),
        ))
    );
    assert_eq!(c.task.as_ref().map(|t| t.id), d.task.as_ref().map(|t| t.id));
    assert_eq!(h.list().await.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn manager_04c_paused_completed_external_collision_and_restart() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("report.pdf", Some(1000), Some("\"pdf-v1\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().push_run(RunScript::HoldWithProgress {
        done: 500,
        checkpoint: serde_json::json!({"saved": 500}),
    });

    let first = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/report.pdf",
            Some("report.pdf"),
            Some(1000),
            false,
            Some("c1"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    let id = first.task.unwrap().id;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    h.cmd(Command::Pause { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Paused)).await;

    // Strong match against Paused task reports partial progress and does not create a task.
    let paused_hit = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/report.pdf",
            Some("report.pdf"),
            Some(1000),
            false,
            Some("c2"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert_eq!(
        paused_hit.decision.outcome,
        DuplicateOutcome::PausedOrFailedMatch
    );
    assert!(paused_hit.decision.partial.is_some());
    assert_eq!(h.list().await.len(), 1);

    // Complete the file and write real bytes to disk to simulate a finished download.
    h.http().set_run(RunScript::Complete);
    h.cmd(Command::Resume { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    let done_path = h.downloads.join("report.pdf");
    let original_bytes = vec![b'O'; 1000];
    std::fs::write(&done_path, &original_bytes).unwrap();

    // Strong match with existing file reports CompletedExists and leaves file untouched.
    let done_hit = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/report.pdf",
            Some("report.pdf"),
            Some(1000),
            false,
            Some("c3"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert_eq!(done_hit.decision.outcome, DuplicateOutcome::CompletedExists);
    assert_eq!(
        done_hit.decision.completed.as_ref().map(|c| c.file_exists),
        Some(true)
    );
    assert_eq!(std::fs::read(&done_path).unwrap(), original_bytes);
    assert_eq!(h.list().await.len(), 1);

    // Restart manager: persisted identity still detects CompletedExists without sensitive index.
    let root = h.home.path().to_path_buf();
    let downloads = h.downloads.clone();
    let settings = fast_settings(CaptureMode::Direct);
    let mut restarted_settings = settings;
    restarted_settings.download_dir = downloads.clone();
    h.manager.shutdown().await;
    let h2 = start_on(&root, &restarted_settings).await;
    h2.pairs.lock().unwrap()[0]
        .http
        .set_probe(ProbeScript::Info(probe.clone()));

    let after_restart = h2
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/report.pdf",
            Some("report.pdf"),
            Some(1000),
            false,
            Some("c4"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert_eq!(
        after_restart.decision.outcome,
        DuplicateOutcome::CompletedExists
    );
    assert_eq!(std::fs::read(&done_path).unwrap(), original_bytes);

    // Deleting the completed file lets a new download be created as CompletedMissing.
    std::fs::remove_file(&done_path).unwrap();
    let after_delete = h2
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/report.pdf",
            Some("report.pdf"),
            Some(1000),
            false,
            Some("c5"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert_eq!(
        after_delete.decision.outcome,
        DuplicateOutcome::CompletedMissing
    );
    assert!(after_delete.task.is_some());

    // External file preempting the target name is never overwritten.
    let ext_path = downloads.join("collision.bin");
    std::fs::write(&ext_path, b"USER-FILE").unwrap();
    let col_probe = http_probe("collision.bin", Some(1000), Some("\"col-1\""), None);
    h2.pairs.lock().unwrap()[0]
        .http
        .set_probe(ProbeScript::Info(col_probe.clone()));
    let col = h2
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/collision.bin",
            Some("collision.bin"),
            Some(1000),
            false,
            Some("c6"),
            CaptureIntent::Normal,
            Some(col_probe),
        ))
        .await;
    let col_id = col.task.unwrap().id;
    wait_view(&h2.manager, col_id, |v| matches!(v.state, TaskState::Done)).await;
    let col_view = match h2.manager.handle(Command::Get { id: col_id }).await {
        Reply::Task { task } => *task,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(col_view.file_name, "collision (2).bin");
    assert_eq!(std::fs::read(&ext_path).unwrap(), b"USER-FILE");

    h2.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn manager_04d_revalidation_and_policy_off_before_dedupe() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("doc.pdf", Some(1000), Some("\"doc-1\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().push_run(RunScript::Hold);

    let first = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/doc.pdf",
            Some("doc.pdf"),
            Some(1000),
            false,
            Some("d1"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    let id = first.task.unwrap().id;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    let (_ident, rev0) = h.manager.task_identity(id).await.unwrap();
    h.http().set_run(RunScript::Complete);
    h.cmd(Command::Pause { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Paused)).await;
    h.cmd(Command::Resume { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;

    // Candidate completed while prompt was open: Resume and Relink are refused.
    assert_eq!(
        h.manager
            .revalidate_candidate(id, rev0, CandidateAction::Resume)
            .await,
        RevalidateResult::AlreadyDone
    );
    assert_eq!(
        h.manager
            .revalidate_candidate(id, rev0, CandidateAction::Relink)
            .await,
        RevalidateResult::AlreadyDone
    );
    assert_eq!(
        h.manager
            .revalidate_candidate(id, rev0, CandidateAction::SaveAnyway)
            .await,
        RevalidateResult::Allowed
    );

    // Switching policy to Off declines even with a matching correlation id.
    let mut off = fast_settings(CaptureMode::Off);
    off.download_dir = h.downloads.clone();
    h.cmd(Command::SetSettings {
        only: None,
        settings: off,
    })
    .await;
    let declined = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/doc.pdf",
            Some("doc.pdf"),
            Some(1000),
            false,
            Some("d1"),
            CaptureIntent::Normal,
            Some(probe),
        ))
        .await;
    assert!(declined.declined);
    assert_eq!(declined.decision.outcome, DuplicateOutcome::Declined);

    // Removed task returns TaskRemoved on revalidation.
    h.cmd(Command::Remove {
        id,
        delete_file: false,
    })
    .await;
    wait_until(|| true).await;
    let mut gone = false;
    for _ in 0..100 {
        if h.get(id).await.is_err() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(gone);
    assert_eq!(
        h.manager
            .revalidate_candidate(id, rev0, CandidateAction::Resume)
            .await,
        RevalidateResult::TaskRemoved
    );
}

#[tokio::test(start_paused = true)]
async fn manager_04_weak_evidence_via_check_duplicate_never_swallows() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("movie.mp4", Some(5000), Some("\"m1\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().set_run(RunScript::Hold);

    let first = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/movie.mp4?sig=1",
            Some("movie.mp4"),
            Some(5000),
            false,
            Some("m-corr-1"),
            CaptureIntent::Normal,
            Some(probe),
        ))
        .await;
    assert!(first.task.is_some());

    // Rotating signed URL without strong match yields PossibleDuplicate and does not swallow.
    let check = h
        .manager
        .check_duplicate(capture_req(
            "https://cdn.test/movie.mp4?sig=2",
            Some("movie.mp4"),
            Some(5000),
            false,
            None,
            CaptureIntent::Normal,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(check.outcome, DuplicateOutcome::PossibleDuplicate);
    assert!(!check.swallows_click);
    assert!(check.creates_task);

    // Actual capture also creates a second task instead of swallowing.
    let second = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/movie.mp4?sig=2",
            Some("movie.mp4"),
            Some(5000),
            false,
            None,
            CaptureIntent::Normal,
            None,
        ))
        .await;
    assert_eq!(second.decision.outcome, DuplicateOutcome::PossibleDuplicate);
    assert!(!second.decision.swallows_click);
    assert!(second.task.is_some());
    assert_eq!(h.list().await.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn manager_04_failed_persist_leaves_no_ghost_task_or_correlation() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("ghost.bin", Some(1000), Some("\"g1\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));

    // Replace tasks dir with a regular file so save_task fails, or lock a future-version file.
    let next_id_path = h.home.path().join("next-id");
    let next_id: u64 = std::fs::read_to_string(&next_id_path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(1);
    let tasks_dir = h.home.path().join("tasks");
    std::fs::create_dir_all(&tasks_dir).unwrap();
    std::fs::write(
        tasks_dir.join(format!("{next_id}.json")),
        r#"{"version":999,"future":true}"#,
    )
    .unwrap();

    let res = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/ghost.bin",
            Some("ghost.bin"),
            Some(1000),
            false,
            Some("ghost-corr"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert!(res.error.is_some(), "persist failure must return error");
    assert!(res.task.is_none(), "no ghost task may be returned");
    assert_eq!(h.list().await.len(), 0);

    // After removing the blocking file, retrying the same correlation succeeds cleanly.
    std::fs::remove_file(tasks_dir.join(format!("{next_id}.json"))).unwrap();
    let retry = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/ghost.bin",
            Some("ghost.bin"),
            Some(1000),
            false,
            Some("ghost-corr"),
            CaptureIntent::Normal,
            Some(probe),
        ))
        .await;
    assert!(
        retry.error.is_none(),
        "retry should succeed: {:?}",
        retry.error
    );
    assert!(retry.task.is_some());
    assert_eq!(h.list().await.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn manager_04_command_capture_never_uses_stale_error_on_invalid_url() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let reply = h
        .cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("javascript:alert(1)"),
                kind: None,
                file_name: None,
                size: None,
                page_title: None,
                site: None,
                site_mode: None,
                quiet: false,
                relink: None,
                correlation: None,
                save_anyway: false,
                variant: None,
                track: None,
                explicit: true,
            },
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::InvalidInput));
}

#[test]
fn review_hostile_unverified_done_file_exists_is_honest() {
    let req_spec = RequestSpec::new("https://cdn.test/done.bin");
    let probe = http_probe("done.bin", Some(100), Some("\"d1\""), None);
    let id_a = SourceIdentity::from_parts(
        &req_spec,
        TaskKind::Http,
        Some("done.bin"),
        Some(100),
        Some(&probe),
        None,
        None,
        None,
    );
    let unverified = snap(1, 2, TaskState::Done, id_a.clone(), 100, None, "done.bin");
    let dec = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_a,
        candidates: &[unverified],
    });
    assert_eq!(dec.outcome, DuplicateOutcome::CompletedExists);
    assert!(!dec.creates_task);
    assert_eq!(
        dec.completed.as_ref().map(|c| c.file_exists),
        Some(false),
        "unverified disk check must not claim file_exists=true"
    );
}

#[tokio::test(start_paused = true)]
async fn review_hostile_invalid_correlation_is_rejected() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let huge = "c".repeat(256);
    let res = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/a.bin",
            Some("a.bin"),
            Some(100),
            false,
            Some(&huge),
            CaptureIntent::Normal,
            None,
        ))
        .await;
    assert!(matches!(res.error, Some(e) if e.kind == ErrorKind::InvalidInput));
    assert!(res.task.is_none());

    let ctrl = "corr\n1";
    let res2 = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/a.bin",
            Some("a.bin"),
            Some(100),
            false,
            Some(ctrl),
            CaptureIntent::Normal,
            None,
        ))
        .await;
    assert!(matches!(res2.error, Some(e) if e.kind == ErrorKind::InvalidInput));
    assert_eq!(h.list().await.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn review_hostile_concurrent_save_anyway_produces_distinct_names() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("multi.bin", Some(1000), Some("\"m-etag\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().set_run(RunScript::Hold);

    let (r1, r2, r3) = tokio::join!(
        h.manager.capture_checked(capture_req(
            "https://cdn.test/multi.bin",
            Some("multi.bin"),
            Some(1000),
            true,
            Some("sa-1"),
            CaptureIntent::SaveAnyway,
            Some(probe.clone()),
        )),
        h.manager.capture_checked(capture_req(
            "https://cdn.test/multi.bin",
            Some("multi.bin"),
            Some(1000),
            true,
            Some("sa-2"),
            CaptureIntent::SaveAnyway,
            Some(probe.clone()),
        )),
        h.manager.capture_checked(capture_req(
            "https://cdn.test/multi.bin",
            Some("multi.bin"),
            Some(1000),
            true,
            Some("sa-3"),
            CaptureIntent::SaveAnyway,
            Some(probe),
        )),
    );
    let ids = [
        r1.task.unwrap().id,
        r2.task.unwrap().id,
        r3.task.unwrap().id,
    ];
    for id in ids {
        h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    }
    let mut names: Vec<String> = Vec::new();
    for id in ids {
        names.push(h.get(id).await.unwrap().file_name);
    }
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 3, "expected 3 distinct names, got {names:?}");
}

#[tokio::test(start_paused = true)]
async fn review2_correlation_reused_for_different_url_is_refused() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("one.bin", Some(1000), Some("\"etag-one\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().set_run(RunScript::Hold);

    let first = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/one.bin?token=SECRET_ONE",
            Some("one.bin"),
            Some(1000),
            false,
            Some("shared-corr"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    assert!(first.error.is_none());
    let t1 = first.task.expect("first task").id;

    // Same correlation id with a DIFFERENT URL must be refused, never returning task 1 or leaking URL 1.
    let forged = h
        .manager
        .capture_checked(capture_req(
            "https://other.test/two.bin?token=SECRET_TWO",
            Some("two.bin"),
            Some(1000),
            false,
            Some("shared-corr"),
            CaptureIntent::Normal,
            Some(probe),
        ))
        .await;
    assert!(
        forged.task.is_none(),
        "must not return first task for different URL"
    );
    let err = forged.error.expect("must refuse mismatched correlation");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert!(!err.message.contains("SECRET_ONE"));
    assert!(!err.message.contains("one.bin"));
    assert!(!err.message.contains("cdn.test"));
    assert_eq!(h.list().await.len(), 1);
    assert!(h.get(t1).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn review2_completed_file_wrong_size_creates_unique_copy_without_overwriting() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("archive.zip", Some(1000), Some("\"zip-v1\""), None);
    h.http().set_probe(ProbeScript::Info(probe.clone()));
    h.http().set_run(RunScript::Complete);

    let first = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/archive.zip",
            Some("archive.zip"),
            Some(1000),
            false,
            Some("zip-1"),
            CaptureIntent::Normal,
            Some(probe.clone()),
        ))
        .await;
    let t1 = first.task.unwrap().id;
    h.wait_state(t1, |s| matches!(s, TaskState::Done)).await;

    // Replace the completed file with a truncated/different-size file.
    let path = h.downloads.join("archive.zip");
    std::fs::write(&path, b"TRUNCATED").unwrap();

    let second = h
        .manager
        .capture_checked(capture_req(
            "https://cdn.test/archive.zip",
            Some("archive.zip"),
            Some(1000),
            false,
            Some("zip-2"),
            CaptureIntent::Normal,
            Some(probe),
        ))
        .await;
    assert_eq!(
        second.decision.outcome,
        DuplicateOutcome::CompletedMissing,
        "wrong-size file must not be reported as CompletedExists"
    );
    assert_eq!(
        second.decision.reason,
        Some(UncertaintyReason::SizeMismatch)
    );
    let t2 = second.task.expect("must create new copy").id;
    assert_ne!(t1, t2);
    h.wait_state(t2, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(h.get(t2).await.unwrap().file_name, "archive (2).zip");
    assert_eq!(std::fs::read(&path).unwrap(), b"TRUNCATED");
}

#[tokio::test(start_paused = true)]
async fn review2_command_capture_beyond_two_seconds_creates_safe_copy_after_done() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("video.mp4", Some(1000), Some("\"vid-1\""), None);
    h.http().set_probe(ProbeScript::Info(probe));
    h.http().set_run(RunScript::Complete);

    let make_cap = || Capture {
        request: RequestSpec::new("https://cdn.test/video.mp4?sig=1"),
        kind: None,
        file_name: Some("video.mp4".into()),
        size: Some(1000),
        page_title: None,
        site: None,
        site_mode: None,
        quiet: false,
        relink: None,
        correlation: None,
        save_anyway: false,
        variant: None,
        track: None,
        explicit: false,
    };
    let t1 = match h
        .cmd(Command::Capture {
            capture: make_cap(),
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    h.wait_state(t1, |s| matches!(s, TaskState::Done)).await;
    let original_path = h.downloads.join("video.mp4");
    let original_bytes = vec![0x42u8; 1000];
    std::fs::write(&original_path, &original_bytes).unwrap();

    // Past 2s short cache, ordinary Command::Capture carries no correlation or validators,
    // so it must create a safe new copy rather than silently vanishing or overwriting.
    tokio::time::advance(Duration::from_secs(3)).await;
    let t2 = match h
        .cmd(Command::Capture {
            capture: make_cap(),
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_ne!(t1, t2);
    h.wait_state(t2, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(h.get(t2).await.unwrap().file_name, "video (2).mp4");
    assert_eq!(std::fs::read(&original_path).unwrap(), original_bytes);
}

#[tokio::test(start_paused = true)]
async fn review2_command_capture_active_beyond_two_seconds_does_not_swallow_without_validators() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let probe = http_probe("stream.bin", Some(5000), Some("\"st-1\""), None);
    h.http().set_probe(ProbeScript::Info(probe));
    h.http().set_run(RunScript::Hold);

    let make_cap = || Capture {
        request: RequestSpec::new("https://cdn.test/stream.bin"),
        kind: None,
        file_name: Some("stream.bin".into()),
        size: Some(5000),
        page_title: None,
        site: None,
        site_mode: None,
        quiet: false,
        relink: None,
        correlation: None,
        save_anyway: false,
        variant: None,
        track: None,
        explicit: false,
    };
    let t1 = match h
        .cmd(Command::Capture {
            capture: make_cap(),
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    h.wait_state(t1, |s| matches!(s, TaskState::Running)).await;

    // Inside 2s: short cache merges.
    tokio::time::advance(Duration::from_millis(500)).await;
    let merged = match h
        .cmd(Command::Capture {
            capture: make_cap(),
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(merged, t1);

    // Beyond 2s without validators/correlation on the wire: must NOT swallow silently.
    tokio::time::advance(Duration::from_secs(3)).await;
    let t2 = match h
        .cmd(Command::Capture {
            capture: make_cap(),
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_ne!(t1, t2);
    h.wait_state(t2, |s| matches!(s, TaskState::Running)).await;
    assert_ne!(
        h.get(t1).await.unwrap().file_name,
        h.get(t2).await.unwrap().file_name
    );
}

#[test]
fn review2_decision_table_done_wrong_size_reports_size_mismatch() {
    let req_spec = RequestSpec::new("https://cdn.test/pkg.tar");
    let probe = http_probe("pkg.tar", Some(1000), Some("\"p1\""), None);
    let id_a = SourceIdentity::from_parts(
        &req_spec,
        TaskKind::Http,
        Some("pkg.tar"),
        Some(1000),
        Some(&probe),
        None,
        None,
        None,
    );
    let mut truncated = snap(
        1,
        3,
        TaskState::Done,
        id_a.clone(),
        1000,
        Some(true),
        "pkg.tar",
    );
    truncated.target_size = Some(42);

    let dec = decide_duplicate(&DuplicateRequest {
        policy: PolicyOutcome::Allow,
        correlation_hit: None,
        short_cache_hit: None,
        intent: CaptureIntent::Normal,
        incoming: &id_a,
        candidates: &[truncated],
    });
    assert_eq!(dec.outcome, DuplicateOutcome::CompletedMissing);
    assert_eq!(dec.reason, Some(UncertaintyReason::SizeMismatch));
    assert!(dec.creates_task);
    assert!(!dec.swallows_click);
    assert_eq!(dec.completed.as_ref().map(|c| c.file_exists), Some(true));
}

#[tokio::test(start_paused = true)]
async fn correlated_save_anyway_survives_restart() {
    let h = Harness::new(fast_settings(CaptureMode::Ask)).await;
    let request = || {
        capture_req(
            "http://127.0.0.1/restart.bin",
            Some("restart.bin"),
            None,
            true,
            Some("restart-1"),
            CaptureIntent::SaveAnyway,
            None,
        )
    };
    let id = h.manager.capture_checked(request()).await.task.unwrap().id;
    h.manager.shutdown().await;
    let restarted = start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    let replay = restarted.manager.capture_checked(request()).await;
    assert_eq!(replay.decision.outcome, DuplicateOutcome::ReplayCorrelation);
    assert_eq!(replay.task.unwrap().id, id);
    restarted.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn capture_write_order_recovers_at_each_crash_boundary() {
    for committed_writes in 0..=2 {
        let h = Harness::new(fast_settings(CaptureMode::Ask)).await;
        let req = || {
            capture_req(
                "http://127.0.0.1/crash.bin",
                Some("crash.bin"),
                None,
                true,
                Some("crash-retry"),
                CaptureIntent::SaveAnyway,
                None,
            )
        };
        let blocked = match committed_writes {
            0 => {
                let path = h.home.path().join("correlations.json");
                std::fs::create_dir(&path).unwrap();
                Some(path)
            }
            1 => {
                let path = h.home.path().join("tasks").join("1.json");
                std::fs::create_dir(&path).unwrap();
                Some(path)
            }
            _ => None,
        };
        let initial = h.manager.capture_checked(req()).await;
        let task = initial.task.map(|task| task.id);
        assert_eq!(initial.error.is_none(), committed_writes == 2);
        assert_eq!(h.list().await.len(), usize::from(committed_writes == 2));
        if let Some(path) = blocked {
            std::fs::remove_dir(path).unwrap();
        }
        let index_present = h.home.path().join("correlations.json").is_file();
        assert_eq!(index_present, committed_writes > 0);
        h.manager.shutdown().await;

        let restarted = start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
        let (first, replay) = tokio::join!(
            restarted.manager.capture_checked(req()),
            restarted.manager.capture_checked(req()),
        );
        let id = first.task.unwrap().id;
        assert_eq!(replay.task.unwrap().id, id);
        assert_eq!(Some(id) == task, committed_writes == 2);
        assert_eq!(h.store.load_tasks().unwrap().len(), 1);
        restarted.manager.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn removed_correlated_task_is_not_restored() {
    let h = Harness::new(fast_settings(CaptureMode::Ask)).await;
    let req = || {
        capture_req(
            "http://127.0.0.1/removed.bin",
            Some("removed.bin"),
            None,
            true,
            Some("removed-task"),
            CaptureIntent::SaveAnyway,
            None,
        )
    };
    let removed = h.manager.capture_checked(req()).await.task.unwrap().id;
    assert!(matches!(
        h.cmd(Command::Remove {
            id: removed,
            delete_file: false
        })
        .await,
        Reply::Ok
    ));
    h.manager.shutdown().await;
    let restarted = start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    assert!(h.store.load_tasks().unwrap().is_empty());
    let replacement = restarted
        .manager
        .capture_checked(req())
        .await
        .task
        .unwrap()
        .id;
    assert_ne!(removed, replacement);
    assert_eq!(h.store.load_tasks().unwrap().len(), 1);
    restarted.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn alias_receipt_is_not_acknowledged_when_index_write_fails() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    let req = |correlation| {
        capture_req(
            "http://127.0.0.1/alias.bin",
            Some("alias.bin"),
            Some(1024),
            true,
            correlation,
            CaptureIntent::Normal,
            Some(http_probe("alias.bin", Some(1024), Some("\"alias\""), None)),
        )
    };
    h.http().set_run(RunScript::Hold);
    let original = h.manager.capture_checked(req(None)).await.task.unwrap().id;
    std::fs::create_dir(h.home.path().join("correlations.json")).unwrap();
    let alias = h.manager.capture_checked(req(Some("alias"))).await;
    assert!(alias.error.is_some());
    assert_eq!(
        h.list()
            .await
            .iter()
            .map(|task| task.id)
            .collect::<Vec<_>>(),
        [original]
    );
    h.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn completed_and_failed_correlations_replay_but_new_save_anyway_binds_new_task() {
    for state in [
        TaskState::Done,
        TaskState::Failed {
            error: sluice_core::Error::new(ErrorKind::Io, "test failure"),
        },
    ] {
        let h = Harness::new(fast_settings(CaptureMode::Ask)).await;
        let request = |key, intent| {
            capture_req(
                "http://127.0.0.1/terminal.bin",
                Some("terminal.bin"),
                None,
                true,
                Some(key),
                intent,
                None,
            )
        };
        let original = h
            .manager
            .capture_checked(request("original", CaptureIntent::Normal))
            .await
            .task
            .unwrap()
            .id;
        h.manager.shutdown().await;
        let mut records = h.store.load_tasks().unwrap();
        records[0].view.state = state.clone();
        h.store.save_task(&records[0]).unwrap();
        let settings = h.store.load_settings().unwrap();
        let restarted = start_on(h.home.path(), &settings).await;
        let replay = restarted
            .manager
            .capture_checked(request("original", CaptureIntent::Normal))
            .await;
        assert_eq!(replay.decision.outcome, DuplicateOutcome::ReplayCorrelation);
        assert_eq!(replay.task.unwrap().id, original);
        let copy = restarted
            .manager
            .capture_checked(request("new-save", CaptureIntent::SaveAnyway))
            .await
            .task
            .unwrap()
            .id;
        assert_ne!(copy, original);
        restarted.manager.shutdown().await;

        let restored = start_on(h.home.path(), &settings).await;
        let replay = restored
            .manager
            .capture_checked(request("new-save", CaptureIntent::SaveAnyway))
            .await;
        assert_eq!(replay.decision.outcome, DuplicateOutcome::ReplayCorrelation);
        assert_eq!(replay.task.unwrap().id, copy);
        restored.manager.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn auxiliary_files_omit_capture_and_relink_secrets() {
    let h = Harness::new(fast_settings(CaptureMode::Ask)).await;
    let mut req = capture_req(
        "http://127.0.0.1/private-source.bin?token=private-query-marker",
        Some("safe.bin"),
        None,
        true,
        Some("client-private-correlation"),
        CaptureIntent::SaveAnyway,
        None,
    );
    req.capture.request.headers = vec![
        ("Cookie".into(), "private-cookie-marker".into()),
        ("Authorization".into(), "private-auth-marker".into()),
        ("X-Private-Header".into(), "private-header-marker".into()),
    ];
    let id = h.manager.capture_checked(req).await.task.unwrap().id;
    h.manager.shutdown().await;
    let mut records = h.store.load_tasks().unwrap();
    records[0].view.state = TaskState::Paused;
    h.store.save_task(&records[0]).unwrap();
    let restarted = start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    restarted
        .manager
        .start_relink_session(id, Some(7))
        .await
        .unwrap();
    h.store
        .put_batch_row(sluice_store::BatchRowRecord {
            batch: [1; 16],
            row: 1,
            outcome: sluice_store::BatchRowOutcome::Reused(id),
        })
        .unwrap();
    for name in [
        "correlations.json",
        "batch-ledger.json",
        "relink-sessions.json",
    ] {
        let content = std::fs::read_to_string(h.home.path().join(name)).unwrap();
        assert!(
            ![
                "http://",
                "private-source",
                "private-query-marker",
                "private-cookie-marker",
                "private-auth-marker",
                "private-header-marker",
                "Cookie",
                "Authorization",
                "X-Private-Header",
                "client-private-correlation"
            ]
            .iter()
            .any(|part| content.contains(part))
        );
    }
    restarted.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn active_task_replays_its_correlation_beyond_ttl_and_restart() {
    let h = Harness::new(fast_settings(CaptureMode::Direct)).await;
    h.http().set_run(RunScript::Hold);
    let request = || {
        capture_req(
            "http://127.0.0.1/long-running.bin",
            Some("long-running.bin"),
            None,
            true,
            Some("long-running"),
            CaptureIntent::SaveAnyway,
            None,
        )
    };
    let id = h.manager.capture_checked(request()).await.task.unwrap().id;
    h.wait_state(id, |state| *state == TaskState::Running).await;
    h.manager.shutdown().await;

    let path = h.home.path().join("correlations.json");
    let mut index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    index["rows"][0]["created_ms"] = serde_json::json!(0);
    std::fs::write(&path, serde_json::to_vec(&index).unwrap()).unwrap();
    let pairs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = common::factory(pairs.clone(), Default::default());
    let restarted = sluice_manager::Manager::start(
        h.store.clone(),
        Box::new(move |settings| {
            let engines = factory(settings)?;
            pairs
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .http
                .set_run(RunScript::Hold);
            Ok(engines)
        }),
    )
    .await
    .unwrap();
    common::wait_view(&restarted, id, |view| view.state == TaskState::Running).await;
    let replay = restarted.capture_checked(request()).await;
    assert_eq!(replay.task.unwrap().id, id);
    restarted.shutdown().await;
}
