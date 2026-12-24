//! Updates from end to end: a real service in a temporary program folder, a release on the
//! local test server, and a stand-in for the new version. No window, no tray, no network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use sluice_core::protocol::{
    Command as Ask, PROTOCOL_VERSION, Reply, UpdatePhase, UpdateProblem, UpdateStatus,
};
use sluice_core::{NewTask, ProxySetting, RequestSpec, Settings, TaskState};
use sluice_ipc::Client;
use sluice_testserver::{Route, TestServer, pattern};

const PROGRAMS: [&str; 4] = [
    "sluicectl.exe",
    "sluice-host.exe",
    "sluice-window.exe",
    "sluice.exe",
];
const OWN: &str = env!("CARGO_PKG_VERSION");
const NEW: &str = "9.9.9";
const LIST: &str = "/latest/download/latest.json";
const SIGNATURE: &str = "/download/v9.9.9/latest.json.sig";

fn public_key() -> String {
    use ring::signature::KeyPair;
    let key = key();
    let bytes = key.public_key().as_ref();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Pc {
    root: tempfile::TempDir,
    pipe: String,
    server: TestServer,
    child: Option<Child>,
}

/// Any 32 bytes are a key; this one is only for these tests.
fn key() -> ring::signature::Ed25519KeyPair {
    ring::signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).expect("key")
}

fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What each program of the new release consists of.
fn new_program(name: &str, kind: &str) -> Vec<u8> {
    if name != "sluice.exe" {
        return format!("new {name}").into_bytes();
    }
    let mut data = fs::read(env!("CARGO_BIN_EXE_fake-update")).expect("stand-in");
    data.extend_from_slice(format!("\nFAKE {NEW} {kind}").as_bytes());
    data
}

impl Pc {
    async fn new() -> Self {
        let root = tempfile::tempdir().expect("root");
        for dir in ["app", "home", "home/downloads"] {
            fs::create_dir_all(root.path().join(dir)).expect("dir");
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pc = Self {
            pipe: format!("sluice-update-{}-{nanos:x}", std::process::id()),
            server: TestServer::start().await,
            root,
            child: None,
        };
        for name in PROGRAMS {
            fs::write(pc.app().join(name), format!("old {name}")).expect("program");
        }
        fs::copy(env!("CARGO_BIN_EXE_sluice"), pc.app().join("sluice.exe")).expect("service");
        fs::write(pc.app().join("com.wazixuan.sluice.json"), "{}").expect("mark");
        pc
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }
    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }
    fn file(&self, name: &str) -> Vec<u8> {
        fs::read(self.app().join(name)).expect("read program")
    }
    fn asked_for(&self, path: &str) -> usize {
        self.server.seen().iter().filter(|s| s.path == path).count()
    }

    /// Publishes version 9.9.9 with the programs as they are.
    fn publish(&self, kind: &str) {
        self.publish_with(kind, |_, _| None);
    }

    /// `packed` gives the compressed file of a program and the size the list says.
    fn publish_with(&self, kind: &str, packed: impl Fn(&str, &[u8]) -> Option<(Vec<u8>, usize)>) {
        let mut files = Vec::new();
        for name in PROGRAMS {
            let data = new_program(name, kind);
            let mut file = serde_json::json!({
                "name": name, "size": data.len(), "sha256": sha256(&data),
            });
            if let Some((small, size)) = packed(name, &data) {
                file["packed"] = size.into();
                if !small.is_empty() {
                    let route = Route {
                        body: small.into(),
                        ..Route::default()
                    };
                    self.server
                        .set(&format!("/download/v{NEW}/{name}.gz"), route);
                }
            }
            files.push(file);
            let route = Route {
                body: data.into(),
                ..Route::default()
            };
            self.server.set(&format!("/download/v{NEW}/{name}"), route);
        }
        let list = serde_json::json!({
            "version": NEW, "notes": {"zh": "新", "en": "new"}, "files": files,
        });
        let list = list.to_string();
        let signature = key().sign(list.as_bytes()).as_ref().to_vec();
        for (path, body) in [(LIST, list.into_bytes()), (SIGNATURE, signature)] {
            let route = Route {
                body: body.into(),
                ..Route::default()
            };
            self.server.set(path, route);
        }
    }

    fn settings(&self, auto_update: bool) -> Settings {
        Settings {
            download_dir: self.home().join("downloads"),
            connections: 1,
            auto_update,
            ..Settings::default()
        }
    }

    fn save(&self, settings: &Settings) {
        let store = sluice_store::Store::open(self.home()).expect("store");
        store.save_settings(settings).expect("save");
    }

    fn start(&mut self) {
        let child = Command::new(self.app().join("sluice.exe"))
            .args(["--no-tray", "--no-window"])
            .env("SLUICE_HOME", self.home())
            .env("SLUICE_PIPE", &self.pipe)
            .env("SLUICE_UPDATE_URL", self.server.url("/"))
            .env("SLUICE_UPDATE_KEY", public_key())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start");
        self.child = Some(child);
    }

    fn log(&self) -> String {
        fs::read_to_string(self.home().join("logs/sluice.log")).unwrap_or_default()
    }

    async fn client(&self) -> Client {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            match Client::connect(&self.pipe).await {
                Ok(client) => return client,
                Err(_) if Instant::now() < until => pause().await,
                Err(e) => panic!("no service: {e:?}\n{}", self.log()),
            }
        }
    }

    async fn ask(&self, command: Ask) -> Reply {
        self.client().await.request(command).await.expect("answer")
    }

    async fn status(&self) -> UpdateStatus {
        match self.ask(Ask::UpdateStatus).await {
            Reply::Update { status } => status,
            other => panic!("{other:?}"),
        }
    }

    async fn status_when(&self, fits: impl Fn(&UpdateStatus) -> bool) -> UpdateStatus {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let status = self.status().await;
            if fits(&status) {
                return status;
            }
            assert!(Instant::now() < until, "{status:?}\n{}", self.log());
            pause().await;
        }
    }

    /// Waits until `version` answers on the pipe.
    async fn running(&self, version: &str) {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(client) = Client::connect(&self.pipe).await {
                let hello = Ask::Hello {
                    version: PROTOCOL_VERSION,
                };
                if let Ok(Reply::Hello { app_version, .. }) = client.request(hello).await
                    && app_version == version
                {
                    return;
                }
            }
            assert!(
                Instant::now() < until,
                "{version} does not run\n{}",
                self.log()
            );
            pause().await;
        }
    }

    /// Waits for the process this test has started, not for its successor.
    async fn first_ends(&mut self) {
        let mut child = self.child.take().expect("started");
        let until = Instant::now() + Duration::from_secs(30);
        while child.try_wait().expect("wait").is_none() {
            if Instant::now() > until {
                let _ = child.kill();
                panic!("the old version does not end\n{}", self.log());
            }
            pause().await;
        }
    }

    /// Ends whatever answers on the pipe, so no process outlives its test.
    async fn end(mut self) {
        if let Ok(client) = Client::connect(&self.pipe).await {
            let _ = client.request(Ask::Quit).await;
        }
        let until = Instant::now() + Duration::from_secs(10);
        while Client::connect(&self.pipe).await.is_ok() && Instant::now() < until {
            pause().await;
        }
        if self.child.is_some() {
            self.first_ends().await;
        }
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn pause() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

fn pack(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    out.write_all(data).unwrap();
    out.finish().unwrap()
}

fn leftovers(app: &Path) -> Vec<String> {
    fs::read_dir(app)
        .expect("read")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !PROGRAMS.contains(&n.as_str()) && n != "com.wazixuan.sluice.json")
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_start_looks_but_only_tells_when_updates_are_manual() {
    let mut pc = Pc::new().await;
    pc.publish("good");
    pc.save(&pc.settings(false));
    for start in 1..=2 {
        pc.start();
        let status = pc.status_when(|s| s.offer.is_some()).await;
        assert_eq!(pc.asked_for(LIST), start, "one look per start");
        let offer = status.offer.expect("offer");
        assert_eq!(
            (status.version.as_str(), offer.version.as_str()),
            (OWN, NEW)
        );
        assert_eq!(
            (offer.notes_zh.as_str(), offer.notes_en.as_str()),
            ("新", "new")
        );
        assert!(status.can_install && status.checked.is_some());
        assert!(matches!(pc.ask(Ask::Quit).await, Reply::Ok));
        pc.first_ends().await;
    }
    // Nothing but the list and its signature was fetched, and the window's own question
    // changes nothing.
    assert_eq!(pc.server.seen().len(), 4);
    assert_eq!(pc.asked_for(SIGNATURE), 2);
    assert_eq!(pc.file("sluicectl.exe"), b"old sluicectl.exe");
}

/// What an update from a version that did not know the extension leaves behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_extension_in_the_program_folder_follows_the_programs() {
    let manifest = |v: &str| format!(r#"{{"version":"{v}"}}"#);
    let list = |sum: &str, size: usize| {
        let mut files: Vec<_> = PROGRAMS
            .iter()
            .map(|n| serde_json::json!({"name": n, "size": 1, "sha256": sum}))
            .collect();
        files.push(serde_json::json!({"name": "extension.bundle", "size": size, "sha256": sum}));
        serde_json::json!({"version": OWN, "files": files}).to_string()
    };
    let new = manifest(OWN);
    let mut bundle = format!(
        r#"[{{"name":"manifest.json","size":{}}},{{"name":"lib/a.js","size":3}}]"#,
        new.len()
    );
    bundle.push('\n');
    bundle.push_str(&new);
    bundle.push_str("abc");
    let text = list(&sha256(bundle.as_bytes()), bundle.len());
    let good = key().sign(text.as_bytes()).as_ref().to_vec();

    for (signature, changes) in [(good, true), (vec![1; 64], false)] {
        let mut pc = Pc::new().await;
        for (name, body) in [
            ("latest.json", text.clone().into_bytes()),
            ("latest.json.sig", signature),
            ("extension.bundle", bundle.clone().into_bytes()),
        ] {
            let route = Route {
                body: body.into(),
                ..Route::default()
            };
            pc.server.set(&format!("/download/v{OWN}/{name}"), route);
        }
        let place = pc.app().join("extension");
        fs::create_dir(&place).expect("folder");
        fs::write(place.join("manifest.json"), manifest("0.0.1")).expect("manifest");
        pc.save(&pc.settings(false));
        pc.start();
        let until = Instant::now() + Duration::from_secs(20);
        let word = if changes { "was updated" } else { "NotSigned" };
        while !pc.log().contains(word) {
            assert!(Instant::now() < until, "{}", pc.log());
            pause().await;
        }
        let now = fs::read_to_string(place.join("manifest.json")).expect("manifest");
        assert_eq!(
            now,
            if changes {
                new.clone()
            } else {
                manifest("0.0.1")
            }
        );
        assert_eq!(place.join("lib/a.js").exists(), changes);
        assert_eq!(leftovers(&pc.app()), ["extension"]);
        pc.end().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recent_look_is_enough_unless_the_user_asks() {
    let mut pc = Pc::new().await;
    pc.save(&pc.settings(false));
    pc.start();
    // No release at all is an answer too.
    let status = pc.status_when(|s| s.checked.is_some()).await;
    assert_eq!((status.offer, status.problem), (None, None));
    pc.ask(Ask::CheckUpdate { force: false }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(pc.asked_for(LIST), 1);
    pc.publish("good");
    pc.ask(Ask::CheckUpdate { force: true }).await;
    pc.status_when(|s| s.offer.is_some()).await;
    assert_eq!(pc.asked_for(LIST), 2);
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_updates_replace_all_programs_and_start_the_new_version() {
    let mut pc = Pc::new().await;
    pc.publish("good");
    pc.save(&pc.settings(true));
    pc.start();
    pc.running(NEW).await;
    pc.first_ends().await;
    for name in PROGRAMS {
        assert!(pc.file(name) == new_program(name, "good"), "{name}");
    }
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compressed_programs_are_used_and_a_bad_one_does_no_harm() {
    // Short stand-ins do not get smaller, so the list says what makes them count.
    let asked = |pc: &Pc, name: &str| {
        let path = format!("/download/v{NEW}/{name}");
        (pc.asked_for(&format!("{path}.gz")), pc.asked_for(&path))
    };
    let mut pc = Pc::new().await;
    pc.publish_with("good", |name, data| match name {
        "sluice.exe" => {
            let small = pack(data);
            let size = small.len();
            Some((small, size))
        }
        // Not there, larger than the list says, and not a compressed file at all.
        "sluicectl.exe" => Some((Vec::new(), 5)),
        "sluice-host.exe" => Some((pack(data), 5)),
        _ => Some((b"junk!".to_vec(), 5)),
    });
    pc.save(&pc.settings(true));
    pc.start();
    pc.running(NEW).await;
    pc.first_ends().await;
    for name in PROGRAMS {
        assert!(pc.file(name) == new_program(name, "good"), "{name}");
        let direct = usize::from(name != "sluice.exe");
        assert_eq!(asked(&pc, name), (1, direct), "{name}");
    }
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_automatic_updates_on_installs_what_was_found() {
    let mut pc = Pc::new().await;
    pc.publish("good");
    pc.save(&pc.settings(false));
    pc.start();
    pc.status_when(|s| s.offer.is_some()).await;
    let settings = pc.settings(true);
    pc.ask(Ask::SetSettings {
        only: None,
        settings,
    })
    .await;
    pc.running(NEW).await;
    pc.first_ends().await;
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_updates_wait_for_downloads() {
    let mut pc = Pc::new().await;
    let body = pattern(600_000, 1);
    let slow = Route {
        body: body.clone(),
        bytes_per_sec: Some(200_000),
        ..Route::default()
    };
    pc.server.set("/slow.bin", slow);
    pc.save(&pc.settings(true));
    pc.start();
    pc.status_when(|s| s.checked.is_some()).await;
    let task = NewTask::new(RequestSpec::new(pc.server.url("/slow.bin")));
    assert!(matches!(
        pc.ask(Ask::Add { task }).await,
        Reply::Task { .. }
    ));
    pc.publish("good");
    pc.ask(Ask::CheckUpdate { force: true }).await;
    pc.status_when(|s| s.phase == UpdatePhase::Waiting).await;
    assert_eq!(pc.asked_for(&format!("/download/v{NEW}/sluice.exe")), 0);
    pc.running(NEW).await;
    pc.first_ends().await;
    let saved = fs::read(pc.home().join("downloads/slow.bin")).expect("finished first");
    assert!(saved == body);
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asking_for_it_does_not_wait_and_the_download_goes_on_afterwards() {
    let mut pc = Pc::new().await;
    let slow = Route {
        body: pattern(4_000_000, 2),
        bytes_per_sec: Some(200_000),
        ..Route::default()
    };
    pc.server.set("/slow.bin", slow);
    pc.publish("good");
    pc.save(&pc.settings(false));
    pc.start();
    pc.status_when(|s| s.offer.is_some()).await;
    let task = NewTask::new(RequestSpec::new(pc.server.url("/slow.bin")));
    let Reply::Task { task } = pc.ask(Ask::Add { task }).await else {
        panic!("not added");
    };
    assert!(matches!(
        pc.ask(Ask::InstallUpdate).await,
        Reply::Update { .. }
    ));
    pc.running(NEW).await;
    pc.first_ends().await;
    let record = pc.home().join(format!("tasks/{}.json", task.id));
    let record = fs::read_to_string(record).expect("task");
    assert!(record.contains("queued"), "not paused: {record}");
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_that_does_not_start_makes_way_for_the_old_one() {
    let mut pc = Pc::new().await;
    let service = pc.file("sluice.exe");
    pc.publish("dead");
    pc.save(&pc.settings(true));
    pc.start();
    pc.first_ends().await;
    pc.running(OWN).await;
    let status = pc.status_when(|s| s.offer.is_some()).await;
    assert_eq!(status.problem, Some(UpdateProblem::DidNotStart));
    assert!(pc.file("sluice.exe") == service);
    for name in &PROGRAMS[..3] {
        assert_eq!(pc.file(name), format!("old {name}").into_bytes());
    }
    // It is not tried again by itself.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(pc.asked_for(&format!("/download/v{NEW}/sluice.exe")), 1);
    assert_eq!(pc.status().await.version, OWN);
    assert!(!pc.app().join("update.json").exists());
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_file_changes_nothing() {
    let mut pc = Pc::new().await;
    pc.publish("good");
    let mut data = new_program("sluice-window.exe", "good");
    data[0] ^= 1;
    let route = Route {
        body: data.into(),
        ..Route::default()
    };
    let path = format!("/download/v{NEW}/sluice-window.exe");
    pc.server.set(&path, route);
    pc.save(&pc.settings(true));
    pc.start();
    let status = pc.status_when(|s| s.problem.is_some()).await;
    assert_eq!(status.problem, Some(UpdateProblem::BadFile));
    assert_eq!(status.phase, UpdatePhase::Idle);
    for name in &PROGRAMS[..3] {
        assert_eq!(pc.file(name), format!("old {name}").into_bytes());
    }
    assert_eq!(leftovers(&pc.app()), ["update"]);
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_release_of_somebody_else_is_not_even_offered() {
    let mut pc = Pc::new().await;
    pc.publish("good");
    // Everything fits together, as it would after a break-in, but the signature is of another list.
    let route = Route {
        body: key().sign(b"another list").as_ref().to_vec().into(),
        ..Route::default()
    };
    pc.server.set(SIGNATURE, route);
    pc.save(&pc.settings(true));
    pc.start();
    let status = pc.status_when(|s| s.problem.is_some()).await;
    assert_eq!(status.problem, Some(UpdateProblem::NotSigned));
    assert_eq!(status.offer, None);
    assert_eq!(pc.asked_for(&format!("/download/v{NEW}/sluice.exe")), 0);
    assert_eq!(leftovers(&pc.app()), [""; 0]);
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_that_was_not_installed_is_left_alone() {
    let mut pc = Pc::new().await;
    fs::remove_file(pc.app().join("com.wazixuan.sluice.json")).expect("remove");
    pc.publish("good");
    pc.save(&pc.settings(true));
    pc.start();
    let status = pc.status_when(|s| s.offer.is_some()).await;
    assert!(!status.can_install);
    assert!(pc.client().await.request(Ask::InstallUpdate).await.is_err());
    tokio::time::sleep(Duration::from_millis(600)).await;
    // The list and its signature, and none of the programs.
    assert_eq!(pc.server.seen().len(), 2);
    assert!(leftovers(&pc.app()).is_empty());
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_goes_around_a_proxy_that_is_off() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let mut pc = Pc::new().await;
    pc.publish("good");
    let settings = Settings {
        proxy: ProxySetting::Manual { url },
        proxy_fallback: false,
        ..pc.settings(true)
    };
    pc.save(&settings);
    pc.start();
    let status = pc.status_when(|s| s.problem.is_some()).await;
    assert_eq!(status.problem, Some(UpdateProblem::ProxyDown));
    assert_eq!(pc.server.seen().len(), 0);
    pc.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_task_does_not_hold_an_update_back() {
    let mut pc = Pc::new().await;
    let slow = Route {
        body: pattern(4_000_000, 3),
        bytes_per_sec: Some(200_000),
        ..Route::default()
    };
    pc.server.set("/slow.bin", slow);
    pc.save(&pc.settings(true));
    pc.start();
    pc.status_when(|s| s.checked.is_some()).await;
    let task = NewTask::new(RequestSpec::new(pc.server.url("/slow.bin")));
    let Reply::Task { task } = pc.ask(Ask::Add { task }).await else {
        panic!("not added");
    };
    let id = task.id;
    pc.ask(Ask::Pause { id }).await;
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Reply::Task { task } = pc.ask(Ask::Get { id }).await
            && task.state == TaskState::Paused
        {
            break;
        }
        assert!(Instant::now() < until, "not paused");
        pause().await;
    }
    pc.publish("good");
    pc.ask(Ask::CheckUpdate { force: true }).await;
    pc.running(NEW).await;
    pc.first_ends().await;
    pc.end().await;
}
