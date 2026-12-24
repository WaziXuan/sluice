//! Behaviour of task storage: round trip, secrets at rest, damaged files, versions, ids, concurrency.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use serde_json::json;
use sluice_core::{
    CheckpointSink, ErrorKind, ProbeInfo, RequestSpec, Settings, TaskId, TaskKind, TaskRecord,
    TaskState, TaskView, Wish,
};
use sluice_store::Store;
use tempfile::TempDir;

const COOKIE: &str = "session=COOKIESECRET42";
const AUTH: &str = "Bearer AUTHSECRET42";
const QUERY: &str = "sig=QUERYSECRET42";

fn sample_record(id: u64) -> TaskRecord {
    let url = format!("https://example.test/file-{id}.bin?{QUERY}&expires=99#frag");
    let request = RequestSpec {
        sound: None,
        url: url.clone(),
        post: None,
        headers: vec![
            ("Cookie".to_string(), COOKIE.to_string()),
            ("Authorization".to_string(), AUTH.to_string()),
            (
                "Referer".to_string(),
                "https://example.test/page".to_string(),
            ),
        ],
    };
    TaskRecord {
        view: TaskView {
            id: TaskId(id),
            kind: TaskKind::Http,
            url,
            dir: PathBuf::from("C:/downloads"),
            file_name: format!("file-{id}.bin"),
            state: TaskState::Queued,
            total: Some(1000),
            done: 10,
            pieces_done: None,
            bytes_per_sec: 0,
            eta_secs: None,
            connections: 8,
            speed_limit: 0,
            resumable: true,
            pieces: Vec::new(),
            variants: Vec::new(),
            created_unix: 1_700_000_000,
            finished_unix: None,
            retry: None,
        },
        request,
        probe: Some(ProbeInfo {
            kind: TaskKind::Http,
            file_name: format!("file-{id}.bin"),
            total: Some(1000),
            resumable: true,
            content_type: Some("application/octet-stream".to_string()),
            etag: Some("\"abc\"".to_string()),
            last_modified: None,
            variants: Vec::new(),
        }),
        variant: Some("v1".to_string()),
        checkpoint: Some(json!({"offset": 10})),
        wish: Wish {
            auto_kind: true,
            auto_dir: true,
            name: Some("My film".to_string()),
            name_is_title: true,
        },
    }
}

#[test]
fn a_task_file_without_a_wish_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.save_task(&sample_record(1)).unwrap();
    assert_eq!(store.load_tasks().unwrap()[0].wish, sample_record(1).wish);
    let path = task_file(dir.path(), 1);
    let mut file: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for wish in [None, Some(json!("damaged"))] {
        let fields = file.as_object_mut().unwrap();
        match wish {
            Some(value) => fields.insert("wish".to_string(), value),
            None => fields.remove("wish"),
        };
        fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let loaded = store.load_tasks().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].wish, Wish::default());
        assert_eq!(loaded[0].view.file_name, "file-1.bin");
    }
}

fn task_file(dir: &Path, id: u64) -> PathBuf {
    dir.join("tasks").join(format!("{id}.json"))
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn store_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Store>();
}

#[test]
fn open_creates_layout() {
    let dir = TempDir::new().unwrap();
    let _store = Store::open(dir.path().to_path_buf()).unwrap();
    assert!(dir.path().join("tasks").is_dir());
    assert!(dir.path().join("logs").is_dir());
    assert!(dir.path().join("next-id").is_file());
}

#[test]
fn round_trip_all_fields() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let record = sample_record(1);
    store.save_task(&record).unwrap();

    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded, vec![record]);
}

#[test]
fn load_is_ordered_by_id() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    for id in [7u64, 2, 5] {
        store.save_task(&sample_record(id)).unwrap();
    }
    let ids: Vec<u64> = store
        .load_tasks()
        .unwrap()
        .iter()
        .map(|r| r.view.id.0)
        .collect();
    assert_eq!(ids, vec![2, 5, 7]);
}

#[test]
fn checkpoint_sink_updates_checkpoint_only() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let mut record = sample_record(3);
    record.checkpoint = Some(json!({"pieces": [1, 2]}));
    store.save_task(&record).unwrap();

    store.save(TaskId(3), json!({"pieces": [1, 2, 3]})).unwrap();

    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].checkpoint, Some(json!({"pieces": [1, 2, 3]})));
    let mut expected = record.clone();
    expected.checkpoint = Some(json!({"pieces": [1, 2, 3]}));
    assert_eq!(loaded[0], expected);
}

#[test]
fn save_task_without_checkpoint_keeps_stored_one() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let record = sample_record(4);
    store.save_task(&record).unwrap();

    let mut update = record.clone();
    update.view.done = 500;
    update.view.state = TaskState::Paused;
    update.checkpoint = None;
    store.save_task(&update).unwrap();

    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].view.done, 500);
    assert_eq!(loaded[0].view.state, TaskState::Paused);
    assert_eq!(loaded[0].checkpoint, record.checkpoint);
}

#[test]
fn checkpoint_for_missing_task_is_not_found() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let err = store.save(TaskId(99), json!({"n": 1})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
}

#[test]
fn secrets_never_appear_in_plaintext_files() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.save_task(&sample_record(1)).unwrap();
    store.save_settings(&Settings::default()).unwrap();

    let mut files = Vec::new();
    collect_files(dir.path(), &mut files);
    assert!(!files.is_empty());
    let needles = [
        "COOKIESECRET42",
        "AUTHSECRET42",
        "QUERYSECRET42",
        "session=",
        "Bearer ",
        "sig=",
        "Cookie",
        "Authorization",
        "expires=99",
    ];
    for path in &files {
        let bytes = fs::read(path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for needle in needles {
            assert!(
                !text.contains(needle),
                "{} contains plaintext secret {needle:?}",
                path.display()
            );
        }
    }

    // The task file only carries the URL up to the path.
    let stored: serde_json::Value =
        serde_json::from_slice(&fs::read(task_file(dir.path(), 1)).unwrap()).unwrap();
    assert_eq!(
        stored["view"]["url"],
        json!("https://example.test/file-1.bin")
    );
}

#[test]
fn damaged_task_files_are_moved_to_bad_not_deleted() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.save_task(&sample_record(1)).unwrap();

    // A file cut off halfway through writing.
    let good = fs::read(task_file(dir.path(), 1)).unwrap();
    let truncated = &good[..good.len() / 2];
    fs::write(task_file(dir.path(), 2), truncated).unwrap();
    let garbage = b"not json at all".to_vec();
    fs::write(task_file(dir.path(), 3), &garbage).unwrap();

    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded, vec![sample_record(1)]);

    assert!(!task_file(dir.path(), 2).exists());
    assert!(!task_file(dir.path(), 3).exists());
    let bad2 = dir.path().join("tasks").join("2.json.bad");
    let bad3 = dir.path().join("tasks").join("3.json.bad");
    assert_eq!(fs::read(&bad2).unwrap(), truncated);
    assert_eq!(fs::read(&bad3).unwrap(), garbage);
}

#[test]
fn bad_rename_does_not_overwrite_earlier_bad_files() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let tasks = dir.path().join("tasks");
    fs::write(tasks.join("2.json.bad"), b"old0").unwrap();
    fs::write(tasks.join("2.json.bad.1"), b"old1").unwrap();

    fs::write(task_file(dir.path(), 2), b"broken one").unwrap();
    assert!(store.load_tasks().unwrap().is_empty());
    assert_eq!(fs::read(tasks.join("2.json.bad")).unwrap(), b"old0");
    assert_eq!(fs::read(tasks.join("2.json.bad.1")).unwrap(), b"old1");
    assert_eq!(fs::read(tasks.join("2.json.bad.2")).unwrap(), b"broken one");

    fs::write(task_file(dir.path(), 2), b"broken two").unwrap();
    assert!(store.load_tasks().unwrap().is_empty());
    assert_eq!(fs::read(tasks.join("2.json.bad.2")).unwrap(), b"broken one");
    assert_eq!(fs::read(tasks.join("2.json.bad.3")).unwrap(), b"broken two");
}

#[test]
fn future_version_task_is_skipped_and_untouched() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.save_task(&sample_record(1)).unwrap();
    let future_bytes = br#"{"version":99,"view":{"whatever":true},"future_field":1}"#.to_vec();
    fs::write(task_file(dir.path(), 9), &future_bytes).unwrap();

    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded, vec![sample_record(1)]);
    assert_eq!(fs::read(task_file(dir.path(), 9)).unwrap(), future_bytes);
    assert!(!dir.path().join("tasks").join("9.json.bad").exists());

    // Saving over a newer-format task must be refused, not clobber it.
    let err = store.save_task(&sample_record(9)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Internal);
    assert_eq!(fs::read(task_file(dir.path(), 9)).unwrap(), future_bytes);
    let err = store.save(TaskId(9), json!({"n": 1})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Internal);
    assert_eq!(fs::read(task_file(dir.path(), 9)).unwrap(), future_bytes);
}

#[test]
fn decrypt_failure_falls_back_to_link_expired() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.save_task(&sample_record(1)).unwrap();
    store.save_task(&sample_record(2)).unwrap();

    // Task 1: valid hex, but not a DPAPI blob.
    let path1 = task_file(dir.path(), 1);
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&path1).unwrap()).unwrap();
    doc["request_enc"] = json!("deadbeef");
    let broken1 = serde_json::to_vec(&doc).unwrap();
    fs::write(&path1, &broken1).unwrap();

    // Task 2: not even hex.
    let path2 = task_file(dir.path(), 2);
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&path2).unwrap()).unwrap();
    doc["request_enc"] = json!("not-hex!!");
    let broken2 = serde_json::to_vec(&doc).unwrap();
    fs::write(&path2, &broken2).unwrap();

    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded.len(), 2);
    for (record, id, path, original) in [
        (&loaded[0], 1u64, &path1, &broken1),
        (&loaded[1], 2u64, &path2, &broken2),
    ] {
        assert_eq!(record.view.id, TaskId(id));
        match &record.view.state {
            TaskState::Failed { error } => assert_eq!(error.kind, ErrorKind::LinkExpired),
            other => panic!("expected Failed(LinkExpired), got {other:?}"),
        }
        assert_eq!(
            record.view.url,
            format!("https://example.test/file-{id}.bin")
        );
        assert_eq!(record.request.url, record.view.url);
        assert!(record.request.headers.is_empty());
        assert_eq!(record.checkpoint, Some(json!({"offset": 10})));
        // The task file stays where it is; nothing is quarantined or rewritten.
        assert_eq!(fs::read(path).unwrap(), **original);
    }
    assert!(!dir.path().join("tasks").join("1.json.bad").exists());
    assert!(!dir.path().join("tasks").join("2.json.bad").exists());
}

#[test]
fn concurrent_checkpoint_and_task_saves_do_not_lose_data() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open(dir.path().to_path_buf()).unwrap());
    let mut initial = sample_record(1);
    initial.checkpoint = Some(json!({"seed": true}));
    store.save_task(&initial).unwrap();

    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();

    // Task writer never carries a checkpoint: the stored one must survive.
    {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || -> Vec<String> {
            barrier.wait();
            let mut errors = Vec::new();
            for i in 0..25u64 {
                let mut record = sample_record(1);
                record.view.done = i;
                record.checkpoint = None;
                if let Err(e) = store.save_task(&record) {
                    errors.push(e.to_string());
                }
                std::thread::yield_now();
            }
            errors
        }));
    }

    // Two checkpoint writers race with the task writer.
    for t in 0..2u64 {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || -> Vec<String> {
            barrier.wait();
            let mut errors = Vec::new();
            for i in 0..25u64 {
                let data = json!({"thread": t, "n": i});
                if let Err(e) = store.save(TaskId(1), data) {
                    errors.push(e.to_string());
                }
                std::thread::yield_now();
            }
            errors
        }));
    }

    for handle in handles {
        let errors = handle.join().unwrap();
        assert!(errors.is_empty(), "save errors: {errors:?}");
    }

    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded.len(), 1);
    let record = &loaded[0];
    assert_eq!(record.view.done, 24, "task save was lost");
    let checkpoint = record
        .checkpoint
        .as_ref()
        .expect("checkpoint must survive task saves");
    assert!(
        checkpoint.get("thread").is_some() && checkpoint.get("n").is_some(),
        "checkpoint write was lost or replaced by stale data: {checkpoint}"
    );
    assert_eq!(record.request.url, sample_record(1).request.url);
}

#[test]
fn next_id_is_unique_across_threads_and_restart() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open(dir.path().to_path_buf()).unwrap());

    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut ids = Vec::new();
            for _ in 0..20 {
                ids.push(store.next_id().unwrap());
            }
            ids
        }));
    }
    let mut all = Vec::new();
    for handle in handles {
        all.extend(handle.join().unwrap());
    }
    let unique: HashSet<TaskId> = all.iter().copied().collect();
    assert_eq!(all.len(), 80);
    assert_eq!(unique.len(), 80, "next_id handed out a duplicate");
    assert_eq!(*all.iter().max().unwrap(), TaskId(80));

    drop(store);
    let reopened = Store::open(dir.path().to_path_buf()).unwrap();
    assert_eq!(reopened.next_id().unwrap(), TaskId(81));
}

#[test]
fn next_id_respects_existing_tasks_after_restart() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let first = store.next_id().unwrap();
    assert_eq!(first, TaskId(1));
    store.save_task(&sample_record(first.0)).unwrap();
    let second = store.next_id().unwrap();
    assert_eq!(second, TaskId(2));
    store.save_task(&sample_record(second.0)).unwrap();
    drop(store);

    // A task with a higher id appears (e.g. restored from elsewhere).
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let mut high = sample_record(10);
    high.checkpoint = None;
    store.save_task(&high).unwrap();
    drop(store);

    let store = Store::open(dir.path().to_path_buf()).unwrap();
    assert_eq!(store.next_id().unwrap(), TaskId(11));

    // Even if the counter file is lost or reset, existing tasks are respected.
    fs::write(dir.path().join("next-id"), b"3").unwrap();
    drop(store);
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    assert_eq!(store.next_id().unwrap(), TaskId(11));
    let counter = fs::read_to_string(dir.path().join("next-id")).unwrap();
    assert_eq!(counter.trim(), "12");
}

#[test]
fn concurrent_checkpoint_and_task_saves_on_different_tasks() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open(dir.path().to_path_buf()).unwrap());
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for t in 1..=4u64 {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || -> Vec<String> {
            let mut errors = Vec::new();
            let mut record = sample_record(t);
            record.checkpoint = Some(json!({"task": t}));
            if let Err(e) = store.save_task(&record) {
                errors.push(e.to_string());
            }
            barrier.wait();
            for i in 0..20u64 {
                let data = json!({"task": t, "n": i});
                if let Err(e) = store.save(TaskId(t), data) {
                    errors.push(e.to_string());
                }
                let mut updated = record.clone();
                updated.view.done = i;
                updated.checkpoint = None;
                if let Err(e) = store.save_task(&updated) {
                    errors.push(e.to_string());
                }
                std::thread::yield_now();
            }
            errors
        }));
    }
    for handle in handles {
        let errors = handle.join().unwrap();
        assert!(errors.is_empty(), "save errors: {errors:?}");
    }
    let loaded = store.load_tasks().unwrap();
    assert_eq!(loaded.len(), 4);
    for record in loaded {
        let id = record.view.id.0;
        assert_eq!(record.view.done, 19, "task {id} lost a task save");
        assert_eq!(
            record.checkpoint,
            Some(json!({"task": id, "n": 19})),
            "task {id} lost a checkpoint save"
        );
    }
}

#[test]
fn remove_task_deletes_its_file() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.save_task(&sample_record(1)).unwrap();
    store.save_task(&sample_record(2)).unwrap();

    store.remove_task(TaskId(1)).unwrap();
    assert!(!task_file(dir.path(), 1).exists());
    assert_eq!(store.load_tasks().unwrap(), vec![sample_record(2)]);

    // Removing an unknown task is not an error.
    store.remove_task(TaskId(1)).unwrap();
}

#[test]
fn queue_priority_documents_are_compatible_in_both_directions() {
    #[derive(serde::Deserialize, serde::Serialize, PartialEq, Debug)]
    struct LegacyTaskDoc {
        version: u64,
        view: TaskView,
        request_enc: String,
        probe: Option<ProbeInfo>,
        variant: Option<String>,
        checkpoint: Option<serde_json::Value>,
        wish: Wish,
    }

    let temp = TempDir::new().unwrap();
    let store = Store::open(temp.path().to_owned()).unwrap();
    let task = sample_record(1);
    let id = task.view.id;
    let path = temp.path().join("tasks/1.json");
    store.save_task(&task).unwrap();
    let legacy: LegacyTaskDoc = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(!store.queue_priority(id));

    store.save_task_with_priority(&task, Some(true)).unwrap();
    let bytes = fs::read(&path).unwrap();
    let new: LegacyTaskDoc = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(new.version, legacy.version);
    assert_eq!(new.view, legacy.view);
    assert_eq!(new.probe, legacy.probe);
    assert_eq!(new.variant, legacy.variant);
    assert_eq!(new.checkpoint, legacy.checkpoint);
    assert_eq!(new.wish, legacy.wish);
    assert!(
        sluice_store::unseal(&new.request_enc).unwrap()
            == sluice_store::unseal(&legacy.request_enc).unwrap()
    );
    store.save(id, json!({"offset": 10})).unwrap();
    assert!(store.queue_priority(id));

    let new: LegacyTaskDoc = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(&new).unwrap()).unwrap();
    let restored = store.load_tasks().unwrap().remove(0);
    assert_eq!(restored.view.id, id);
    assert_eq!(restored.checkpoint, Some(json!({"offset": 10})));
    assert!(!store.queue_priority(id));
}

#[test]
fn correlation_index_prunes_and_corruption_does_not_lose_tasks() {
    use sluice_store::{
        CORRELATION_TTL_MS, CorrelationDisposition, CorrelationRecord, MAX_STORED_CORRELATIONS,
    };
    let temp = TempDir::new().unwrap();
    let store = Store::open(temp.path().to_owned()).unwrap();
    let mut task = sample_record(1);
    task.view.state = TaskState::Done;
    store.save_task(&task).unwrap();
    for i in 0..=MAX_STORED_CORRELATIONS as u64 {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&i.to_le_bytes());
        store
            .put_correlation(CorrelationRecord {
                key,
                request: [2; 32],
                task: task.view.id,
                disposition: CorrelationDisposition::Accepted,
                created_ms: i,
            })
            .unwrap();
    }
    let rows = store.correlations(MAX_STORED_CORRELATIONS as u64).unwrap();
    assert_eq!(rows.len(), MAX_STORED_CORRELATIONS);
    assert!(rows.iter().all(|row| row.created_ms != 0));
    assert!(
        store
            .correlations(CORRELATION_TTL_MS + MAX_STORED_CORRELATIONS as u64)
            .unwrap()
            .is_empty()
    );

    fs::write(temp.path().join("correlations.json"), b"{").unwrap();
    assert!(store.correlations(0).unwrap().is_empty());
    assert_eq!(store.load_tasks().unwrap().len(), 1);
}

#[test]
fn malformed_and_oversized_indexes_leave_tasks_intact() {
    let temp = TempDir::new().unwrap();
    let store = Store::open(temp.path().to_owned()).unwrap();
    let task = sample_record(1);
    store.save_task(&task).unwrap();
    for name in [
        "correlations.json",
        "batch-ledger.json",
        "relink-sessions.json",
    ] {
        for bytes in [Vec::new(), b"{".to_vec(), b"invalid".to_vec()] {
            fs::write(temp.path().join(name), bytes).unwrap();
            assert!(store.correlations(100).unwrap().is_empty());
            assert!(store.batch_rows().unwrap().unwrap_or_default().is_empty());
            assert!(store.relink_sessions().unwrap().is_empty());
            assert_eq!(store.load_tasks().unwrap().len(), 1);
        }
        // Start with a valid nonempty index; trailing whitespace counts toward
        // the byte limit even though serde accepts it.
        let row = match name {
            "correlations.json" => serde_json::to_value(sluice_store::CorrelationRecord {
                key: [7; 32],
                request: [8; 32],
                task: task.view.id,
                disposition: sluice_store::CorrelationDisposition::Accepted,
                created_ms: 100,
            })
            .unwrap(),
            "batch-ledger.json" => serde_json::to_value(sluice_store::BatchRowRecord {
                batch: [9; 16],
                row: 1,
                outcome: sluice_store::BatchRowOutcome::Created(task.view.id),
            })
            .unwrap(),
            _ => serde_json::to_value(sluice_store::RelinkRecord {
                reference: [4; 32],
                task: task.view.id,
                identity: [9; 32],
                created_ms: 100,
                deadline_ms: 120,
                origin: None,
                tab: None,
                restart_lost: false,
            })
            .unwrap(),
        };
        let mut bytes = serde_json::to_vec(&json!({"version":1,"rows":[row]})).unwrap();
        bytes.resize(4 * 1024 * 1024 + 1, b' ');
        fs::write(temp.path().join(name), bytes).unwrap();
        assert!(store.correlations(100).unwrap().is_empty());
        assert!(store.batch_rows().unwrap().unwrap_or_default().is_empty());
        assert!(store.relink_sessions().unwrap().is_empty());
        assert_eq!(store.load_tasks().unwrap().len(), 1);
        if name == "batch-ledger.json" {
            assert!(store.batch_rows().unwrap().is_none());
        }
        fs::remove_file(temp.path().join(name)).unwrap();
    }
}

#[test]
fn correlation_prune_preserves_active_tasks_and_orders_ties() {
    use sluice_store::{
        CORRELATION_TTL_MS, CorrelationDisposition, CorrelationRecord, MAX_STORED_CORRELATIONS,
    };
    let temp = TempDir::new().unwrap();
    let store = Store::open(temp.path().to_owned()).unwrap();
    let mut active = sample_record(1);
    active.view.state = TaskState::Probing;
    let mut done = sample_record(2);
    done.view.state = TaskState::Done;
    store.save_task(&active).unwrap();
    store.save_task(&done).unwrap();
    let row = |number: usize, task: TaskId, created_ms| {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&(number as u64).to_be_bytes());
        CorrelationRecord {
            key,
            request: [0; 32],
            task,
            disposition: CorrelationDisposition::Accepted,
            created_ms,
        }
    };
    let now = CORRELATION_TTL_MS + 100;
    let protected = row(0, active.view.id, 1);
    let mut rows = vec![protected];
    rows.extend(
        (1..=MAX_STORED_CORRELATIONS)
            .rev()
            .map(|n| row(n, done.view.id, now)),
    );
    fs::write(
        temp.path().join("correlations.json"),
        serde_json::to_vec(&json!({"version":1,"rows":rows})).unwrap(),
    )
    .unwrap();
    let kept = store.correlations(now).unwrap();
    assert_eq!(kept.len(), MAX_STORED_CORRELATIONS);
    assert!(kept.contains(&protected));
    assert!(!kept.contains(&row(1, done.view.id, now)));
    assert!(kept.contains(&row(2, done.view.id, now)));
    store.prune_correlations(now, |_| true).unwrap();
    assert_eq!(kept, store.correlations(now).unwrap());
}

#[test]
fn clock_rollback_does_not_expire_a_correlation_early() {
    use sluice_store::{CORRELATION_TTL_MS, CorrelationDisposition, CorrelationRecord};
    let temp = TempDir::new().unwrap();
    let store = Store::open(temp.path().to_owned()).unwrap();
    let mut task = sample_record(1);
    task.view.state = TaskState::Done;
    store.save_task(&task).unwrap();
    let row = CorrelationRecord {
        key: [1; 32],
        request: [2; 32],
        task: task.view.id,
        disposition: CorrelationDisposition::Accepted,
        created_ms: 1000,
    };
    store.put_correlation(row).unwrap();
    store.prune_correlations(500, |_| true).unwrap();
    assert_eq!(store.correlations(500).unwrap(), [row]);
    assert!(
        store
            .correlations(1000 + CORRELATION_TTL_MS)
            .unwrap()
            .is_empty()
    );
    assert!(store.correlations(500).unwrap().is_empty());
}

#[test]
fn concurrent_store_instances_publish_complete_index_documents() {
    use sluice_store::{
        BatchRowOutcome, BatchRowRecord, CorrelationDisposition, CorrelationRecord, RelinkRecord,
    };
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let stores = [
        Store::open(root.to_owned()).unwrap(),
        Store::open(root.to_owned()).unwrap(),
    ];
    let read_doc = |name| {
        let bytes = fs::read(root.join(name)).unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(doc["version"], 1);
        assert!(doc["rows"].as_array().is_some_and(|rows| !rows.is_empty()));
    };
    let barrier = Barrier::new(3);
    std::thread::scope(|scope| {
        for (index, store) in stores.iter().enumerate() {
            let barrier = &barrier;
            scope.spawn(move || {
                let tag = index as u8 + 1;
                let task = TaskId(u64::from(tag));
                let write = || {
                    store
                        .put_correlation(CorrelationRecord {
                            key: [tag; 32],
                            request: [tag; 32],
                            task,
                            disposition: CorrelationDisposition::Accepted,
                            created_ms: 10,
                        })
                        .unwrap();
                    store
                        .put_batch_row(BatchRowRecord {
                            batch: [tag; 16],
                            row: 1,
                            outcome: BatchRowOutcome::Created(task),
                        })
                        .unwrap();
                    store
                        .save_relink_sessions(vec![RelinkRecord {
                            reference: [tag; 32],
                            task,
                            identity: [tag; 32],
                            created_ms: 10,
                            deadline_ms: 100,
                            origin: None,
                            tab: None,
                            restart_lost: false,
                        }])
                        .unwrap();
                };
                write();
                barrier.wait();
                for _ in 0..12 {
                    write();
                }
            });
        }
        barrier.wait();
        for _ in 0..64 {
            read_doc("correlations.json");
            read_doc("batch-ledger.json");
            read_doc("relink-sessions.json");
        }
    });
}

#[cfg(windows)]
fn hold(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let open = fs::OpenOptions::new().read(true).share_mode(0).open(path);
    open.expect("hold the file")
}

/// Another program holds one task file: the others load, and nothing happens to it.
#[cfg(windows)]
#[test]
fn a_task_file_that_cannot_be_read_does_not_stop_the_others() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    for id in 1..=3 {
        store.save_task(&sample_record(id)).unwrap();
    }
    drop(store);
    let held = hold(&task_file(dir.path(), 3));
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let ids: Vec<u64> = store
        .load_tasks()
        .unwrap()
        .iter()
        .map(|r| r.view.id.0)
        .collect();
    assert_eq!(ids, [1, 2]);
    assert_eq!(store.next_id().unwrap(), TaskId(4), "its id stays taken");
    drop(held);
    assert_eq!(store.load_tasks().unwrap().len(), 3);
}

#[cfg(windows)]
#[test]
fn a_task_file_held_for_a_moment_is_waited_for() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.save_task(&sample_record(1)).unwrap();
    let held = hold(&task_file(dir.path(), 1));
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(held);
    });
    assert_eq!(store.load_tasks().unwrap().len(), 1);
}

/// Nothing is written on a start that has nothing new, so a full drive does not matter.
#[test]
fn opening_again_does_not_write_the_counter() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    store.next_id().unwrap();
    let counter = dir.path().join("next-id");
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let file = fs::File::options().write(true).open(&counter).unwrap();
    file.set_modified(old).unwrap();
    drop(file);
    Store::open(dir.path().to_path_buf()).unwrap();
    assert_eq!(fs::metadata(&counter).unwrap().modified().unwrap(), old);
}
