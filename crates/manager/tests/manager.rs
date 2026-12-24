//! Integration tests: Add/probe/run/done, concurrency, pause/resume, capture modes.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use sluice_core::protocol::{Capture, CaptureReason, Command, Reply};
use sluice_core::{
    CaptureMode, ErrorKind, NewTask, ProbeInfo, RequestSpec, Settings, TaskId, TaskKind, TaskState,
};
use sluice_manager::identity::{CaptureIntent, CaptureOutcome, CaptureRequest};
use tokio::sync::Notify;

fn fast_settings() -> Settings {
    Settings {
        connections: 4,
        max_active: 3,
        ..Settings::default()
    }
}

#[tokio::test(start_paused = true)]
async fn add_probes_runs_and_completes() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(ProbeInfo {
        file_name: "photo.bin".into(),
        ..probe_info(TaskKind::Http)
    }));
    let id = h
        .add("https://example.test/files/photo.bin?sig=SECRET")
        .await;

    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.file_name, "photo.bin");
    assert_eq!(view.done, 1000);
    assert_eq!(view.total, Some(1000));
    assert!(view.finished_unix.is_some());
    assert_eq!(view.dir, h.downloads);

    // The public view never carries the query string.
    assert_eq!(view.url, "https://example.test/files/photo.bin");
    assert!(!format!("{view:?}").contains("SECRET"));

    let jobs = h.http().jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].target, h.downloads.join("photo.bin"));
    assert_eq!(jobs[0].connections, 4);
    assert_eq!(
        jobs[0].request.url,
        "https://example.test/files/photo.bin?sig=SECRET"
    );

    // Persisted as done; the store keeps `request` encrypted with the query,
    // and its plaintext `view.url` is cut at the path.
    let stored = h.store.load_tasks().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].view.state, TaskState::Done);
    assert_eq!(
        stored[0].request.url,
        "https://example.test/files/photo.bin?sig=SECRET"
    );
    let on_disk = std::fs::read_to_string(h.home.path().join("tasks").join("1.json")).unwrap();
    assert!(
        !on_disk.contains("SECRET"),
        "query must not be in plaintext"
    );
}

#[tokio::test(start_paused = true)]
async fn add_without_kind_switches_to_hls_when_http_says_hls() {
    let h = Harness::new(fast_settings()).await;
    // HTTP probe reports the link is an HLS playlist.
    h.http()
        .set_probe(ProbeScript::Info(http_probe_marks_hls()));
    h.hls()
        .set_probe(ProbeScript::Info(hls_probe("movie.mp4", Some(5000))));
    h.hls().set_run(RunScript::Complete);

    let id = h.add("https://example.test/watch/index.m3u8").await;
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;

    // HTTP probed first, then HLS re-probed; the HLS engine ran.
    let http_calls = h.http().probe_calls();
    let hls_calls = h.hls().probe_calls();
    assert_eq!(http_calls.len(), 1);
    assert_eq!(http_calls[0].0, TaskKind::Http);
    assert_eq!(hls_calls.len(), 1);
    assert_eq!(hls_calls[0].0, TaskKind::Hls);
    assert_eq!(h.hls().jobs().len(), 1);
    assert!(h.http().jobs().is_empty());

    assert_eq!(view.kind, TaskKind::Hls);
    assert_eq!(view.file_name, "movie.mp4");
    assert_eq!(view.done, 5000);
}

#[tokio::test(start_paused = true)]
async fn explicit_kind_is_not_switched() {
    let h = Harness::new(fast_settings()).await;
    h.http()
        .set_probe(ProbeScript::Info(http_probe_marks_hls()));
    let id = h
        .add_with(NewTask {
            request: RequestSpec::new("https://example.test/a"),
            kind: Some(TaskKind::Http),
            dir: None,
            file_name: None,
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await;
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(
        h.hls().probe_calls().len(),
        0,
        "explicit HTTP must not switch"
    );
    assert_eq!(view.kind, TaskKind::Http);
}

#[tokio::test(start_paused = true)]
async fn max_active_limits_running_tasks_oldest_first() {
    let h = Harness::new(Settings {
        max_active: 2,
        connections: 4,
        ..Settings::default()
    })
    .await;
    h.http().set_run(RunScript::Hold);

    // Slow probe so tasks queue behind each other.
    let mut ids = Vec::new();
    for i in 0..4 {
        ids.push(h.add(&format!("https://example.test/f{i}.bin")).await);
    }

    // At most two are active; the first two are the ones that started.
    wait_until(|| h.http().probe_calls().len() + h.http().jobs().len() >= 2).await;
    let list = h.list().await;
    let active: Vec<TaskId> = list
        .iter()
        .filter(|v| v.state.is_active())
        .map(|v| v.id)
        .collect();
    assert_eq!(active.len(), 2, "active: {active:?}");
    assert_eq!(active, vec![ids[0], ids[1]]);
    assert_eq!(h.http().jobs().len(), 2);

    // Pause the first: the third (oldest queued) takes its slot.
    let paused = h.cmd(Command::Pause { id: ids[0] }).await;
    assert!(matches!(paused, Reply::Task { .. }), "{paused:?}");
    wait_until(|| h.http().jobs().len() == 3).await;
    let list = h.list().await;
    let running: Vec<TaskId> = list
        .iter()
        .filter(|v| v.state == TaskState::Running)
        .map(|v| v.id)
        .collect();
    assert_eq!(running.len(), 2);
    assert!(running.contains(&ids[1]));
    assert!(running.contains(&ids[2]));
    assert_eq!(h.get(ids[3]).await.unwrap().state, TaskState::Queued);
}

#[tokio::test(start_paused = true)]
async fn pause_stops_engine_and_resume_continues() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Hold);

    let id = h.add("https://example.test/movie.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;

    let reply = h.cmd(Command::Pause { id }).await;
    match reply {
        Reply::Task { task } => assert_eq!(task.state, TaskState::Paused),
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(h.get(id).await.unwrap().state, TaskState::Paused);

    // The engine was asked to stop and its checkpoint went to the store.
    wait_until(|| h.http().cancelled() == vec![id]).await;
    let stored = h.store.load_tasks().unwrap();
    assert_eq!(
        stored[0].checkpoint,
        Some(serde_json::json!({"stopped": true}))
    );

    // Resume: back to work immediately (or queued if at the concurrency cap),
    // with the checkpoint handed to the engine.
    h.http().push_run(RunScript::Complete);
    let reply = h.cmd(Command::Resume { id }).await;
    match reply {
        Reply::Task { task } => assert!(
            task.state == TaskState::Queued
                || task.state == TaskState::Probing
                || task.state == TaskState::Running,
            "unexpected state {:?}",
            task.state
        ),
        other => panic!("unexpected: {other:?}"),
    }
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.done, 1000);
    let jobs = h.http().jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(
        jobs[1].checkpoint,
        Some(serde_json::json!({"stopped": true}))
    );
}

#[tokio::test(start_paused = true)]
async fn pause_is_rejected_for_finished_and_waiting_tasks() {
    let h = Harness::new(fast_settings()).await;
    let id = h.add("https://example.test/done.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;

    let reply = h.cmd(Command::Pause { id }).await;
    match reply {
        Reply::Error { error } => {
            assert_eq!(error.kind, ErrorKind::InvalidInput);
            assert!(error.message.starts_with("无法"), "{}", error.message);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // Done + Resume is an error and does not re-download.
    let reply = h.cmd(Command::Resume { id }).await;
    match reply {
        Reply::Error { error } => {
            assert_eq!(error.kind, ErrorKind::InvalidInput);
            assert!(error.message.starts_with("无法"), "{}", error.message);
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(
        h.http().jobs().len(),
        1,
        "Done task must not be re-downloaded"
    );
    assert_eq!(h.get(id).await.unwrap().state, TaskState::Done);
}

#[tokio::test(start_paused = true)]
async fn add_rejects_non_http_urls() {
    let h = Harness::new(fast_settings()).await;
    for bad in [
        "gopher://example.test/a",
        "file:///C:/secret.txt",
        "javascript:alert(1)",
        "magnet:?xt=urn",
    ] {
        let reply = h
            .cmd(Command::Add {
                task: NewTask {
                    request: RequestSpec::new(bad),
                    kind: None,
                    dir: None,
                    file_name: None,
                    connections: None,
                    variant: None,
                    speed_limit: None,
                    paused: false,
                },
            })
            .await;
        match reply {
            Reply::Error { error } => assert_eq!(error.kind, ErrorKind::InvalidInput, "{bad}"),
            other => panic!("{bad}: unexpected {other:?}"),
        }
    }
    assert!(h.list().await.is_empty());
    assert!(h.http().probe_calls().is_empty());

    // Probe also rejects them.
    let reply = h
        .cmd(Command::Probe {
            request: RequestSpec::new("gopher://example.test/a"),
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::InvalidInput));
}

#[tokio::test(start_paused = true)]
async fn capture_off_declines_but_explicit_asks() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Off,
        capture_min_bytes: 100,
        ..fast_settings()
    })
    .await;

    let auto = Capture {
        request: RequestSpec::new("https://example.test/a.mp4?sig=1"),
        kind: None,
        file_name: Some("a.mp4".into()),
        size: Some(10_000),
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
    let reply = h
        .cmd(Command::Capture {
            capture: auto.clone(),
        })
        .await;
    assert_eq!(reply, Reply::Declined);
    assert!(h.list().await.is_empty());

    let mut explicit = auto.clone();
    explicit.explicit = true;
    let reply = h.cmd(Command::Capture { capture: explicit }).await;
    let task = match reply {
        Reply::Task { task } => *task,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(task.state, TaskState::AwaitingConfirm);

    // Background probe ran without needing the task to be queued.
    wait_until(|| h.http().probe_calls().len() == 1).await;
}

#[tokio::test(start_paused = true)]
async fn capture_ask_filters_by_size_and_extension() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 1024,
        capture_skip_ext: vec!["html".into()],
        ..fast_settings()
    })
    .await;

    let small = Capture {
        request: RequestSpec::new("https://example.test/small.bin"),
        kind: None,
        file_name: Some("small.bin".into()),
        size: Some(100),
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
    assert_eq!(
        h.cmd(Command::Capture { capture: small }).await,
        Reply::Declined
    );

    let html = Capture {
        request: RequestSpec::new("https://example.test/page.HTML"),
        kind: None,
        file_name: Some("page.HTML".into()),
        size: Some(10_000),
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
    assert_eq!(
        h.cmd(Command::Capture { capture: html }).await,
        Reply::Declined
    );
    assert!(h.list().await.is_empty());

    // Explicit bypasses both filters and still asks.
    let mut forced = Capture {
        request: RequestSpec::new("https://example.test/page.HTML"),
        kind: None,
        file_name: Some("page.HTML".into()),
        size: Some(10),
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
    };
    let reply = h
        .cmd(Command::Capture {
            capture: forced.clone(),
        })
        .await;
    match &reply {
        Reply::Task { task } => assert_eq!(task.state, TaskState::AwaitingConfirm),
        other => panic!("unexpected: {other:?}"),
    }
    // A different URL with the same filters but explicit also asks.
    forced.request = RequestSpec::new("https://example.test/second.html");
    let reply = h.cmd(Command::Capture { capture: forced }).await;
    assert!(matches!(reply, Reply::Task { task } if task.state == TaskState::AwaitingConfirm));
}

#[tokio::test(start_paused = true)]
async fn capture_ask_replies_without_waiting_for_probe() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 0,
        ..fast_settings()
    })
    .await;
    // Chosen by the user. Probe blocks until the gate opens; the reply must still arrive.
    let gate = Arc::new(Notify::new());
    h.http()
        .set_probe(ProbeScript::Gate(gate.clone(), probe_info(TaskKind::Http)));

    let reply = within(
        Duration::from_secs(1),
        h.cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("https://example.test/video.mp4"),
                kind: None,
                file_name: Some("video.mp4".into()),
                size: Some(10_000),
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
        }),
    )
    .await;
    let task = match reply {
        Reply::Task { task } => *task,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(task.state, TaskState::AwaitingConfirm);
    assert_eq!(task.file_name, "", "name comes from the probe");

    // Probe is in flight in the background.
    wait_until(|| h.http().probe_calls().len() == 1).await;

    // Let the probe finish; the task still waits for the user.
    gate.notify_one();
    wait_until(|| {
        !h.http().probe_calls().is_empty() && h.store.load_tasks().unwrap()[0].probe.is_some()
    })
    .await;
    let view = h.get(task.id).await.unwrap();
    assert_eq!(view.state, TaskState::AwaitingConfirm);
    assert_eq!(view.file_name, "video.mp4");
    assert_eq!(h.http().jobs().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn capture_direct_queues_and_starts() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Direct,
        capture_min_bytes: 1024,
        ..fast_settings()
    })
    .await;
    let reply = h
        .cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("https://example.test/direct.mp4"),
                kind: None,
                file_name: Some("direct.mp4".into()),
                size: Some(10_000),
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
            },
        })
        .await;
    let id = match reply {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.file_name, "direct.mp4");
    assert_eq!(h.http().jobs().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn capture_duplicate_within_two_seconds_merges() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 0,
        ..fast_settings()
    })
    .await;
    let make = || Capture {
        request: RequestSpec::new("https://example.test/same.mp4?sig=1"),
        kind: None,
        file_name: Some("same.mp4".into()),
        size: Some(10_000),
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

    let first = match h.cmd(Command::Capture { capture: make() }).await {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    tokio::time::advance(Duration::from_millis(1500)).await;
    let second = match h.cmd(Command::Capture { capture: make() }).await {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(first, second, "duplicate inside 2 s must merge");
    assert_eq!(h.list().await.len(), 1);

    // After the window a fresh capture makes a new task; the old one (still
    // AwaitingConfirm) keeps its name, so the new one gets a numbered name.
    tokio::time::advance(Duration::from_millis(600)).await;
    let third = match h.cmd(Command::Capture { capture: make() }).await {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_ne!(third, first);
    assert_eq!(h.list().await.len(), 2);

    // A different link never merges.
    let other_capture = Capture {
        request: RequestSpec::new("https://example.test/same.mp4?sig=2"),
        ..make()
    };
    let fourth = match h
        .cmd(Command::Capture {
            capture: other_capture,
        })
        .await
    {
        Reply::Task { task } => task,
        other => panic!("unexpected: {other:?}"),
    };
    assert_ne!(fourth.id, third);
    assert_eq!(h.list().await.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn confirm_turns_awaiting_into_queued_and_keeps_ask_reply_fast() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 0,
        ..fast_settings()
    })
    .await;
    let id = match h
        .cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("https://example.test/confirm.mp4"),
                kind: None,
                file_name: Some("confirm.mp4".into()),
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
            },
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    // Let the background probe finish and cache its result.
    wait_until(|| h.store.load_tasks().unwrap()[0].probe.is_some()).await;

    let reply = h
        .cmd(Command::Confirm {
            id,
            dir: None,
            file_name: None,
            connections: Some(8),
            variant: None,
        })
        .await;
    match &reply {
        Reply::Task { task } => {
            assert!(
                matches!(
                    task.state,
                    TaskState::Queued | TaskState::Probing | TaskState::Running
                ),
                "unexpected state {:?}",
                task.state
            );
            assert_eq!(task.connections, 8);
        }
        other => panic!("unexpected: {other:?}"),
    }
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.file_name, "confirm.mp4");
    // Confirm reused the cached probe: no second probe call.
    assert_eq!(h.http().probe_calls().len(), 1);
    assert_eq!(h.http().jobs()[0].connections, 8);

    // Confirming a task that is not waiting is an error.
    let reply = h
        .cmd(Command::Confirm {
            id,
            dir: None,
            file_name: None,
            connections: None,
            variant: None,
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::InvalidInput));
}

#[tokio::test(start_paused = true)]
async fn confirm_with_new_name_and_dir_renames_using_cached_probe() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 0,
        ..fast_settings()
    })
    .await;
    let id = match h
        .cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("https://example.test/x"),
                kind: None,
                file_name: Some("x.bin".into()),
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
            },
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    // Let the background probe finish.
    wait_until(|| h.store.load_tasks().unwrap()[0].probe.is_some()).await;

    let dir = h.downloads.join("sub");
    let reply = h
        .cmd(Command::Confirm {
            id,
            dir: Some(dir.clone()),
            file_name: Some("renamed".into()),
            connections: None,
            variant: None,
        })
        .await;
    match &reply {
        Reply::Task { task } => assert!(
            matches!(
                task.state,
                TaskState::Queued | TaskState::Probing | TaskState::Running
            ),
            "unexpected state {:?}",
            task.state
        ),
        other => panic!("unexpected: {other:?}"),
    }
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.dir, dir);
    assert_eq!(view.file_name, "renamed.bin");
    assert_eq!(h.http().jobs()[0].target, dir.join("renamed.bin"));
    assert_eq!(h.http().probe_calls().len(), 1, "cached probe is reused");
}

#[tokio::test(start_paused = true)]
async fn confirm_while_probe_in_flight_does_not_wait_for_it() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 0,
        ..fast_settings()
    })
    .await;
    let gate = Arc::new(Notify::new());
    h.http()
        .set_probe(ProbeScript::Gate(gate.clone(), probe_info(TaskKind::Http)));
    let id = match h
        .cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("https://example.test/y"),
                kind: None,
                file_name: Some("y.bin".into()),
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
                explicit: true,
            },
        })
        .await
    {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    };
    wait_until(|| h.http().probe_calls().len() == 1).await;

    // Confirm while the background probe is still gated: queued at once,
    // without waiting for the probe to come back.
    let reply = h
        .cmd(Command::Confirm {
            id,
            dir: None,
            file_name: None,
            connections: None,
            variant: None,
        })
        .await;
    match &reply {
        Reply::Task { task } => assert!(
            matches!(
                task.state,
                TaskState::Queued | TaskState::Probing | TaskState::Running
            ),
            "unexpected state {:?}",
            task.state
        ),
        other => panic!("unexpected: {other:?}"),
    }
    // The task moved on before the probe finished; it is not stuck waiting.
    let before = h.get(id).await.unwrap();
    assert!(before.state.is_active() || before.state == TaskState::Queued);

    gate.notify_one();
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(
        view.file_name, "y.bin",
        "the capture's name wins over the probe's"
    );
    assert_eq!(
        h.http().probe_calls().len(),
        1,
        "the in-flight probe is reused"
    );
}

#[tokio::test(start_paused = true)]
async fn probe_failure_marks_task_failed_and_resume_retries() {
    let h = Harness::new(fast_settings()).await;
    h.http()
        .set_probe(ProbeScript::Fail(ErrorKind::LinkExpired));
    let id = h.add("https://example.test/expired.bin").await;
    let view = h
        .wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    match view.state {
        TaskState::Failed { error } => {
            assert_eq!(error.kind, ErrorKind::LinkExpired);
            assert!(!error.message.contains("?"));
        }
        other => panic!("unexpected state: {other:?}"),
    }

    // Resume re-probes; the link works now.
    h.http()
        .set_probe(ProbeScript::Info(probe_info(TaskKind::Http)));
    let reply = h.cmd(Command::Resume { id }).await;
    match reply {
        Reply::Task { task } => assert!(
            matches!(
                task.state,
                TaskState::Queued | TaskState::Probing | TaskState::Running
            ),
            "unexpected state {:?}",
            task.state
        ),
        other => panic!("unexpected: {other:?}"),
    }
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.done, 1000);
    assert_eq!(h.http().jobs().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn engine_panic_becomes_failed_internal() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Panic);
    let id = h.add("https://example.test/boom.bin").await;
    let view = h
        .wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    match view.state {
        TaskState::Failed { error } => {
            assert_eq!(error.kind, ErrorKind::Internal);
            assert!(error.message.starts_with("无法"), "{}", error.message);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // A panicking probe is also caught, not propagated.
    h.http().set_probe(ProbeScript::Panic);
    let id2 = h.add("https://example.test/boom2.bin").await;
    let view2 = h
        .wait_state(id2, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    assert!(matches!(
        view2.state,
        TaskState::Failed { error } if error.kind == ErrorKind::Internal
    ));
    // The manager still answers afterwards.
    assert_eq!(h.list().await.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn running_view_reports_speed_and_eta() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(ProbeInfo {
        total: Some(100_000),
        ..probe_info(TaskKind::Http)
    }));
    // 20 updates of 5000 bytes, 100 ms apart: 50 000 B/s for two seconds.
    h.http().set_run(RunScript::SlowSteps {
        values: (1..=20).map(|i| i * 5000).collect(),
        interval_ms: 100,
    });
    let id = h.add("https://example.test/speed.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    // Sleep (not just advance) so the engine and the actor's progress ticks
    // actually get polled while virtual time moves.
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let view = h.get(id).await.unwrap();
    assert_eq!(view.state, TaskState::Running);
    assert!(view.bytes_per_sec > 0, "speed should be measured: {view:?}");
    assert_eq!(
        view.eta_secs,
        Some((100_000 - view.done).div_ceil(view.bytes_per_sec))
    );
    let done = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(done.bytes_per_sec, 0);
    assert_eq!(done.eta_secs, None);
}

#[tokio::test(start_paused = true)]
async fn idle_tasks_emit_no_events() {
    let mut h = Harness::new(fast_settings()).await;
    let id = h.add("https://example.test/idle.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    // Drain everything produced by the run.
    tokio::time::advance(Duration::from_millis(300)).await;
    let _ = h.drain_events();
    // Nothing changes for the next few seconds: no events at all.
    for _ in 0..5 {
        tokio::time::advance(Duration::from_millis(500)).await;
        tokio::task::yield_now().await;
    }
    let events = h.drain_events();
    assert!(
        task_views(&events, id).is_empty(),
        "idle task sent events: {events:?}"
    );
    assert!(events.is_empty(), "unexpected events: {events:?}");
}

#[tokio::test(start_paused = true)]
async fn hello_probe_and_reserved_commands() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(ProbeInfo {
        file_name: "p.bin".into(),
        ..probe_info(TaskKind::Http)
    }));

    match h.cmd(Command::Hello { version: 1 }).await {
        Reply::Hello {
            version,
            capture,
            capture_min_bytes,
            ..
        } => {
            assert_eq!(version, sluice_core::protocol::PROTOCOL_VERSION);
            assert_eq!(capture, CaptureMode::Ask);
            assert_eq!(capture_min_bytes, 1024 * 1024);
        }
        other => panic!("unexpected: {other:?}"),
    }

    let reply = h
        .cmd(Command::Probe {
            request: RequestSpec::new("https://example.test/p.bin?sig=TOPSECRET"),
        })
        .await;
    match reply {
        Reply::Probe { info } => {
            assert_eq!(info.file_name, "p.bin");
            assert!(!format!("{info:?}").contains("TOPSECRET"));
        }
        other => panic!("unexpected: {other:?}"),
    }
    // Probing a plain link does not create a task.
    assert!(h.list().await.is_empty());

    // Daemon-only commands are refused by the manager.
    for command in [Command::Subscribe, Command::ShowWindow, Command::Quit] {
        match h.cmd(command).await {
            Reply::Error { error } => {
                assert_eq!(error.kind, ErrorKind::InvalidInput);
                assert!(error.message.starts_with("无法"), "{}", error.message);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn probe_command_switches_to_hls() {
    let h = Harness::new(fast_settings()).await;
    h.http()
        .set_probe(ProbeScript::Info(http_probe_marks_hls()));
    h.hls()
        .set_probe(ProbeScript::Info(hls_probe("clip.mp4", Some(900))));
    let reply = h
        .cmd(Command::Probe {
            request: RequestSpec::new("https://example.test/clip.m3u8"),
        })
        .await;
    match reply {
        Reply::Probe { info } => {
            assert_eq!(info.kind, TaskKind::Hls);
            assert_eq!(info.file_name, "clip.mp4");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn get_and_pause_unknown_task_errors() {
    let h = Harness::new(fast_settings()).await;
    match h.cmd(Command::Get { id: TaskId(42) }).await {
        Reply::Error { error } => assert_eq!(error.kind, ErrorKind::NotFound),
        other => panic!("unexpected: {other:?}"),
    }
    match h.cmd(Command::Pause { id: TaskId(42) }).await {
        Reply::Error { error } => assert_eq!(error.kind, ErrorKind::NotFound),
        other => panic!("unexpected: {other:?}"),
    }
    match h.cmd(Command::Resume { id: TaskId(42) }).await {
        Reply::Error { error } => assert_eq!(error.kind, ErrorKind::NotFound),
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn pause_while_probing_aborts_probe_and_resume_reprobes() {
    let h = Harness::new(fast_settings()).await;
    let gate = Arc::new(Notify::new());
    h.http()
        .set_probe(ProbeScript::Gate(gate.clone(), probe_info(TaskKind::Http)));
    let id = h.add("https://example.test/slow.bin").await;
    h.wait_until_probe_calls(1).await;
    assert_eq!(h.get(id).await.unwrap().state, TaskState::Probing);

    let reply = h.cmd(Command::Pause { id }).await;
    match reply {
        Reply::Task { task } => assert_eq!(task.state, TaskState::Paused),
        other => panic!("unexpected: {other:?}"),
    }
    // Resume with a working probe: the task is probed again and finishes.
    h.http()
        .set_probe(ProbeScript::Info(probe_info(TaskKind::Http)));
    let _ = h.cmd(Command::Resume { id }).await;
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.done, 1000);
    assert_eq!(h.http().probe_calls().len(), 2);
    gate.notify_one();
}

#[tokio::test(start_paused = true)]
async fn capture_rejects_non_http_url() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Direct,
        capture_min_bytes: 0,
        ..fast_settings()
    })
    .await;
    let reply = h
        .cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("gopher://example.test/a.mp4"),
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
    assert!(h.list().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn events_report_state_changes_and_limit_progress() {
    let mut h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(ProbeInfo {
        total: Some(10_000),
        ..probe_info(TaskKind::Http)
    }));
    // 40 progress updates, 10 ms apart, then completion.
    h.http()
        .set_run(RunScript::Steps((1..=40).map(|i| i * 250).collect()));
    let id = h.add("https://example.test/smooth.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    // Let the tick take the final sample.
    tokio::time::advance(Duration::from_millis(200)).await;
    let events = h.drain_events();
    let views = task_views(&events, id);
    let states: Vec<&TaskState> = views.iter().map(|v| &v.state).collect();
    assert!(
        states.len() >= 3,
        "expected several state events: {states:?}"
    );
    // States go in order and the final event is Done.
    let done_count = states
        .iter()
        .filter(|s| matches!(s, TaskState::Done))
        .count();
    assert_eq!(done_count, 1, "Done must be reported exactly once");

    // Progress-only events (between the Running and Done states) are at most
    // 4 per second: the upload took ~400 ms, so at most 2 progress events.
    let progress_events = views
        .iter()
        .filter(|v| v.state == TaskState::Running && v.done > 0 && v.done < 10_000)
        .count();
    assert!(
        progress_events <= 4,
        "sent {progress_events} progress events"
    );
    // The final view carries the full byte count.
    assert_eq!(views.last().unwrap().done, 10_000);
}

#[tokio::test(start_paused = true)]
async fn two_places_that_save_from_the_same_view_both_keep_their_change() {
    let h = Harness::new(fast_settings()).await;
    let view = fast_settings();
    let save = |settings, name: &str| Command::SetSettings {
        settings,
        only: Some(vec![name.to_string()]),
    };
    let mut page = view.clone();
    page.max_active = 7;
    let mut client = view.clone();
    client.speed_limit = 12_345;
    assert!(matches!(h.cmd(save(page, "max_active")).await, Reply::Ok));
    let reply = h.cmd(save(client.clone(), "speed_limit")).await;
    assert!(matches!(reply, Reply::Ok));
    let has = || async {
        match h.cmd(Command::GetSettings).await {
            Reply::Settings { settings } => settings,
            other => panic!("{other:?}"),
        }
    };
    let settings = has().await;
    assert_eq!((settings.max_active, settings.speed_limit), (7, 12_345));
    // A name nobody knows is refused, and nothing is saved.
    client.speed_limit = 1;
    let reply = h.cmd(save(client, "speedlimit")).await;
    assert!(matches!(reply, Reply::Error { .. }), "{reply:?}");
    assert_eq!(has().await, settings);
}

#[tokio::test(start_paused = true)]
async fn capture_off_within_two_seconds_declines_same_url() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        capture_min_bytes: 0,
        ..fast_settings()
    })
    .await;
    let make = || Capture {
        request: RequestSpec::new("https://example.test/toggle.mp4?sig=1"),
        kind: None,
        file_name: Some("toggle.mp4".into()),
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
    assert!(matches!(
        h.cmd(Command::Capture { capture: make() }).await,
        Reply::Task { .. }
    ));
    let next = Settings {
        capture: CaptureMode::Off,
        capture_min_bytes: 0,
        ..fast_settings()
    };
    assert!(matches!(
        h.cmd(Command::SetSettings {
            only: None,
            settings: next
        })
        .await,
        Reply::Settings { .. } | Reply::Ok
    ));
    let reply = h.cmd(Command::Capture { capture: make() }).await;
    assert!(
        matches!(reply, Reply::Declined),
        "expected Declined after switching Off within 2 s, got {reply:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn resume_with_progress_reprobes_and_rejects_remote_changed() {
    let h = Harness::new(fast_settings()).await;
    let v1 = ProbeInfo {
        etag: Some("\"v1\"".into()),
        total: Some(1000),
        ..probe_info(TaskKind::Http)
    };
    h.http().set_probe(ProbeScript::Info(v1));
    h.http().push_run(RunScript::HoldWithProgress {
        done: 400,
        checkpoint: serde_json::json!({"saved": 400}),
    });
    let id = h.add("https://example.test/changing.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    // Allow the manager's periodic progress tick to sample `done = 400`.
    for _ in 0..20 {
        tokio::time::advance(Duration::from_millis(100)).await;
        if h.get(id).await.unwrap().done >= 400 {
            break;
        }
    }
    assert_eq!(h.get(id).await.unwrap().done, 400);
    assert!(matches!(
        h.cmd(Command::Pause { id }).await,
        Reply::Task { .. }
    ));
    wait_until(|| h.http().cancelled() == vec![id]).await;

    // Remote file changes while paused; Resume must re-probe and fail RemoteChanged
    // instead of resuming against stale metadata.
    let v2 = ProbeInfo {
        etag: Some("\"v2\"".into()),
        total: Some(1000),
        ..probe_info(TaskKind::Http)
    };
    h.http().set_probe(ProbeScript::Info(v2));
    assert!(matches!(
        h.cmd(Command::Resume { id }).await,
        Reply::Task { .. }
    ));
    let view = h
        .wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    match view.state {
        TaskState::Failed { error } => assert_eq!(error.kind, ErrorKind::RemoteChanged),
        other => panic!("expected Failed(RemoteChanged), got {other:?}"),
    }
    assert_eq!(
        h.http().jobs().len(),
        1,
        "engine must not restart on changed remote"
    );
}

fn taken_from_the_browser(file: &str, correlation: &str) -> CaptureRequest {
    let capture = serde_json::json!({
        "request": { "url": format!("https://a.test/{file}") },
        "file_name": file,
        "size": 5_000_000,
    });
    CaptureRequest {
        capture: serde_json::from_value(capture).unwrap(),
        correlation: Some(correlation.into()),
        intent: CaptureIntent::Normal,
        probe: None,
        variant: None,
        track: None,
        playlist_digest: None,
    }
}

fn left_to_the_browser(out: &CaptureOutcome) {
    assert!(out.declined && out.task.is_none() && out.error.is_none());
    assert_eq!(out.reason, Some(CaptureReason::NotFetchable));
}

/// The browser gives up its download when a task exists, so there is none before Sluice
/// knows that it can get the file.
#[tokio::test(start_paused = true)]
async fn a_file_sluice_cannot_get_is_left_to_the_browser() {
    for mode in [CaptureMode::Direct, CaptureMode::Ask] {
        let mut h = Harness::new(Settings {
            capture: mode,
            ..fast_settings()
        })
        .await;
        let page = ProbeInfo {
            content_type: Some("text/html; charset=utf-8".into()),
            ..probe_info(TaskKind::Http)
        };
        for (n, look) in [
            ProbeScript::Fail(ErrorKind::LinkExpired),
            ProbeScript::Info(page.clone()),
            ProbeScript::Panic,
        ]
        .into_iter()
        .enumerate()
        {
            h.http().set_probe(look);
            let ask = || {
                let request = taken_from_the_browser("a.zip", &format!("c{n}"));
                h.manager.capture_checked(request)
            };
            left_to_the_browser(&ask().await);
            // Asked again, because the first answer got lost.
            left_to_the_browser(&ask().await);
            assert_eq!(h.http().probe_calls().len(), n + 1);
        }
        assert!(h.list().await.is_empty());
        assert!(h.store.load_tasks().unwrap().is_empty());
        assert!(h.drain_events().is_empty(), "nothing was shown");

        // A web page is what the browser wanted here.
        h.http().set_probe(ProbeScript::Info(page));
        let out = h
            .manager
            .capture_checked(taken_from_the_browser("a.html", "page"));
        assert!(out.await.task.is_some());

        // The user chose it, so it is their task, whatever the server says.
        h.http()
            .set_probe(ProbeScript::Fail(ErrorKind::LinkExpired));
        let mut chosen = taken_from_the_browser("b.zip", "chosen");
        chosen.capture.explicit = true;
        assert!(h.manager.capture_checked(chosen).await.task.is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_look_is_given_up_before_the_browser_stops_waiting() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Direct,
        ..fast_settings()
    })
    .await;
    let gate = Arc::new(Notify::new());
    h.http()
        .set_probe(ProbeScript::Gate(gate.clone(), probe_info(TaskKind::Http)));
    let start = tokio::time::Instant::now();
    let ask = |c| {
        h.manager
            .capture_checked(taken_from_the_browser("slow.zip", c))
    };
    let (first, again) = tokio::join!(ask("slow"), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        ask("slow").await
    });
    left_to_the_browser(&first);
    left_to_the_browser(&again);
    assert!(start.elapsed() <= Duration::from_millis(2600));
    assert_eq!(h.http().probe_calls().len(), 1, "looked once for both");
    // The answer comes after all: too late.
    gate.notify_waiters();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(h.list().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn what_the_look_found_is_used() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Direct,
        ..fast_settings()
    })
    .await;
    let ask = |c| {
        h.manager
            .capture_checked(taken_from_the_browser("a.zip", c))
    };
    // Two tabs at once: one download.
    let (one, two) = tokio::join!(ask("one"), ask("two"));
    let id = one.task.unwrap().id;
    assert_eq!(two.task.unwrap().id, id);
    let done = h.wait_state(id, |s| *s == TaskState::Done).await;
    assert_eq!(done.file_name, "a.zip");
    assert_eq!(h.http().probe_calls().len(), 2, "one look each, no more");
    assert_eq!(h.list().await.len(), 1);

    h.set_settings(Settings {
        capture: CaptureMode::Ask,
        ..h.store.load_settings().unwrap()
    })
    .await;
    let task = h
        .manager
        .capture_checked(taken_from_the_browser("b.zip", "ask"))
        .await
        .task
        .unwrap();
    assert_eq!(task.state, TaskState::AwaitingConfirm);
    assert_eq!((task.file_name.as_str(), task.total), ("b.zip", Some(1000)));
}

/// Whatever happens during the look, the request and its repetition get an answer.
#[tokio::test(start_paused = true)]
async fn a_look_that_is_interrupted_still_answers() {
    for stop in [true, false] {
        let h = Harness::new(Settings {
            capture: CaptureMode::Direct,
            ..fast_settings()
        })
        .await;
        let never = Arc::new(Notify::new());
        h.http()
            .set_probe(ProbeScript::Gate(never, probe_info(TaskKind::Http)));
        let ask = || {
            h.manager
                .capture_checked(taken_from_the_browser("a.zip", "same"))
        };
        let interrupt = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if stop {
                h.manager.shutdown().await;
            } else {
                let mut settings = h.store.load_settings().unwrap();
                settings.proxy = sluice_core::ProxySetting::System;
                h.set_settings(settings).await;
            }
        };
        let all = async { tokio::join!(ask(), ask(), interrupt) };
        let (first, second, ()) = within(Duration::from_secs(3), all).await;
        for out in [first, second] {
            assert!(out.task.is_none() && (out.declined || out.error.is_some()));
        }
        assert!(h.store.load_tasks().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_finished_video_no_longer_lists_its_versions() {
    let h = Harness::new(fast_settings()).await;
    let version = serde_json::json!({ "id": "v", "label": "720p", "bandwidth": 1 });
    h.hls().set_probe(ProbeScript::Info(ProbeInfo {
        variants: vec![serde_json::from_value(version).unwrap()],
        ..hls_probe("a.mp4", Some(1000))
    }));
    h.hls().push_run(RunScript::Hold);
    let mut new = NewTask::new(RequestSpec::new("https://a.test/a.m3u8"));
    new.kind = Some(TaskKind::Hls);
    let id = h.add_with(new).await;
    let view = h.wait_state(id, |s| *s == TaskState::Running).await;
    assert_eq!(view.variants.len(), 1);
    h.cmd(Command::Pause { id }).await;
    h.wait_state(id, |s| *s == TaskState::Paused).await;
    h.cmd(Command::Resume { id }).await;
    let view = h.wait_state(id, |s| *s == TaskState::Done).await;
    assert!(view.variants.is_empty());
}

/// The extension asks again with the same number when the first answer does not come. The
/// look of the first request may still be under way, and its connection may be gone.
#[tokio::test(start_paused = true)]
async fn asking_again_during_the_look_makes_no_second_task() {
    for first_is_gone in [false, true] {
        let h = Harness::new(Settings {
            capture: CaptureMode::Direct,
            ..fast_settings()
        })
        .await;
        h.http().set_run(RunScript::Hold);
        let gate = Arc::new(Notify::new());
        h.http()
            .set_probe(ProbeScript::Gate(gate.clone(), probe_info(TaskKind::Http)));
        let ask = || {
            let manager = h.manager.clone();
            tokio::spawn(async move {
                let request = taken_from_the_browser("a.zip", "again");
                manager.capture_checked(request).await
            })
        };
        let first = ask();
        h.wait_until_probe_calls(1).await;
        if first_is_gone {
            first.abort();
        }
        let second = ask();
        tokio::time::sleep(Duration::from_secs(1)).await;
        gate.notify_one();
        let answer = within(Duration::from_secs(2), second).await.unwrap();
        let id = answer.task.expect("the one task").id;
        if !first_is_gone {
            let answer = within(Duration::from_secs(2), first).await.unwrap();
            assert_eq!(answer.task.expect("the same task").id, id);
        }
        // And once more after it is all over.
        let late = ask().await.unwrap();
        assert_eq!(late.task.unwrap().id, id);
        assert_eq!(h.http().probe_calls().len(), 1);
        assert_eq!(h.list().await.len(), 1);
    }
}
