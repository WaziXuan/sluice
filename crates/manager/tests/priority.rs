mod common;

use common::{Harness, RunScript, start_on, wait_until, wait_view};
use sluice_core::{Settings, TaskId, TaskState, protocol::Command};
async fn fixture(max_active: u8) -> Harness {
    let h = Harness::new(Settings {
        max_active,
        download_dir: Default::default(),
        ..Settings::default()
    })
    .await;
    h.http().set_run(RunScript::Hold);
    h
}

async fn add(h: &Harness, number: usize) -> TaskId {
    h.add(&format!("http://127.0.0.1/{number}.bin")).await
}

async fn wait_jobs(h: &Harness, count: usize) -> Vec<TaskId> {
    wait_until(|| h.http().jobs().len() >= count).await;
    h.http().jobs().iter().map(|job| job.id).collect()
}

#[tokio::test(start_paused = true)]
async fn mixed_tiers_are_fifo_with_a_three_start_bound() {
    for max in [1, 3] {
        let h = fixture(max).await;
        let mut running = Vec::new();
        for n in 0..max {
            running.push(add(&h, usize::from(n)).await);
        }
        let initial = wait_jobs(&h, running.len()).await;
        let normal = add(&h, 10).await;
        let p1 = add(&h, 11).await;
        let p2 = add(&h, 12).await;
        let p3 = add(&h, 13).await;
        let p4 = add(&h, 14).await;
        let restored = add(&h, 15).await;
        let paused = add(&h, 16).await;

        h.manager
            .set_queue_priority(vec![p4, p2, p1, p3, p2, restored, paused], true)
            .await
            .unwrap();
        h.manager
            .set_queue_priority(vec![restored], false)
            .await
            .unwrap();
        h.cmd(Command::Pause { id: paused }).await;
        let view = h.get(p1).await.unwrap();
        assert_eq!(view.state, TaskState::Queued);
        assert_eq!(view.bytes_per_sec, 0);

        // The public list remains in creation order regardless of dispatch priority.
        assert_eq!(
            h.list().await.iter().map(|t| t.id).collect::<Vec<_>>(),
            [
                running.as_slice(),
                &[normal, p1, p2, p3, p4, restored, paused]
            ]
            .concat()
        );

        for (i, expected) in [p1, p2, p3, normal, p4, restored].into_iter().enumerate() {
            let count = usize::from(max) + i;
            let jobs = wait_jobs(&h, count).await;
            h.cmd(Command::Pause { id: jobs[i] }).await;
            let jobs = wait_jobs(&h, count + 1).await;
            assert_eq!(jobs.len(), count + 1);
            assert_eq!(jobs[count], expected);
            assert_eq!(&jobs[..initial.len()], initial.as_slice());
        }
        assert_eq!(h.get(paused).await.unwrap().state, TaskState::Paused);
        h.manager.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn lowering_capacity_does_not_start_priority_until_below_the_limit() {
    let h = fixture(3).await;
    let a = add(&h, 1).await;
    let b = add(&h, 2).await;
    let c = add(&h, 3).await;
    wait_jobs(&h, 3).await;
    add(&h, 4).await;
    let priority = add(&h, 5).await;
    h.manager
        .set_queue_priority(vec![priority], true)
        .await
        .unwrap();
    let view = h.get(priority).await.unwrap();
    assert_eq!(view.state, TaskState::Queued);
    let mut settings = h.store.load_settings().unwrap();
    settings.max_active = 1;
    h.set_settings(settings).await;

    for id in [a, b] {
        h.cmd(Command::Pause { id }).await;
        wait_until(|| h.http().cancelled().contains(&id)).await;
        assert_eq!(h.http().jobs().len(), 3);
    }
    h.cmd(Command::Pause { id: c }).await;
    assert_eq!(wait_jobs(&h, 4).await[3], priority);
    h.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn manual_pause_and_tuning_win_and_restart_preserves_priority() {
    let h = fixture(1).await;
    let active = add(&h, 1).await;
    wait_jobs(&h, 1).await;
    let oldest = add(&h, 2).await;
    let priority = add(&h, 3).await;
    let paused = add(&h, 4).await;
    h.manager
        .set_queue_priority(vec![paused, priority], true)
        .await
        .unwrap();
    h.cmd(Command::Pause { id: paused }).await;
    assert_eq!(
        h.manager
            .set_queue_priority(vec![paused, active], true)
            .await
            .unwrap(),
        0
    );
    h.cmd(Command::Tune {
        id: paused,
        speed_limit: Some(2048),
        connections: Some(2),
    })
    .await;
    h.manager.shutdown().await;

    let restarted = start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    wait_view(&restarted.manager, oldest, |v| v.state == TaskState::Done).await;
    wait_view(&restarted.manager, priority, |v| v.state == TaskState::Done).await;
    let jobs = restarted.pairs.lock().unwrap()[0].http.jobs();
    assert_eq!(
        jobs.iter().map(|job| job.id).collect::<Vec<_>>(),
        [priority, active, oldest]
    );
    let view = common::get_from(&restarted.manager, paused).await.unwrap();
    assert_eq!(view.state, TaskState::Paused);
    assert_eq!(view.speed_limit, 2048);
    assert_eq!(view.connections, 2);
    restarted.manager.shutdown().await;
}

#[test]
fn deterministic_mixed_load_records_waits_at_capacity_one_and_three() {
    use sluice_manager::priority::{QueueIntent, QueuePriority, QueueSchedule};

    // All jobs arrive at tick zero. Each occupies one slot for its full duration.
    let jobs = [
        (false, 7),
        (false, 5),
        (true, 2),
        (true, 3),
        (true, 1),
        (true, 4),
        (true, 2),
        (true, 3),
        (false, 6),
        (true, 1),
    ];
    let intent = |index: usize| QueueIntent {
        task: TaskId(index as u64 + 1),
        priority: if jobs[index].0 {
            QueuePriority::Priority
        } else {
            QueuePriority::Normal
        },
        sequence: (0, index as u64),
        temporary_yield: None,
    };
    for (capacity, expected, expected_max_normal) in [
        (
            1,
            [
                (3, 0),
                (4, 2),
                (5, 5),
                (1, 6),
                (6, 13),
                (7, 17),
                (8, 19),
                (2, 22),
                (10, 27),
                (9, 28),
            ],
            28,
        ),
        (
            3,
            [
                (3, 0),
                (4, 0),
                (5, 0),
                (1, 1),
                (6, 2),
                (7, 3),
                (8, 5),
                (2, 6),
                (10, 8),
                (9, 8),
            ],
            8,
        ),
    ] {
        let mut queue: Vec<_> = (0..jobs.len()).rev().map(intent).collect();
        let mut schedule = QueueSchedule::default();
        let mut active = Vec::new();
        let mut starts = Vec::new();
        for tick in 0..40 {
            active.retain(|finish| *finish > tick);
            while let Some(id) =
                schedule.admit(active.len(), capacity, false, queue.iter().copied())
            {
                starts.push((id.0, tick));
                queue.retain(|job| job.task != id);
                active.push(tick + jobs[(id.0 - 1) as usize].1);
                assert!(active.len() <= capacity);
            }
        }
        assert_eq!(starts, expected);
        let max_normal = starts
            .iter()
            .filter(|(id, _)| !jobs[(*id - 1) as usize].0)
            .map(|(_, wait)| *wait)
            .max()
            .unwrap();
        assert_eq!(max_normal, expected_max_normal);
        println!("capacity={capacity}, (task, wait ticks)={starts:?}, max_normal={max_normal}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_canceling_run_still_owns_its_slot_after_resume() {
    let h = fixture(1).await;
    h.http().set_run(RunScript::Hang);
    let active = add(&h, 1).await;
    wait_jobs(&h, 1).await;
    h.cmd(Command::Pause { id: active }).await;
    h.cmd(Command::Resume { id: active }).await;
    let waiting = add(&h, 2).await;
    assert_eq!(h.get(active).await.unwrap().state, TaskState::Queued);
    assert_eq!(
        h.manager
            .set_queue_priority(vec![active, waiting, waiting, TaskId(0)], true)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        h.manager
            .set_queue_priority(vec![active, waiting], true)
            .await
            .unwrap(),
        0
    );
    assert_eq!(h.get(waiting).await.unwrap().state, TaskState::Queued);
    assert_eq!(h.http().jobs().len(), 1);
    h.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_paused_waiter_resumes_with_a_fresh_priority_burst() {
    let h = fixture(1).await;
    let blocker = add(&h, 1).await;
    wait_jobs(&h, 1).await;
    let normal = add(&h, 2).await;
    let mut priorities = Vec::new();
    for index in 3..=6 {
        priorities.push(add(&h, index).await);
    }
    h.manager
        .set_queue_priority(priorities.clone(), true)
        .await
        .unwrap();
    h.cmd(Command::Pause { id: blocker }).await;
    assert_eq!(wait_jobs(&h, 2).await[1], priorities[0]);

    // No slot opens between these two messages. The brief ineligibility
    // must count even when admission never observed an empty normal tier.
    h.cmd(Command::Pause { id: normal }).await;
    h.cmd(Command::Resume { id: normal }).await;
    for (index, pair) in priorities.windows(2).enumerate() {
        h.cmd(Command::Pause { id: pair[0] }).await;
        assert_eq!(wait_jobs(&h, index + 3).await[index + 2], pair[1]);
    }
    h.cmd(Command::Pause { id: priorities[3] }).await;
    assert_eq!(wait_jobs(&h, 6).await[5], normal);
    h.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn prioritizing_as_a_slot_is_released_never_launches_twice() {
    for request_first in [false, true] {
        let h = fixture(1).await;
        let active = add(&h, 1).await;
        wait_jobs(&h, 1).await;
        let normal = add(&h, 2).await;
        let preferred = add(&h, 3).await;
        let prioritize = h
            .manager
            .set_queue_priority(vec![preferred, preferred], true);
        let release = h.cmd(Command::Pause { id: active });
        let (result, _) = if request_first {
            tokio::join!(prioritize, release)
        } else {
            let (released, changed) = tokio::join!(release, prioritize);
            (changed, released)
        };
        assert!(result.unwrap() <= 1);
        let started = wait_jobs(&h, 2).await;
        assert_eq!(started.len(), 2);
        assert!(started[1] == normal || started[1] == preferred);
        h.cmd(Command::Pause { id: started[1] }).await;
        let jobs = wait_jobs(&h, 3).await;
        assert_eq!(jobs.len(), 3);
        assert_ne!(jobs[1], jobs[2]);
        h.manager.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn priority_snapshot_only_includes_actionable_queued_tasks() {
    use sluice_manager::priority::QueuePriority::{Normal, Priority};

    let h = fixture(1).await;
    let active = add(&h, 1).await;
    wait_jobs(&h, 1).await;
    let normal = add(&h, 2).await;
    let preferred = add(&h, 3).await;
    let paused = add(&h, 4).await;
    h.manager
        .set_queue_priority(vec![preferred, paused], true)
        .await
        .unwrap();
    h.cmd(Command::Pause { id: paused }).await;
    assert_eq!(
        h.manager.queue_priorities().await.unwrap(),
        [(normal, Normal), (preferred, Priority)]
    );
    h.cmd(Command::Pause { id: active }).await;
    assert_eq!(wait_jobs(&h, 2).await[1], preferred);
    assert_eq!(
        h.manager.queue_priorities().await.unwrap(),
        [(normal, Normal)]
    );
    h.cmd(Command::Resume { id: paused }).await;
    assert_eq!(
        h.manager.queue_priorities().await.unwrap(),
        [(normal, Normal), (paused, Normal)]
    );
    h.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn queued_priority_survives_restart_without_reviving_pause() {
    let h = fixture(1).await;
    let active = add(&h, 1).await;
    wait_jobs(&h, 1).await;
    let normal = add(&h, 2).await;
    let priority = add(&h, 3).await;
    let paused = add(&h, 4).await;
    h.manager
        .set_queue_priority(vec![priority, paused], true)
        .await
        .unwrap();
    h.cmd(Command::Pause { id: paused }).await;
    h.manager.shutdown().await;

    let restarted = start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    wait_view(&restarted.manager, normal, |v| v.state == TaskState::Done).await;
    wait_view(&restarted.manager, priority, |v| v.state == TaskState::Done).await;
    assert_eq!(
        restarted.pairs.lock().unwrap()[0]
            .http
            .jobs()
            .iter()
            .map(|job| job.id)
            .collect::<Vec<_>>(),
        [priority, active, normal]
    );
    assert_eq!(
        common::get_from(&restarted.manager, paused)
            .await
            .unwrap()
            .state,
        TaskState::Paused
    );
    restarted.manager.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn removing_prioritized_task_leaves_no_priority_record() {
    let h = fixture(1).await;
    add(&h, 1).await;
    wait_jobs(&h, 1).await;
    let id = add(&h, 2).await;
    h.manager.set_queue_priority(vec![id], true).await.unwrap();
    assert!(h.store.queue_priority(id));
    let reply = h
        .cmd(Command::Remove {
            id,
            delete_file: false,
        })
        .await;
    assert!(matches!(reply, sluice_core::protocol::Reply::Ok));
    assert!(!h.store.queue_priority(id));
    h.manager.shutdown().await;
    let restarted = start_on(h.home.path(), &h.store.load_settings().unwrap()).await;
    assert!(common::get_from(&restarted.manager, id).await.is_err());
    restarted.manager.shutdown().await;
}
