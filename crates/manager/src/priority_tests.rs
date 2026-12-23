use std::{future::pending, sync::Arc};

use sluice_core::{
    Error, ErrorKind, ProbeInfo, RequestSpec, Settings, TaskId, TaskKind, TaskRecord, TaskState,
    protocol::Command,
};
use sluice_store::Store;
use tempfile::TempDir;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::{
    actor::{Actor, Msg, ProbeSlot, Task},
    commands::task_view,
    priority::QueuePriority,
    state::Transition,
};

fn fixture(max_active: u8) -> (TempDir, Actor) {
    let home = TempDir::new().unwrap();
    let store = Arc::new(Store::open(home.path().to_path_buf()).unwrap());
    let (tx, _) = mpsc::unbounded_channel();
    let (events, _) = broadcast::channel(32);
    let settings = Settings {
        max_active,
        download_dir: home.path().to_path_buf(),
        ..Settings::default()
    };
    let actor = Actor::new(store, Box::new(|_| Ok(vec![])), settings, tx, events).unwrap();
    (home, actor)
}

fn task(actor: &mut Actor, index: u64, state: TaskState) -> TaskId {
    let id = TaskId(index);
    let request = RequestSpec::new("http://127.0.0.1/file.bin");
    let mut view = task_view(
        id,
        TaskKind::Http,
        &request.url,
        actor.settings.download_dir.clone(),
        state,
        1,
        true,
        Some(7),
    );
    view.created_unix = 0;
    view.file_name = format!("{index}.bin");
    actor.insert_task(Task::new(
        id,
        TaskRecord {
            view,
            request,
            probe: None,
            variant: None,
            checkpoint: None,
            wish: Default::default(),
        },
        false,
    ));
    id
}

fn probe() -> ProbeInfo {
    ProbeInfo {
        kind: TaskKind::Http,
        file_name: "file.bin".into(),
        total: Some(7),
        resumable: true,
        content_type: None,
        etag: None,
        last_modified: None,
        variants: vec![],
    }
}

fn command(
    actor: &mut Actor,
    command: Command,
) -> oneshot::Receiver<sluice_core::Result<sluice_core::protocol::Reply>> {
    let (reply, response) = oneshot::channel();
    actor.handle_msg(Msg::Command {
        command: Box::new(command),
        reply,
    });
    response
}

fn prioritize(actor: &mut Actor, id: TaskId) {
    assert_eq!(actor.set_queue_priority(vec![id], true).unwrap(), 1);
}

#[tokio::test]
async fn pause_completion_failure_and_cancel_clear_the_preference() {
    let (_home, mut actor) = fixture(1);
    let blocker = task(&mut actor, 1, TaskState::Running);
    let paused = task(&mut actor, 2, TaskState::Queued);
    let done = task(&mut actor, 3, TaskState::Queued);
    let failed = task(&mut actor, 4, TaskState::Queued);
    let canceled = task(&mut actor, 5, TaskState::Queued);
    for id in [paused, done, failed, canceled] {
        prioritize(&mut actor, id);
    }
    command(&mut actor, Command::Pause { id: paused })
        .await
        .unwrap()
        .unwrap();
    for id in [done, canceled] {
        actor.apply_transition(id, Transition::Start).unwrap();
        actor.apply_transition(id, Transition::Probed).unwrap();
    }
    actor.apply_transition(done, Transition::Complete).unwrap();
    actor
        .fail_task(failed, Error::new(ErrorKind::Internal, "failed"))
        .unwrap();

    // A cleanup error can leave the task in the list, so resetting only on
    // successful deletion would preserve the cancelled request's priority.
    let response = command(
        &mut actor,
        Command::Remove {
            id: canceled,
            delete_file: false,
        },
    );
    actor.handle_msg(Msg::CleanupDone {
        id: canceled,
        result: Err(Error::new(ErrorKind::Internal, "cleanup failed")),
    });
    assert!(response.await.unwrap().is_err());
    assert_eq!(actor.tasks[&canceled].state(), &TaskState::Paused);

    for id in [paused, done, failed, canceled] {
        assert_eq!(
            actor.tasks[&id].queue_priority,
            QueuePriority::Normal,
            "task {id}"
        );
    }
    assert!(
        command(&mut actor, Command::Resume { id: done })
            .await
            .unwrap()
            .is_err()
    );
    command(&mut actor, Command::Resume { id: failed })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(actor.tasks[&failed].state(), &TaskState::Queued);
    assert_eq!(actor.tasks[&failed].queue_priority, QueuePriority::Normal);
    let response = command(
        &mut actor,
        Command::Relink {
            id: paused,
            request: RequestSpec::new("http://127.0.0.1/renewed.bin"),
        },
    );
    // Deliver the matching successful probe in the actor, with disk and network
    // work absent from this fixture.
    assert!(actor.tasks[&paused].relink_pending);
    let (reply, result) = oneshot::channel();
    actor.handle_msg(Msg::RelinkDone {
        id: paused,
        request: RequestSpec::new("http://127.0.0.1/renewed.bin"),
        old_probe: Box::new(None),
        result: Ok((probe(), None)),
        reply,
    });
    result.await.unwrap().unwrap();
    drop(response);
    assert_eq!(actor.tasks[&paused].state(), &TaskState::Queued);
    assert_eq!(actor.tasks[&paused].queue_priority, QueuePriority::Normal);
    assert_eq!(actor.tasks[&blocker].state(), &TaskState::Running);
}

#[tokio::test]
async fn rejected_or_empty_priority_requests_do_not_dispatch() {
    let (_home, mut actor) = fixture(1);
    let eligible = task(&mut actor, 1, TaskState::Queued);
    let removing = task(&mut actor, 2, TaskState::Queued);
    actor.tasks.get_mut(&removing).unwrap().removing = Some(false);
    let probing = task(&mut actor, 3, TaskState::Queued);
    let probe_slot = tokio::spawn(pending());
    let epoch = actor.fresh_gen();
    actor.tasks.get_mut(&probing).unwrap().probe_slot = Some(ProbeSlot {
        epoch,
        join: probe_slot,
    });
    assert_eq!(actor.set_queue_priority(vec![], true).unwrap(), 0);
    assert_eq!(
        actor
            .set_queue_priority(vec![TaskId(0), removing, probing], true)
            .unwrap(),
        0
    );
    assert_eq!(actor.busy_slots(), 0);
    assert_eq!(actor.tasks[&eligible].state(), &TaskState::Queued);
    actor.begin_shutdown();
    assert!(actor.set_queue_priority(vec![eligible], true).is_err());
    assert_eq!(actor.tasks[&eligible].queue_priority, QueuePriority::Normal);
}

#[tokio::test]
async fn a_failed_launch_is_still_a_priority_admission() {
    let (_home, mut actor) = fixture(1);
    let blocker = task(&mut actor, 1, TaskState::Running);
    let normal = task(&mut actor, 2, TaskState::Queued);
    for index in 3..=6 {
        let id = task(&mut actor, index, TaskState::Queued);
        if index < 6 {
            let t = actor.tasks.get_mut(&id).unwrap();
            t.name_final = true;
            t.record.probe = Some(probe());
            // The cached probe reaches spawn_run_for synchronously, which
            // rejects the start because this actor has no download engines.
        }
        prioritize(&mut actor, id);
    }
    actor.remove_task_entry(blocker);
    actor.dispatch();
    for index in 3..=5 {
        assert!(matches!(
            actor.tasks[&TaskId(index)].state(),
            TaskState::Failed { .. }
        ));
    }
    assert_eq!(actor.tasks[&normal].state(), &TaskState::Probing);
    assert_eq!(actor.tasks[&TaskId(6)].state(), &TaskState::Queued);
    actor.finish_shutdown();
}
