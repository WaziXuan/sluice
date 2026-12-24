//! The network goes away and comes back.

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use sluice_core::protocol::{Command, Reply};
use sluice_core::{Engine, ErrorKind, Settings, TaskId, TaskKind, TaskState, TaskView};
use sluice_manager::Manager;

async fn harness() -> Harness {
    Harness::new(Settings::default()).await
}

/// Like the next sign-in, before the network is up.
async fn start_offline(root: &Path) -> Manager {
    let store = Arc::new(sluice_store::Store::open(root.to_path_buf()).unwrap());
    let http = FakeShared::new(TaskKind::Http);
    http.set_probe(ProbeScript::Fail(ErrorKind::Network));
    http.set_run(RunScript::Fail(ErrorKind::Network));
    let engines: Mutex<Vec<Arc<dyn Engine>>> = Mutex::new(vec![
        Arc::new(FakeEngine { shared: http }),
        Arc::new(FakeEngine {
            shared: FakeShared::new(TaskKind::Hls),
        }),
    ]);
    let factory = Box::new(move |_: &Settings| Ok(engines.lock().unwrap().clone()));
    Manager::start(store, factory).await.unwrap()
}

async fn lost(h: &Harness, name: &str) -> TaskId {
    h.http().push_run(RunScript::Fail(ErrorKind::Network));
    let id = h.add(&format!("https://a.test/{name}")).await;
    h.wait_view(id, |v| v.retry.is_some()).await;
    id
}

fn waits(view: &TaskView) -> bool {
    view.state == TaskState::Queued && view.retry.is_some()
}

#[tokio::test(start_paused = true)]
async fn a_lost_download_goes_on_by_itself() {
    let h = harness().await;
    let id = lost(&h, "a.bin").await;
    let view = h.get(id).await.unwrap();
    assert!(waits(&view));
    assert_eq!(view.retry.unwrap().error.kind, ErrorKind::Network);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(h.http().jobs().len(), 1, "too early");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let done = h.wait_state(id, |s| *s == TaskState::Done).await;
    assert_eq!(done.retry, None);
    assert_eq!(h.http().jobs().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn waiting_keeps_no_place_and_the_user_can_end_it() {
    let h = harness().await;
    let mut settings = h.store.load_settings().unwrap();
    settings.max_active = 1;
    h.set_settings(settings.clone()).await;
    let first = lost(&h, "a.bin").await;
    let second = h.add("https://a.test/b.bin").await;
    h.wait_state(second, |s| *s == TaskState::Done).await;
    assert!(waits(&h.get(first).await.unwrap()));

    // Paused: nothing happens any more.
    let reply = h.cmd(Command::Pause { id: first }).await;
    assert!(matches!(reply, Reply::Task { task } if task.retry.is_none()));
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(h.get(first).await.unwrap().state, TaskState::Paused);

    // "Try now" does not wait for the time.
    let third = lost(&h, "c.bin").await;
    let before = tokio::time::Instant::now();
    h.cmd(Command::Resume { id: third }).await;
    h.wait_state(third, |s| *s == TaskState::Done).await;
    assert!(before.elapsed() < Duration::from_secs(4));

    // Nor does a new proxy.
    let fourth = lost(&h, "d.bin").await;
    let before = tokio::time::Instant::now();
    settings.proxy = sluice_core::ProxySetting::System;
    h.set_settings(settings).await;
    h.wait_state(fourth, |s| *s == TaskState::Done).await;
    assert!(before.elapsed() < Duration::from_secs(4));
}

#[tokio::test(start_paused = true)]
async fn what_waiting_cannot_help_fails_at_once() {
    let h = harness().await;
    h.http().push_run(RunScript::Fail(ErrorKind::HttpStatus));
    let id = h.add("https://a.test/a.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
    // A new link that never answered: probably a typing mistake.
    h.http().set_probe(ProbeScript::Fail(ErrorKind::Network));
    let id = h.add("https://wrong.test/a.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_queue_survives_an_outage_and_a_long_one_ends_as_failed() {
    let h = harness().await;
    let first = lost(&h, "a.bin").await;
    h.http().set_probe(ProbeScript::Fail(ErrorKind::Network));
    h.http().set_run(RunScript::Fail(ErrorKind::Network));
    // Never looked at before, but others are waiting for the network too.
    let second = h.add("https://a.test/b.bin").await;
    h.wait_view(second, waits).await;
    tokio::time::advance(Duration::from_secs(11 * 3600)).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let state = h.get(first).await.unwrap().state;
    assert!(!matches!(state, TaskState::Failed { .. }), "{state:?}");
    tokio::time::advance(Duration::from_secs(2 * 3600)).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    for id in [first, second] {
        let state = h.get(id).await.unwrap().state;
        assert!(matches!(state, TaskState::Failed { .. }), "{state:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn after_a_start_without_network_the_queue_waits() {
    let h = harness().await;
    h.http().set_run(RunScript::Hold);
    let mut settings = h.store.load_settings().unwrap();
    settings.max_active = 1;
    h.set_settings(settings).await;
    let running = h.add("https://a.test/a.bin").await;
    h.wait_state(running, |s| *s == TaskState::Running).await;
    let queued = h.add("https://a.test/b.bin").await;
    h.manager.shutdown().await;

    let again = start_offline(h.home.path()).await;
    for id in [running, queued] {
        wait_view(&again, id, waits).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_busy_server_is_tried_again_for_an_hour() {
    let h = harness().await;
    h.http().push_run(RunScript::Status(503));
    let id = h.add("https://a.test/a.bin").await;
    h.wait_view(id, waits).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    h.wait_state(id, |s| *s == TaskState::Done).await;

    h.http().set_run(RunScript::Status(429));
    let id = h.add("https://a.test/b.bin").await;
    h.wait_view(id, waits).await;
    tokio::time::advance(Duration::from_secs(3700)).await;
    h.wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;

    h.http().set_run(RunScript::Status(418));
    let id = h.add("https://a.test/c.bin").await;
    h.wait_state(id, |s| matches!(s, TaskState::Failed { .. }))
        .await;
}
