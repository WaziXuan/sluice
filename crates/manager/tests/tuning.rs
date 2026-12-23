//! Integration tests part 3: per-task limits, adding paused, category folders, the
//! User-Agent setting and waiting for a new link from the browser.

mod common;

use common::*;
use sluice_core::protocol::{Capture, Command, Reply};
use sluice_core::{
    CaptureMode, ErrorKind, NewTask, RequestSpec, Settings, TaskId, TaskKind, TaskState,
};

fn fast_settings() -> Settings {
    Settings {
        connections: 4,
        max_active: 3,
        ..Settings::default()
    }
}

fn capture(url: &str) -> Capture {
    Capture {
        request: RequestSpec::new(url),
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
    }
}

fn header<'a>(request: &'a RequestSpec, name: &str) -> Vec<&'a str> {
    request
        .headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn tune_reaches_the_running_engine_and_is_kept() {
    let h = Harness::new(fast_settings()).await;
    h.http().set_run(RunScript::Hold);
    let id = h.add("https://example.test/a.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    assert_eq!(h.http().limiter().unwrap().limit(), 0);

    let reply = h
        .cmd(Command::Tune {
            id,
            speed_limit: Some(50_000),
            connections: Some(3),
        })
        .await;
    let Reply::Task { task } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert_eq!((task.speed_limit, task.connections), (50_000, 3));
    assert_eq!(h.http().limiter().unwrap().limit(), 50_000);
    assert_eq!(h.http().connections(), Some(3));
    assert_eq!(h.http().jobs().len(), 1, "no restart");

    // Only what was named changes; out-of-range counts are clamped.
    h.cmd(Command::Tune {
        id,
        speed_limit: None,
        connections: Some(99),
    })
    .await;
    let view = h.get(id).await.unwrap();
    assert_eq!((view.speed_limit, view.connections), (50_000, 32));

    // A pause and a resume keep both.
    h.cmd(Command::Pause { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Paused)).await;
    h.cmd(Command::Resume { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Running)).await;
    assert_eq!(h.http().limiter().unwrap().limit(), 50_000);
    assert_eq!(h.http().connections(), Some(32));
    assert_eq!(h.store.load_tasks().unwrap()[0].view.speed_limit, 50_000);

    let missing = h
        .cmd(Command::Tune {
            id: TaskId(99),
            speed_limit: Some(1),
            connections: None,
        })
        .await;
    assert!(matches!(missing, Reply::Error { error } if error.kind == ErrorKind::NotFound));
}

#[tokio::test(start_paused = true)]
async fn a_task_added_paused_waits_but_shows_its_name() {
    let h = Harness::new(fast_settings()).await;
    let mut task = NewTask::new(RequestSpec::new("https://example.test/x"));
    task.paused = true;
    task.speed_limit = Some(7);
    let id = h.add_with(task).await;
    let view = h.wait_view(id, |v| !v.file_name.is_empty()).await;
    assert_eq!(view.state, TaskState::Paused);
    assert_eq!(view.file_name, "file.bin");
    assert_eq!(view.total, Some(1000));
    assert_eq!(view.speed_limit, 7);
    assert!(h.http().jobs().is_empty());
    h.cmd(Command::Resume { id }).await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
}

#[tokio::test(start_paused = true)]
async fn category_folders_apply_only_without_a_chosen_folder() {
    let h = Harness::new(Settings {
        category_folders: true,
        ..fast_settings()
    })
    .await;
    for (name, folder) in [
        ("a.mp4", "视频"),
        ("b.zip", "压缩包"),
        ("c.unknown", "其他"),
    ] {
        let mut probe = probe_info(TaskKind::Http);
        probe.file_name = name.into();
        h.http().set_probe(ProbeScript::Info(probe));
        let id = h.add(&format!("https://example.test/{name}")).await;
        let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
        assert_eq!(view.dir, h.downloads.join(folder), "{name}");
        assert_eq!(
            h.http().jobs().last().unwrap().target,
            h.downloads.join(folder).join(name)
        );
    }
    let chosen = h.downloads.join("mine");
    let mut task = NewTask::new(RequestSpec::new("https://example.test/d"));
    task.dir = Some(chosen.clone());
    let id = h.add_with(task).await;
    let view = h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    assert_eq!(view.dir, chosen);
}

#[tokio::test(start_paused = true)]
async fn the_user_agent_setting_fills_in_but_never_replaces() {
    let h = Harness::new(Settings {
        user_agent: "My Agent/1".into(),
        capture: CaptureMode::Direct,
        ..fast_settings()
    })
    .await;
    let id = h.add("https://example.test/a").await;
    h.wait_state(id, |s| matches!(s, TaskState::Done)).await;
    let mut from_browser = capture("https://example.test/b");
    from_browser
        .request
        .headers
        .push(("user-agent".into(), "Browser/2".into()));
    let Reply::Task { task } = h
        .cmd(Command::Capture {
            capture: from_browser,
        })
        .await
    else {
        panic!("not captured");
    };
    h.wait_state(task.id, |s| matches!(s, TaskState::Done))
        .await;
    let jobs = h.http().jobs();
    assert_eq!(header(&jobs[0].request, "User-Agent"), ["My Agent/1"]);
    assert_eq!(header(&jobs[1].request, "User-Agent"), ["Browser/2"]);
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_link_can_be_called_off_and_runs_out() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Direct,
        ..fast_settings()
    })
    .await;
    let mut task = NewTask::new(RequestSpec::new("https://example.test/file"));
    task.paused = true;
    let id = h.add_with(task).await;
    h.wait_view(id, |v| !v.file_name.is_empty()).await;

    h.cmd(Command::AwaitLink { id, on: true }).await;
    h.cmd(Command::AwaitLink { id, on: false }).await;
    let Reply::Task { task } = h
        .cmd(Command::Capture {
            capture: capture("https://example.test/one"),
        })
        .await
    else {
        panic!("not captured");
    };
    assert_ne!(task.id, id);

    h.cmd(Command::AwaitLink { id, on: true }).await;
    tokio::time::advance(std::time::Duration::from_secs(601)).await;
    let Reply::Task { task } = h
        .cmd(Command::Capture {
            capture: capture("https://example.test/two"),
        })
        .await
    else {
        panic!("not captured");
    };
    assert_ne!(task.id, id);
}

#[tokio::test(start_paused = true)]
async fn the_same_thing_can_be_downloaded_again() {
    let h = Harness::new(fast_settings()).await;
    let mut request = RequestSpec::new("https://example.test/f?sig=1");
    request.headers.push(("Cookie".into(), "a=b".into()));
    let mut task = NewTask::new(request.clone());
    task.speed_limit = Some(9);
    let first = h.add_with(task).await;
    h.wait_state(first, |s| matches!(s, TaskState::Done)).await;
    std::fs::create_dir_all(&h.downloads).unwrap();
    std::fs::write(h.downloads.join("file.bin"), b"1").unwrap();
    let Reply::Task { task } = h.cmd(Command::Again { id: first }).await else {
        panic!("no new task");
    };
    assert_ne!(task.id, first);
    let view = h
        .wait_state(task.id, |s| matches!(s, TaskState::Done))
        .await;
    assert_eq!(view.file_name, "file (2).bin");
    assert_eq!(view.speed_limit, 9);
    assert_eq!(h.http().jobs()[1].request, request);
}

#[tokio::test(start_paused = true)]
async fn waiting_does_not_claim_unbound_capture_of_same_version() {
    let h = Harness::new(Settings {
        capture: CaptureMode::Direct,
        ..fast_settings()
    })
    .await;
    let mut original = NewTask::new(RequestSpec::new("http://127.0.0.1/old"));
    original.paused = true;
    let id = h.add_with(original).await;
    h.wait_view(id, |v| !v.file_name.is_empty()).await;
    assert!(matches!(
        h.cmd(Command::AwaitLink { id, on: true }).await,
        Reply::AwaitingLink { .. }
    ));

    let Reply::Task { task } = h
        .cmd(Command::Capture {
            capture: capture("http://127.0.0.1/new"),
        })
        .await
    else {
        panic!("unbound capture should proceed independently");
    };
    assert_ne!(task.id, id);
    assert_eq!(h.get(id).await.unwrap().state, TaskState::Paused);
}

#[tokio::test(start_paused = true)]
async fn await_link_reply_projects_only_a_safe_return_page() {
    let h = Harness::new(fast_settings()).await;
    let mut request = RequestSpec::new("http://127.0.0.1/file");
    request.headers.push((
        "Referer".into(),
        ["http://127.0.0.1/page", "private=synthetic"].join("?"),
    ));
    let mut original = NewTask::new(request);
    original.paused = true;
    let id = h.add_with(original).await;
    let Reply::AwaitingLink { page, .. } = h.cmd(Command::AwaitLink { id, on: true }).await else {
        panic!("expected a waiting session");
    };
    assert!(
        page.as_deref() == Some("http://127.0.0.1/page"),
        "unsafe page projection"
    );
}

#[tokio::test(start_paused = true)]
async fn cancel_or_expire_during_manual_probe_preserves_original_task() {
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    for expired in [false, true] {
        let h = Harness::new(fast_settings()).await;
        let mut original = NewTask::new(RequestSpec::new("http://127.0.0.1/old"));
        original.paused = true;
        let id = h.add_with(original).await;
        h.wait_view(id, |v| !v.file_name.is_empty()).await;
        h.cmd(Command::AwaitLink { id, on: true }).await;

        let gate = Arc::new(Notify::new());
        let probe_count = h.http().probe_calls().len();
        h.http()
            .set_probe(ProbeScript::Gate(gate.clone(), probe_info(TaskKind::Http)));
        let reply = tokio::join!(
            h.cmd(Command::Relink {
                id,
                request: RequestSpec::new("http://127.0.0.1/replacement"),
            }),
            async {
                h.wait_until_probe_calls(probe_count + 1).await;
                if expired {
                    tokio::time::advance(Duration::from_secs(601)).await;
                } else {
                    h.cmd(Command::AwaitLink { id, on: false }).await;
                }
                gate.notify_one();
            }
        )
        .0;
        assert!(
            matches!(reply, Reply::Error { .. }),
            "stale result committed"
        );
        let task = h.get(id).await.unwrap();
        assert_eq!(task.url, "http://127.0.0.1/old");
        assert_eq!(task.state, TaskState::Paused);
    }
}
