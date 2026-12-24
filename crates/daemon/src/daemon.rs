//! The `sluice` background service: store, engines, manager, pipe, tray,
//! notifications, Mark of the Web and orderly shutdown.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sluice_core::protocol::{Capture, Command, Event, Reply};
use sluice_core::{
    BoxFuture, CaptureMode, Error, ErrorKind, Result, Settings, TaskId, TaskState, TaskView,
};
use sluice_ipc::{Client, Handler};
use sluice_manager::Manager;
use sluice_manager::identity::{CaptureIntent, CaptureRequest, DuplicateOutcome};
use sluice_plugin::{Registry, Tried};
use sluice_store::Store;
use tokio::sync::{broadcast, mpsc};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::args::Args;
use crate::awake::Awake;
use crate::journal::Journal;
use crate::launcher::WindowLauncher;
use crate::logs::Log;
use crate::ndm::{self, Bridge};
use crate::questions::Questions;
use crate::update::{Around, Updater};
use crate::{notify, tray_win, words};

/// Time allowed for `manager.shutdown()` after a quit or session-end message.
pub const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);
/// Small pause so the `Quit` reply leaves the pipe before the server stops.
const QUIT_REPLY_GRACE: Duration = Duration::from_millis(150);

/// How often a question that is held back looks whether the desktop is free.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// The running tray icon, so notifications can reach it from anywhere.
static TRAY: OnceLock<tray_win::TrayHandle> = OnceLock::new();

/// Pops a balloon on the tray icon when one is running.
pub(crate) fn notify_tray(title: &str, body: &str) {
    if let Some(tray) = TRAY.get() {
        tray.notify(title, body);
    }
}

/// Teardown of the tray icon after the runtime has stopped.
fn stop_tray() {
    if let Some(tray) = TRAY.get() {
        tray.stop();
        tray.join();
    }
}

/// Marker for "another process already owns this pipe" from `sluice-ipc`.
fn is_pipe_owned(err: &Error) -> bool {
    err.kind == ErrorKind::Io && err.message.contains("already owns this pipe")
}

/// Where quit requests come from: the `Quit` command, the tray menu or Windows
/// ending the session.
#[derive(Clone)]
struct QuitSignal {
    tx: mpsc::UnboundedSender<()>,
}

impl QuitSignal {
    fn request(&self) {
        let _ = self.tx.send(());
    }
    fn request_after_reply(&self) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(QUIT_REPLY_GRACE).await;
            let _ = tx.send(());
        });
    }
}

/// Runs the service until quit or session end. Returns the process exit code.
pub async fn run(args: Args, log: Arc<Log>, home: PathBuf) -> i32 {
    let pipe = match sluice_ipc::pipe_name() {
        Ok(name) => name,
        Err(err) => {
            log.error(&format!("cannot resolve the pipe name: {}", err.message));
            return 1;
        }
    };

    // Acquire process-level single-instance ownership BEFORE opening the store,
    // restoring active downloads, or showing the tray icon.
    let instance_lock = match acquire_instance_lock(&pipe) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            notify_existing_instance(&pipe, args.background, &log).await;
            return 0;
        }
        Err(err) => {
            log.error(&format!("cannot acquire instance lock: {err}"));
            return 1;
        }
    };

    let exe_dir = crate::paths::exe_dir();
    let program_dir = crate::update::installed(exe_dir.as_deref());
    let settled = crate::update::settle(program_dir.as_deref(), &home, &log);
    if let Some(dir) = &program_dir {
        match crate::host_file::refresh(dir) {
            Ok(true) => log.info("Chrome may now start the host for a new extension ID"),
            Ok(false) => {}
            Err(e) => log.warn(&format!("cannot update the file for Chrome: {e}")),
        }
    }

    let store = match Store::open(home.clone()) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            log.error(&format!("cannot open the data folder: {}", err.message));
            return 1;
        }
    };
    let settings = match store.load_settings() {
        Ok(settings) => settings,
        Err(err) => {
            log.error(&format!("cannot read settings: {}", err.message));
            Settings::default()
        }
    };
    words::follow(&settings.language);
    let ffmpeg = crate::tools::find_ffmpeg(exe_dir.as_deref());
    log.info(&format!(
        "starting: version {}, ffmpeg {}",
        crate::update::VERSION,
        if ffmpeg.is_some() {
            "found next to the daemon or in PATH"
        } else {
            "not found (HLS tasks will not remux to MP4)"
        }
    ));
    let dir = exe_dir.clone();
    let find = move || crate::tools::find_ffmpeg(dir.as_deref());
    let factory = crate::factory::engine_factory(sluice_hls::Ffmpeg::found_by(find));
    let manager = match Manager::start(Arc::clone(&store), factory).await {
        Ok(manager) => manager,
        Err(err) => {
            log.error(&format!("cannot start the manager: {}", err.message));
            return 1;
        }
    };

    let windows = WindowLauncher::new(
        crate::tools::window_exe(exe_dir.as_deref()),
        args.no_window,
        Arc::clone(&log),
    );

    // Capture mode is shared between the manager settings and the tray menu.
    let capture = Arc::new(Mutex::new(settings.capture));
    let (quit_tx, mut quit_rx) = mpsc::unbounded_channel::<()>();
    let quit = QuitSignal { tx: quit_tx };
    let stop = CancellationToken::new();
    let progress = Progress {
        on: Arc::new(AtomicBool::new(settings.progress_window)),
        windows: windows.clone(),
    };
    let bridge = Bridge::start(
        ndm::port(),
        ndm::Options::from(&settings),
        capture_sink(manager.clone(), progress.clone(), Arc::clone(&log)),
        stop.clone(),
        Arc::clone(&log),
    );
    let updater = Updater::start(
        Around {
            home: home.clone(),
            dir: program_dir,
            manager: manager.clone(),
            windows: windows.clone(),
            quit: {
                let quit = quit.clone();
                Box::new(move || quit.request())
            },
            log: Arc::clone(&log),
        },
        settled,
    );
    let live = Live {
        updater: updater.clone(),
        notify_done: Arc::new(AtomicBool::new(settings.notify_done)),
        done_window: Arc::new(AtomicBool::new(settings.done_window)),
        capture: Arc::clone(&capture),
        progress: progress.clone(),
        bridge: bridge.clone(),
    };

    // Tray icon and its event loop.
    if !args.no_tray {
        let (tray_tx, tray_rx) = mpsc::unbounded_channel::<tray_win::TrayEvent>();
        let sender = move |event: tray_win::TrayEvent| {
            let _ = tray_tx.send(event);
        };
        match tray_win::TrayHandle::spawn(Arc::new(sender), Arc::clone(&capture)) {
            Ok(handle) => {
                let _ = TRAY.set(handle);
                tokio::spawn(tray_loop(
                    tray_rx,
                    manager.clone(),
                    windows.clone(),
                    quit.clone(),
                    capture.clone(),
                    Arc::clone(&log),
                ));
            }
            Err(err) => log.warn(&format!("cannot start the tray icon: {err}")),
        }
    }

    let program = std::env::current_exe().unwrap_or_default();
    let (plugins, broken) = Registry::open(home.join("plugins"), program);
    if broken > 0 {
        log.warn(&format!("{broken} plugin(s) cannot be read"));
    }
    let handler: Arc<dyn Handler> = Arc::new(ServiceHandler {
        plugins,
        manager: manager.clone(),
        windows: windows.clone(),
        quit: quit.clone(),
        progress,
        bridge,
        updater: updater.clone(),
    });

    spawn_event_watcher(manager.clone(), windows.clone(), Arc::clone(&log), live);

    // Started by hand: show something.
    if !args.background {
        windows.show();
    }

    let mut serve = std::pin::pin!(sluice_ipc::serve(&pipe, handler, stop.clone()));

    enum End {
        Serve(Result<()>),
        Quit,
    }
    let end = tokio::select! {
        result = &mut serve => End::Serve(result),
        _ = quit_rx.recv() => End::Quit,
    };

    match end {
        End::Serve(Err(err)) if is_pipe_owned(&err) => {
            notify_existing_instance(&pipe, args.background, &log).await;
            return 0;
        }
        End::Serve(Ok(())) => {}
        End::Serve(Err(err)) => {
            log.error(&format!("cannot serve the pipe: {}", err.message));
            return 1;
        }
        End::Quit => {}
    }

    log.info("shutting down");
    stop.cancel();
    // The manager budgets itself under 5 s; the outer timeout is the hard stop.
    let _ = tokio::time::timeout(SHUTDOWN_LIMIT, manager.shutdown()).await;
    if let Some(tray) = TRAY.get() {
        tray.saved();
    }
    let _ = serve.await;
    let _ = tokio::task::spawn_blocking(stop_tray).await;
    log.info("stopped");
    if let Some(plan) = updater.take_plan() {
        let claim = || drop(instance_lock);
        crate::hand_over::run(plan, &pipe, &args.for_next(), &home, &log, claim).await;
    }
    0
}

async fn notify_existing_instance(pipe: &str, background: bool, log: &Arc<Log>) {
    if background {
        log.info("another instance is running; exiting quietly");
        return;
    }
    log.info("another instance is running; asking it to show its window");
    match Client::connect(pipe).await {
        Ok(client) => {
            if let Err(err) = client.request(Command::ShowWindow).await {
                log.warn(&format!("cannot ask the running instance: {}", err.message));
            }
        }
        Err(err) => log.warn(&format!(
            "cannot reach the running instance: {}",
            err.message
        )),
    }
}

struct InstanceLock {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
// SAFETY: the mutex handle is only closed on drop and never used across threads after creation.
unsafe impl Send for InstanceLock {}

#[cfg(windows)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle was created by CreateMutexW and is owned exclusively here.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

fn instance_lock_name(pipe: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in pipe.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("Local\\SluiceInstance-{hash:016x}")
}

#[cfg(windows)]
fn acquire_instance_lock(pipe: &str) -> std::io::Result<Option<InstanceLock>> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = instance_lock_name(pipe)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `name` is NUL-terminated UTF-16 and lives through the call.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: reading GetLastError immediately after CreateMutexW on the same thread.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: handle came from CreateMutexW above.
        unsafe {
            CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(InstanceLock { handle }))
}

#[cfg(not(windows))]
fn acquire_instance_lock(_pipe: &str) -> std::io::Result<Option<InstanceLock>> {
    Ok(Some(InstanceLock {}))
}

fn spawn_event_watcher(manager: Manager, windows: WindowLauncher, log: Arc<Log>, live: Live) {
    // Subscribe BEFORE listing initial tasks so no event is missed in between.
    let mut events = manager.events();
    let mut state = WatchState::default();
    tokio::spawn(async move {
        // Reconcile restored tasks: queue the questions for AwaitingConfirm,
        // and seed `finished_seen` with already-Done tasks so we do not re-notify them.
        if let Reply::Tasks { tasks } = manager.handle(Command::List).await {
            state.awake.see_all(&tasks);
            log.info(&format!("{} tasks from before", tasks.len()));
            for task in tasks {
                state.journal.known(&task);
                match &task.state {
                    TaskState::Done => {
                        state.finished_seen.insert(task.id);
                    }
                    TaskState::AwaitingConfirm => {
                        state.confirm_opened.insert(task.id);
                        state.questions.add(task.id, None);
                    }
                    _ => {}
                }
            }
        }
        let mut look_again = tokio::time::interval(LOOK_AGAIN);
        look_again.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let event = tokio::select! {
                event = events.recv() => event,
                _ = look_again.tick(), if !state.questions.is_empty() => {
                    ask(&mut state.questions, &windows).await;
                    continue;
                }
            };
            match event {
                Ok(Event::Task { task }) => {
                    state.awake.see(&task);
                    handle_task_event(*task, &windows, &log, &mut state, &live);
                }
                Ok(Event::Removed { id }) => {
                    state.no_question(id);
                    state.finished_seen.remove(&id);
                    state.under_way.remove(&id);
                    state.awake.forget(id);
                    log.info(&state.journal.removed(id));
                }
                Ok(Event::Settings { settings }) => {
                    live.apply(&settings);
                }
                Ok(Event::Lagged) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Events were lost: re-list tasks and settings so tray and
                    // confirm windows stay in sync.
                    if let Reply::Tasks { tasks } = manager.handle(Command::List).await {
                        state.awake.see_all(&tasks);
                        for task in tasks {
                            handle_task_event(task, &windows, &log, &mut state, &live);
                        }
                    }
                    if let Reply::Settings { settings } = manager.handle(Command::GetSettings).await
                    {
                        live.apply(&settings);
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
            if std::mem::take(&mut state.new_question) {
                ask(&mut state.questions, &windows).await;
            }
        }
    });
}

/// Opens the questions that may open now.
async fn ask(questions: &mut Questions, windows: &WindowLauncher) {
    let Ok(desktop) = tokio::task::spawn_blocking(notify::Desktop::now).await else {
        return;
    };
    while let Some(id) = questions.next(&desktop, Instant::now(), |id| windows.is_open(id)) {
        windows.confirm(id);
    }
}

/// The settings the service itself follows while it runs.
#[derive(Clone)]
struct Live {
    notify_done: Arc<AtomicBool>,
    done_window: Arc<AtomicBool>,
    capture: Arc<Mutex<CaptureMode>>,
    progress: Progress,
    bridge: Bridge,
    updater: Updater,
}

/// Opens the progress window for downloads that come from the browser.
#[derive(Clone)]
struct Progress {
    on: Arc<AtomicBool>,
    windows: WindowLauncher,
}

impl Progress {
    /// Looks at the answer to a capture. One that still waits for its confirm window
    /// shows the progress there.
    fn follow(&self, reply: &Reply) {
        let task = match reply {
            Reply::Task { task } => Some(task),
            Reply::CaptureResult {
                task,
                reused: false,
                ..
            } => task.as_ref(),
            _ => None,
        };
        if let Some(task) = task
            && self.on.load(Ordering::SeqCst)
            && !matches!(task.state, TaskState::AwaitingConfirm | TaskState::Done)
        {
            self.windows.progress(task.id);
        }
    }

    /// The window that follows `id` to its end, so nothing else has to announce it.
    fn shows(&self, id: TaskId) -> bool {
        self.on.load(Ordering::SeqCst) && self.windows.is_open(id)
    }
}

async fn capture_reply(manager: &Manager, mut capture: Capture) -> Reply {
    if capture.correlation.as_deref().is_some_and(|correlation| {
        correlation.is_empty()
            || correlation.len() > 128
            || !correlation
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':'))
    }) {
        return Reply::Error {
            error: Error::new(
                ErrorKind::InvalidInput,
                "无法执行操作：请求关联号格式不正确",
            ),
        };
    }
    if capture.relink.is_some() {
        // The manager owns session authentication and candidate validation.
        return manager.handle(Command::Capture { capture }).await;
    }
    if capture.variant.as_ref().is_some_and(|variant| {
        variant.is_empty()
            || variant.len() > 128
            || !variant
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b':')
    }) {
        return Reply::Error {
            error: invalid_track(),
        };
    }
    if let Some(track) = &capture.track {
        let Some(variant) = capture.variant.as_mut() else {
            return Reply::Error {
                error: invalid_track(),
            };
        };
        let Some((index, version)) = track.strip_prefix("t1:").and_then(|id| id.split_once(':'))
        else {
            return Reply::Error {
                error: invalid_track(),
            };
        };
        if index.parse::<usize>().is_err()
            || version.len() != 32
            || !version.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !variant.starts_with("v1:")
            || variant
                .rsplit_once(':')
                .is_none_or(|(_, hash)| hash != version)
        {
            return Reply::Error {
                error: invalid_track(),
            };
        }
        variant.push_str(":av:");
        variant.push_str(track);
    }
    let Some(correlation) = capture.correlation.take() else {
        return manager.handle(Command::Capture { capture }).await;
    };
    let intent = if capture.save_anyway && capture.explicit {
        CaptureIntent::SaveAnyway
    } else {
        CaptureIntent::Normal
    };
    let result = manager
        .capture_checked(CaptureRequest {
            variant: capture.variant.take(),
            track: capture.track.take(),
            capture,
            correlation: Some(correlation.clone()),
            intent,
            probe: None,
            playlist_digest: None,
        })
        .await;
    if let Some(error) = result.error {
        return Reply::Error { error };
    }
    let candidate_only =
        result.task.is_some() && !result.decision.creates_task && !result.decision.swallows_click;
    let possible_duplicate =
        candidate_only || result.decision.outcome == DuplicateOutcome::PossibleDuplicate;
    let task = if candidate_only { None } else { result.task };
    let reused = task.is_some() && !result.decision.creates_task;
    let disposition = match task.as_deref() {
        _ if result.declined => "declined",
        Some(_) if reused => "reused",
        _ if possible_duplicate => "possible_duplicate",
        Some(task) if task.state == TaskState::AwaitingConfirm => "pending_confirm",
        Some(_) => "accepted",
        None => "unknown",
    };
    Reply::CaptureResult {
        correlation: Some(correlation),
        disposition: disposition.into(),
        task,
        reused,
        possible_duplicate,
        candidate: result.decision.candidate_id,
        reason: result.reason,
    }
}

fn invalid_track() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "无法下载：音轨选择无效，请重新选择",
    )
}

impl Live {
    fn apply(&self, settings: &Settings) {
        self.notify_done
            .store(settings.notify_done, Ordering::SeqCst);
        self.progress
            .on
            .store(settings.progress_window, Ordering::SeqCst);
        self.done_window
            .store(settings.done_window, Ordering::SeqCst);
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = settings.capture;
        self.bridge.set(ndm::Options::from(settings));
        words::follow(&settings.language);
        self.updater.look_again();
    }
}

/// Hands downloads from the NDM extension to the manager. The extension gets no
/// answer, so a refusal is shown as a notification.
fn capture_sink(
    manager: Manager,
    progress: Progress,
    log: Arc<Log>,
) -> Arc<dyn Fn(Capture) + Send + Sync> {
    Arc::new(move |capture| {
        let manager = manager.clone();
        let progress = progress.clone();
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            let reply = manager.handle(Command::Capture { capture }).await;
            progress.follow(&reply);
            if let Reply::Error { error } = reply {
                log.warn(&format!(
                    "cannot take a download from the NDM extension: {}",
                    error.message
                ));
                // Asked for just now, so whatever the setting for finished downloads says;
                // but not over a game.
                let title = words::t("无法开始下载", "Couldn't start the download");
                notify_result(title, words::reason(&error), &log, true);
            }
        });
    })
}

#[derive(Default)]
struct WatchState {
    /// Tasks whose question was opened or queued this session.
    confirm_opened: HashSet<TaskId>,
    questions: Questions,
    new_question: bool,
    /// Done tasks whose notification and zone marker were already handled.
    finished_seen: HashSet<TaskId>,
    /// Tasks that were on their way this session, so that their failure is news.
    under_way: HashSet<TaskId>,
    awake: Awake,
    journal: Journal,
}

impl WatchState {
    fn no_question(&mut self, id: TaskId) {
        if self.confirm_opened.remove(&id) {
            self.questions.answered(id);
        }
    }
}

fn handle_task_event(
    task: TaskView,
    windows: &WindowLauncher,
    log: &Arc<Log>,
    state: &mut WatchState,
    live: &Live,
) {
    if let Some(line) = state.journal.line(&task) {
        log.info(&line);
    }
    if task.state.is_active() {
        state.under_way.insert(task.id);
    }
    match &task.state {
        TaskState::AwaitingConfirm => {
            if state.confirm_opened.insert(task.id) {
                state.questions.add(task.id, Some(Instant::now()));
                state.new_question = true;
            }
        }
        TaskState::Done => {
            state.no_question(task.id);
            if !state.finished_seen.insert(task.id) {
                return;
            }
            let path = task.dir.join(&task.file_name);
            mark_finished(&path, log);
            if live.progress.shows(task.id) {
                return;
            }
            if live.done_window.load(Ordering::SeqCst) {
                open_done(windows.clone(), task.id, log);
            } else {
                let notify = live.notify_done.load(Ordering::SeqCst);
                notify_finished(&task, log, notify);
            }
        }
        TaskState::Failed { error } => {
            state.no_question(task.id);
            if state.under_way.remove(&task.id) && !live.progress.shows(task.id) {
                let notify = live.notify_done.load(Ordering::SeqCst);
                let name = words::short_name(&task.file_name);
                let body = format!("{name}\n{}", words::reason(error));
                let title = words::t("下载失败", "Download failed");
                notify_result(title, body, log, notify);
            }
        }
        _ => {
            state.no_question(task.id);
        }
    }
}

/// Writes the zone marker on a blocking thread; a failure is only logged.
fn mark_finished(path: &std::path::Path, log: &Arc<Log>) {
    let path = path.to_path_buf();
    let log = Arc::clone(log);
    tokio::spawn(async move {
        let outcome = tokio::task::spawn_blocking(move || sluice_core::motw::mark(&path)).await;
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(err)) => log.warn(&format!("cannot write the zone marker: {err}")),
            Err(_) => log.warn("cannot write the zone marker: helper task failed"),
        }
    });
}

/// Shows a balloon when a tray exists, notifications are on, and no full-screen
/// program or quiet-hours state owns the desktop.
fn notify_finished(task: &TaskView, log: &Arc<Log>, notify_done: bool) {
    let title = words::t("下载完成", "Download complete");
    let body = words::saved(&task.file_name, &task.dir);
    notify_result(title, body, log, notify_done);
}

fn notify_result(title: &'static str, body: String, log: &Arc<Log>, notify: bool) {
    if !notify || TRAY.get().is_none() {
        return;
    }
    let log = Arc::clone(log);
    tokio::spawn(async move {
        let state = tokio::task::spawn_blocking(notify::desktop_state)
            .await
            .ok()
            .flatten();
        if notify::should_notify(false, true, state) {
            notify_tray(title, &body);
        } else {
            log.info("notification suppressed: full-screen program or quiet time");
        }
    });
}

/// Opens the finished window, but not over a game or a full-screen film.
fn open_done(windows: WindowLauncher, id: TaskId, log: &Arc<Log>) {
    let log = Arc::clone(log);
    tokio::spawn(async move {
        let state = tokio::task::spawn_blocking(notify::desktop_state)
            .await
            .ok()
            .flatten();
        if notify::should_notify(false, true, state) {
            windows.done(id);
        } else {
            log.info("finished window suppressed: full-screen program or quiet time");
        }
    });
}

async fn tray_loop(
    mut rx: mpsc::UnboundedReceiver<tray_win::TrayEvent>,
    manager: Manager,
    windows: WindowLauncher,
    quit: QuitSignal,
    capture: Arc<Mutex<CaptureMode>>,
    log: Arc<Log>,
) {
    while let Some(event) = rx.recv().await {
        match event {
            tray_win::TrayEvent::Open => windows.show(),
            tray_win::TrayEvent::PauseAll => pause_all(&manager, &log).await,
            tray_win::TrayEvent::ResumeAll => resume_all(&manager, &log).await,
            tray_win::TrayEvent::SetCapture(mode) => {
                set_capture(&manager, &capture, mode, &log).await
            }
            tray_win::TrayEvent::Quit | tray_win::TrayEvent::SessionEnding => {
                quit.request();
                break;
            }
        }
    }
}

async fn pause_all(manager: &Manager, log: &Arc<Log>) {
    let Reply::Tasks { tasks } = manager.handle(Command::List).await else {
        return;
    };
    for task in tasks {
        if matches!(
            task.state,
            TaskState::Queued | TaskState::Probing | TaskState::Running | TaskState::Merging
        ) {
            let reply = manager.handle(Command::Pause { id: task.id }).await;
            if let Reply::Error { error } = reply {
                log.warn(&format!("cannot pause task {}: {}", task.id, error.message));
            }
        }
    }
}

async fn resume_all(manager: &Manager, log: &Arc<Log>) {
    let Reply::Tasks { tasks } = manager.handle(Command::List).await else {
        return;
    };
    for task in tasks {
        if matches!(task.state, TaskState::Paused | TaskState::Failed { .. }) {
            let reply = manager.handle(Command::Resume { id: task.id }).await;
            if let Reply::Error { error } = reply {
                log.warn(&format!(
                    "cannot resume task {}: {}",
                    task.id, error.message
                ));
            }
        }
    }
}

async fn set_capture(
    manager: &Manager,
    capture: &Arc<Mutex<CaptureMode>>,
    mode: CaptureMode,
    log: &Arc<Log>,
) {
    *capture.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    let Reply::Settings { mut settings } = manager.handle(Command::GetSettings).await else {
        return;
    };
    settings.capture = mode;
    if let Reply::Error { error } = manager
        .handle(Command::SetSettings {
            settings,
            only: Some(vec!["capture".into()]),
        })
        .await
    {
        log.warn(&format!("cannot save the capture mode: {}", error.message));
    }
}

/// The IPC handler: `Subscribe`, `ShowWindow` and `Quit` live here; everything
/// else goes to the manager.
struct ServiceHandler {
    plugins: Registry,
    progress: Progress,
    manager: Manager,
    windows: WindowLauncher,
    quit: QuitSignal,
    bridge: Bridge,
    updater: Updater,
}

impl ServiceHandler {
    async fn plugin(&self, command: Command) -> Result<Reply> {
        let view = |plugin| Reply::Plugin {
            plugin: Box::new(plugin),
        };
        Ok(match command {
            Command::InspectPlugin { source } => view(
                self.plugins
                    .inspect(&self.page_client().await?, &source)
                    .await?,
            ),
            Command::InstallPlugin { id, digest } => view(self.plugins.install(&id, &digest)?),
            Command::ChangePlugin { id, change } => view(self.plugins.change(&id, change)?),
            Command::RemovePlugin { id } => {
                self.plugins.remove(&id)?;
                Reply::Ok
            }
            Command::Resolve { url } => {
                let settings = self.settings().await?;
                match self
                    .plugins
                    .resolve(&settings.proxy, settings.proxy_fallback, &url)
                    .await?
                {
                    Tried::Found(found) => Reply::Resolved { found },
                    Tried::NeedsSites { id, plugin, sites } => {
                        Reply::NeedsSites { id, plugin, sites }
                    }
                }
            }
            _ => Reply::Plugins {
                plugins: self.plugins.list(),
            },
        })
    }

    /// Follows the proxy settings as they are now.
    async fn page_client(&self) -> Result<reqwest::Client> {
        let settings = self.settings().await?;
        sluice_http::build_page_client(&settings.proxy, settings.proxy_fallback, &[])
    }

    async fn settings(&self) -> Result<Settings> {
        match self.manager.handle(Command::GetSettings).await {
            Reply::Settings { settings } => Ok(settings),
            _ => Err(Error::new(ErrorKind::Internal, "无法读取设置")),
        }
    }
}

impl Handler for ServiceHandler {
    fn handle(&self, command: Command) -> BoxFuture<'_, Reply> {
        match command {
            Command::BridgeStatus => {
                let status = self.bridge.status();
                Box::pin(async move { Reply::Bridge { status } })
            }
            Command::UpdateStatus => {
                let status = self.updater.status();
                Box::pin(async move { Reply::Update { status } })
            }
            Command::CheckUpdate { force } => {
                let status = self.updater.check(force);
                Box::pin(async move { Reply::Update { status } })
            }
            Command::InstallUpdate => {
                let reply = match self.updater.install() {
                    Ok(status) => Reply::Update { status },
                    Err(error) => Reply::Error { error },
                };
                Box::pin(async move { reply })
            }
            Command::Subscribe => Box::pin(async { Reply::Ok }),
            Command::ShowWindow => {
                self.windows.show();
                Box::pin(async { Reply::Ok })
            }
            Command::Quit => {
                self.quit.request_after_reply();
                Box::pin(async { Reply::Ok })
            }
            Command::Capture { capture } => Box::pin(async move {
                let quiet = capture.quiet;
                let reply = capture_reply(&self.manager, capture).await;
                if !quiet {
                    self.progress.follow(&reply);
                }
                reply
            }),
            command @ (Command::Plugins
            | Command::InspectPlugin { .. }
            | Command::InstallPlugin { .. }
            | Command::ChangePlugin { .. }
            | Command::RemovePlugin { .. }
            | Command::Resolve { .. }) => Box::pin(async move {
                let reply = self.plugin(command).await;
                reply.unwrap_or_else(|error| Reply::Error { error })
            }),
            other => self.manager.handle(other),
        }
    }

    fn events(&self) -> broadcast::Receiver<Event> {
        self.manager.events()
    }
}

/// Records a panic in the log; installed once at startup.
pub fn install_panic_hook(log: Arc<Log>) {
    static HOOKED: AtomicBool = AtomicBool::new(false);
    if HOOKED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        let payload = panic_payload(info);
        log.panic(location.as_deref(), &payload);
    }));
}

fn panic_payload(info: &std::panic::PanicHookInfo<'_>) -> String {
    if let Some(text) = info.payload().downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = info.payload().downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_owned_is_recognised_by_the_ipc_message() {
        let err = Error::new(
            ErrorKind::Io,
            "another Sluice service already owns this pipe",
        );
        assert!(is_pipe_owned(&err));
        assert!(!is_pipe_owned(&Error::new(ErrorKind::Io, "disk full")));
        assert!(!is_pipe_owned(&Error::new(
            ErrorKind::Internal,
            "another Sluice service already owns this pipe"
        )));
    }
}
