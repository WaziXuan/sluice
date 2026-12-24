//! Made-up task list for `--play` / `--shot`: lets the window be pictured without a
//! daemon or anyone's real files. Times are fixed, so screenshots are reproducible.

use std::path::PathBuf;

use sluice_core::protocol::{Command, Reply, UpdateOffer, UpdateStatus};
use sluice_core::{
    Error, ErrorKind, PieceView, PluginSetting, PluginView, ProbeInfo, RequestSpec, Resolved,
    ResolvedFile, Settings, TaskId, TaskKind, TaskState, TaskView, Variant,
};

pub fn demo_settings(dir: &str) -> Settings {
    Settings {
        download_dir: PathBuf::from(dir),
        connections: 16,
        max_active: 3,
        speed_limit: 0,
        capture: sluice_core::CaptureMode::Ask,
        capture_min_bytes: 1024 * 1024,
        capture_skip_ext: vec!["exe".into(), "msi".into()],
        proxy: sluice_core::ProxySetting::None,
        proxy_fallback: true,
        remux_mp4: true,
        notify_done: true,
        language: String::new(),
        ..Settings::default()
    }
}

pub fn demo_update(offer: bool) -> UpdateStatus {
    let notes = |text: &str| text.to_string();
    UpdateStatus {
        version: "0.1.0".into(),
        offer: offer.then(|| UpdateOffer {
            version: "0.2.0".into(),
            notes_zh: notes("- 可以定时开始下载\n- 修正了大文件续传后进度显示不准的问题"),
            notes_en: notes(
                "- Downloads can start at a set time\n- Progress is right again after a large file resumes",
            ),
        }),
        checked: Some(1_797_750_000),
        can_install: true,
        ..Default::default()
    }
}

/// What the service would answer about plugins.
pub fn demo_answer(command: &Command) -> Reply {
    let sites = ["share.example.test", "api.example.test"].map(String::from);
    let setting = |name: &str, title: &str, kind: &str, secret| PluginSetting {
        name: name.into(),
        title: title.into(),
        description: String::new(),
        kind: kind.into(),
        value: if kind == "boolean" {
            true.into()
        } else {
            serde_json::Value::Null
        },
        secret,
        filled: secret,
        options: vec![],
    };
    let plugin = PluginView {
        id: "example@share-links".into(),
        title: "Share Links".into(),
        author: "example".into(),
        description: "Finds the files behind links of share.example.test".into(),
        version: "1.2.0".into(),
        source: "https://github.com/example/share-links".into(),
        digest: "demo".into(),
        enabled: true,
        links: vec!["*://share.example.test/s/*".into()],
        sites: sites.to_vec(),
        own_sites: sites[..1].to_vec(),
        installed: None,
        missing: vec!["onStart".into()],
        settings: vec![
            setting("cookie", "Cookie", "string", true),
            setting("folders", "Keep folders", "boolean", false),
        ],
    };
    let file = |n: u64| ResolvedFile {
        name: format!("lecture-{n:02}.mp4"),
        path: if n > 4 { "extra".into() } else { String::new() },
        size: Some(n * 37_000_000),
        request: RequestSpec::new(format!("https://share.example.test/f/{n}")),
    };
    match command {
        Command::Resolve { url } if url.contains("/ask") => Reply::NeedsSites {
            id: plugin.id,
            plugin: plugin.title,
            sites: sites[1..].to_vec(),
        },
        Command::Resolve { url } => Reply::Resolved {
            found: url.contains("/s/").then(|| Resolved {
                plugin: plugin.title,
                name: "lectures".into(),
                files: (1..=8).map(file).collect(),
            }),
        },
        Command::Plugins => Reply::Plugins {
            plugins: vec![plugin],
        },
        Command::InspectPlugin { source } => Reply::Plugin {
            plugin: Box::new(PluginView {
                source: source.clone(),
                ..plugin
            }),
        },
        _ => Reply::Plugin {
            plugin: Box::new(plugin),
        },
    }
}

fn http(id: u64, name: &str, dir: &str, state: TaskState, total: u64, done: u64) -> TaskView {
    TaskView {
        id: TaskId(id),
        kind: TaskKind::Http,
        url: format!("https://downloads.example.test/files/{name}"),
        dir: PathBuf::from(dir),
        file_name: name.to_string(),
        state,
        total: Some(total),
        done: done.min(total),
        pieces_done: None,
        bytes_per_sec: 0,
        eta_secs: None,
        connections: 16,
        speed_limit: 0,
        resumable: true,
        pieces: Vec::new(),
        variants: Vec::new(),
        created_unix: 1_780_000_000 + id * 60,
        finished_unix: None,
        retry: None,
    }
}

/// Eight pieces with staggered progress: the usual picture of a 16-connection part file.
pub fn demo_pieces(done_bytes: u64, total: u64) -> Vec<PieceView> {
    let n = 8u64;
    let each = total / n;
    (0..n)
        .map(|i| {
            let start = i * each;
            let end = if i + 1 == n { total } else { start + each };
            let len = end - start;
            let done = done_bytes.saturating_sub(start).min(len);
            PieceView {
                start,
                end,
                done,
                active: done > 0 && done < len,
            }
        })
        .collect()
}

/// Tasks for the picture: a mix of running, paused, waiting, finished and failed.
pub fn demo_tasks(dir: &str) -> Vec<TaskView> {
    let mb = 1024 * 1024;
    let mut tasks = Vec::new();

    // running: large ISO, 16 connections
    let mut t = http(
        1001,
        "ubuntu-24.04.3-desktop-amd64.iso",
        dir,
        TaskState::Running,
        5_300 * mb,
        3_140 * mb,
    );
    t.bytes_per_sec = 7_400_000;
    t.eta_secs = Some(290);
    t.pieces = demo_pieces(t.done, t.total.unwrap_or(0));
    tasks.push(t);

    // running HLS with pieces_done
    let mut t = http(
        1002,
        "lecture-07-optimization.mp4",
        dir,
        TaskState::Running,
        0,
        48 * mb,
    );
    t.kind = TaskKind::Hls;
    t.total = None;
    t.resumable = false;
    t.connections = 1;
    t.bytes_per_sec = 1_250_000;
    t.eta_secs = Some(95);
    t.pieces_done = Some((42, 94));
    t.url = "https://video.example.test/course/lecture-07/master.m3u8".into();
    t.variants = demo_variants();
    tasks.push(t);

    // merging HLS
    let mut t = http(
        1003,
        "documentary-short.mp4",
        dir,
        TaskState::Merging,
        320 * mb,
        320 * mb,
    );
    t.kind = TaskKind::Hls;
    t.total = None;
    t.pieces_done = Some((120, 120));
    t.url = "https://video.example.test/stream/master.m3u8".into();
    tasks.push(t);

    // queued
    let t = http(
        1004,
        "dataset-2026-q4.tar.zst",
        dir,
        TaskState::Queued,
        2_100 * mb,
        0,
    );
    tasks.push(t);

    // paused
    let mut t = http(
        1005,
        "photos-backup.zip",
        dir,
        TaskState::Paused,
        880 * mb,
        410 * mb,
    );
    t.pieces = demo_pieces(t.done, t.total.unwrap_or(0));
    tasks.push(t);

    // done
    let mut t = http(
        1006,
        "rust-1.94.1-x86_64-pc-windows-msvc.msi",
        dir,
        TaskState::Done,
        212 * mb,
        212 * mb,
    );
    t.finished_unix = Some(1_780_020_000);
    tasks.push(t);

    let mut t = http(
        1007,
        "annual-report-2025.pdf",
        dir,
        TaskState::Done,
        14 * mb,
        14 * mb,
    );
    t.finished_unix = Some(1_780_010_000);
    tasks.push(t);

    // failed: link expired
    let mut t = http(
        1008,
        "summer-recording-1080p.mp4",
        dir,
        TaskState::Failed {
            error: Error::new(ErrorKind::LinkExpired, "the signed link expired"),
        },
        1_200 * mb,
        730 * mb,
    );
    t.url = "https://cdn.example.test/recordings/summer-1080p.mp4".into();
    t.pieces = demo_pieces(t.done, t.total.unwrap_or(0));
    tasks.push(t);

    // failed: network
    let mut t = http(
        1009,
        "model-weights-8b.safetensors",
        dir,
        TaskState::Failed {
            error: Error::new(ErrorKind::Timeout, "timed out"),
        },
        4_000 * mb,
        512 * mb,
    );
    t.url = "https://models.example.test/weights/8b.safetensors".into();
    tasks.push(t);

    // waiting for confirmation (captured from the browser)
    let mut t = http(
        1010,
        "invoice-2026-12.pdf",
        dir,
        TaskState::AwaitingConfirm,
        420 * 1024,
        0,
    );
    t.url = "https://billing.example.test/invoices/2026-12.pdf".into();
    tasks.push(t);

    // failed: no longer on the server, and the proxy is off
    let gone = Error::new(ErrorKind::NotFound, "x").with_status(404);
    let proxy = Error::new(ErrorKind::Network, "无法连接代理：请确认代理程序已启动");
    for (id, name, error) in [
        (1011, "nightly-build-0412.zip", gone),
        (1012, "field-recordings.flac", proxy),
    ] {
        let state = TaskState::Failed { error };
        tasks.push(http(id, name, dir, state, 640 * mb, 0));
    }

    // waits for the network and goes on by itself
    let mut t = http(
        1013,
        "city-map-tiles.tar",
        dir,
        TaskState::Queued,
        960 * mb,
        380 * mb,
    );
    t.retry = Some(sluice_core::WaitingRetry {
        error: Error::new(ErrorKind::HttpStatus, "x").with_status(503),
        at_unix: crate::win::now_unix() + 15,
    });
    t.pieces = demo_pieces(t.done, t.total.unwrap_or(0));
    tasks.push(t);

    tasks
}

/// A captured task waiting for confirmation, as the confirm window shows it.
/// A name and a folder that fit nowhere, for the small windows.
const LONG_NAME: &str =
    "2026 秋季学期 计算机网络 第 08 讲 传输层与拥塞控制 lecture-08-transport-layer-final.mp4";
const LONG_DIR: &str =
    r"D:\资料\2026 秋季学期\Computer Networks and Distributed Systems\第 08 讲\录像";

/// 1: a video with qualities; 2: long names; 3: one file of a known size.
pub fn demo_confirm_task(id: TaskId, dir: &str) -> TaskView {
    let mut t = http(
        id.0,
        "lecture-08-networking.mp4",
        dir,
        TaskState::AwaitingConfirm,
        0,
        0,
    );
    if id.0 == 3 {
        (t.file_name, t.total) = ("ubuntu-26.04-desktop-amd64.iso".into(), Some(6_114_656_256));
        return t;
    }
    t.kind = TaskKind::Hls;
    t.total = None;
    t.resumable = false;
    t.connections = 16;
    t.url = "https://video.example.test/course/lecture-08/master.m3u8".into();
    t.variants = demo_variants();
    if id.0 == 2 {
        (t.file_name, t.dir) = (LONG_NAME.into(), LONG_DIR.into());
    }
    t
}

/// 1: running; 2: long names and numbers; 3: failed; 4: paused; 5: waits for the network;
/// 6: needs a new link; 7: just finished; 8: protected; 9: the least that is known.
pub fn demo_progress_task(id: TaskId, dir: &str) -> TaskView {
    let task = demo_tasks(dir).into_iter().find(|t| t.pieces.len() > 1);
    let mut task = task.expect("the list has one in pieces");
    task.id = id;
    let failed = |kind, status: Option<u16>, message: &str| {
        let mut error = Error::new(kind, message);
        error.status = status;
        TaskState::Failed { error }
    };
    if (3..9).contains(&id.0) {
        (task.bytes_per_sec, task.eta_secs) = (0, None);
    }
    match id.0 {
        2 => {
            (task.file_name, task.dir) = (LONG_NAME.into(), LONG_DIR.into());
            (task.bytes_per_sec, task.eta_secs) = (1_047_527_424, Some(12 * 3600 + 59 * 60));
        }
        3 => task.state = failed(ErrorKind::Network, None, ""),
        4 => task.state = TaskState::Paused,
        5 => {
            task.state = TaskState::Queued;
            task.retry = Some(sluice_core::WaitingRetry {
                at_unix: crate::win::now_unix() + 15,
                error: Error::new(ErrorKind::Network, ""),
            });
        }
        6 => task.state = failed(ErrorKind::LinkExpired, Some(403), "无法下载：HTTP 403"),
        7 => return demo_done_task(id, dir),
        8 => task.state = failed(ErrorKind::Protected, None, ""),
        9 => {
            task.state = TaskState::Probing;
            (task.total, task.done, task.eta_secs) = (None, 0, None);
            (task.bytes_per_sec, task.pieces) = (0, Vec::new());
        }
        _ => {}
    }
    task
}

/// 2: long names.
pub fn demo_done_task(id: TaskId, dir: &str) -> TaskView {
    let mut t = http(
        id.0,
        "annual-report-2025.pdf",
        dir,
        TaskState::Done,
        14 << 20,
        14 << 20,
    );
    t.finished_unix = Some(1_780_010_000);
    if id.0 == 2 {
        (t.file_name, t.dir) = (LONG_NAME.into(), LONG_DIR.into());
    }
    t
}

pub fn demo_variants() -> Vec<Variant> {
    vec![
        Variant {
            id: "v1".into(),
            bandwidth: 6_200_000,
            resolution: Some((1920, 1080)),
            codecs: None,
        },
        Variant {
            id: "v2".into(),
            bandwidth: 2_800_000,
            resolution: Some((1280, 720)),
            codecs: None,
        },
        Variant {
            id: "v3".into(),
            bandwidth: 900_000,
            resolution: Some((854, 480)),
            codecs: None,
        },
    ]
}

pub fn demo_probe(name: &str) -> ProbeInfo {
    ProbeInfo {
        kind: TaskKind::Hls,
        file_name: name.to_string(),
        total: None,
        resumable: false,
        content_type: Some("application/vnd.apple.mpegurl".into()),
        etag: None,
        last_modified: None,
        variants: demo_variants(),
    }
}

/// A long list for the virtual-scrolling picture: 1000 rows, mostly finished.
pub fn demo_many(dir: &str) -> Vec<TaskView> {
    let mb = 1024 * 1024;
    (1..=1000u64)
        .map(|i| {
            let total = (1 + i % 97) * mb;
            let partial = i % 11 == 0 || i % 37 == 0;
            let done = if partial { total / 3 } else { total };
            let state = if i % 11 == 0 {
                TaskState::Running
            } else if i % 37 == 0 {
                TaskState::Failed {
                    error: Error::new(ErrorKind::Network, "network"),
                }
            } else {
                TaskState::Done
            };
            let mut t = http(
                2000 + i,
                &format!("archive-{i:04}.bin"),
                dir,
                state,
                total,
                done,
            );
            if i % 11 == 0 {
                t.bytes_per_sec = if i.is_multiple_of(3) { 2_000_000 } else { 0 };
                t.eta_secs = (t.bytes_per_sec > 0).then_some(40);
            }
            t
        })
        .collect()
}
