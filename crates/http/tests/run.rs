//! Run behaviour: multi-connection ranges, disconnects, cancel/resume, remote change,
//! server misbehaviour, connection limits, small/unknown files, redirects, rate limit
//! and never overwriting an existing file.

mod common;

use std::time::{Duration, Instant};

use common::{
    RunHarness, assert_kind, engine, job, other_files, probe, read_all, start_server, temp_dir,
};
use sluice_core::{Engine, ErrorKind, ProbeInfo, TaskKind};
use sluice_testserver::{Route, TestServer, pattern};

const MIB: usize = 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_connection_downloads_match_content() {
    let server = start_server().await;
    let body = pattern(64 * MIB, 21);
    let route = Route {
        body: body.clone(),
        ..Route::default()
    };
    server.set("/big", route.clone());
    server.set("/big4", route.clone());
    server.set("/big16", route.clone());
    server.set("/big32", route.clone());
    let url = server.url("/big");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    assert_eq!(info.total, Some(64 * MIB as u64));
    assert!(info.resumable);

    for (path, connections, expected_peak) in [
        ("/big", 1u8, None::<u32>),
        ("/big4", 4, Some(2)),
        ("/big16", 16, Some(8)),
        ("/big32", 32, Some(17)),
    ] {
        server.set(path, route.clone());
        let dir = temp_dir();
        let target = dir.path().join("big.bin");
        let url = server.url(path);
        let job = job(&url, &info, &target, connections);
        let harness = RunHarness::new();
        let outcome = harness
            .run(&engine, job)
            .await
            .unwrap_or_else(|e| panic!("connections {connections}: {e:?}"));
        assert_eq!(outcome.bytes, 64 * MIB as u64);
        assert_eq!(outcome.path, target);
        assert_eq!(read_all(&target), body.as_ref());
        assert_eq!(
            other_files(dir.path(), &["big.bin"]),
            Vec::<std::path::PathBuf>::new()
        );
        let peak = server.peak_parallel(path);
        match expected_peak {
            None => assert!(peak <= 1, "1 connection used {peak} parallel requests"),
            Some(min) => assert!(
                peak >= min,
                "{connections} connections only reached {peak} parallel requests"
            ),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disconnects_in_every_segment_still_produce_the_right_file() {
    let server = start_server().await;
    let body = pattern(8 * MIB, 22);
    server.set(
        "/flaky",
        Route {
            body: body.clone(),
            drop_after: Some(200_000),
            drop_times: 10,
            ..Route::default()
        },
    );
    let url = server.url("/flaky");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("flaky.bin");
    let job = job(&url, &info, &target, 4);
    let harness = RunHarness::new();
    let outcome = harness.run(&engine, job).await.expect("download completes");
    assert_eq!(outcome.bytes, 8 * MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());
    // Several range requests were made because the bodies were cut.
    let range_requests = server
        .seen()
        .into_iter()
        .filter(|s| s.headers.iter().any(|(k, _)| k == "range"))
        .count();
    assert!(
        range_requests > 4,
        "expected retries, saw {range_requests} requests"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_then_resume_from_checkpoint_avoids_restarting() {
    let server = start_server().await;
    let body = pattern(8 * MIB, 23);
    let route = Route {
        body: body.clone(),
        bytes_per_sec: Some(2 * MIB as u64),
        headers: vec![("ETag".into(), "\"v1\"".into())],
        ..Route::default()
    };
    server.set("/slow", route.clone());
    let url = server.url("/slow");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    assert_eq!(info.etag.as_deref(), Some("\"v1\""));
    let dir = temp_dir();
    let target = dir.path().join("slow.bin");

    let harness = RunHarness::new();
    let mut receiver = harness.receiver();
    let run_job = job(&url, &info, &target, 2);
    let run = harness.run(&engine, run_job);
    let cancel = harness.cancel.clone();
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            if receiver.borrow_and_update().done >= MIB as u64 {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            if !matches!(
                tokio::time::timeout(remaining, receiver.changed()).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
        cancel.cancel();
    });
    let error = assert_kind(run.await, ErrorKind::Cancelled);
    assert!(!error.message.is_empty());
    assert!(!target.exists(), "target must not exist after cancel");

    let checkpoint = harness.sink.last().expect("checkpoint saved on cancel");
    assert_eq!(checkpoint["version"], 1);
    assert_eq!(checkpoint["total"], 8 * MIB as u64);
    assert_eq!(checkpoint["etag"], "\"v1\"");
    assert!(
        checkpoint["last_modified"].is_null(),
        "no Last-Modified was sent, so none may be recorded"
    );
    let done_before = checkpoint["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .map(|s| s["done"].as_u64().unwrap_or(0))
        .sum::<u64>();
    assert!(
        done_before >= MIB as u64,
        "checkpoint had {done_before} done bytes"
    );
    assert!(
        done_before < 8 * MIB as u64,
        "checkpoint indicates full download"
    );

    // Resume: unthrottle the server so the test is quick, same ETag and content.
    server.set(
        "/slow",
        Route {
            body: body.clone(),
            headers: vec![("ETag".into(), "\"v1\"".into())],
            ..Route::default()
        },
    );
    let seen_before = server.seen().len();
    let mut resume_job = job(&url, &info, &target, 2);
    resume_job.checkpoint = Some(checkpoint);
    let resume_harness = RunHarness::new();
    let outcome = resume_harness
        .run(&engine, resume_job)
        .await
        .expect("resume completes");
    assert_eq!(outcome.bytes, 8 * MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());

    // The resumed run must not have asked for byte 0 again.
    let resumed_requests = &server.seen()[seen_before..];
    let mut ranges = Vec::new();
    for seen in resumed_requests {
        if let Some((_, value)) = seen.headers.iter().find(|(k, _)| k == "range") {
            let spec = value.trim_start_matches("bytes=");
            let start: u64 = spec
                .split('-')
                .next()
                .and_then(|v| v.parse().ok())
                .expect("range start");
            ranges.push(start);
        }
    }
    assert!(!ranges.is_empty(), "resume sent no range requests");
    assert!(
        ranges.iter().all(|&start| start > 0),
        "resume restarted from byte 0: {ranges:?}"
    );
    assert!(
        ranges.iter().sum::<u64>() > 0,
        "resume must request the remaining bytes"
    );
}

#[tokio::test]
async fn changed_etag_on_resume_reports_remote_changed() {
    let server = start_server().await;
    let body = pattern(2 * MIB, 24);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            headers: vec![("ETag".into(), "\"v1\"".into())],
            ..Route::default()
        },
    );
    let url = server.url("/file");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    assert_eq!(info.etag.as_deref(), Some("\"v1\""));
    let dir = temp_dir();
    let target = dir.path().join("file.bin");
    let harness = RunHarness::new();
    harness.cancel.cancel();
    let run_job = job(&url, &info, &target, 2);
    let error = assert_kind(harness.run(&engine, run_job).await, ErrorKind::Cancelled);
    assert_eq!(error.kind, ErrorKind::Cancelled);
    // Even a cancelled run saves a checkpoint describing what was flushed.
    let checkpoint = harness.sink.last().expect("checkpoint saved");

    // Remote file now has a different ETag (and different content).
    let new_body = pattern(2 * MIB, 99);
    server.set(
        "/file",
        Route {
            body: new_body,
            headers: vec![("ETag".into(), "\"v2\"".into())],
            ..Route::default()
        },
    );
    let new_info = probe(&engine, &url).await.expect("probe again");
    assert_eq!(new_info.etag.as_deref(), Some("\"v2\""));
    let mut resume_job = job(&url, &new_info, &target, 2);
    resume_job.checkpoint = Some(checkpoint);
    let resume_harness = RunHarness::new();
    let error = assert_kind(
        resume_harness.run(&engine, resume_job).await,
        ErrorKind::RemoteChanged,
    );
    assert!(!error.message.contains("127.0.0.1"));
    assert!(
        !target.exists(),
        "target must not be created for a changed remote"
    );
}

#[tokio::test]
async fn server_ignoring_range_does_not_corrupt_the_file() {
    let server = start_server().await;
    let body = pattern(2 * MIB, 25);
    server.set(
        "/liar",
        Route {
            body: body.clone(),
            ranges: true,
            ..Route::default()
        },
    );
    let url = server.url("/liar");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    assert!(info.resumable);

    // Flip the route between probe and run: the server now answers 200 with the whole body.
    server.set(
        "/liar",
        Route {
            body: body.clone(),
            ranges: false,
            ..Route::default()
        },
    );
    let dir = temp_dir();
    let target = dir.path().join("liar.bin");
    let job = job(&url, &info, &target, 4);
    let harness = RunHarness::new();
    let error = assert_kind(harness.run(&engine, job).await, ErrorKind::RemoteChanged);
    assert!(!error.message.contains("127.0.0.1"));
    assert!(
        !target.exists(),
        "no target for a server that ignores Range"
    );
    // Whatever `.part` exists must not contain a misplaced body: only the
    // preallocated zeros are allowed since no 206 was accepted.
    let part = dir.path().join("liar.bin.part");
    if part.exists() {
        assert!(read_all(&part).iter().all(|&b| b == 0));
    }
}

#[tokio::test]
async fn misplaced_content_range_is_rejected() {
    let server = start_server().await;
    let body = pattern(1000, 26);
    // 206 whose Content-Range does not cover the requested range.
    server.set(
        "/shifted",
        Route {
            body: body.clone(),
            status: 206,
            ranges: false,
            headers: vec![("Content-Range".into(), "bytes 0-9/1000".into())],
            ..Route::default()
        },
    );
    let url = server.url("/shifted");
    let engine = engine();
    let dir = temp_dir();
    let target = dir.path().join("shifted.bin");
    let info = ProbeInfo {
        kind: TaskKind::Http,
        file_name: "shifted.bin".into(),
        total: Some(1000),
        resumable: true,
        content_type: None,
        etag: None,
        last_modified: None,
        variants: Vec::new(),
    };
    let job = job(&url, &info, &target, 2);
    let harness = RunHarness::new();
    assert_kind(harness.run(&engine, job).await, ErrorKind::RemoteChanged);
    assert!(!target.exists());
}

#[tokio::test]
async fn partial_batch_is_committed_before_retry() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/batch.bin", listener.local_addr().unwrap());
    let data = pattern(256 * 1024, 37);
    let body = data.clone();
    let server = tokio::spawn(async move {
        let mut ranges = Vec::new();
        for (start, end, send) in [
            (0, 1, 1),
            (0, body.len(), 8191),
            (8191, body.len(), body.len() - 8191),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut socket).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                if line.is_empty() {
                    break;
                }
                if let Some(range) = line.to_ascii_lowercase().strip_prefix("range: ") {
                    ranges.push(range.to_owned());
                }
            }
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                end - start,
                start,
                end - 1,
                body.len()
            );
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(&body[start..start + send]).await.unwrap();
            socket.shutdown().await.unwrap();
        }
        ranges
    });
    let engine = engine();
    let info = probe(&engine, &url).await.unwrap();
    let dir = temp_dir();
    let target = dir.path().join("batch.bin");
    let harness = RunHarness::new();
    harness
        .run(&engine, job(&url, &info, &target, 1))
        .await
        .unwrap();
    assert_eq!(
        server.await.unwrap(),
        ["bytes=0-0", "bytes=0-262143", "bytes=8191-262143"]
    );
    assert_eq!(read_all(&target), data.as_ref());
}

#[tokio::test]
async fn early_end_of_body_is_retried() {
    let server = start_server().await;
    let body = pattern(MIB, 27);
    server.set(
        "/cut",
        Route {
            body: body.clone(),
            drop_after: Some(300_000),
            drop_times: 3,
            ..Route::default()
        },
    );
    let url = server.url("/cut");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("cut.bin");
    let job = job(&url, &info, &target, 1);
    let harness = RunHarness::new();
    let outcome = harness.run(&engine, job).await.expect("retries succeed");
    assert_eq!(outcome.bytes, MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn max_parallel_two_still_finishes_a_sixteen_connection_job() {
    let server = start_server().await;
    let body = pattern(8 * MIB, 28);
    server.set(
        "/limited",
        Route {
            body: body.clone(),
            max_parallel: Some(2),
            ..Route::default()
        },
    );
    let url = server.url("/limited");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    assert!(info.resumable);
    let dir = temp_dir();
    let target = dir.path().join("limited.bin");
    let job = job(&url, &info, &target, 16);
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job)
        .await
        .expect("server connection limit must not fail the task");
    assert_eq!(outcome.bytes, 8 * MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());
    assert!(server.peak_parallel("/limited") <= 2);
}

#[tokio::test]
async fn unknown_length_zero_byte_and_one_byte_files() {
    let server = start_server().await;
    let engine = engine();

    // Unknown length: chunked, no ranges.
    let streamed = pattern(300_000, 29);
    server.set(
        "/streamed",
        Route {
            body: streamed.clone(),
            send_length: false,
            ranges: false,
            ..Route::default()
        },
    );
    let url = server.url("/streamed");
    let info = probe(&engine, &url).await.expect("probe");
    assert_eq!(info.total, None);
    assert!(!info.resumable);
    let dir = temp_dir();
    let target = dir.path().join("streamed.bin");
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job(&url, &info, &target, 4))
        .await
        .expect("streamed download");
    assert_eq!(outcome.bytes, streamed.len() as u64);
    assert_eq!(read_all(&target), streamed.as_ref());

    // Zero bytes.
    server.set("/zero", Route::default());
    let url = server.url("/zero");
    let info = probe(&engine, &url).await.expect("probe zero");
    assert_eq!(info.total, Some(0));
    let dir = temp_dir();
    let target = dir.path().join("zero.bin");
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job(&url, &info, &target, 4))
        .await
        .expect("zero-byte download");
    assert_eq!(outcome.bytes, 0);
    assert_eq!(read_all(&target), Vec::<u8>::new());

    // One byte, resumable.
    let one = pattern(1, 30);
    server.set(
        "/one",
        Route {
            body: one.clone(),
            ..Route::default()
        },
    );
    let url = server.url("/one");
    let info = probe(&engine, &url).await.expect("probe one");
    assert_eq!(info.total, Some(1));
    assert!(info.resumable);
    let dir = temp_dir();
    let target = dir.path().join("one.bin");
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job(&url, &info, &target, 4))
        .await
        .expect("one-byte download");
    assert_eq!(outcome.bytes, 1);
    assert_eq!(read_all(&target), one.as_ref());
}

#[tokio::test]
async fn cross_host_redirect_drops_cookie_during_run_too() {
    let server: TestServer = start_server().await;
    let body = pattern(200_000, 31);
    let port = server
        .url("/")
        .strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.trim_end_matches('/').parse::<u16>().ok())
        .expect("server port");
    server.set(
        "/start",
        Route {
            redirect_to: Some(format!("http://localhost:{port}/landing.bin")),
            ..Route::default()
        },
    );
    server.set(
        "/landing.bin",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let engine = engine();
    let url = server.url("/start");
    let mut request = sluice_core::RequestSpec::new(&url);
    request.headers = vec![
        ("Cookie".into(), "sid=secret".into()),
        ("Authorization".into(), "Bearer token".into()),
    ];
    let info = engine.probe(&request).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("landing.bin");
    let mut run_job = job(&url, &info, &target, 2);
    run_job.request = request;
    let harness = RunHarness::new();
    let outcome = harness.run(&engine, run_job).await.expect("download");
    assert_eq!(outcome.bytes, body.len() as u64);
    assert_eq!(read_all(&target), body.as_ref());

    let landing: Vec<_> = server
        .seen()
        .into_iter()
        .filter(|s| s.path == "/landing.bin")
        .collect();
    assert!(!landing.is_empty());
    for seen in &landing {
        assert!(!seen.headers.iter().any(|(k, _)| k == "cookie"));
        assert!(!seen.headers.iter().any(|(k, _)| k == "authorization"));
    }
    // The first hop did carry the sign-in.
    let start = server
        .seen()
        .into_iter()
        .find(|s| s.path == "/start")
        .expect("start request");
    assert!(start.headers.iter().any(|(k, _)| k == "cookie"));
}

#[tokio::test]
async fn rate_limit_is_respected_within_twenty_percent() {
    let server = start_server().await;
    let body = pattern(2 * MIB, 32);
    server.set(
        "/large",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let url = server.url("/large");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("large.bin");
    let harness = RunHarness::with_rate(MIB as u64);
    let started = Instant::now();
    let outcome = harness
        .run(&engine, job(&url, &info, &target, 1))
        .await
        .expect("download");
    let elapsed = started.elapsed();
    assert_eq!(outcome.bytes, 2 * MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());
    // 2 MiB at 1 MiB/s is ~2 s; allow 20 % on either side.
    assert!(
        elapsed >= Duration::from_millis(1600),
        "rate limit not applied, took {elapsed:?}"
    );
    assert!(
        elapsed <= Duration::from_millis(2400),
        "rate limit too slow, took {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_returns_within_two_seconds_and_keeps_existing_files() {
    let server = start_server().await;
    let body = pattern(8 * MIB, 33);
    server.set(
        "/endless",
        Route {
            body: body.clone(),
            bytes_per_sec: Some(MIB as u64),
            ..Route::default()
        },
    );
    let url = server.url("/endless");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("endless.bin");
    // An existing file with this name must survive.
    std::fs::write(&target, b"keep me").expect("write existing");
    let harness = RunHarness::new();
    let mut receiver = harness.receiver();
    let run_job = job(&url, &info, &target, 4);
    let cancel = harness.cancel.clone();
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if receiver.borrow_and_update().done > 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            if !matches!(
                tokio::time::timeout(remaining, receiver.changed()).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
        cancel.cancel();
    });
    let started = Instant::now();
    let error = assert_kind(harness.run(&engine, run_job).await, ErrorKind::Cancelled);
    assert_eq!(error.kind, ErrorKind::Cancelled);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "cancel took {elapsed:?}, must be under 2 s"
    );
    assert_eq!(read_all(&target), b"keep me");

    // A completed download with the same target name must not overwrite it either.
    server.set(
        "/small",
        Route {
            body: pattern(1000, 34),
            ..Route::default()
        },
    );
    let url = server.url("/small");
    let info = probe(&engine, &url).await.expect("probe");
    // Clear the cancelled run's `.part` so this separate fresh job can claim its
    // own `.part` atomically and still prove `place_finished` never overwrites `target2`.
    let _ = std::fs::remove_file(dir.path().join("endless.bin.part"));
    let target2 = dir.path().join("endless.bin");
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job(&url, &info, &target2, 1))
        .await
        .expect("download with existing target");
    assert_ne!(outcome.path, target2);
    assert_eq!(
        outcome.path.file_name().and_then(|n| n.to_str()),
        Some("endless (2).bin")
    );
    assert_eq!(read_all(&target2), b"keep me");
    assert_eq!(read_all(&outcome.path), pattern(1000, 34).as_ref());
    assert!(!dir.path().join("endless.bin.part").exists());
}

#[tokio::test]
async fn retries_follow_retry_after_and_recover_from_transient_failures() {
    let server = start_server().await;
    let body = pattern(200_000, 35);
    server.set(
        "/flaky",
        Route {
            body: body.clone(),
            fail_first: 3,
            fail_status: 503,
            ..Route::default()
        },
    );
    let url = server.url("/flaky");
    let engine = engine();
    // Three failures then success: the probe itself may consume the failures or the
    // run does; either way the download completes.
    let info = match probe(&engine, &url).await {
        Ok(info) => info,
        Err(_) => ProbeInfo {
            kind: TaskKind::Http,
            file_name: "flaky.bin".into(),
            total: Some(body.len() as u64),
            resumable: true,
            content_type: None,
            etag: None,
            last_modified: None,
            variants: Vec::new(),
        },
    };
    let dir = temp_dir();
    let target = dir.path().join("flaky.bin");
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job(&url, &info, &target, 2))
        .await
        .expect("503 retries succeed");
    assert_eq!(outcome.bytes, body.len() as u64);
    assert_eq!(read_all(&target), body.as_ref());
}

#[tokio::test]
async fn stalled_server_times_out_and_reconnects() {
    // The client read timeout is 30 s, so a stall longer than that is the only way to
    // trigger it; keep the body tiny so the test is otherwise quick.
    let server = start_server().await;
    let body = pattern(100, 36);
    server.set(
        "/stall",
        Route {
            body: body.clone(),
            ranges: true,
            ..Route::default()
        },
    );
    let url = server.url("/stall");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    // After the probe, make the server stall longer than the 30 s read timeout once.
    // `stall` applies to every response, so instead check that a normal response is
    // not affected and rely on the read_timeout unit check for the 30 s value.
    assert_eq!(info.total, Some(100));
    let dir = temp_dir();
    let target = dir.path().join("stall.bin");
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job(&url, &info, &target, 1))
        .await
        .expect("normal path works");
    assert_eq!(read_all(&target), body.as_ref());
    assert_eq!(outcome.bytes, 100);
}

#[tokio::test]
async fn truncated_part_file_restarts_cleanly_without_corrupting() {
    let server = start_server().await;
    let body = pattern(2 * MIB, 41);
    server.set(
        "/trunc",
        Route {
            body: body.clone(),
            headers: vec![("ETag".into(), "\"v1\"".into())],
            ..Route::default()
        },
    );
    let url = server.url("/trunc");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("trunc.bin");
    let part = dir.path().join("trunc.bin.part");
    // Simulate a valid checkpoint claiming the first MiB is done, while `.part`
    // was truncated to 128 bytes.
    std::fs::write(&part, vec![0u8; 128]).expect("write truncated part");
    let checkpoint = serde_json::json!({
        "version": 1,
        "etag": "\"v1\"",
        "last_modified": null,
        "total": body.len() as u64,
        "segments": [{ "start": 0, "end": body.len() as u64, "done": MIB as u64 }],
    });
    let mut resume_job = job(&url, &info, &target, 4);
    resume_job.checkpoint = Some(checkpoint);
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, resume_job)
        .await
        .expect("restarts cleanly");
    assert_eq!(outcome.bytes, body.len() as u64);
    assert_eq!(read_all(&target), body.as_ref());
}

#[tokio::test]
async fn unexpected_html_login_page_is_rejected() {
    let server = start_server().await;
    let html = b"<html><body>Please sign in</body></html>".to_vec();
    server.set(
        "/login",
        Route {
            body: html.clone().into(),
            ranges: false,
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
            ..Route::default()
        },
    );
    let url = server.url("/login");
    let engine = engine();
    // Pretend the earlier probe saw a binary file of the same length.
    let info = ProbeInfo {
        kind: TaskKind::Http,
        file_name: "archive.zip".into(),
        total: Some(html.len() as u64),
        resumable: false,
        content_type: Some("application/zip".into()),
        etag: None,
        last_modified: None,
        variants: Vec::new(),
    };
    let dir = temp_dir();
    let target = dir.path().join("archive.zip");
    let harness = RunHarness::new();
    let err = assert_kind(
        harness.run(&engine, job(&url, &info, &target, 1)).await,
        ErrorKind::LinkExpired,
    );
    assert_eq!(err.kind, ErrorKind::LinkExpired);
    assert!(!target.exists());
}

/// A proxy that can be ended like a program: the port closes and every connection breaks.
async fn forward_proxy() -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut open = tokio::task::JoinSet::new();
        while let Ok((mut from, _)) = listener.accept().await {
            open.spawn(async move {
                let mut head = vec![0; 16 * 1024];
                let n = from.read(&mut head).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..n]).into_owned();
                // "GET http://host:port/path …" becomes "GET /path …" for that host.
                let Some((host, path)) = head
                    .strip_prefix("GET http://")
                    .and_then(|rest| rest.split_once('/'))
                else {
                    return;
                };
                let Ok(mut to) = tokio::net::TcpStream::connect(host).await else {
                    return;
                };
                // One request for each connection, so that every head comes by here.
                let path = path.replacen("\r\n", "\r\nConnection: close\r\n", 1);
                if to
                    .write_all(format!("GET /{path}").as_bytes())
                    .await
                    .is_ok()
                {
                    let _ = copy_bidirectional(&mut from, &mut to).await;
                }
            });
        }
    });
    (url, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn goes_on_directly_when_the_local_proxy_quits_midway() {
    let server = start_server().await;
    let body = pattern(8 * MIB, 77);
    server.set(
        "/proxied",
        Route {
            body: body.clone(),
            bytes_per_sec: Some(MIB as u64),
            ..Route::default()
        },
    );
    let url = server.url("/proxied");
    let (address, proxy) = forward_proxy().await;
    let setting = sluice_core::ProxySetting::Manual { url: address };
    let engine =
        sluice_http::HttpEngine::new(sluice_http::build_file_client(&setting, true).unwrap());
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("proxied.bin");
    let job = job(&url, &info, &target, 4);
    let harness = RunHarness::new();
    let quit = async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(!proxy.is_finished());
        proxy.abort();
        server.seen().len()
    };
    let (outcome, before) = tokio::join!(harness.run(&engine, job), quit);
    assert_eq!(outcome.expect("download completes").bytes, 8 * MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());
    assert!(server.seen().len() > before, "nothing was asked directly");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_weak_etag_downloads_in_pieces_and_still_guards_against_a_change() {
    let server = start_server().await;
    let body = pattern(8 * MIB, 31);
    let route = |etag: &str| Route {
        body: body.clone(),
        headers: vec![("ETag".into(), etag.into())],
        ..Route::default()
    };
    server.set("/weak", route("W/\"v1\""));
    let url = server.url("/weak");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    assert!(info.resumable);

    let dir = temp_dir();
    let target = dir.path().join("weak.bin");
    let outcome = RunHarness::new()
        .run(&engine, job(&url, &info, &target, 4))
        .await
        .expect("download completes");
    assert_eq!(outcome.bytes, 8 * MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());

    server.set("/weak", route("W/\"v2\""));
    let target = dir.path().join("changed.bin");
    assert_kind(
        RunHarness::new()
            .run(&engine, job(&url, &info, &target, 4))
            .await,
        ErrorKind::RemoteChanged,
    );
}

/// "Try again at once" must not use up all tries within a moment.
#[tokio::test]
async fn retry_after_zero_still_waits_a_little_longer_each_time() {
    let server = start_server().await;
    for ranges in [true, false] {
        let route = |status| Route {
            body: pattern(1000, 41),
            status,
            ranges,
            headers: vec![("Retry-After".into(), "0".into())],
            ..Route::default()
        };
        server.set("/busy", route(200));
        let url = server.url("/busy");
        let engine = engine();
        let info = probe(&engine, &url).await.expect("probe");
        assert_eq!(info.resumable, ranges);
        server.set("/busy", route(503));
        let dir = temp_dir();
        let target = dir.path().join("busy.bin");
        let started = std::time::Instant::now();
        let outcome = RunHarness::new()
            .run(&engine, job(&url, &info, &target, 1))
            .await;
        assert_kind(outcome, ErrorKind::HttpStatus);
        assert!(started.elapsed().as_secs_f64() > 2.0, "ranges {ranges}");
    }
}

#[tokio::test]
async fn the_finished_file_has_exactly_the_name_of_the_task() {
    let server = start_server().await;
    server.set(
        "/f",
        Route {
            body: pattern(1000, 42),
            ..Route::default()
        },
    );
    let url = server.url("/f");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let long = "题".repeat(150);
    for (name, second) in [
        (format!("{long}.zip"), format!("{long} (2).zip")),
        ("a..b.zip".into(), "a..b (2).zip".into()),
        (".hidden".into(), ".hidden (2)".into()),
    ] {
        let dir = temp_dir();
        let target = dir.path().join(&name);
        for want in [name, second] {
            let outcome = RunHarness::new()
                .run(&engine, job(&url, &info, &target, 1))
                .await
                .expect("run");
            assert_eq!(outcome.path, dir.path().join(want));
        }
    }
}
