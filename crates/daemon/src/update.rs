//! New versions: looks for one at every start, and installs it on request or, when the
//! user wants that, by itself as soon as nothing is in use.
//!
//! A release on GitHub carries the programs and `latest.json`, which lists them with their
//! checksums. Only that fixed address is asked, over the proxy of the settings, and nothing
//! is sent but the request itself.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sluice_core::protocol::{
    Command, Reply, UpdateOffer, UpdatePhase, UpdateProblem, UpdateStatus,
};
use sluice_core::{Error, ErrorKind, Settings, TaskState};
use sluice_manager::Manager;
use tokio::sync::Notify;

use crate::extension;
use crate::hand_over::{Plan, says_version};
use crate::launcher::WindowLauncher;
use crate::logs::Log;
use crate::release::{File, Release, fetch, latest, release_of};
use crate::swap::{self, Settled};
use crate::words::t;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/WaziXuan/sluice/releases/";

/// After this the new version has proved itself; `hand_over` has long stopped watching.
const TRUST_AFTER: Duration = Duration::from_secs(90);
/// The window asks when it opens; a look this recent is good enough for it.
const FRESH: Duration = Duration::from_secs(10 * 60);

/// Waiting times; tests cannot wait that long.
#[derive(Clone, Copy)]
struct Pace {
    /// Windows has just started: the network or the proxy may need a moment.
    first: Duration,
    /// After each look that got no answer.
    retry: [Duration; 3],
    daily: Duration,
    /// Between looks at whether anything is in use.
    idle: Duration,
}

const PACE: Pace = Pace {
    first: Duration::from_secs(5),
    retry: [
        Duration::from_secs(30),
        Duration::from_secs(5 * 60),
        Duration::from_secs(60 * 60),
    ],
    daily: Duration::from_secs(24 * 60 * 60),
    idle: Duration::from_secs(20),
};

const TEST_PACE: Pace = Pace {
    first: Duration::ZERO,
    retry: [Duration::from_secs(60); 3],
    daily: Duration::from_secs(24 * 60 * 60),
    idle: Duration::from_millis(200),
};

/// What has to outlast a restart, in the data folder.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Memory {
    checked: Option<u64>,
    /// The version the user was told about.
    told: String,
    /// A version that did not start: not installed again without being asked.
    failed: String,
}

impl Memory {
    fn file(home: &Path) -> PathBuf {
        home.join("update.json")
    }
    fn load(home: &Path) -> Self {
        std::fs::read(Self::file(home))
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }
    fn save(&self, home: &Path, log: &Log) {
        let save = || {
            let new = home.join("update.json.new");
            std::fs::write(&new, serde_json::to_vec(self)?)?;
            std::fs::rename(new, Self::file(home))
        };
        let saved: std::io::Result<()> = save();
        if let Err(e) = saved {
            log.warn(&format!("cannot save the state of updates: {e}"));
        }
    }
}

/// `version` could not be installed or did not start.
pub fn remember_failure(home: &Path, version: &str, log: &Log) {
    let mut memory = Memory::load(home);
    memory.failed = version.to_string();
    memory.save(home, log);
}

#[derive(Default)]
struct State {
    status: UpdateStatus,
    release: Option<Release>,
    memory: Memory,
    /// What the user has asked for.
    check: bool,
    install: bool,
    plan: Option<Plan>,
}

struct Inner {
    /// Address of the releases; `None` in test instances without a server of their own.
    source: Option<String>,
    pace: Pace,
    home: PathBuf,
    /// The folder of the running binary, used to locate a portable `extension/` folder.
    exe_dir: Option<PathBuf>,
    /// The program folder, when it is one the install script made.
    dir: Option<PathBuf>,
    manager: Manager,
    windows: WindowLauncher,
    quit: Box<dyn Fn() + Send + Sync>,
    log: Arc<Log>,
    state: Mutex<State>,
    wake: Notify,
}

#[derive(Clone)]
pub struct Updater(Arc<Inner>);

/// Test instances must not touch the network: they have a data folder or a pipe of their
/// own, and look only where `SLUICE_UPDATE_URL` points.
fn source() -> (Option<String>, Pace) {
    match std::env::var("SLUICE_UPDATE_URL") {
        Ok(url) => (Some(url), TEST_PACE),
        Err(_) => {
            let test = ["SLUICE_HOME", "SLUICE_PIPE"]
                .iter()
                .any(|name| std::env::var_os(name).is_some());
            ((!test).then(|| RELEASES.to_string()), PACE)
        }
    }
}

/// Only a source of its own may bring a key of its own.
fn test_key() -> Option<String> {
    std::env::var("SLUICE_UPDATE_URL")
        .and_then(|_| std::env::var("SLUICE_UPDATE_KEY"))
        .ok()
}

/// Finds out how the last update went; call before anything else starts.
pub fn settle(dir: Option<&Path>, home: &Path, log: &Log) -> Settled {
    let Some(dir) = dir else {
        return Settled::Nothing;
    };
    match swap::settle(dir, VERSION) {
        Ok(settled) => {
            if let Settled::TakenBack { to } = &settled {
                log.warn(&format!("the update to {to} was cut short and taken back"));
                remember_failure(home, to, log);
            }
            settled
        }
        Err(e) => {
            log.error(&format!("cannot settle the last update: {e}"));
            Settled::Nothing
        }
    }
}

/// The program folder if it may be updated.
pub fn installed(exe_dir: Option<&Path>) -> Option<PathBuf> {
    exe_dir
        .filter(|dir| crate::paths::file_in(dir, swap::INSTALLED).is_some())
        .map(Path::to_path_buf)
}

/// What the updater needs from the service around it.
pub struct Around {
    pub home: PathBuf,
    pub exe_dir: Option<PathBuf>,
    pub dir: Option<PathBuf>,
    pub manager: Manager,
    pub windows: WindowLauncher,
    pub quit: Box<dyn Fn() + Send + Sync>,
    pub log: Arc<Log>,
}

impl Updater {
    pub fn start(around: Around, settled: Settled) -> Self {
        let (source, pace) = source();
        let memory = Memory::load(&around.home);
        let this = Updater(Arc::new(Inner {
            state: Mutex::new(State {
                status: UpdateStatus {
                    version: VERSION.into(),
                    checked: memory.checked,
                    can_install: around.dir.is_some(),
                    ..Default::default()
                },
                memory,
                ..Default::default()
            }),
            source,
            pace,
            home: around.home,
            exe_dir: around.exe_dir,
            dir: around.dir,
            manager: around.manager,
            windows: around.windows,
            quit: around.quit,
            log: around.log,
            wake: Notify::new(),
        }));
        tokio::spawn(this.clone().watch());
        let this_too = this.clone();
        tokio::spawn(async move {
            this_too.clone().trust(settled).await;
            this_too.bring_extension().await;
        });
        this
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn phase(&self, phase: UpdatePhase) {
        self.state().status.phase = phase;
    }

    pub fn status(&self) -> UpdateStatus {
        self.state().status.clone()
    }

    /// Asks for a look; without `force` only if the last one was a while ago.
    pub fn check(&self, force: bool) -> UpdateStatus {
        let mut state = self.state();
        let fresh = state.status.checked.is_some_and(|at| {
            let now = now();
            at <= now && now - at < FRESH.as_secs()
        });
        let idle = matches!(state.status.phase, UpdatePhase::Idle | UpdatePhase::Waiting);
        if self.0.source.is_some() && idle && (force || !fresh) {
            state.check = true;
            state.status.phase = UpdatePhase::Checking;
            self.0.wake.notify_one();
        }
        state.status.clone()
    }

    pub fn install(&self) -> sluice_core::Result<UpdateStatus> {
        let mut state = self.state();
        if !state.status.can_install {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法更新：这个 Sluice 不是用安装脚本安装的",
            ));
        }
        if state.release.is_none() {
            return Err(Error::new(ErrorKind::NotFound, "无法更新：没有新版本"));
        }
        state.install = true;
        self.0.wake.notify_one();
        Ok(state.status.clone())
    }

    /// The settings may have changed.
    pub fn look_again(&self) {
        self.0.wake.notify_one();
    }

    /// What to do once the service has ended.
    pub fn take_plan(&self) -> Option<Plan> {
        self.state().plan.take()
    }

    /// A new version that has run for a while keeps its place.
    async fn trust(self, settled: Settled) {
        let Some(dir) = self.0.dir.clone() else {
            return;
        };
        if let Settled::Updated { automatic } = settled {
            let text = format!("this is the first start of {VERSION}");
            self.0.log.info(&text);
            if automatic {
                let title = t("Sluice 已自动更新", "Sluice was updated");
                let body = format!("{} {VERSION}", t("当前版本", "This is version"));
                tell(title, &body).await;
            }
            tokio::time::sleep(TRUST_AFTER).await;
        }
        let _ = tokio::task::spawn_blocking(move || {
            if swap::accept(&dir).is_ok() {
                swap::clean_up(&dir);
            }
        })
        .await;
    }

    /// Keeps an existing unpacked extension folder at the version of these programs.
    /// Offline builds sync immediately from the embedded bundle; custom update URLs
    /// exercise the signed release bundle path.
    async fn bring_extension(self) {
        let inner = &self.0;
        let target =
            extension::root_dir(&inner.home, inner.exe_dir.as_deref(), inner.dir.as_deref());
        if let Err(e) = extension::settle(&target) {
            let text = format!("cannot put the extension back: {e}");
            inner.log.warn(&text);
        }
        if !extension::outdated(&target, VERSION) {
            return;
        }
        if std::env::var_os("SLUICE_UPDATE_URL").is_none() {
            let folder = target.clone();
            match tokio::task::spawn_blocking(move || extension::unpack_embedded(&folder, VERSION))
                .await
            {
                Ok(Ok(())) => {
                    inner.log.info("the browser extension was updated");
                    return;
                }
                Ok(Err(e)) => inner
                    .log
                    .warn(&format!("cannot sync embedded browser extension: {e}")),
                Err(e) => inner
                    .log
                    .warn(&format!("cannot sync embedded browser extension: {e}")),
            }
        }
        let (Some(source), Some(dir)) = (&inner.source, &inner.dir) else {
            return;
        };
        let mut failures = 0;
        while extension::outdated(dir, VERSION) {
            match self.fetch_extension(source, dir).await {
                Ok(true) => inner.log.info("the browser extension was updated"),
                Ok(false) => {
                    inner.log.info("this release has no browser extension");
                    return;
                }
                Err(why) => {
                    let text = format!("cannot update the browser extension: {why}");
                    inner.log.warn(&text);
                    tokio::time::sleep(inner.pace.retry[failures.min(2)]).await;
                    failures += 1;
                }
            }
        }
    }

    /// False when there is nothing to fetch.
    async fn fetch_extension(&self, source: &str, dir: &Path) -> Result<bool, String> {
        let problem = |p: UpdateProblem| format!("{p:?}");
        let settings = self.settings().await.ok_or("no settings")?;
        let key = test_key();
        let release = release_of(source, &settings, VERSION, key.as_deref())
            .await
            .map_err(problem)?;
        let Some(file) = release.as_ref().and_then(Release::extension) else {
            return Ok(false);
        };
        let url = format!("{source}download/v{VERSION}/{}", file.name);
        let data = fetch(&url, &settings, file.size, |_| {})
            .await
            .map_err(problem)?
            .filter(|data| file.matches(data))
            .ok_or("the file is damaged or missing")?;
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || extension::replace(&dir, &data, VERSION))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    async fn watch(self) {
        let inner = &self.0;
        let Some(source) = inner.source.clone() else {
            return;
        };
        let mut due = Instant::now() + inner.pace.first;
        let mut failures = 0;
        loop {
            let asked = std::mem::take(&mut self.state().check);
            if asked || due <= Instant::now() {
                let wait = if self.look(&source).await {
                    failures = 0;
                    inner.pace.daily
                } else {
                    failures += 1;
                    inner.pace.retry[(failures - 1).min(2)]
                };
                due = Instant::now() + wait;
            }
            let waiting = self.follow_up(&source).await;
            if self.state().plan.is_some() {
                // Time for the window to learn what is going on.
                tokio::time::sleep(Duration::from_millis(600)).await;
                (inner.quit)();
                return;
            }
            let mut wait = due.saturating_duration_since(Instant::now());
            if waiting {
                wait = wait.min(inner.pace.idle);
            }
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = inner.wake.notified() => {}
            }
        }
    }

    async fn settings(&self) -> Option<Settings> {
        match self.0.manager.handle(Command::GetSettings).await {
            Reply::Settings { settings } => Some(settings),
            _ => None,
        }
    }

    /// False when GitHub gave no answer.
    async fn look(&self, source: &str) -> bool {
        self.phase(UpdatePhase::Checking);
        let found = match self.settings().await {
            Some(settings) => {
                let key = test_key();
                latest(source, &settings, VERSION, key.as_deref()).await
            }
            None => Err(UpdateProblem::Unreachable),
        };
        let mut state = self.state();
        state.status.phase = UpdatePhase::Idle;
        let found = match found {
            Ok(found) => found,
            Err(problem) => {
                let text = format!("no answer about updates: {problem:?}");
                self.0.log.info(&text);
                state.status.problem = Some(problem);
                return false;
            }
        };
        state.status.offer = found.as_ref().map(|r| UpdateOffer {
            version: r.version.clone(),
            notes_zh: r.notes.zh.clone(),
            notes_en: r.notes.en.clone(),
        });
        state.status.checked = Some(now());
        state.memory.checked = state.status.checked;
        // Stays on show for as long as that version is the newest.
        let failed = found
            .as_ref()
            .is_some_and(|r| r.version == state.memory.failed);
        state.status.problem = failed.then_some(UpdateProblem::DidNotStart);
        state.release = found;
        state.memory.save(&self.0.home, &self.0.log);
        true
    }

    /// Installs or announces what was found. True while it waits for a better moment.
    async fn follow_up(&self, source: &str) -> bool {
        let (asked, release) = {
            let mut state = self.state();
            (std::mem::take(&mut state.install), state.release.clone())
        };
        let (Some(release), Some(settings)) = (release, self.settings().await) else {
            return false;
        };
        let (failed, told) = {
            let state = self.state();
            (
                state.status.problem.is_some(),
                state.memory.told == release.version,
            )
        };
        let automatic = settings.auto_update && !failed;
        let Some(dir) = self.0.dir.as_ref().filter(|_| asked || automatic) else {
            self.rest();
            return !told && !self.announce(&release).await;
        };
        if !asked && !self.idle().await {
            self.phase(UpdatePhase::Waiting);
            return true;
        }
        let stage = swap::stage_dir(dir, &release.version);
        if let Err(problem) = self.stage(source, &settings, &release, &stage).await {
            self.0.log.warn(&format!("cannot update: {problem:?}"));
            let mut state = self.state();
            state.status.phase = UpdatePhase::Idle;
            state.status.problem = Some(problem);
            return false;
        }
        // Something may have started during the download.
        if !asked && !self.idle().await {
            self.phase(UpdatePhase::Waiting);
            return true;
        }
        let text = format!("updating from {VERSION} to {}", release.version);
        self.0.log.info(&text);
        let mut state = self.state();
        state.status.phase = UpdatePhase::Restarting;
        state.status.problem = None;
        state.plan = Some(Plan {
            dir: dir.clone(),
            stage,
            version: release.version,
            automatic: !asked,
        });
        false
    }

    /// It no longer waits for a quiet moment.
    fn rest(&self) {
        let mut state = self.state();
        if state.status.phase == UpdatePhase::Waiting {
            state.status.phase = UpdatePhase::Idle;
        }
    }

    /// Says once per version that there is one. False when now is not the time.
    async fn announce(&self, release: &Release) -> bool {
        let body = format!(
            "{} {}{}",
            t("新版本", "Version"),
            release.version,
            t("，可以在设置里更新", " can be installed in Settings")
        );
        let title = t("Sluice 有新版本", "A new version of Sluice");
        let shown = tell(title, &body).await;
        if shown {
            let mut state = self.state();
            state.memory.told = release.version.clone();
            state.memory.save(&self.0.home, &self.0.log);
        }
        shown
    }

    /// Nothing downloads and no window is open.
    async fn idle(&self) -> bool {
        let Reply::Tasks { tasks } = self.0.manager.handle(Command::List).await else {
            return false;
        };
        let busy = tasks.iter().any(|task| {
            !matches!(
                task.state,
                TaskState::Paused | TaskState::Done | TaskState::Failed { .. }
            )
        });
        // One taken off the list has nothing left to disturb either.
        let finished = |id| {
            tasks
                .iter()
                .find(|task| task.id == id)
                .is_none_or(|task| task.state == TaskState::Done)
        };
        !busy && !self.0.windows.in_use(finished)
    }

    /// Downloads and checks all programs. What an earlier try left is used again.
    async fn stage(
        &self,
        source: &str,
        settings: &Settings,
        release: &Release,
        stage: &Path,
    ) -> Result<(), UpdateProblem> {
        let io = |e: std::io::Error| {
            self.0.log.warn(&format!("cannot store the update: {e}"));
            UpdateProblem::NotReplaced
        };
        let mut total: u64 = release
            .programs()
            .map(|f| f.packed().unwrap_or(f.size))
            .sum();
        let mut before = 0;
        self.phase(UpdatePhase::Downloading { done: 0, total });
        tokio::fs::create_dir_all(stage).await.map_err(io)?;
        for file in release.programs() {
            let place = stage.join(&file.name);
            let mut size = file.packed().unwrap_or(file.size);
            if !tokio::fs::read(&place)
                .await
                .is_ok_and(|d| file.matches(&d))
            {
                let url = format!("{source}download/v{}/{}", release.version, file.name);
                let report = |total| {
                    move |done| {
                        let done = before + done;
                        self.phase(UpdatePhase::Downloading { done, total });
                    }
                };
                let small = match file.packed() {
                    Some(size) => unpacked(file, &url, settings, size, report(total)).await?,
                    None => None,
                };
                let data = match small {
                    Some(data) => data,
                    None => {
                        total += file.size - file.packed().unwrap_or(file.size);
                        size = file.size;
                        let data = fetch(&url, settings, file.size, report(total)).await?;
                        data.ok_or(UpdateProblem::Unreachable)?
                    }
                };
                if !file.matches(&data) {
                    return Err(UpdateProblem::BadFile);
                }
                tokio::fs::write(&place, data).await.map_err(io)?;
            }
            before += size;
        }
        let folder = stage.to_path_buf();
        tokio::task::spawn_blocking(move || swap::sync(&folder))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)))
            .map_err(io)?;
        // Better to find out now than after the old version has ended.
        let exe = stage.join("sluice.exe");
        let says = tokio::task::spawn_blocking(move || says_version(&exe)).await;
        if says.ok().flatten().as_deref() != Some(&release.version) {
            self.0.log.warn("the new version does not run here");
            return Err(UpdateProblem::NotReplaced);
        }
        Ok(())
    }
}

/// The program from its compressed file, less than half as large. `None` when that file
/// is missing or damaged; the program itself is there as well.
async fn unpacked(
    file: &File,
    url: &str,
    settings: &Settings,
    size: u64,
    report: impl Fn(u64),
) -> Result<Option<Vec<u8>>, UpdateProblem> {
    let packed = match fetch(&format!("{url}.gz"), settings, size, report).await {
        Ok(Some(packed)) => packed,
        Ok(None) | Err(UpdateProblem::BadFile) => return Ok(None),
        Err(problem) => return Err(problem),
    };
    let file = file.clone();
    let data = tokio::task::spawn_blocking(move || file.unpack(&packed)).await;
    Ok(data.ok().flatten())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// A balloon, unless a game or film is on. False when it was not shown.
async fn tell(title: &str, body: &str) -> bool {
    let state = tokio::task::spawn_blocking(crate::notify::foreground_state);
    let fits = crate::notify::may_announce(state.await.ok().flatten());
    if fits {
        crate::daemon::notify_tray(title, body, None);
    }
    fits
}
