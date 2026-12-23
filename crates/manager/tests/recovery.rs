//! Integration tests for recovery classification, SourceCheck seam and safe relink sessions (Task 05).

mod common;

use common::{Harness, start_on};

use sluice_core::{Error, ErrorKind, ProbeInfo, TaskId, TaskKind, TaskState};
use sluice_manager::recovery::{
    Candidate, CandidateMatch, CheckVerdict, ConservativeSourceCheck, EvidenceKind, FailureReason,
    IdentitySourceCheck, PrimaryAction, ProbedIdentity, RecoveryAction, RelinkOutcome, RelinkStore,
    SessionConfig, SessionStatus, SourceCheck, StoredIdentity, UnknownReason,
    VersionMismatchReason, classify_error, is_strong_etag, safe_return_page_url, sanitize_text,
};

fn strong_probe(total: Option<u64>, etag: Option<&str>, ct: Option<&str>) -> ProbeInfo {
    ProbeInfo {
        kind: TaskKind::Http,
        file_name: "file.bin".into(),
        total,
        resumable: true,
        content_type: ct.map(str::to_string),
        etag: etag.map(str::to_string),
        last_modified: None,
        variants: Vec::new(),
    }
}

fn stored_http(etag: Option<&str>, has_progress: bool) -> StoredIdentity {
    StoredIdentity {
        kind: TaskKind::Http,
        total: Some(1000),
        content_type: Some("application/zip".into()),
        etag: etag.map(str::to_string),
        last_modified: None,
        resumable: true,
        hls_fingerprint: None,
        has_progress,
        source_site: Some("https://origin.test".into()),
    }
}

fn probed_http(etag: Option<&str>) -> ProbedIdentity {
    ProbedIdentity {
        kind: TaskKind::Http,
        total: Some(1000),
        content_type: Some("application/zip".into()),
        etag: etag.map(str::to_string),
        last_modified: None,
        resumable: true,
        hls_fingerprint: None,
        is_login_page: false,
    }
}

struct MockSourceCheck {
    verdict: CheckVerdict,
}

impl SourceCheck for MockSourceCheck {
    fn compare(&self, _stored: &StoredIdentity, _probed: &ProbedIdentity) -> CheckVerdict {
        self.verdict.clone()
    }
}

#[test]
fn classifies_every_recovery_reason_and_fallback() {
    let transient_net = classify_error(&Error::new(ErrorKind::Network, "connection reset"));
    assert_eq!(transient_net.reason, FailureReason::Transient);
    assert_eq!(transient_net.primary, PrimaryAction::RetryWithBackoff);
    assert!(transient_net.fallbacks.contains(&RecoveryAction::RetryNow));
    assert!(transient_net.fallbacks.contains(&RecoveryAction::Pause));

    let busy_429 = classify_error(&Error::new(
        ErrorKind::HttpStatus,
        "无法下载：服务器返回 429（请求过于频繁）",
    ));
    assert_eq!(busy_429.reason, FailureReason::Transient);

    let busy_503 = classify_error(&Error::new(
        ErrorKind::HttpStatus,
        "无法下载：服务器返回了 503",
    ));
    assert_eq!(busy_503.reason, FailureReason::Transient);

    let auth_401 = classify_error(&Error::new(
        ErrorKind::LinkExpired,
        "无法下载：HTTP 401，需要登录或重新验证身份",
    ));
    assert_eq!(auth_401.reason, FailureReason::AuthNeeded);
    assert_eq!(auth_401.primary, PrimaryAction::SignInOnOrigin);
    assert!(
        auth_401
            .fallbacks
            .contains(&RecoveryAction::ReplaceLinkManual)
    );

    let auth_403 = classify_error(&Error::new(
        ErrorKind::LinkExpired,
        "无法下载：HTTP 403，服务器拒绝访问",
    ));
    assert_eq!(auth_403.reason, FailureReason::AuthNeeded);
    assert!(!auth_403.claims_expired);
    assert!(!auth_403.explanation_zh.contains("过期"));
    assert!(
        !auth_403
            .explanation_en
            .to_ascii_lowercase()
            .contains("expired")
    );

    let login_page = classify_error(&Error::new(
        ErrorKind::LinkExpired,
        "无法下载：服务器返回了网页而不是目标文件，请确认链接是否需要登录",
    ));
    assert_eq!(login_page.reason, FailureReason::AuthNeeded);
    assert!(!login_page.claims_expired);

    let gone_410 = classify_error(&Error::new(
        ErrorKind::LinkExpired,
        "无法下载：HTTP 410，资源已移除，请更换链接",
    ));
    assert_eq!(gone_410.reason, FailureReason::ExpiredOrRemoved);
    assert_eq!(gone_410.primary, PrimaryAction::FetchNewLink);
    assert!(gone_410.fallbacks.contains(&RecoveryAction::PasteLink));
    assert!(gone_410.fallbacks.contains(&RecoveryAction::Defer));

    let gone_404 = classify_error(&Error::new(ErrorKind::NotFound, "找不到这个文件"));
    assert_eq!(gone_404.reason, FailureReason::ExpiredOrRemoved);

    let changed = classify_error(&Error::new(ErrorKind::RemoteChanged, "file changed"));
    assert_eq!(changed.reason, FailureReason::VersionChanged);
    assert_eq!(changed.primary, PrimaryAction::SaveAsNewTask);
    assert!(changed.fallbacks.contains(&RecoveryAction::KeepOriginal));

    let disk_full = classify_error(&Error::new(ErrorKind::DiskFull, "no space left"));
    assert_eq!(disk_full.reason, FailureReason::DiskOrLock);
    assert_eq!(disk_full.primary, PrimaryAction::OpenFolder);
    assert!(!disk_full.allows_change_dir);

    let locked = classify_error(&Error::new(
        ErrorKind::Io,
        "The process cannot access the file because it is being used by another process",
    ));
    assert_eq!(locked.reason, FailureReason::DiskOrLock);
    assert!(!locked.allows_change_dir);

    let proxy_down = classify_error(&Error::new(
        ErrorKind::Network,
        "无法连接代理：请确认代理程序已启动",
    ));
    assert_eq!(proxy_down.reason, FailureReason::ProxyUnavailable);
    assert_eq!(proxy_down.primary, PrimaryAction::OpenProxySettings);
    assert!(proxy_down.respects_no_direct_policy);

    let ftp_no_direct = classify_error(&Error::new(
        ErrorKind::InvalidInput,
        "无法下载：FTP 不能经过代理，而设置不允许直连",
    ));
    assert_eq!(ftp_no_direct.reason, FailureReason::ProxyUnavailable);
    assert!(ftp_no_direct.respects_no_direct_policy);

    let protected = classify_error(&Error::new(ErrorKind::Protected, "SAMPLE-AES"));
    assert_eq!(protected.reason, FailureReason::UnsupportedOrProtected);
    assert_eq!(protected.primary, PrimaryAction::ExplainLimits);
    assert!(!protected.allows_bypass_protection);

    let ffmpeg_missing = classify_error(&Error::new(
        ErrorKind::Internal,
        "无法合并：未找到 ffmpeg，可保留分段文件",
    ));
    assert_eq!(ffmpeg_missing.reason, FailureReason::UnsupportedOrProtected);
    assert!(!ffmpeg_missing.allows_bypass_protection);
}

#[test]
fn redacts_tokens_cookies_auth_and_queries() {
    let dirty = "GET https://user:pw@cdn.example/f.zip?token=SECRET_TOK&sig=SIGVAL Cookie: sid=COOKIE_SECRET Authorization: Bearer BEARER_TOK";
    let clean = sanitize_text(dirty);
    for secret in [
        "SECRET_TOK",
        "SIGVAL",
        "COOKIE_SECRET",
        "BEARER_TOK",
        "user:pw",
    ] {
        assert!(!clean.contains(secret), "leaked {secret} in {clean}");
    }

    let plan = classify_error(&Error::new(ErrorKind::Network, dirty));
    for secret in [
        "SECRET_TOK",
        "SIGVAL",
        "COOKIE_SECRET",
        "BEARER_TOK",
        "user:pw",
    ] {
        assert!(!plan.explanation_zh.contains(secret));
        assert!(!plan.explanation_en.contains(secret));
    }
}

#[test]
fn safe_return_page_url_never_exposes_signed_download_url_or_query() {
    assert_eq!(
        safe_return_page_url(
            Some("https://u:p@site.test/dl/page?token=secret#frag"),
            "https://cdn.test/file.zip?sig=dlsecret"
        )
        .as_deref(),
        Some("https://site.test/dl/page")
    );
    assert_eq!(
        safe_return_page_url(
            Some("https://cdn.test/file.zip?sig=dlsecret"),
            "https://cdn.test/file.zip?sig=other"
        ),
        None
    );
    assert_eq!(
        safe_return_page_url(Some("javascript:alert(1)"), "https://cdn.test/file.zip"),
        None
    );
    assert_eq!(
        safe_return_page_url(Some("file:///C:/Users/secret"), "https://cdn.test/file.zip"),
        None
    );
    assert_eq!(
        safe_return_page_url(None, "https://cdn.test/file.zip"),
        None
    );
}

#[test]
fn strong_etag_check_rejects_weak_and_empty_etags() {
    assert!(is_strong_etag(Some("\"abc123\"")));
    assert!(!is_strong_etag(Some("W/\"abc123\"")));
    assert!(!is_strong_etag(Some("w/\"abc123\"")));
    assert!(!is_strong_etag(Some("")));
    assert!(!is_strong_etag(None));
}

#[test]
fn conservative_source_check_verdicts() {
    let checker = ConservativeSourceCheck;

    let v = checker.compare(
        &stored_http(Some("\"v1\""), true),
        &probed_http(Some("\"v1\"")),
    );
    assert!(matches!(
        v,
        CheckVerdict::SameVersion { ref evidence } if evidence.contains(&EvidenceKind::StrongEtag)
    ));

    let v = checker.compare(
        &stored_http(Some("\"v1\""), true),
        &probed_http(Some("\"v2\"")),
    );
    assert!(matches!(
        v,
        CheckVerdict::DifferentVersion {
            reason: VersionMismatchReason::EtagChanged
        }
    ));

    let v = checker.compare(
        &stored_http(Some("W/\"v1\""), true),
        &probed_http(Some("W/\"v1\"")),
    );
    assert!(matches!(
        v,
        CheckVerdict::Unknown {
            reason: UnknownReason::WeakValidatorOnly
        }
    ));

    let v = checker.compare(&stored_http(None, true), &probed_http(None));
    assert!(matches!(
        v,
        CheckVerdict::Unknown {
            reason: UnknownReason::MissingStrongValidator
        }
    ));

    let mut login = probed_http(Some("\"v1\""));
    login.is_login_page = true;
    login.content_type = Some("text/html; charset=utf-8".into());
    let v = checker.compare(&stored_http(Some("\"v1\""), true), &login);
    assert!(matches!(
        v,
        CheckVerdict::DifferentVersion {
            reason: VersionMismatchReason::LoginPage
        }
    ));

    let mut no_range = probed_http(Some("\"v1\""));
    no_range.resumable = false;
    let v = checker.compare(&stored_http(Some("\"v1\""), true), &no_range);
    assert!(matches!(
        v,
        CheckVerdict::DifferentVersion {
            reason: VersionMismatchReason::RangeLost
        }
    ));

    let hls_old = StoredIdentity {
        kind: TaskKind::Hls,
        total: None,
        content_type: None,
        etag: None,
        last_modified: None,
        resumable: true,
        hls_fingerprint: Some("fp-1".into()),
        has_progress: true,
        source_site: Some("https://origin.test".into()),
    };
    let mut hls_new = ProbedIdentity {
        kind: TaskKind::Hls,
        total: None,
        content_type: None,
        etag: None,
        last_modified: None,
        resumable: true,
        hls_fingerprint: Some("fp-2".into()),
        is_login_page: false,
    };
    assert!(matches!(
        checker.compare(&hls_old, &hls_new),
        CheckVerdict::DifferentVersion {
            reason: VersionMismatchReason::HlsPlaylistChanged
        }
    ));
    hls_new.hls_fingerprint = Some("fp-1".into());
    assert!(matches!(
        checker.compare(&hls_old, &hls_new),
        CheckVerdict::SameVersion { .. }
    ));

    let info = strong_probe(Some(1000), Some("\"v1\""), Some("text/html"));
    let probed = ProbedIdentity::from_probe(&info, None);
    assert!(probed.is_login_page);
}

fn base_config() -> SessionConfig {
    SessionConfig {
        task_id: TaskId(7),
        task_rev: 3,
        task_state: TaskState::Failed {
            error: Error::new(ErrorKind::LinkExpired, "HTTP 410"),
        },
        source_site: Some("https://origin.test/dl?token=secret".into()),
        page_url: Some("https://origin.test/dl/item?token=secret".into()),
        download_url: "https://cdn.test/file.zip?sig=secret".into(),
        tab_id: Some(42),
        saved_bytes: 950,
        original_file_name: "file.zip".into(),
        now_ms: 1_000,
        ttl_ms: 60_000,
    }
}

#[test]
fn unrelated_downloads_and_wrong_tabs_never_hijack_session() {
    let mut store = RelinkStore::new();
    let session = store.start(base_config()).expect("start session");
    assert_eq!(session.source_site.as_deref(), Some("https://origin.test"));
    assert_eq!(
        session.safe_page_url.as_deref(),
        Some("https://origin.test/dl/item")
    );
    let sref = session.session_ref.clone();

    let wrong_tab = Candidate {
        session_ref: Some(sref.clone()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(99),
        now_ms: 2_000,
    };
    assert!(matches!(
        store.match_candidate(&wrong_tab),
        CandidateMatch::Unmatched { .. }
    ));

    let wrong_site = Candidate {
        session_ref: Some(sref.clone()),
        source_site: Some("https://other.test".into()),
        tab_id: Some(42),
        now_ms: 2_000,
    };
    assert!(matches!(
        store.match_candidate(&wrong_site),
        CandidateMatch::Unmatched { .. }
    ));

    let no_ref = Candidate {
        session_ref: None,
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms: 2_000,
    };
    assert!(matches!(
        store.match_candidate(&no_ref),
        CandidateMatch::Unmatched { .. }
    ));

    let good = Candidate {
        session_ref: Some(sref.clone()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms: 2_000,
    };
    let attempt = match store.match_candidate(&good) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("expected Matched, got {other:?}"),
    };

    assert!(matches!(
        store.match_candidate(&good),
        CandidateMatch::Unmatched { .. }
    ));

    let mock = MockSourceCheck {
        verdict: CheckVerdict::SameVersion {
            evidence: vec![EvidenceKind::StrongEtag],
        },
    };
    let outcome = store.finish_probe(
        &sref,
        attempt,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &mock,
        true,
        3,
        3_000,
    );
    assert!(matches!(
        outcome,
        RelinkOutcome::ContinuedFromSaved { saved_bytes: 950 }
    ));
    let second = store.finish_probe(
        &sref,
        attempt,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &mock,
        true,
        3,
        3_100,
    );
    assert!(matches!(
        second,
        RelinkOutcome::NotReplacedKeptProgress { .. }
    ));
}

#[test]
fn stale_probe_cannot_commit_after_cancel_timeout_remove_or_rev_change() {
    let mock = MockSourceCheck {
        verdict: CheckVerdict::SameVersion {
            evidence: vec![EvidenceKind::StrongEtag],
        },
    };
    let good_cand = |sref: &str, now_ms| Candidate {
        session_ref: Some(sref.to_string()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms,
    };

    let mut store = RelinkStore::new();
    let s = store.start(base_config()).unwrap();
    let attempt = match store.match_candidate(&good_cand(&s.session_ref, 2_000)) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    store.cancel(&s.session_ref);
    let out = store.finish_probe(
        &s.session_ref,
        attempt,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &mock,
        true,
        3,
        2_500,
    );
    assert!(matches!(
        out,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: false,
            ..
        }
    ));

    let mut store = RelinkStore::new();
    let s = store.start(base_config()).unwrap();
    let attempt = match store.match_candidate(&good_cand(&s.session_ref, 2_000)) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    let out = store.finish_probe(
        &s.session_ref,
        attempt,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &mock,
        true,
        3,
        62_000,
    );
    assert!(matches!(
        out,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: false,
            ..
        }
    ));
    assert_eq!(
        store.get(&s.session_ref).unwrap().status,
        SessionStatus::Expired
    );

    let mut store = RelinkStore::new();
    let s = store.start(base_config()).unwrap();
    let attempt = match store.match_candidate(&good_cand(&s.session_ref, 2_000)) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    let out = store.finish_probe(
        &s.session_ref,
        attempt,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &mock,
        false,
        3,
        2_500,
    );
    assert!(matches!(
        out,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: false,
            ..
        }
    ));
    assert_eq!(
        store.get(&s.session_ref).unwrap().status,
        SessionStatus::TaskRemoved
    );

    let mut store = RelinkStore::new();
    let s = store.start(base_config()).unwrap();
    let attempt = match store.match_candidate(&good_cand(&s.session_ref, 2_000)) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    let out = store.finish_probe(
        &s.session_ref,
        attempt,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &mock,
        true,
        4,
        2_500,
    );
    assert!(matches!(
        out,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: false,
            ..
        }
    ));
    assert_eq!(
        store.get(&s.session_ref).unwrap().status,
        SessionStatus::RevisionChanged
    );
}

#[test]
fn failed_new_link_allows_retry_and_restart_ends_waiting() {
    let mut store = RelinkStore::new();
    let s = store.start(base_config()).unwrap();
    let good = Candidate {
        session_ref: Some(s.session_ref.clone()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms: 2_000,
    };

    let a1 = match store.match_candidate(&good) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    let out1 = store.finish_probe(
        &s.session_ref,
        a1,
        &stored_http(Some("\"v1\""), true),
        Err(Error::new(ErrorKind::LinkExpired, "HTTP 403")),
        &ConservativeSourceCheck,
        true,
        3,
        2_500,
    );
    assert!(matches!(
        out1,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: true,
            ..
        }
    ));
    assert_eq!(
        store.get(&s.session_ref).unwrap().status,
        SessionStatus::Waiting
    );

    let a2 = match store.match_candidate(&Candidate {
        now_ms: 3_000,
        ..good.clone()
    }) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    let out2 = store.finish_probe(
        &s.session_ref,
        a2,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v2\""))),
        &ConservativeSourceCheck,
        true,
        3,
        3_500,
    );
    assert!(matches!(out2, RelinkOutcome::MustRedownload { .. }));
    assert_eq!(
        store.get(&s.session_ref).unwrap().status,
        SessionStatus::Waiting
    );

    store.on_restart();
    let ended = store.get(&s.session_ref).unwrap();
    assert_eq!(ended.status, SessionStatus::RestartLost);
    assert!(matches!(
        store.match_candidate(&Candidate {
            now_ms: 4_000,
            ..good
        }),
        CandidateMatch::Unmatched { .. }
    ));
}

#[test]
fn sanitize_text_scrubs_quoted_and_embedded_urls_and_compact_headers() {
    let samples = [
        (
            "err (\"https://user:pw@cdn.example/f?token=QSECRET#frag\")",
            "QSECRET",
        ),
        ("url=https://cdn.example/f?sig=ESECRET", "ESECRET"),
        ("Cookie:sid=COMPACT_COOKIE", "COMPACT_COOKIE"),
        ("Authorization:Bearer COMPACT_BEARER", "COMPACT_BEARER"),
    ];
    for (raw, secret) in samples {
        let clean = sanitize_text(raw);
        assert!(!clean.contains(secret), "leaked {secret} in {clean}");
    }
    assert!(!sanitize_text("https://user:pw@cdn.example/f").contains("user:pw"));
}

#[test]
fn starting_second_session_for_same_task_cancels_previous_waiting_session() {
    let mut store = RelinkStore::new();
    let first = store.start(base_config()).expect("first");
    let second = store
        .start(SessionConfig {
            now_ms: 2_000,
            ..base_config()
        })
        .expect("second");
    assert_ne!(first.session_ref, second.session_ref);
    assert_eq!(
        store.get(&first.session_ref).unwrap().status,
        SessionStatus::Canceled
    );
    assert_eq!(
        store.get(&second.session_ref).unwrap().status,
        SessionStatus::Waiting
    );
    assert!(matches!(
        store.match_candidate(&Candidate {
            session_ref: Some(first.session_ref),
            source_site: Some("https://origin.test".into()),
            tab_id: Some(42),
            now_ms: 2_500,
        }),
        CandidateMatch::Unmatched { .. }
    ));
}

#[test]
fn relink_store_bounds_growth_and_never_evicts_live_waiting_session() {
    let mut store = RelinkStore::new();
    let live_cfg = SessionConfig {
        task_id: TaskId(1),
        now_ms: 1_000,
        ttl_ms: 600_000,
        ..base_config()
    };
    let live = store.start(live_cfg).expect("live session");

    for i in 2..202u64 {
        let s = store
            .start(SessionConfig {
                task_id: TaskId(i),
                now_ms: 1_000 + i * 10,
                ttl_ms: 50,
                ..base_config()
            })
            .expect("flood session");
        if i % 2 == 0 {
            store.cancel(&s.session_ref);
        }
    }

    assert!(
        store.len() <= 64,
        "expected bounded RelinkStore (<= 64), got {}",
        store.len()
    );
    assert_eq!(
        store.get(&live.session_ref).map(|s| s.status),
        Some(SessionStatus::Waiting),
        "live Waiting session on task 1 must never be evicted"
    );
}

#[test]
fn backwards_and_saturating_clock_never_extend_deadline() {
    let mut store = RelinkStore::new();
    let s = store
        .start(SessionConfig {
            now_ms: 10_000,
            ttl_ms: 5_000,
            ..base_config()
        })
        .expect("start");

    // Backwards clock before start must not extend session.
    let back = store.match_candidate(&Candidate {
        session_ref: Some(s.session_ref.clone()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms: 9_999,
    });
    assert!(matches!(
        back,
        CandidateMatch::Unmatched {
            reason: "session_expired"
        }
    ));
    assert_eq!(
        store.get(&s.session_ref).unwrap().status,
        SessionStatus::Expired
    );

    // Same rule in finish_probe when clock goes backwards after match.
    let s2 = store
        .start(SessionConfig {
            now_ms: 10_000,
            ttl_ms: 5_000,
            ..base_config()
        })
        .expect("start 2");
    let att = match store.match_candidate(&Candidate {
        session_ref: Some(s2.session_ref.clone()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms: 11_000,
    }) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    let out = store.finish_probe(
        &s2.session_ref,
        att,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &ConservativeSourceCheck,
        true,
        3,
        9_000,
    );
    assert!(matches!(
        out,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: false,
            ..
        }
    ));
    assert_eq!(
        store.get(&s2.session_ref).unwrap().status,
        SessionStatus::Expired
    );

    // Saturation: ttl_ms = u64::MAX must still expire at now_ms = u64::MAX.
    let s3 = store
        .start(SessionConfig {
            now_ms: u64::MAX - 10,
            ttl_ms: u64::MAX,
            ..base_config()
        })
        .expect("start sat");
    let sat = store.match_candidate(&Candidate {
        session_ref: Some(s3.session_ref.clone()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms: u64::MAX,
    });
    assert!(matches!(
        sat,
        CandidateMatch::Unmatched {
            reason: "session_expired"
        }
    ));
}

#[test]
fn exactly_once_and_stale_attempt_cannot_commit_or_disturb_latest() {
    let mut store = RelinkStore::new();
    let s = store.start(base_config()).expect("start");
    let cand = |now_ms| Candidate {
        session_ref: Some(s.session_ref.clone()),
        source_site: Some("https://origin.test".into()),
        tab_id: Some(42),
        now_ms,
    };

    let att_a = match store.match_candidate(&cand(2_000)) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    // Second candidate while A is in flight is rejected.
    assert!(matches!(
        store.match_candidate(&cand(2_100)),
        CandidateMatch::Unmatched {
            reason: "attempt_in_flight"
        }
    ));
    // A fails transiently so B can start.
    let fail_a = store.finish_probe(
        &s.session_ref,
        att_a,
        &stored_http(Some("\"v1\""), true),
        Err(Error::new(ErrorKind::Network, "reset")),
        &ConservativeSourceCheck,
        true,
        3,
        2_200,
    );
    assert!(matches!(
        fail_a,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: true,
            ..
        }
    ));

    let att_b = match store.match_candidate(&cand(2_300)) {
        CandidateMatch::Matched { attempt_id, .. } => attempt_id,
        other => panic!("{other:?}"),
    };
    assert_ne!(att_a, att_b);

    // Late/replayed success for A while B is active is discarded without touching session or B.
    let stale_a = store.finish_probe(
        &s.session_ref,
        att_a,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &ConservativeSourceCheck,
        true,
        3,
        2_400,
    );
    assert!(matches!(
        stale_a,
        RelinkOutcome::NotReplacedKeptProgress {
            can_retry: false,
            ..
        }
    ));
    assert_eq!(
        store.get(&s.session_ref).unwrap().status,
        SessionStatus::Waiting
    );

    // Only B commits.
    let ok_b = store.finish_probe(
        &s.session_ref,
        att_b,
        &stored_http(Some("\"v1\""), true),
        Ok(probed_http(Some("\"v1\""))),
        &ConservativeSourceCheck,
        true,
        3,
        2_500,
    );
    assert!(matches!(
        ok_b,
        RelinkOutcome::ContinuedFromSaved { saved_bytes: 950 }
    ));

    // Replays after commit never produce a second replacement.
    for replay in [att_a, att_b] {
        let dup = store.finish_probe(
            &s.session_ref,
            replay,
            &stored_http(Some("\"v1\""), true),
            Ok(probed_http(Some("\"v1\""))),
            &ConservativeSourceCheck,
            true,
            3,
            2_600,
        );
        assert!(matches!(
            dup,
            RelinkOutcome::NotReplacedKeptProgress {
                can_retry: false,
                ..
            }
        ));
    }
    assert!(matches!(
        store.match_candidate(&cand(2_700)),
        CandidateMatch::Unmatched {
            reason: "session_not_waiting"
        }
    ));
}

/// Reusable equivalence table so the integrator can verify swapping
/// `ConservativeSourceCheck` for Task 04's `compare_content_for_relink`.
fn assert_source_check_table(checker: &dyn SourceCheck) {
    let base_stored = |etag: Option<&str>, lm: Option<&str>, has_progress: bool| StoredIdentity {
        kind: TaskKind::Http,
        total: Some(1000),
        content_type: Some("application/zip".into()),
        etag: etag.map(str::to_string),
        last_modified: lm.map(str::to_string),
        resumable: true,
        hls_fingerprint: None,
        has_progress,
        source_site: Some("https://origin.test".into()),
    };
    let base_probed = |etag: Option<&str>, lm: Option<&str>| ProbedIdentity {
        kind: TaskKind::Http,
        total: Some(1000),
        content_type: Some("application/zip".into()),
        etag: etag.map(str::to_string),
        last_modified: lm.map(str::to_string),
        resumable: true,
        hls_fingerprint: None,
        is_login_page: false,
    };
    let hls_stored = |fp: Option<&str>| StoredIdentity {
        kind: TaskKind::Hls,
        total: None,
        content_type: Some("application/vnd.apple.mpegurl".into()),
        etag: None,
        last_modified: None,
        resumable: true,
        hls_fingerprint: fp.map(str::to_string),
        has_progress: true,
        source_site: Some("https://origin.test".into()),
    };
    let hls_probed = |fp: Option<&str>| ProbedIdentity {
        kind: TaskKind::Hls,
        total: None,
        content_type: Some("application/vnd.apple.mpegurl".into()),
        etag: None,
        last_modified: None,
        resumable: true,
        hls_fingerprint: fp.map(str::to_string),
        is_login_page: false,
    };

    let cases: Vec<(&str, StoredIdentity, ProbedIdentity, CheckVerdict)> = vec![
        (
            "strong etag equal",
            base_stored(Some("\"v1\""), None, true),
            base_probed(Some("\"v1\""), None),
            CheckVerdict::SameVersion {
                evidence: vec![EvidenceKind::StrongEtag],
            },
        ),
        (
            "strong etag different",
            base_stored(Some("\"v1\""), None, true),
            base_probed(Some("\"v2\""), None),
            CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::EtagChanged,
            },
        ),
        (
            "weak etag equal with progress",
            base_stored(Some("W/\"v1\""), None, true),
            base_probed(Some("W/\"v1\""), None),
            CheckVerdict::Unknown {
                reason: UnknownReason::WeakValidatorOnly,
            },
        ),
        (
            "weak etag equal without progress",
            base_stored(Some("W/\"v1\""), None, false),
            base_probed(Some("W/\"v1\""), None),
            CheckVerdict::Unknown {
                reason: UnknownReason::WeakValidatorOnly,
            },
        ),
        (
            "unquoted etag treated as weak",
            base_stored(Some("unquoted-v1"), None, true),
            base_probed(Some("unquoted-v1"), None),
            CheckVerdict::Unknown {
                reason: UnknownReason::WeakValidatorOnly,
            },
        ),
        (
            "no validators with progress",
            base_stored(None, None, true),
            base_probed(None, None),
            CheckVerdict::Unknown {
                reason: UnknownReason::MissingStrongValidator,
            },
        ),
        (
            "no validators without progress",
            base_stored(None, None, false),
            base_probed(None, None),
            CheckVerdict::Unknown {
                reason: UnknownReason::MissingStrongValidator,
            },
        ),
        (
            "length changed",
            base_stored(Some("\"v1\""), None, true),
            ProbedIdentity {
                total: Some(2000),
                ..base_probed(Some("\"v1\""), None)
            },
            CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::TotalChanged,
            },
        ),
        (
            "last-modified differs",
            base_stored(None, Some("Mon, 01 Jan 2024 00:00:00 GMT"), true),
            base_probed(None, Some("Tue, 02 Jan 2024 00:00:00 GMT")),
            CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::LastModifiedChanged,
            },
        ),
        (
            "last-modified equal with length",
            base_stored(None, Some("Mon, 01 Jan 2024 00:00:00 GMT"), true),
            base_probed(None, Some("Mon, 01 Jan 2024 00:00:00 GMT")),
            CheckVerdict::SameVersion {
                evidence: vec![EvidenceKind::LastModifiedAndLength],
            },
        ),
        (
            "range answered 200",
            base_stored(Some("\"v1\""), None, true),
            ProbedIdentity {
                resumable: false,
                ..base_probed(Some("\"v1\""), None)
            },
            CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::RangeLost,
            },
        ),
        (
            "login page content-type",
            base_stored(Some("\"v1\""), None, true),
            ProbedIdentity {
                content_type: Some("text/html; charset=utf-8".into()),
                is_login_page: true,
                ..base_probed(Some("\"v1\""), None)
            },
            CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::LoginPage,
            },
        ),
        (
            "hls sequence changed",
            hls_stored(Some("fp_seq_1")),
            hls_probed(Some("fp_seq_2")),
            CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::HlsPlaylistChanged,
            },
        ),
        (
            "hls fingerprint equal",
            hls_stored(Some("fp_seq_1")),
            hls_probed(Some("fp_seq_1")),
            CheckVerdict::SameVersion {
                evidence: vec![EvidenceKind::HlsFingerprint],
            },
        ),
        (
            "hls missing fingerprint",
            hls_stored(None),
            hls_probed(Some("fp_seq_1")),
            CheckVerdict::Unknown {
                reason: UnknownReason::MissingHlsFingerprint,
            },
        ),
        (
            "task kind changed",
            base_stored(Some("\"v1\""), None, true),
            hls_probed(Some("fp_seq_1")),
            CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::KindChanged,
            },
        ),
    ];
    assert!(cases.len() >= 12);
    for (name, stored, probed, expected) in cases {
        assert_eq!(checker.compare(&stored, &probed), expected, "row: {name}");
    }
}

#[test]
fn conservative_source_check_matches_equivalence_table() {
    assert_source_check_table(&ConservativeSourceCheck);
}

#[test]
fn sanitize_and_classify_strip_canary_url_auth_and_windows_user_path() {
    let canary = "failed: https://h/x?sig=SECRET&Authorization: Bearer abc at C:\\Users\\AliceSecret\\Downloads\\movie.part";
    let clean = sanitize_text(canary);
    let plan = classify_error(&Error::new(ErrorKind::Network, canary));
    for text in [clean, plan.explanation_zh, plan.explanation_en] {
        assert!(!text.contains("SECRET"), "leaked SECRET in {text}");
        assert!(!text.contains("abc"), "leaked bearer token in {text}");
        assert!(!text.contains("AliceSecret"), "leaked user name in {text}");
        assert!(!text.contains("sig="), "leaked query in {text}");
    }
}

#[test]
fn identity_source_check_matches_equivalence_table() {
    // Integration: relink uses task 04's comparator and must agree with the
    // conservative table that 05 was developed against.
    assert_source_check_table(&IdentitySourceCheck);
}

#[tokio::test(start_paused = true)]
async fn relink_session_survives_restart_without_capturing_the_next_download() {
    use sluice_manager::recovery::{Candidate, SessionStatus};

    let h = Harness::new(sluice_core::Settings::default()).await;
    let id = h.add("http://127.0.0.1/original.bin").await;
    h.wait_state(id, |s| matches!(s, sluice_core::TaskState::Done))
        .await;
    let mut stored = h.store.load_tasks().unwrap().remove(0);
    h.manager.shutdown().await;
    stored.view.state = sluice_core::TaskState::Paused;
    h.store.save_task(&stored).unwrap();

    let settings = h.store.load_settings().unwrap();
    let first = start_on(h.home.path(), &settings).await;
    let reference = first
        .manager
        .start_relink_session(id, Some(8))
        .await
        .unwrap();
    first.manager.shutdown().await;

    let restarted = start_on(h.home.path(), &settings).await;
    assert_eq!(
        restarted
            .manager
            .relink_session_status(&reference)
            .await
            .unwrap(),
        Some(SessionStatus::Waiting)
    );
    let rejected = restarted
        .manager
        .submit_relink_candidate(
            Candidate {
                session_ref: None,
                source_site: Some("http://127.0.0.1".into()),
                tab_id: Some(8),
                now_ms: 0,
            },
            sluice_core::RequestSpec::new("http://127.0.0.1/unrelated.bin"),
        )
        .await;
    assert!(rejected.is_err());
    assert_eq!(
        common::get_from(&restarted.manager, id)
            .await
            .unwrap()
            .state,
        sluice_core::TaskState::Paused
    );
    restarted.manager.shutdown().await;

    stored.request = sluice_core::RequestSpec::new("http://127.0.0.1/changed.bin");
    h.store.save_task(&stored).unwrap();
    let changed = start_on(h.home.path(), &settings).await;
    assert_eq!(
        changed
            .manager
            .relink_session_status(&reference)
            .await
            .unwrap(),
        Some(SessionStatus::RestartLost)
    );
    let fresh = changed
        .manager
        .start_relink_session(id, Some(8))
        .await
        .unwrap();
    let accepted = changed
        .manager
        .submit_relink_candidate(
            Candidate {
                session_ref: Some(fresh),
                source_site: Some("http://127.0.0.1".into()),
                tab_id: Some(8),
                now_ms: 0,
            },
            sluice_core::RequestSpec::new("http://127.0.0.1/changed.bin"),
        )
        .await
        .unwrap();
    assert!(matches!(accepted, sluice_core::protocol::Reply::Task { task } if task.id == id));
    changed.manager.shutdown().await;
}

#[test]
fn wiring_adapter_restores_only_task_ids_and_removes_markers() {
    use sluice_manager::StoreSessionPersist;
    use std::sync::Arc;

    let temp = tempfile::tempdir().unwrap();
    let id = sluice_core::TaskId(124);
    {
        let store = Arc::new(sluice_store::Store::open(temp.path().to_owned()).unwrap());
        let mut adapter = StoreSessionPersist::new(store);
        adapter.save(id, 8000).unwrap();
        adapter.save(id, 9000).unwrap();
    }
    let store = Arc::new(sluice_store::Store::open(temp.path().to_owned()).unwrap());
    let mut adapter = StoreSessionPersist::new(store);
    assert_eq!(adapter.load().unwrap(), [id]);
    let bytes = std::fs::read(temp.path().join("relink-markers.json")).unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        doc["rows"],
        serde_json::json!([{"task":124,"deadline_ms":9000}])
    );
    adapter.remove(id).unwrap();
    assert!(adapter.load().unwrap().is_empty());
}
