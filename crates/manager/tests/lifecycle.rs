//! Integration tests part 2: restart recovery, relink, remove, settings, shutdown, names.

mod common;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use sluice_core::protocol::{Capture, Command, Reply};
use sluice_core::{
    CaptureMode, ErrorKind, NewTask, ProbeInfo, ProxySetting, RequestSpec, Settings, TaskId,
    TaskKind, TaskState, TaskView,
};
use tokio::sync::Notify;

fn fast_settings() -> Settings {
    Settings {
        connections: 4,
        max_active: 3,
        ..Settings::default()
    }
}

fn http_probe_with(file_name: &str, total: Option<u64>, etag: Option<&str>) -> ProbeInfo {
    ProbeInfo {
        file_name: file_name.to_string(),
        total,
        etag: etag.map(str::to_string),
        ..probe_info(TaskKind::Http)
    }
}

#[tokio::test(start_paused = true)]
async fn restart_recovers_active_states_and_keeps_paused_awaiting_done() {
    let home = tempfile::TempDir::new().unwrap();
    let downloads = home.path().join("downloads");
    fs::create_dir_all(&downloads).unwrap();
    let settings = Settings {
        download_dir: downloads.clone(),
        ..fast_settings()
    };

    // Seed the store as if the process had died mid-flight.
    {
        let store = sluice_store::Store::open(home.path().to_path_buf()).unwrap();
        store.save_settings(&settings).unwrap();
        let active_states = [
            TaskState::Probing,
            TaskState::Running,
            TaskState::Merging,
            TaskState::Paused,
            TaskState::AwaitingConfirm,
            TaskState::Done,
            TaskState::Queued,
        ];
        for (i, state) in active_states.into_iter().enumerate() {
            let id = i as u64 + 1;
            let name = format!("file{i}.bin");
            let mut record = stored_record(
                id,
                TaskState::Queued,
                &downloads,
                &format!("https://example.test/{name}"),
                &name,
                None,
            );
            record.view.created_unix = 100 + id;
            record.view.state = state.clone();
            store.save_task(&record).unwrap();
        }
        // A failed task stays failed across restarts.
        let mut failed = stored_record(
            8,
            TaskState::Queued,
            &downloads,
            "https://example.test/failed.bin",
            "failed.bin",
            None,
        );
        failed.view.created_unix = 108;
        failed.view.state = TaskState::Failed {
            error: sluice_core::Error::new(ErrorKind::Network, "net down"),
        };
        store.save_task(&failed).unwrap();
    }

    let started = start_on(home.path(), &settings).await;
    // Tasks that were active when the process died are queued again and run
    // to completion without a new link; the other states keep theirs.
    let manager = started.manager;
    let views = wait_all_settled(&manager).await;
    let states: Vec<(u64, TaskState)> = views.iter().map(|v| (v.id.0, v.state.clone())).collect();
    let done_ids: Vec<u64> = states
        .iter()
        .filter(|(_, s)| matches!(s, TaskState::Done))
        .map(|(id, _)| *id)
        .collect();
    // 1 (Probing), 2 (Running), 3 (Merging) and 7 (Queued) all ran to Done.
    for id in [1u64, 2, 3, 7] {
        assert!(
            done_ids.contains(&id),
            "task {id} should have run: {states:?}"
        );
    }
    assert!(
        states
            .iter()
            .any(|(id, s)| *id == 4 && *s == TaskState::Paused)
    );
    assert!(
        states
            .iter()
            .any(|(id, s)| *id == 5 && *s == TaskState::AwaitingConfirm)
    );
    assert!(
        states
            .iter()
            .any(|(id, s)| *id == 6 && *s == TaskState::Done)
    );
    assert!(
        states
            .iter()
            .any(|(id, s)| *id == 8 && matches!(s, TaskState::Failed { .. }))
    );
    // Paused, AwaitingConfirm and Failed tasks never reached an engine.
    let probed: Vec<String> = started
        .pairs
        .lock()
        .unwrap()
        .iter()
        .flat_map(|pair| pair.http.probe_calls())
        .map(|(_, url)| url)
        .collect();
    assert!(
        !probed.iter().any(|url| url.contains("file3.bin")),
        "{probed:?}"
    );
    assert!(
        !probed.iter().any(|url| url.contains("file4.bin")),
        "{probed:?}"
    );
    assert!(
        !probed.iter().any(|url| url.contains("failed.bin")),
        "{probed:?}"
    );

    // Done task: Resume is an error and never re-downloads.
    let before = started.pairs.lock().unwrap()[0].http.jobs().len();
    let reply = manager.handle(Command::Resume { id: TaskId(6) }).await;
    match reply {
        Reply::Error { error } => {
            assert_eq!(error.kind, ErrorKind::InvalidInput);
            assert!(error.message.contains("已经完成"), "{}", error.message);
        }
        other => panic!("unexpected: {other:?}"),
    }
    tokio::time::advance(Duration::from_millis(500)).await;
    assert_eq!(started.pairs.lock().unwrap()[0].http.jobs().len(), before);
}

async fn wait_all_settled(manager: &sluice_manager::Manager) -> Vec<TaskView> {
    for _ in 0..2000 {
        let list = match manager.handle(Command::List).await {
            Reply::Tasks { tasks } => tasks,
            other => panic!("unexpected: {other:?}"),
        };
        if !list.iter().any(|v| v.state.is_active()) {
            return list;
        }
        tokio::task::yield_now().await;
    }
    panic!("tasks did not settle");
}

#[tokio::test(start_paused = true)]
async fn relink_keeps_progress_when_size_and_etag_match() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(http_probe_with(
        "file.bin",
        Some(1000),
        Some("\"a\""),
    )));
    h.http().set_run(RunScript::Hold);
    let id = h.add("https://example.test/old?sig=old-secret").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    // Pause: the engine stops and saves a checkpoint.
    let _ = h.cmd(Command::Pause { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Paused)).await;
    wait_until(|| h.store.load_tasks().unwrap()[0].checkpoint.is_some()).await;
    let old_checkpoint = h.store.load_tasks().unwrap()[0].checkpoint.clone();
    assert!(old_checkpoint.is_some());
    // Resume, but the run fails: the task is now Failed with its checkpoint.
    h.http().set_run(RunScript::Fail(ErrorKind::LinkExpired));
    let _ = h.cmd(Command::Resume { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    let failed = h.get(id).await.unwrap();
    assert_eq!(failed.url, "https://example.test/old");

    // A new link for the SAME file (same size and ETag) keeps the progress.
    h.http().set_probe(ProbeScript::Info(http_probe_with(
        "file.bin",
        Some(1000),
        Some("\"a\""),
    )));
    h.http().set_run(RunScript::Complete);
    let reply = h
        .cmd(Command::Relink {
            id,
            request: RequestSpec::new("https://example.test/old?sig=new-secret"),
        })
        .await;
    let view = match reply {
        Reply::Task { task } => *task,
        other => panic!("unexpected: {other:?}"),
    };
    // The URL shown has no query; the task went back to work.
    assert_eq!(view.url, "https://example.test/old");
    assert!(!format!("{view:?}").contains("secret"));
    let done = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(done.done, 1000);
    // The old checkpoint was kept and handed to the engine on the new run.
    let jobs = h.http().jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[2].checkpoint, old_checkpoint);
    assert_eq!(
        jobs[2].request.url,
        "https://example.test/old?sig=new-secret"
    );

    let stored = h.store.load_tasks().unwrap();
    assert_eq!(
        stored[0].request.url,
        "https://example.test/old?sig=new-secret"
    );
}

#[tokio::test(start_paused = true)]
async fn relink_reports_remote_changed_and_keeps_data() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(http_probe_with(
        "file.bin",
        Some(1000),
        Some("\"a\""),
    )));
    h.http().set_run(RunScript::Fail(ErrorKind::HttpStatus));
    let id = h.add("https://example.test/old").await;
    h.wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    let before = h.store.load_tasks().unwrap()[0].clone();
    assert!(before.probe.is_some());
    let before_file = h.downloads.join("old.part");
    fs::write(&before_file, b"precious bytes").unwrap();

    let cases = [
        // size differs
        http_probe_with("file.bin", Some(2000), Some("\"a\"")),
        // etag differs
        http_probe_with("file.bin", Some(1000), Some("\"b\"")),
        // etag missing when the old probe had one
        http_probe_with("file.bin", Some(1000), None),
    ];
    for probe in cases {
        h.http().set_probe(ProbeScript::Info(probe.clone()));
        let reply = h
            .cmd(Command::Relink {
                id,
                request: RequestSpec::new("https://example.test/new"),
            })
            .await;
        match reply {
            Reply::Error { error } => {
                assert_eq!(error.kind, ErrorKind::RemoteChanged, "{probe:?}");
                assert!(error.message.starts_with("无法"), "{}", error.message);
            }
            other => panic!("unexpected for {probe:?}: {other:?}"),
        }
        // The task is left exactly as it was and its data is untouched.
        let view = h.get(id).await.unwrap();
        assert!(matches!(view.state, TaskState::Failed { .. }));
        assert_eq!(view.url, "https://example.test/old");
        let after = h.store.load_tasks().unwrap()[0].clone();
        assert_eq!(after.request.url, before.request.url);
        assert_eq!(after.view.url, before.view.url);
        assert_eq!(after.checkpoint, before.checkpoint);
        assert_eq!(fs::read(&before_file).unwrap(), b"precious bytes");
    }
    // A finished task cannot be relinked.
    h.http().set_run(RunScript::Complete);
    let ok_id = h.add("https://example.test/ok.bin").await;
    h.wait_state(ok_id, |s| matches!(s, TaskState::Done)).await;
    let reply = h
        .cmd(Command::Relink {
            id: ok_id,
            request: RequestSpec::new("https://example.test/ok2.bin"),
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::InvalidInput));
    // Bad scheme on Relink is rejected too.
    let reply = h
        .cmd(Command::Relink {
            id,
            request: RequestSpec::new("gopher://example.test/x"),
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::InvalidInput));
}

#[tokio::test(start_paused = true)]
async fn remove_stops_task_deletes_part_and_only_own_finished_file() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(http_probe_with(
        "movie.bin",
        Some(1000),
        Some("\"a\""),
    )));
    h.http().set_run(RunScript::Hold);
    let id = h.add("https://example.test/movie.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    let part = h.downloads.join("movie.bin.part");
    fs::write(&part, b"partial").unwrap();
    // A file that happens to share the target name, but was not produced by
    // this unfinished task, must not be deleted.
    let unrelated_finished = h.downloads.join("movie.bin");
    fs::write(&unrelated_finished, b"not ours yet").unwrap();

    // Remove with delete_file = true while the engine is holding: it is
    // cancelled first, then the .part goes.
    let reply = h
        .cmd(Command::Remove {
            id,
            delete_file: true,
        })
        .await;
    assert_eq!(reply, Reply::Ok, "remove must finish");
    // Engine stopped before cleanup: cancel came first.
    assert_eq!(h.http().cancelled(), vec![id]);
    assert!(!part.exists(), ".part must be deleted");
    assert!(
        unrelated_finished.exists(),
        "an unfinished task created no finished file, so none is deleted"
    );
    assert!(h.get(id).await.is_err(), "task gone");
    assert!(h.store.load_tasks().unwrap().is_empty());

    // A Done task's finished file is deleted only with delete_file = true.
    let h_done = Harness::new(fast_settings()).await;
    h_done.http().set_probe(ProbeScript::Info(http_probe_with(
        "done.bin",
        Some(1000),
        Some("\"a\""),
    )));
    let done_id = h_done.add("https://example.test/done.bin").await;
    h_done
        .wait_state(done_id, |s| matches!(s, TaskState::Done))
        .await;
    let done_file = h_done.downloads.join("done.bin");
    fs::write(&done_file, b"finished").unwrap();
    let reply = h_done
        .cmd(Command::Remove {
            id: done_id,
            delete_file: true,
        })
        .await;
    assert_eq!(reply, Reply::Ok);
    assert!(
        !done_file.exists(),
        "finished file deleted because delete_file = true"
    );
    assert!(h_done.get(done_id).await.is_err());

    // Without delete_file the task row goes, while the finished file and any
    // unowned same-named `.part` stay untouched.
    let h2 = Harness::new(fast_settings()).await;
    h2.http().set_probe(ProbeScript::Info(http_probe_with(
        "keep.bin",
        Some(1000),
        Some("\"a\""),
    )));
    let id2 = h2.add("https://example.test/keep.bin").await;
    h2.wait_state(id2, |s| matches!(s, TaskState::Done)).await;
    let finished2 = h2.downloads.join("keep.bin");
    fs::write(&finished2, b"finished").unwrap();
    let part2 = h2.downloads.join("keep.bin.part");
    fs::write(&part2, b"stale").unwrap();
    let reply = h2
        .cmd(Command::Remove {
            id: id2,
            delete_file: false,
        })
        .await;
    assert_eq!(reply, Reply::Ok);
    assert!(part2.exists(), "Done task must not delete an unowned .part");
    assert!(finished2.exists(), "finished file kept without delete_file");
    assert!(h2.get(id2).await.is_err());

    // An unrelated file with a similar name is never touched.
    let h3 = Harness::new(fast_settings()).await;
    let unrelated = h3.downloads.join("neighbour.bin");
    fs::write(&unrelated, b"not ours").unwrap();
    let id3 = h3.add("https://example.test/other.bin").await;
    h3.wait_state(id3, |s| matches!(s, TaskState::Done)).await;
    let reply = h3
        .cmd(Command::Remove {
            id: id3,
            delete_file: true,
        })
        .await;
    assert_eq!(reply, Reply::Ok);
    assert!(
        unrelated.exists(),
        "only the task's own paths may be deleted"
    );

    // Remove of an unknown id is a NotFound error.
    let reply = h3
        .cmd(Command::Remove {
            id: TaskId(999),
            delete_file: true,
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::NotFound));
}

#[tokio::test(start_paused = true)]
async fn remove_without_delete_file_part_behavior_by_state() {
    // Paused with progress/checkpoint: manager removes owned `.part` per manager spec
    // ("先停再删 .part；delete_file 才删成品"), even when delete_file is false.
    let h_paused = Harness::new(fast_settings()).await;
    h_paused.http().set_probe(ProbeScript::Info(http_probe_with(
        "paused.bin",
        Some(1000),
        Some("\"a\""),
    )));
    h_paused.http().set_run(RunScript::HoldWithProgress {
        done: 200,
        checkpoint: serde_json::json!({"pos": 200}),
    });
    let pid = h_paused.add("https://example.test/paused.bin").await;
    h_paused
        .wait_state(pid, |s| matches!(s, TaskState::Running))
        .await;
    let p_part = h_paused.downloads.join("paused.bin.part");
    fs::write(&p_part, b"partial-paused").unwrap();
    h_paused.cmd(Command::Pause { id: pid }).await;
    h_paused
        .wait_state(pid, |s| matches!(s, TaskState::Paused))
        .await;
    let r = h_paused
        .cmd(Command::Remove {
            id: pid,
            delete_file: false,
        })
        .await;
    assert_eq!(r, Reply::Ok);
    assert!(
        !p_part.exists(),
        "manager deletes owned .part on Remove even with delete_file=false"
    );

    // Failed with progress/checkpoint: owned `.part` is also deleted.
    let h_failed = Harness::new(fast_settings()).await;
    h_failed.http().set_probe(ProbeScript::Info(http_probe_with(
        "failed.bin",
        Some(1000),
        Some("\"a\""),
    )));
    h_failed.http().set_run(RunScript::HoldWithProgress {
        done: 150,
        checkpoint: serde_json::json!({"pos": 150}),
    });
    let fid = h_failed.add("https://example.test/failed.bin").await;
    h_failed
        .wait_state(fid, |s| matches!(s, TaskState::Running))
        .await;
    let f_part = h_failed.downloads.join("failed.bin.part");
    fs::write(&f_part, b"partial-failed").unwrap();
    h_failed
        .http()
        .set_run(RunScript::Fail(ErrorKind::HttpStatus));
    h_failed.cmd(Command::Pause { id: fid }).await;
    h_failed
        .wait_state(fid, |s| matches!(s, TaskState::Paused))
        .await;
    h_failed.cmd(Command::Resume { id: fid }).await;
    h_failed
        .wait_state(fid, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    let r = h_failed
        .cmd(Command::Remove {
            id: fid,
            delete_file: false,
        })
        .await;
    assert_eq!(r, Reply::Ok);
    assert!(
        !f_part.exists(),
        "manager deletes owned .part on Failed Remove even with delete_file=false"
    );

    // AwaitingConfirm (no checkpoint, done=0): any same-named `.part` is left untouched.
    let mut ask_settings = fast_settings();
    ask_settings.capture = CaptureMode::Ask;
    let h_ask = Harness::new(ask_settings).await;
    h_ask.http().set_probe(ProbeScript::Info(http_probe_with(
        "ask.bin",
        Some(1000),
        Some("\"a\""),
    )));
    let cap = h_ask
        .cmd(Command::Capture {
            capture: Capture {
                request: RequestSpec::new("https://example.test/ask.bin"),
                kind: None,
                file_name: Some("ask.bin".into()),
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
    let ask_id = match cap {
        Reply::Task { task } => task.id,
        other => panic!("expected Task reply, got {other:?}"),
    };
    h_ask
        .wait_state(ask_id, |s| matches!(s, TaskState::AwaitingConfirm))
        .await;
    let a_part = h_ask.downloads.join("ask.bin.part");
    fs::write(&a_part, b"foreign-ask").unwrap();
    let r = h_ask
        .cmd(Command::Remove {
            id: ask_id,
            delete_file: false,
        })
        .await;
    assert_eq!(r, Reply::Ok);
    assert!(
        a_part.exists(),
        "AwaitingConfirm has no file ownership so .part stays untouched"
    );

    // Probing (no checkpoint, done=0): any same-named `.part` is left untouched.
    let h_probe = Harness::new(fast_settings()).await;
    let probe_gate = Arc::new(Notify::new());
    h_probe.http().set_probe(ProbeScript::Gate(
        probe_gate,
        http_probe_with("probe.bin", Some(1000), Some("\"a\"")),
    ));
    let pr_id = h_probe.add("https://example.test/probe.bin").await;
    h_probe
        .wait_state(pr_id, |s| matches!(s, TaskState::Probing))
        .await;
    let pr_part = h_probe.downloads.join("probe.bin.part");
    fs::write(&pr_part, b"foreign-probe").unwrap();
    let r = h_probe
        .cmd(Command::Remove {
            id: pr_id,
            delete_file: false,
        })
        .await;
    assert_eq!(r, Reply::Ok);
    assert!(
        pr_part.exists(),
        "Probing has no file ownership so .part stays untouched"
    );
}

#[tokio::test(start_paused = true)]
async fn remove_deletes_hls_part_folder() {
    let h = Harness::new(fast_settings()).await;
    h.hls()
        .set_probe(ProbeScript::Info(hls_probe("video.mp4", Some(4000))));
    h.hls().set_run(RunScript::Hold);
    let id = h
        .add_with(NewTask {
            request: RequestSpec::new("https://example.test/v.m3u8"),
            kind: Some(TaskKind::Hls),
            dir: None,
            file_name: None,
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    let part_dir = h.downloads.join("video.mp4.part");
    fs::create_dir_all(&part_dir).unwrap();
    fs::write(part_dir.join(".sluice-owner"), id.0.to_string()).unwrap();
    fs::write(part_dir.join("piece0.ts"), b"0").unwrap();
    let reply = h
        .cmd(Command::Remove {
            id,
            delete_file: true,
        })
        .await;
    assert_eq!(reply, Reply::Ok);
    assert!(!part_dir.exists(), "HLS .part folder must be deleted");
}

#[tokio::test(start_paused = true)]
async fn remove_while_probing_and_while_queued() {
    let h = Harness::new(Settings {
        max_active: 1,
        ..fast_settings()
    })
    .await;
    let gate = Arc::new(Notify::new());
    h.http()
        .set_probe(ProbeScript::Gate(gate.clone(), probe_info(TaskKind::Http)));
    let first = h.add("https://example.test/a.bin").await;
    h.wait_until_probe_calls(1).await;
    let second = h.add("https://example.test/b.bin").await;
    assert_eq!(h.get(second).await.unwrap().state, TaskState::Queued);

    // Removin the queued task is immediate and frees nothing (it held no slot).
    let reply = h
        .cmd(Command::Remove {
            id: second,
            delete_file: true,
        })
        .await;
    assert_eq!(reply, Reply::Ok);
    assert!(h.list().await.iter().all(|v| v.id != second));

    // Removing the probing task aborts the probe and removes the task.
    let reply = h
        .cmd(Command::Remove {
            id: first,
            delete_file: true,
        })
        .await;
    assert_eq!(reply, Reply::Ok);
    assert!(h.get(first).await.is_err());
    gate.notify_one();
    tokio::time::advance(Duration::from_millis(100)).await;
    assert!(h.list().await.is_empty());
    assert!(h.http().jobs().is_empty());
}

#[tokio::test(start_paused = true)]
async fn settings_speed_limit_applies_immediately() {
    let mut h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Hold);
    let id = h.add("https://example.test/speed.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    let limiter = h.http().limiter().expect("engine got a limiter");
    // Unset by default: acquiring any amount takes no virtual time.
    let t0 = now();
    limiter.acquire(1_000_000).await;
    assert_eq!(t0.elapsed(), Duration::ZERO);

    let mut settings: Settings = match h.cmd(Command::GetSettings).await {
        Reply::Settings { settings } => settings,
        other => panic!("unexpected: {other:?}"),
    };
    settings.speed_limit = 1000;
    let reply = h.set_settings(settings.clone()).await;
    assert_eq!(reply, Reply::Ok);

    // The SAME limiter instance (the one running tasks hold) is now limited.
    let t1 = now();
    limiter.acquire(1000).await;
    assert!(
        t1.elapsed() >= Duration::from_secs(1),
        "took {:?}",
        t1.elapsed()
    );

    // Saved, and the event announced it.
    let stored = h.store.load_settings().unwrap();
    assert_eq!(stored.speed_limit, 1000);
    settings.speed_limit = 0;
    let reply = h.set_settings(settings).await;
    assert_eq!(reply, Reply::Ok);
    let stored = h.store.load_settings().unwrap();
    // The tray menu brings it back.
    assert_eq!((stored.speed_limit, stored.last_limit), (0, 1000));
    let events = h.drain_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, sluice_core::protocol::Event::Settings { settings } if settings.speed_limit == 1000))
    );
    let _ = id;
}

#[tokio::test(start_paused = true)]
async fn settings_proxy_change_rebuilds_engines_but_running_keeps_old() {
    let h = Harness::new(fast_settings()).await;
    assert_eq!(h.factory_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    h.first_http().set_run(RunScript::Hold);
    let running = h.add("https://example.test/running.bin").await;
    h.wait_state(running, |s| matches!(s, TaskState::Running))
        .await;
    let old_jobs = h.first_http().jobs().len();
    assert_eq!(old_jobs, 1);

    let mut settings: Settings = match h.cmd(Command::GetSettings).await {
        Reply::Settings { settings } => settings,
        other => panic!("unexpected: {other:?}"),
    };
    settings.proxy = ProxySetting::Manual {
        url: "http://127.0.0.1:8888".into(),
    };
    assert_eq!(h.set_settings(settings.clone()).await, Reply::Ok);
    assert_eq!(
        h.factory_calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "proxy change rebuilds engines once"
    );

    // The running task keeps its old engine: it is still the first fake.
    let first = h.first_http();
    assert_eq!(first.jobs().len(), 1);
    first.push_run(RunScript::Complete);
    let cancelled = {
        // Stop it: the cancelled engine must be the old one.
        h.cmd(Command::Pause { id: running }).await
    };
    assert!(matches!(cancelled, Reply::Task { .. }));
    wait_until(|| first.cancelled() == vec![running]).await;

    // New tasks use the new engine (second fake pair).
    let new_pair = h.current();
    assert!(!Arc::ptr_eq(&new_pair.http, &first));
    let fresh = h.add("https://example.test/fresh.bin").await;
    h.wait_state(fresh, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(
        new_pair.http.jobs().len(),
        1,
        "new tasks use the rebuilt engine"
    );
    assert_eq!(first.jobs().len(), 1, "the old engine saw no new job");

    // Non-proxy changes do not rebuild.
    let mut settings2 = settings.clone();
    settings2.speed_limit = 500;
    settings2.connections = 8;
    assert_eq!(h.set_settings(settings2).await, Reply::Ok);
    assert_eq!(h.factory_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn settings_max_active_shrink_does_not_interrupt_running_tasks() {
    let h = Harness::new(Settings {
        max_active: 3,
        ..fast_settings()
    })
    .await;
    h.http().set_run(RunScript::Hold);
    let mut ids = Vec::new();
    for i in 0..3 {
        ids.push(h.add(&format!("https://example.test/t{i}.bin")).await);
    }
    for id in &ids {
        h.wait_state(*id, |s| matches!(s, TaskState::Running)).await;
    }
    assert_eq!(h.http().jobs().len(), 3);

    let mut settings: Settings = match h.cmd(Command::GetSettings).await {
        Reply::Settings { settings } => settings,
        other => panic!("unexpected: {other:?}"),
    };
    settings.max_active = 1;
    assert_eq!(h.set_settings(settings.clone()).await, Reply::Ok);

    tokio::time::advance(Duration::from_millis(200)).await;
    // All three are still running; none was paused or cancelled.
    for id in &ids {
        assert_eq!(h.get(*id).await.unwrap().state, TaskState::Running);
    }
    assert!(h.http().cancelled().is_empty());

    // A new task waits because slots are over the new cap.
    let extra = h.add("https://example.test/extra.bin").await;
    tokio::time::advance(Duration::from_millis(100)).await;
    assert_eq!(h.get(extra).await.unwrap().state, TaskState::Queued);

    // Finishing all three (pausing them) lets the new cap take effect.
    for id in &ids {
        let _ = h.cmd(Command::Pause { id: *id }).await;
    }
    wait_until(|| h.http().cancelled().len() == 3).await;
    let view = h.wait_state(extra, |s| matches!(s, TaskState::Running));
    let view = tokio::time::timeout(Duration::from_secs(2), view)
        .await
        .expect("extra task should start after the pause");
    assert!(view.state.is_active() || view.state == TaskState::Done);
}

#[tokio::test(start_paused = true)]
async fn shutdown_stops_tasks_persists_and_completes_within_five_seconds() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Hold);
    let id = h.add("https://example.test/stop.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;

    let t0 = now();
    h.manager.shutdown().await;
    let elapsed = t0.elapsed();
    assert!(
        elapsed <= Duration::from_secs(5),
        "shutdown took {elapsed:?}"
    );
    // The cooperative engine stopped, so shutdown did not need the full budget.
    assert!(
        elapsed < Duration::from_secs(1),
        "shutdown took {elapsed:?}"
    );

    // A task that was active is stored as Queued so the next start resumes it.
    wait_until(|| h.http().cancelled() == vec![id]).await;
    let stored = h.store.load_tasks().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].view.state, TaskState::Queued);
    assert!(
        stored[0].checkpoint.is_some(),
        "checkpoint saved before shutdown"
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_abandons_engine_that_ignores_cancel() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Hang);
    let id = h.add("https://example.test/hang.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;

    let t0 = now();
    // Virtual time: the 4.8 s budget passes instantly in the paused runtime.
    h.manager.shutdown().await;
    let elapsed = t0.elapsed();
    assert!(
        elapsed <= Duration::from_secs(5),
        "shutdown took {elapsed:?}"
    );
    assert!(
        elapsed >= Duration::from_secs(4),
        "expected to wait for the engine: {elapsed:?}"
    );
    let stored = h.store.load_tasks().unwrap();
    assert_eq!(stored[0].view.state, TaskState::Queued);
}

#[tokio::test(start_paused = true)]
async fn shutdown_while_idle_returns_at_once() {
    let h = Harness::new(fast_settings()).await;
    let t0 = now();
    h.manager.shutdown().await;
    assert!(t0.elapsed() < Duration::from_millis(50));
}

#[tokio::test(start_paused = true)]
async fn file_name_is_cleaned_unique_and_gets_probe_extension() {
    // An existing file and its .part occupy the first two names.
    let h = Harness::new_with(fast_settings(), |downloads| {
        fs::write(downloads.join("movie.mp4"), b"old").unwrap();
        fs::write(downloads.join("movie (2).mp4.part"), b"old part").unwrap();
    })
    .await;
    let probe = || ProbeScript::Info(http_probe_with("movie.mp4", Some(1000), Some("\"a\"")));

    // 1. Existing file + .part force the third name.
    h.http().set_probe(probe());
    let first = h.add("https://example.test/one").await;
    let view = h.wait_state(first, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.file_name, "movie (3).mp4");

    // 2. A dirty requested name is cleaned; extension added from the probe.
    h.http().set_probe(probe());
    let second = h
        .add_with(NewTask {
            request: RequestSpec::new("https://example.test/two"),
            kind: None,
            dir: None,
            file_name: Some("..\\..\\CON".into()),
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await;
    let view = h.wait_state(second, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.file_name, "_CON.mp4");
    assert_eq!(
        view.dir, h.downloads,
        "name must stay inside the chosen folder"
    );

    // 3. A requested name that already has an extension keeps it.
    h.http().set_probe(probe());
    let third = h
        .add_with(NewTask {
            request: RequestSpec::new("https://example.test/three"),
            kind: None,
            dir: None,
            file_name: Some("clip.mkv".into()),
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await;
    let view = h.wait_state(third, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.file_name, "clip.mkv");

    // 4. Two unfinished tasks in the same folder must not collide: the second
    //    gets a numbered name while the first still holds its name.
    let h2 = Harness::new_with(fast_settings(), |_| {}).await;
    let other_dir = h2.home.path().join("other-downloads");
    fs::create_dir_all(&other_dir).unwrap();
    h2.http().set_run(RunScript::Hold);
    let some_dir = other_dir.clone();
    let a = h2
        .add_with(NewTask {
            request: RequestSpec::new("https://example.test/a"),
            kind: None,
            dir: Some(some_dir),
            file_name: Some("same.bin".into()),
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await;
    h2.wait_state(a, |s| matches!(s, TaskState::Running)).await;
    let b = h2
        .add_with(NewTask {
            request: RequestSpec::new("https://example.test/b"),
            kind: None,
            dir: Some(other_dir.clone()),
            file_name: Some("same.bin".into()),
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await;
    h2.wait_state(b, |s| matches!(s, TaskState::Running)).await;
    let name_a = h2.get(a).await.unwrap().file_name;
    let name_b = h2.get(b).await.unwrap().file_name;
    assert_eq!(name_a, "same.bin");
    assert_eq!(name_b, "same (2).bin", "unfinished task name reserved");
    // Both were written into the requested folder, not the default one.
    let jobs = h2.http().jobs();
    assert!(jobs.iter().any(|j| j.target == other_dir.join("same.bin")));
    assert!(
        jobs.iter()
            .any(|j| j.target == other_dir.join("same (2).bin"))
    );
}

#[tokio::test(start_paused = true)]
async fn task_view_url_never_includes_fragment_or_query() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Info(ProbeInfo {
        file_name: "f.bin".into(),
        ..probe_info(TaskKind::Http)
    }));
    let id = h
        .add("https://example.test/a/f.bin?token=TOPSECRET&x=1#frag")
        .await;
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.url, "https://example.test/a/f.bin");
    assert!(!format!("{view:?}").contains("TOPSECRET"));
    let list = h.list().await;
    assert!(list.iter().all(|v| !v.url.contains('?')));
    let get = match h.cmd(Command::Get { id }).await {
        Reply::Task { task } => *task,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(get.url, "https://example.test/a/f.bin");
}

#[tokio::test(start_paused = true)]
async fn forbidding_direct_connections_moves_running_tasks_to_the_new_engines() {
    let h = Harness::new(fast_settings()).await;
    let old = h.first_http();
    old.set_run(RunScript::Hold);
    let id = h.add("https://example.test/running.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    let mut settings: Settings = match h.cmd(Command::GetSettings).await {
        Reply::Settings { settings } => settings,
        other => panic!("unexpected: {other:?}"),
    };
    settings.proxy = ProxySetting::Manual {
        url: "http://127.0.0.1:8888".into(),
    };
    settings.proxy_fallback = false;
    assert_eq!(h.set_settings(settings).await, Reply::Ok);
    wait_until(|| old.cancelled() == vec![id]).await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(h.current().http.jobs().len(), 1);
    assert_eq!(old.jobs().len(), 1, "the old engine got the task again");
}

fn capture(url: &str, title: Option<&str>) -> Command {
    Command::Capture {
        capture: Capture {
            request: RequestSpec::new(url),
            kind: None,
            file_name: title.map(str::to_string),
            size: None,
            page_title: title.map(str::to_string),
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
    }
}

async fn captured(h: &Harness, url: &str, title: Option<&str>) -> TaskId {
    match h.cmd(capture(url, title)).await {
        Reply::Task { task } => task.id,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn forbid_direct(h: &Harness) {
    let mut settings: Settings = match h.cmd(Command::GetSettings).await {
        Reply::Settings { settings } => settings,
        other => panic!("unexpected: {other:?}"),
    };
    settings.proxy = ProxySetting::Manual {
        url: "http://127.0.0.1:8888".into(),
    };
    settings.proxy_fallback = false;
    assert_eq!(h.set_settings(settings).await, Reply::Ok);
}

/// Stops the service and starts it again on the same data.
async fn restarted(h: &Harness, mut settings: Settings) -> Started {
    h.manager.shutdown().await;
    settings.download_dir = h.downloads.clone();
    start_on(h.home.path(), &settings).await
}

#[tokio::test(start_paused = true)]
async fn a_restart_keeps_what_was_asked_for_before_the_first_look() {
    let settings = Settings {
        max_active: 1,
        category_folders: true,
        ..fast_settings()
    };
    let h = Harness::new(settings.clone()).await;
    h.http().set_run(RunScript::Hold);
    let first = h.add("https://example.test/first.bin").await;
    h.wait_state(first, |s| matches!(s, TaskState::Running))
        .await;
    let id = h
        .add_with(NewTask {
            request: RequestSpec::new("https://example.test/live/index.m3u8"),
            kind: None,
            dir: None,
            file_name: Some("My film".into()),
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        })
        .await;

    let again = restarted(&h, settings).await;
    let pair = again.pairs.lock().unwrap()[0].clone();
    pair.http
        .set_probe(ProbeScript::Info(http_probe_marks_hls()));
    pair.hls
        .set_probe(ProbeScript::Info(hls_probe("video.mp4", None)));
    let view = wait_view(&again.manager, id, |v| matches!(v.state, TaskState::Done)).await;
    assert_eq!(view.kind, TaskKind::Hls);
    assert_eq!(view.file_name, "My film.mp4");
    assert_eq!(view.dir, h.downloads.join("视频"));
}

#[tokio::test(start_paused = true)]
async fn a_link_waiting_for_confirmation_is_looked_at_after_a_restart() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_probe(ProbeScript::Gate(
        Arc::new(Notify::new()),
        probe_info(TaskKind::Http),
    ));
    let id = captured(&h, "https://example.test/v", Some("Lesson 1.5 Intro")).await;
    let again = restarted(&h, fast_settings()).await;
    let view = wait_view(&again.manager, id, |v| !v.file_name.is_empty()).await;
    assert_eq!(view.state, TaskState::AwaitingConfirm);
    assert_eq!(view.file_name, "Lesson 1.5 Intro.bin");
}

#[tokio::test(start_paused = true)]
async fn a_page_title_with_a_dot_gets_the_extension() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Direct,
        ..fast_settings()
    })
    .await;
    h.http().set_probe(ProbeScript::Info(http_probe_with(
        "videoplayback.mp4",
        Some(1000),
        None,
    )));
    for (n, (title, want)) in [
        ("Lesson 1.5 Introduction", "Lesson 1.5 Introduction.mp4"),
        ("Cats - youtube.com", "Cats - youtube.com.mp4"),
        ("Mr.Robot", "Mr.Robot.mp4"),
        ("holiday.mp4", "holiday.mp4"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = captured(&h, &format!("https://example.test/{n}"), Some(title)).await;
        let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
        assert_eq!(view.file_name, want);
    }
}

#[tokio::test(start_paused = true)]
async fn progress_goes_back_when_a_download_starts_over() {
    let h = Harness::new(fast_settings()).await;
    for done in [900, 100] {
        h.http().push_run(RunScript::HoldWithProgress {
            done,
            checkpoint: serde_json::json!({"owned": true}),
        });
    }
    let id = h.add("https://example.test/a.bin").await;
    h.wait_view(id, |v| v.done == 900).await;
    h.cmd(Command::Pause { id }).await;
    wait_until(|| h.http().cancelled().len() == 1).await;
    h.cmd(Command::Resume { id }).await;
    // Until the engine has something to say, the old number stays.
    let view = h.wait_view(id, |v| v.done != 900).await;
    assert_eq!(view.done, 100);
}

#[tokio::test(start_paused = true)]
async fn only_a_download_with_saved_ranges_is_refused_when_the_file_changed() {
    for (kind, resumable, refused) in [
        (TaskKind::Http, true, true),
        (TaskKind::Http, false, false),
        // The HLS engine compares the playlist itself.
        (TaskKind::Hls, true, false),
    ] {
        let h = Harness::new(fast_settings()).await;
        let engine = match kind {
            TaskKind::Http => h.http(),
            TaskKind::Hls => h.hls(),
        };
        let mut info = ProbeInfo {
            resumable,
            etag: None,
            last_modified: Some("10:00".into()),
            ..probe_info(kind)
        };
        engine.set_probe(ProbeScript::Info(info.clone()));
        engine.push_run(RunScript::Hold);
        let id = h
            .add_with(NewTask {
                request: RequestSpec::new("https://example.test/export.csv"),
                kind: Some(kind),
                dir: None,
                file_name: None,
                connections: None,
                variant: None,
                speed_limit: None,
                paused: false,
            })
            .await;
        h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
        h.cmd(Command::Pause { id }).await;
        wait_until(|| engine.cancelled().len() == 1).await;
        info.last_modified = Some("10:01".into());
        engine.set_probe(ProbeScript::Info(info));
        h.cmd(Command::Resume { id }).await;
        let view = h
            .wait_state(id, |s| {
                matches!(s, TaskState::Done | TaskState::Failed { .. })
            })
            .await;
        match view.state {
            TaskState::Failed { error } if refused => {
                assert_eq!(error.kind, ErrorKind::RemoteChanged);
            }
            state => assert!(!refused && state == TaskState::Done, "{kind:?}: {state:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn forbidding_direct_connections_also_stops_looks_under_way() {
    let h = Harness::new(fast_settings()).await;
    let old = h.first_http();
    let gate = Arc::new(Notify::new());
    let stale = http_probe_with("stale.bin", Some(1), None);
    old.set_probe(ProbeScript::Gate(gate.clone(), stale));
    let id = captured(&h, "https://example.test/v", None).await;
    let manager = h.manager.clone();
    let free = tokio::spawn(async move {
        let request = RequestSpec::new("https://example.test/w");
        manager.handle(Command::Probe { request }).await
    });
    wait_until(|| old.probe_calls().len() == 2).await;

    // An ordinary change of proxy lets them go on; forbidding stops those, too.
    let changed = Settings {
        proxy: ProxySetting::System,
        download_dir: h.downloads.clone(),
        ..fast_settings()
    };
    assert_eq!(h.set_settings(changed).await, Reply::Ok);
    assert!(!free.is_finished());
    forbid_direct(&h).await;
    // Whatever the old engines still find comes too late.
    gate.notify_waiters();
    let view = h.wait_view(id, |v| !v.file_name.is_empty()).await;
    assert_ne!(view.file_name, "stale.bin");
    assert_eq!(h.current().http.probe_calls().len(), 1);
    assert!(
        matches!(free.await.unwrap(), Reply::Error { error } if error.kind == ErrorKind::Cancelled)
    );
}

#[tokio::test(start_paused = true)]
async fn relink_rejects_equal_validators_on_another_resource_with_saved_bytes() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Hold);
    let id = h.add("http://127.0.0.1/old").await;
    h.wait_state(id, |state| matches!(state, TaskState::Running))
        .await;
    h.cmd(Command::Pause { id }).await;
    h.wait_state(id, |state| matches!(state, TaskState::Paused))
        .await;
    wait_until(|| h.store.load_tasks().unwrap()[0].checkpoint.is_some()).await;

    let before = h.store.load_tasks().unwrap().remove(0);
    let reply = h
        .cmd(Command::Relink {
            id,
            request: RequestSpec::new("http://127.0.0.1/other"),
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::RemoteChanged));
    let after = h.store.load_tasks().unwrap().remove(0);
    assert!(before.request.url == after.request.url);
    assert!(before.checkpoint == after.checkpoint);
}

#[tokio::test(start_paused = true)]
async fn hls_relink_preserves_parts_when_no_selected_playlist_identity_is_available() {
    let h = Harness::new(fast_settings()).await;
    let mut original = NewTask::new(RequestSpec::new("http://127.0.0.1/video.m3u8"));
    original.kind = Some(TaskKind::Hls);
    original.paused = true;
    let id = h.add_with(original).await;
    let task = h.wait_view(id, |view| !view.file_name.is_empty()).await;
    let part_dir = task.dir.join(format!("{}.part", task.file_name));
    fs::create_dir_all(&part_dir).unwrap();
    fs::write(part_dir.join("piece"), b"saved").unwrap();
    let before = h.store.load_tasks().unwrap().remove(0);
    assert!(before.checkpoint.is_none());

    let reply = h
        .cmd(Command::Relink {
            id,
            request: RequestSpec::new(["http://127.0.0.1/video.m3u8", "new=1"].join("?")),
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::RemoteChanged));
    let after = h.store.load_tasks().unwrap().remove(0);
    assert!(before.request.url == after.request.url);
    assert_eq!(fs::read(part_dir.join("piece")).unwrap(), b"saved");
}

#[tokio::test(start_paused = true)]
async fn relink_refuses_while_the_previous_run_can_still_write() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Hang);
    let id = h.add("http://127.0.0.1/old").await;
    h.wait_state(id, |state| matches!(state, TaskState::Running))
        .await;
    h.cmd(Command::Pause { id }).await;
    let reply = h
        .cmd(Command::Relink {
            id,
            request: RequestSpec::new("http://127.0.0.1/replacement"),
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::InvalidInput));
    assert_eq!(h.get(id).await.unwrap().url, "http://127.0.0.1/old");
}

#[tokio::test(start_paused = true)]
async fn hls_relink_with_checkpoint_rejects_engine_without_preflight_support() {
    let h = Harness::new(fast_settings()).await;
    h.hls().set_run(RunScript::HoldWithProgress {
        done: 5,
        checkpoint: serde_json::json!({"fixture": "saved"}),
    });
    let mut original = NewTask::new(RequestSpec::new("http://127.0.0.1/video.m3u8"));
    original.kind = Some(TaskKind::Hls);
    let id = h.add_with(original).await;
    h.wait_state(id, |state| matches!(state, TaskState::Running))
        .await;
    h.cmd(Command::Pause { id }).await;
    wait_until(|| h.store.load_tasks().unwrap()[0].checkpoint.is_some()).await;
    let before = h.store.load_tasks().unwrap().remove(0);
    let reply = h
        .cmd(Command::Relink {
            id,
            request: RequestSpec::new("http://127.0.0.1/replacement.m3u8"),
        })
        .await;
    assert!(matches!(reply, Reply::Error { error } if error.kind == ErrorKind::RemoteChanged));
    let after = h.store.load_tasks().unwrap().remove(0);
    assert!(before.request.url == after.request.url && before.checkpoint == after.checkpoint);
}

#[tokio::test(start_paused = true)]
async fn the_date_of_the_server_is_used_only_when_asked_for() {
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_445_412_480);
    for wanted in [false, true] {
        let h = Harness::new(Settings {
            server_date: wanted,
            ..Settings::default()
        })
        .await;
        let mut info = probe_info(TaskKind::Http);
        info.last_modified = Some("Wed, 21 Oct 2015 07:28:00 GMT".into());
        h.http().set_probe(ProbeScript::Info(info));
        // The fake engine writes nothing, so the finished file is put there first.
        let gate = RunScript::SlowSteps {
            values: vec![500],
            interval_ms: 1000,
        };
        h.http().set_run(gate);
        let id = h.add("http://127.0.0.1/file.bin").await;
        let view = h.wait_state(id, |s| s.is_active()).await;
        wait_until(|| !h.http().jobs().is_empty()).await;
        let path = h.http().jobs()[0].target.clone();
        std::fs::create_dir_all(&view.dir).unwrap();
        std::fs::write(&path, b"done").unwrap();
        h.wait_state(id, |s| *s == TaskState::Done).await;
        let date = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(date == old, wanted);
    }
}

#[tokio::test(start_paused = true)]
async fn a_relative_folder_is_refused() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Ask,
        ..fast_settings()
    })
    .await;
    let waiting = captured(&h, "https://example.test/ask", None).await;
    for dir in [".", "sub", "C:sub", "\\sub"] {
        let added = h
            .cmd(Command::Add {
                task: NewTask {
                    request: RequestSpec::new("https://example.test/a.bin"),
                    kind: None,
                    dir: Some(dir.into()),
                    file_name: None,
                    connections: None,
                    variant: None,
                    speed_limit: None,
                    paused: false,
                },
            })
            .await;
        let confirmed = h
            .cmd(Command::Confirm {
                id: waiting,
                dir: Some(dir.into()),
                file_name: None,
                connections: None,
                variant: None,
            })
            .await;
        for reply in [added, confirmed] {
            assert!(
                matches!(&reply, Reply::Error { error } if error.kind == ErrorKind::InvalidInput),
                "{dir}: {reply:?}"
            );
        }
    }
    assert_eq!(h.list().await.len(), 1);
}

/// A backup program reads the task file while the download ends: the end is stored later.
#[cfg(windows)]
#[tokio::test(start_paused = true)]
async fn a_task_file_held_at_the_end_is_written_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let h = Harness::new(fast_settings()).await;
    h.http().push_run(RunScript::SlowSteps {
        values: vec![1000],
        interval_ms: 500,
    });
    let id = h.add("https://example.test/held.bin").await;
    h.wait_state(id, |s| *s == TaskState::Running).await;
    let file = h.home.path().join("tasks").join(format!("{id}.json"));
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(file);
    let held = held.unwrap();
    h.wait_state(id, |s| *s == TaskState::Done).await;
    drop(held);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let stored = h.store.load_tasks().unwrap();
    assert_eq!(stored[0].view.state, TaskState::Done);
}
