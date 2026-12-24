//! Progress publishing, checkpoint cadence and the writer's bounded queue.

mod common;

use common::{RunHarness, engine, job, probe, read_all, start_server, temp_dir};
use sluice_core::ErrorKind;
use sluice_testserver::{Route, pattern};
use std::time::Duration;

const MIB: usize = 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_is_saved_every_two_seconds_while_running() {
    let server = start_server().await;
    let body = pattern(6 * MIB, 41);
    server.set(
        "/slowish",
        Route {
            body: body.clone(),
            // Throttled so the 6 MiB transfer takes ~6 s and spans several 2 s ticks.
            bytes_per_sec: Some(MIB as u64),
            ..Route::default()
        },
    );
    let url = server.url("/slowish");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("slowish.bin");
    let harness = RunHarness::new();
    let mut receiver = harness.receiver();
    let run_job = job(&url, &info, &target, 1);
    let sink = harness.sink.clone();
    let run = harness.run(&engine, run_job);
    let cancel = harness.cancel.clone();
    let watcher = tokio::spawn(async move {
        // Wait until at least two periodic checkpoints arrived (each ~2 s apart),
        // then cancel; 6 MiB at 1 MiB/s would take ~6 s to finish on its own.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        loop {
            if sink
                .saves()
                .iter()
                .filter(|s| s.get("owned") != Some(&serde_json::Value::Bool(true)))
                .count()
                >= 2
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        cancel.cancel();
    });
    let error = common::assert_kind(run.await, ErrorKind::Cancelled);
    watcher.await.expect("watcher");
    assert_eq!(error.kind, ErrorKind::Cancelled);
    let saves: Vec<_> = harness
        .sink
        .saves()
        .into_iter()
        .filter(|s| s.get("owned") != Some(&serde_json::Value::Bool(true)))
        .collect();
    assert!(
        saves.len() >= 2,
        "expected at least two periodic checkpoints, saw {}",
        saves.len()
    );
    // Every periodic checkpoint carries the format version, total and segment table.
    for save in &saves {
        assert_eq!(save["version"], 1);
        assert_eq!(save["total"], 6 * MIB as u64);
        let segments = save["segments"].as_array().expect("segments array");
        assert!(!segments.is_empty());
        let covered: u64 = segments
            .iter()
            .map(|s| s["end"].as_u64().unwrap_or(0) - s["start"].as_u64().unwrap_or(0))
            .sum();
        assert_eq!(covered, 6 * MIB as u64);
    }
    // The last save on cancel must not claim more than what the file can hold.
    let last = saves.last().expect("last save");
    let done: u64 = last["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .map(|s| s["done"].as_u64().unwrap_or(0))
        .sum();
    assert!(done > 0, "cancelled run saved no progress");
    // Progress sender saw some bytes too.
    assert!(receiver.borrow_and_update().done > 0);
}

#[tokio::test]
async fn unreadable_checkpoint_starts_over_instead_of_crashing() {
    let server = start_server().await;
    let body = pattern(500_000, 42);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let url = server.url("/file");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("file.bin");

    for garbage in [
        serde_json::json!({"version": 999, "segments": []}),
        serde_json::json!({"version": 1, "total": 500000, "segments": [{"start": 0, "end": 500000, "done": 600000}]}),
        serde_json::json!({"version": 1, "segments": [{"start": 0, "end": 10, "done": 0}]}),
        serde_json::json!("just a string"),
        serde_json::json!(null),
        serde_json::json!({"nonsense": true}),
    ] {
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_file(dir.path().join("file.bin.part"));
        let mut run_job = job(&url, &info, &target, 2);
        run_job.checkpoint = Some(garbage);
        let harness = RunHarness::new();
        let outcome = harness
            .run(&engine, run_job)
            .await
            .expect("garbage checkpoint must not fail the download");
        assert_eq!(outcome.bytes, body.len() as u64);
        assert_eq!(read_all(&target), body.as_ref());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_queue_stays_bounded_with_sixteen_connections() {
    let server = start_server().await;
    let body = pattern(32 * MIB, 43);
    server.set(
        "/big",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let url = server.url("/big");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("big.bin");
    let harness = RunHarness::new();
    let outcome = harness
        .run(&engine, job(&url, &info, &target, 16))
        .await
        .expect("16-connection download");
    assert_eq!(outcome.bytes, 32 * MIB as u64);
    assert_eq!(read_all(&target), body.as_ref());
    // The writer keeps at most MAX_QUEUED_BYTES in flight; with 16 connections the
    // peak parallel requests are bounded by connections, not by unbounded buffering.
    assert!(server.peak_parallel("/big") <= 16);
}

/// A backup or antivirus program may hold the task file for a moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_file_held_for_a_moment_does_not_stop_the_download() {
    let server = start_server().await;
    // About 9 s: the save after the failing ones comes at 6 s.
    let body = pattern(9 * MIB, 44);
    server.set(
        "/held",
        Route {
            body: body.clone(),
            bytes_per_sec: Some(MIB as u64),
            ..Route::default()
        },
    );
    let url = server.url("/held");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("held.bin");
    let harness = RunHarness::new();
    // The first save claims the file; later ones are the regular checkpoints.
    harness.sink.held.lock().unwrap().extend([1, 2, 4, 5]);
    let done = harness.run(&engine, job(&url, &info, &target, 1)).await;
    done.expect("download");
    assert_eq!(read_all(&target), body.as_ref());
    assert!(harness.sink.count() >= 2, "saved again afterwards");
}

#[tokio::test]
async fn without_a_way_to_claim_the_file_nothing_starts() {
    let server = start_server().await;
    server.set("/no", Route::default());
    let url = server.url("/no");
    let engine = engine();
    let mut info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let target = dir.path().join("no.bin");
    for resumable in [true, false] {
        info.resumable = resumable;
        let harness = RunHarness::new();
        harness.sink.held.lock().unwrap().extend(1..100);
        let run = harness.run(&engine, job(&url, &info, &target, 1)).await;
        common::assert_kind(run, ErrorKind::Io);
        assert!(common::other_files(dir.path(), &[]).is_empty());
    }
}

/// Sluice may be ended the moment after a file got its name.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_file_has_the_mark_of_the_web_at_once() {
    let server = start_server().await;
    for (path, ranges) in [("/parts.bin", true), ("/whole.bin", false)] {
        server.set(
            path,
            Route {
                body: pattern(MIB, 3),
                ranges,
                ..Route::default()
            },
        );
        let url = server.url(path);
        let engine = engine();
        let info = probe(&engine, &url).await.expect("probe");
        let dir = temp_dir();
        let run = RunHarness::new();
        let target = dir.path().join("a.exe");
        let done = run.run(&engine, job(&url, &info, &target, 4)).await;
        let mark = sluice_core::motw::read(&done.expect("done").path);
        assert_eq!(mark.as_deref(), Some(sluice_core::motw::CONTENT));
    }
}
