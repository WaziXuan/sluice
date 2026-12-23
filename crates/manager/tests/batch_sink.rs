//! 09 batch submission over the real manager: 04 duplicate decision and 08 priority.
mod common;

use common::{Harness, RunScript, wait_until};
use sluice_core::{Settings, TaskState};
use sluice_manager::batch::{Batch, Outcome, Priority, Row};
use sluice_manager::batch_sink::ManagerSink;

async fn harness() -> Harness {
    let h = Harness::new(Settings {
        max_active: 1,
        download_dir: Default::default(),
        ..Settings::default()
    })
    .await;
    h.http().set_run(RunScript::Hold);
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_create_weak_match_replay_and_priority() {
    let h = harness().await;
    let manager = h.manager.clone();
    let dir = h.downloads.clone();
    let handle = tokio::runtime::Handle::current();
    let outcomes = tokio::task::spawn_blocking(move || {
        let mut sink = ManagerSink::new(manager, handle);
        let mut batch = Batch::new(7);
        let first = Row::new(1, "http://127.0.0.1/a.bin", "a.bin");
        let second = Row::new(2, "http://127.0.0.1/b.bin", "b.bin").with_priority(Priority::Next);
        let same = Row::new(3, "http://127.0.0.1/a.bin", "a2.bin");
        let out: Vec<Outcome> = [&first, &second, &same, &first]
            .iter()
            .map(|row| batch.submit(&mut sink, &dir, row, false))
            .collect();
        out
    })
    .await
    .unwrap();
    assert!(matches!(outcomes[0], Outcome::Created(_)));
    assert!(matches!(outcomes[1], Outcome::Created(_)));
    // 04: the same URL without a validator is only a weak match. It must never be
    // swallowed silently, so the row is created as its own task.
    assert!(
        matches!(outcomes[2], Outcome::Created(_)),
        "{:?}",
        outcomes[2]
    );
    assert_eq!(
        outcomes[3], outcomes[0],
        "double submit replays the receipt"
    );
    wait_until(|| h.http().jobs().len() == 1).await;
    assert_eq!(h.list().await.len(), 3, "a replayed row creates nothing");
    let tiers = h.manager.queue_priorities().await.unwrap();
    let Outcome::Created(second) = outcomes[1] else {
        unreachable!()
    };
    assert!(
        tiers.iter().any(|(id, tier)| id.0 == second
            && *tier == sluice_manager::priority::QueuePriority::Priority),
        "{tiers:?}"
    );
    assert!(
        h.list()
            .await
            .iter()
            .all(|t| !matches!(t.state, TaskState::Failed { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_receipt_survives_manager_restart() {
    let h = harness().await;
    let submit = |manager, dir: std::path::PathBuf| {
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let mut sink = ManagerSink::new(manager, handle);
            Batch::new(928).submit(
                &mut sink,
                &dir,
                &Row::new(1, "http://127.0.0.1/replay.bin", "replay.bin"),
                false,
            )
        })
    };
    let first = submit(h.manager.clone(), h.downloads.clone())
        .await
        .unwrap();
    assert!(matches!(first, Outcome::Created(_)));
    h.manager.shutdown().await;
    let restarted = common::start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    let second = submit(restarted.manager.clone(), h.downloads.clone())
        .await
        .unwrap();
    assert_eq!(second, first);
    restarted.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_row_from_legacy_store_is_unavailable() {
    let h = harness().await;
    let id = h.add("http://127.0.0.1/legacy.bin").await;
    h.manager.shutdown().await;
    let ledger = h.home.path().join("batch-ledger.json");
    if ledger.is_file() {
        std::fs::remove_file(ledger).unwrap();
    }
    let restarted = common::start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    let handle = tokio::runtime::Handle::current();
    let manager = restarted.manager.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let mut sink = ManagerSink::new(manager, handle);
        sluice_manager::batch::BatchSink::lookup(
            &mut sink,
            sluice_manager::batch::Key { batch: 82, row: 1 },
        )
    })
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        sluice_manager::batch::Lookup::Unavailable
    ));
    assert_eq!(
        h.store
            .load_tasks()
            .unwrap()
            .iter()
            .map(|task| task.view.id)
            .collect::<Vec<_>>(),
        [id]
    );
    let handle = tokio::runtime::Handle::current();
    let manager = restarted.manager.clone();
    let dir = h.downloads.clone();
    let fresh = tokio::task::spawn_blocking(move || {
        let mut sink = ManagerSink::new(manager, handle);
        sink.new_batch().unwrap().submit(
            &mut sink,
            &dir,
            &Row::new(1, "http://127.0.0.1/fresh.bin", "fresh.bin"),
            false,
        )
    })
    .await
    .unwrap();
    assert!(matches!(fresh, Outcome::Created(other) if other != id.0));
    restarted.manager.shutdown().await;
}
