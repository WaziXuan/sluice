//! Local 127.0.0.1 HTTP recovery tests (05A, 05C, 05D).

mod common;

use std::fs;

use common::{RunHarness, assert_kind, engine, job, probe, read_all, start_server, temp_dir};
use sluice_core::{Engine, ErrorKind, ProbeInfo, RequestSpec, TaskKind};
use sluice_testserver::{Route, pattern};

const MIB: usize = 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relink_at_95_percent_resumes_byte_exact_and_records_redownloaded() {
    let server = start_server().await;
    let total = 2 * MIB;
    let body = pattern(total, 55);
    let v1_headers = vec![("ETag".into(), "\"v1\"".into())];

    server.set(
        "/old",
        Route {
            body: body.clone(),
            headers: v1_headers.clone(),
            bytes_per_sec: Some(256 * 1024),
            ..Route::default()
        },
    );
    let old_url = server.url("/old?token=old-secret-123");
    let engine = engine();
    let info = probe(&engine, &old_url).await.expect("probe old");
    assert_eq!(info.etag.as_deref(), Some("\"v1\""));
    assert_eq!(info.total, Some(total as u64));
    assert!(info.resumable);

    let dir = temp_dir();
    let target = dir.path().join("archive.bin");
    let harness = RunHarness::new();
    let mut rx = harness.receiver();
    let cancel = harness.cancel.clone();
    let threshold = (total as u64 * 95) / 100;
    let watcher = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            if rx.borrow().done >= threshold {
                cancel.cancel();
                break;
            }
        }
    });
    let run_job = job(&old_url, &info, &target, 1);
    let first = harness.run(&engine, run_job).await;
    let _ = watcher.await;
    let err = assert_kind(first, ErrorKind::Cancelled);
    assert_eq!(err.kind, ErrorKind::Cancelled);

    let checkpoint = harness.sink.last().expect("checkpoint saved at >=95%");
    let saved_bytes = checkpoint["segments"]
        .as_array()
        .expect("segments array")
        .iter()
        .map(|s| s["done"].as_u64().unwrap_or(0))
        .sum::<u64>();
    assert!(
        saved_bytes >= threshold && saved_bytes < total as u64,
        "expected saved_bytes in [{threshold}, {total}), got {saved_bytes}"
    );

    server.set(
        "/old",
        Route {
            status: 410,
            ..Route::default()
        },
    );
    let dead = probe(&engine, &old_url)
        .await
        .expect_err("old link must be 410");
    assert_eq!(dead.kind, ErrorKind::LinkExpired);
    assert!(!dead.message.contains("old-secret-123"));

    server.set(
        "/new",
        Route {
            body: body.clone(),
            headers: v1_headers,
            ..Route::default()
        },
    );
    let new_url = server.url("/new?token=fresh-secret-456");
    let new_info = probe(&engine, &new_url).await.expect("probe new");
    assert_eq!(new_info.etag.as_deref(), Some("\"v1\""));
    assert_eq!(new_info.total, Some(total as u64));
    assert!(new_info.resumable);

    let mut resume_job = job(&new_url, &new_info, &target, 1);
    resume_job.checkpoint = Some(checkpoint);
    let resume_harness = RunHarness::new();
    let outcome = resume_harness
        .run(&engine, resume_job)
        .await
        .expect("resume on new link");
    assert_eq!(outcome.bytes, total as u64);
    assert_eq!(read_all(&target), body.as_ref());

    let redownloaded = total as u64 - saved_bytes;
    let new_reqs = server
        .seen()
        .iter()
        .filter(|s| s.path.starts_with("/new"))
        .count();
    assert!(
        new_reqs <= 4,
        "expected few requests on /new, got {new_reqs}"
    );
    assert!(
        redownloaded <= (total as u64) / 10,
        "expected <= 10% redownloaded, got {redownloaded} of {total}"
    );
}

#[tokio::test]
async fn relink_rejects_same_size_different_etag_login_page_and_range_200() {
    let server = start_server().await;
    let total = 256 * 1024;
    let body = pattern(total, 77);
    let dir = temp_dir();
    let target = dir.path().join("bundle.zip");
    let part = dir.path().join("bundle.zip.part");

    server.set(
        "/old",
        Route {
            body: body.clone(),
            headers: vec![
                ("ETag".into(), "\"v1\"".into()),
                ("Content-Type".into(), "application/zip".into()),
            ],
            ..Route::default()
        },
    );
    let old_url = server.url("/old");
    let engine = engine();
    let info = probe(&engine, &old_url).await.expect("probe old");
    let h = RunHarness::new();
    h.cancel.cancel();
    let _ = h.run(&engine, job(&old_url, &info, &target, 2)).await;
    let checkpoint = h.sink.last().expect("checkpoint");
    let part_before = fs::read(&part).expect("part exists");

    server.set(
        "/diff-etag",
        Route {
            body: pattern(total, 88),
            headers: vec![
                ("ETag".into(), "\"v2\"".into()),
                ("Content-Type".into(), "application/zip".into()),
            ],
            ..Route::default()
        },
    );
    let diff_url = server.url("/diff-etag");
    let diff_info = probe(&engine, &diff_url).await.expect("probe diff");
    let mut diff_job = job(&diff_url, &diff_info, &target, 2);
    diff_job.checkpoint = Some(checkpoint.clone());
    let err = assert_kind(
        RunHarness::new().run(&engine, diff_job).await,
        ErrorKind::RemoteChanged,
    );
    assert!(err.message.starts_with("无法"));
    assert!(!target.exists());
    assert_eq!(fs::read(&part).expect("part kept"), part_before);

    server.set(
        "/login",
        Route {
            body: bytes::Bytes::from_static(b"<html><body>Sign in</body></html>"),
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
            ..Route::default()
        },
    );
    let login_url = server.url("/login?token=login-secret");
    let login_info = ProbeInfo {
        kind: TaskKind::Http,
        file_name: "bundle.zip".into(),
        total: Some(total as u64),
        resumable: true,
        content_type: Some("application/zip".into()),
        etag: Some("\"v1\"".into()),
        last_modified: None,
        variants: Vec::new(),
    };
    let mut login_job = job(&login_url, &login_info, &target, 1);
    login_job.checkpoint = Some(checkpoint.clone());
    let login_err = assert_kind(
        RunHarness::new().run(&engine, login_job).await,
        ErrorKind::LinkExpired,
    );
    assert!(!login_err.message.contains("login-secret"));
    assert!(!target.exists());
    assert_eq!(fs::read(&part).expect("part kept"), part_before);

    server.set(
        "/range200",
        Route {
            body: body.clone(),
            ranges: false,
            headers: vec![
                ("ETag".into(), "\"v1\"".into()),
                ("Content-Type".into(), "application/zip".into()),
            ],
            ..Route::default()
        },
    );
    let r200_url = server.url("/range200");
    let mut r200_job = job(&r200_url, &info, &target, 1);
    r200_job.checkpoint = Some(checkpoint);
    let r200_err = assert_kind(
        RunHarness::new().run(&engine, r200_job).await,
        ErrorKind::RemoteChanged,
    );
    assert!(!target.exists());
    assert_eq!(fs::read(&part).expect("part kept"), part_before);
    let _ = r200_err;
}

#[tokio::test]
async fn http_403_does_not_claim_expired_and_failed_new_link_can_be_retried() {
    let server = start_server().await;
    server.set(
        "/forbidden",
        Route {
            status: 403,
            ..Route::default()
        },
    );
    let url_403 = server.url("/forbidden?token=tok403");
    let engine = engine();
    let err = engine
        .probe(&RequestSpec::new(&url_403))
        .await
        .expect_err("403 must fail");
    assert_eq!(err.kind, ErrorKind::LinkExpired);
    assert!(!err.message.contains("过期"));
    assert!(!err.message.contains("tok403"));

    let body = pattern(64 * 1024, 19);
    server.set(
        "/ok",
        Route {
            body: body.clone(),
            headers: vec![("ETag".into(), "\"v1\"".into())],
            ..Route::default()
        },
    );
    let info = probe(&engine, &server.url("/ok?token=tokok"))
        .await
        .expect("retry link works");
    assert_eq!(info.total, Some(64 * 1024));
}

/// Refused connections shrink the pool; once the server is well, it grows back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_come_back_after_the_server_refused_them() {
    let server = start_server().await;
    let body = pattern(48 * MIB, 7);
    let route = |max_parallel| Route {
        body: body.clone(),
        bytes_per_sec: Some(150_000),
        max_parallel,
        headers: vec![("ETag".into(), "\"v1\"".into())],
        ..Default::default()
    };
    server.set("/f.bin", route(None));
    let url = server.url("/f.bin");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("f.bin");
    server.set("/f.bin", route(Some(1)));
    let harness = RunHarness::new();
    let ctx = harness.context();
    let run = tokio::spawn(async move {
        let job = job(&url, &info, &target, 8);
        engine.run(job, ctx).await
    });
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(server.peak_parallel("/f.bin"), 1);
    server.set("/f.bin", route(None));
    let started = std::time::Instant::now();
    while server.peak_parallel("/f.bin") < 7 {
        assert!(
            started.elapsed().as_secs() < 40,
            "still {}",
            server.peak_parallel("/f.bin")
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    harness.cancel.cancel();
    assert!(run.await.expect("join").is_err());
}

/// Some servers answer the connections above their limit like a link that is no longer valid.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_extra_connections_do_not_fail_a_working_download() {
    for status in [401, 403, 404, 410] {
        let server = start_server().await;
        let body = pattern(16 * MIB, 21);
        server.set(
            "/f.bin",
            Route {
                body: body.clone(),
                bytes_per_sec: Some(2 * MIB as u64),
                max_parallel: Some(4),
                busy_status: status,
                headers: vec![("ETag".into(), "\"v1\"".into())],
                ..Default::default()
            },
        );
        let url = server.url("/f.bin");
        let engine = engine();
        let info = probe(&engine, &url).await.expect("probe");
        let dir = temp_dir();
        let target = dir.path().join("f.bin");
        let outcome = RunHarness::new()
            .run(&engine, job(&url, &info, &target, 16))
            .await
            .unwrap_or_else(|e| panic!("{status}: {e}"));
        assert_eq!(read_all(&outcome.path), body.as_ref());
        assert!(server.peak_parallel("/f.bin") >= 3);
        // Refused once each, with a few more tries later; not hammered.
        let asked = server.seen().len();
        assert!(asked < 60, "{status}: {asked} requests");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_expires_midway_fails_soon() {
    let server = start_server().await;
    let route = |status| Route {
        status,
        body: pattern(16 * MIB, 22),
        bytes_per_sec: Some(MIB as u64),
        drop_after: Some(MIB as u64),
        drop_times: 100,
        ..Default::default()
    };
    server.set("/f.bin", route(200));
    let url = server.url("/f.bin");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("f.bin");
    let harness = RunHarness::new();
    let expire = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        server.set("/f.bin", route(403));
    };
    let started = std::time::Instant::now();
    let (outcome, ()) = tokio::join!(harness.run(&engine, job(&url, &info, &target, 8)), expire);
    assert_kind(outcome, ErrorKind::LinkExpired);
    // One second until the connections end, then two in which nobody gets in.
    assert!(started.elapsed().as_secs_f64() < 5.0);
    assert!(!target.exists());

    // Expired from the start: at once, without a storm of requests.
    let before = server.seen().len();
    let started = std::time::Instant::now();
    let target = dir.path().join("g.bin");
    let outcome = RunHarness::new()
        .run(&engine, job(&url, &info, &target, 16))
        .await;
    assert_kind(outcome, ErrorKind::LinkExpired);
    assert!(started.elapsed().as_secs_f64() < 1.5);
    assert!(server.seen().len() - before <= 40);
}

/// The folder is on a drive that is not there yet: nothing may be started over, and the
/// download goes on from where it was once the drive is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resuming_without_the_folder_keeps_the_saved_progress() {
    let server = start_server().await;
    let body = pattern(4 * MIB, 3);
    let route = |bytes_per_sec| Route {
        body: body.clone(),
        bytes_per_sec,
        headers: vec![("ETag".into(), "\"v1\"".into())],
        ..Default::default()
    };
    server.set("/f.bin", route(Some(MIB as u64)));
    let url = server.url("/f.bin");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let folder = dir.path().join("drive");
    let away = dir.path().join("away");
    let target = folder.join("f.bin");

    let first = RunHarness::new();
    let mut progress = first.receiver();
    let cancel = first.cancel.clone();
    tokio::spawn(async move {
        let _ = progress.wait_for(|p| p.done > MIB as u64).await;
        cancel.cancel();
    });
    assert_kind(
        first.run(&engine, job(&url, &info, &target, 2)).await,
        ErrorKind::Cancelled,
    );
    let mut again = job(&url, &info, &target, 2);
    again.checkpoint = first.sink.last();

    fs::rename(&folder, &away).expect("take the folder away");
    for blocked in [false, true] {
        if blocked {
            fs::write(&folder, b"").expect("a file where the folder was");
        }
        let run = RunHarness::new();
        let e = assert_kind(run.run(&engine, again.clone()).await, ErrorKind::Io);
        assert!(e.message.contains("请确认磁盘已连接"), "{}", e.message);
        assert_eq!(run.sink.count(), 0, "the checkpoint was replaced");
    }
    assert!(!folder.is_dir());

    fs::remove_file(&folder).expect("remove the file");
    fs::rename(&away, &folder).expect("bring the folder back");
    server.set("/f.bin", route(None));
    let last = RunHarness::new();
    let start = last.receiver();
    last.run(&engine, again.clone()).await.expect("goes on");
    assert_eq!(read_all(&target), body.as_ref());
    assert!(start.borrow().done >= MIB as u64);
    let asked = server.seen();
    let since_zero = asked.iter().filter(|s| {
        let range = s
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("range"));
        range.is_some_and(|(_, v)| v.starts_with("bytes=0-") && v != "bytes=0-0")
    });
    assert_eq!(since_zero.count(), 1, "started over");

    // Only the `.part` is gone: the user deleted it, so it does start over.
    fs::remove_file(&target).expect("remove");
    RunHarness::new().run(&engine, again).await.expect("anew");
    assert_eq!(read_all(&target), body.as_ref());
}
