//! The `sluice` background service: store, engines, manager, pipe, tray,
//! notifications, Mark of the Web and orderly shutdown.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sluice_core::protocol::{
    AfterAction, AfterStatus, Capture, Command, Event, Reply, Startup, Surroundings,
};
use sluice_core::{
    BoxFuture, CaptureMode, Error, ErrorKind, Result, Settings, TaskId, TaskState, TaskView, home,
};
use sluice_ipc::{Client, Handler};
use sluice_manager::Manager;
use sluice_manager::identity::{CaptureIntent, CaptureRequest, DuplicateOutcome};
use sluice_plugin::{Registry, Tried};
use sluice_store::Store;
use tokio::sync::{Notify, broadcast, mpsc};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::after_all::{AfterAll, AfterEffect};
use crate::args::Args;
use crate::awake::Awake;
use crate::journal::Journal;
use crate::launcher::WindowLauncher;
use crate::logs::Log;
use crate::ndm::{self, Bridge};
use crate::notices::{Notice, Notices, Outcome, Say};
use crate::questions::Questions;
use crate::update::{Around, Updater};
use crate::{notify, tray_win, words};

/// Time allowed for `manager.shutdown()` after a quit or session-end message.
pub const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);
/// Small pause so the `Quit` reply leaves the pipe before the server stops.
const QUIT_REPLY_GRACE: Duration = Duration::from_millis(150);

/// How often a question that is held back looks whether the desktop is free.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// The same for a notification, which is in no hurry.
const ANNOUNCE_AGAIN: Duration = Duration::from_secs(3);
/// Minimum interval between steady-state tray tooltip speed updates.
const TIP_THROTTLE: Duration = Duration::from_secs(2);

/// The running tray icon, so notifications can reach it from anywhere.
static TRAY: OnceLock<tray_win::TrayHandle> = OnceLock::new();

/// Pops a balloon on the tray icon when one is running.
pub(crate) fn notify_tray(title: &str, body: &str, focus: Option<TaskId>) {
    if let Some(tray) = TRAY.get() {
        tray.notify(title, body, focus);
    }
}

/// Updates the tray icon hover tooltip when one is running.
fn set_tray_tooltip(tip: &str) {
    if let Some(tray) = TRAY.get() {
        tray.set_tooltip(tip);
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

/// Why the service ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// The `Quit` command, the tray menu or an update.
    Asked,
    SessionEnds,
}

/// Where quit requests come from.
#[derive(Clone)]
struct QuitSignal {
    tx: mpsc::UnboundedSender<Why>,
}

impl QuitSignal {
    fn request(&self, why: Why) {
        let _ = self.tx.send(why);
    }
    fn request_after_reply(&self) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(QUIT_REPLY_GRACE).await;
            let _ = tx.send(Why::Asked);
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

    if let Err(e) = home::set_stopped(&home, false) {
        log.warn(&format!("cannot note that Sluice runs: {e}"));
    }
    let exe_dir = crate::paths::exe_dir();
    let program_dir = crate::update::installed(exe_dir.as_deref());
    let settled = crate::update::settle(program_dir.as_deref(), &home, &log);
    if let Some(dir) = &program_dir {
        match crate::host_file::refresh(dir) {
            Ok(true) => log.info("Chrome may now start the host for a new extension ID"),
            Ok(false) => {}
            Err(e) => log.warn(&format!("cannot update the file for Chrome: {e}")),
        }
        if let Err(e) = crate::host_file::register_manifest(&dir.join(crate::swap::INSTALLED)) {
            log.warn(&format!("cannot register native messaging host: {e}"));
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
    let limit = Arc::new(Mutex::new(tray_win::Limit::of(&settings)));
    let after_menu = Arc::new(Mutex::new(AfterAction::None));
    let after = AfterControl::new(AfterAll::new(Arc::clone(&after_menu)));
    let (power_tx, power_rx) = mpsc::unbounded_channel::<AfterAction>();
    let (quit_tx, mut quit_rx) = mpsc::unbounded_channel::<Why>();
    let quit = QuitSignal { tx: quit_tx };
    let stop = CancellationToken::new();
    let progress = Progress {
        on: Arc::new(AtomicBool::new(settings.progress_window)),
        windows: windows.clone(),
    };
    let notices = notices(windows.clone());
    let bridge = Bridge::start(
        ndm::port(),
        ndm::Options::from(&settings),
        capture_sink(
            manager.clone(),
            progress.clone(),
            notices.clone(),
            Arc::clone(&log),
        ),
        stop.clone(),
        Arc::clone(&log),
    );
    let updater = Updater::start(
        Around {
            home: home.clone(),
            exe_dir: exe_dir.clone(),
            dir: program_dir.clone(),
            manager: manager.clone(),
            windows: windows.clone(),
            quit: {
                let quit = quit.clone();
                Box::new(move || quit.request(Why::Asked))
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
        limit: Arc::clone(&limit),
        notices,
        progress: progress.clone(),
        bridge: bridge.clone(),
    };

    // Tray icon and its event loop.
    if !args.no_tray {
        let (tray_tx, tray_rx) = mpsc::unbounded_channel::<tray_win::TrayEvent>();
        let sender = move |event: tray_win::TrayEvent| {
            let _ = tray_tx.send(event);
        };
        match tray_win::TrayHandle::spawn(
            Arc::new(sender),
            Arc::clone(&capture),
            limit,
            Arc::clone(&after_menu),
        ) {
            Ok(handle) => {
                let _ = TRAY.set(handle);
                tokio::spawn(tray_loop(
                    tray_rx,
                    manager.clone(),
                    windows.clone(),
                    quit.clone(),
                    capture.clone(),
                    after.clone(),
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
        computer: Arc::new(Computer::new(&home, exe_dir, program_dir, Arc::clone(&log))),
        after: after.clone(),
        power_tx,
    });

    spawn_event_watcher(
        manager.clone(),
        windows.clone(),
        Arc::clone(&log),
        live,
        after,
        power_rx,
        quit.clone(),
    );

    // Started by hand: show something.
    if !args.background {
        windows.show();
    }

    let mut serve = std::pin::pin!(sluice_ipc::serve(&pipe, handler, stop.clone()));

    enum End {
        Serve(Result<()>),
        Quit(Why),
    }
    let end = tokio::select! {
        result = &mut serve => End::Serve(result),
        why = quit_rx.recv() => End::Quit(why.unwrap_or(Why::Asked)),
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
        End::Quit(why) => {
            // Before anything that takes time: the browser may ask at once.
            if why == Why::Asked
                && let Err(e) = home::set_stopped(&home, true)
            {
                log.warn(&format!("cannot note that Sluice was ended: {e}"));
            }
        }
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

/// Couples `AfterAll` with a wakeup notify so tray tooltip refreshes immediately
/// whenever the armed post-download action changes.
#[derive(Clone)]
struct AfterControl {
    all: AfterAll,
    tip_notify: Arc<Notify>,
}

impl AfterControl {
    fn new(all: AfterAll) -> Self {
        Self {
            all,
            tip_notify: Arc::new(Notify::new()),
        }
    }

    fn set(&self, action: AfterAction) {
        self.all.set(action);
        self.tip_notify.notify_one();
    }

    fn run_now(&self) -> Option<AfterAction> {
        let action = self.all.run_now();
        if action.is_some() {
            self.tip_notify.notify_one();
        }
        action
    }
}

fn spawn_event_watcher(
    manager: Manager,
    windows: WindowLauncher,
    log: Arc<Log>,
    live: Live,
    after: AfterControl,
    mut power_rx: mpsc::UnboundedReceiver<AfterAction>,
    quit: QuitSignal,
) {
    let AfterControl {
        all: after_all,
        tip_notify,
    } = after;
    // Subscribe BEFORE listing initial tasks so no event is missed in between.
    let mut events = manager.events();
    let mut state = WatchState::default();
    tokio::spawn(async move {
        // Reconcile restored tasks: queue the questions for AwaitingConfirm,
        // and seed `finished_seen` with already-Done tasks so we do not re-notify them.
        if let Reply::Tasks { tasks } = manager.handle(Command::List).await {
            state.awake.see_all(&tasks);
            state.sync_active_all(&tasks);
            after_all.sync_all(&tasks, screen_busy());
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
            state.maybe_update_tooltip(&after_all, true, Instant::now());
        }
        let mut look_again = tokio::time::interval(LOOK_AGAIN);
        look_again.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let need_tick = !state.questions.is_empty() || after_all.needs_tick();
            let event = tokio::select! {
                event = events.recv() => event,
                Some(action) = power_rx.recv() => {
                    execute_after_action(action, &mut state, &quit, &log);
                    state.maybe_update_tooltip(&after_all, true, Instant::now());
                    continue;
                }
                _ = tip_notify.notified() => {
                    state.maybe_update_tooltip(&after_all, true, Instant::now());
                    continue;
                }
                _ = look_again.tick(), if need_tick => {
                    if !state.questions.is_empty() {
                        ask(&mut state.questions, &windows).await;
                    }
                    let effect = after_all.tick(screen_busy());
                    apply_after_effect(effect, &after_all, &mut state, &windows, &quit, &log);
                    state.maybe_update_tooltip(&after_all, false, Instant::now());
                    continue;
                }
            };
            match event {
                Ok(Event::Task { task }) => {
                    state.awake.see(&task);
                    let count_changed = state.sync_active_task(&task);
                    let effect = handle_task_event(*task, &log, &mut state, &live, &after_all);
                    apply_after_effect(effect, &after_all, &mut state, &windows, &quit, &log);
                    state.maybe_update_tooltip(&after_all, count_changed, Instant::now());
                }
                Ok(Event::Removed { id }) => {
                    state.no_question(id);
                    state.finished_seen.remove(&id);
                    state.under_way.remove(&id);
                    let count_changed = state.remove_active(id);
                    state.awake.forget(id);
                    live.notices.forget(id);
                    log.info(&state.journal.removed(id));
                    let effect = after_all.on_removed(id, screen_busy());
                    apply_after_effect(effect, &after_all, &mut state, &windows, &quit, &log);
                    state.maybe_update_tooltip(&after_all, count_changed, Instant::now());
                }
                Ok(Event::Settings { settings }) => {
                    live.apply(&settings);
                    state.maybe_update_tooltip(&after_all, true, Instant::now());
                }
                Ok(Event::Lagged) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Events were lost: re-list tasks and settings so tray and
                    // confirm windows stay in sync.
                    if let Reply::Tasks { tasks } = manager.handle(Command::List).await {
                        state.awake.see_all(&tasks);
                        state.sync_active_all(&tasks);
                        let effect = after_all.sync_all(&tasks, screen_busy());
                        apply_after_effect(effect, &after_all, &mut state, &windows, &quit, &log);
                        for task in tasks {
                            let effect =
                                handle_task_event(task, &log, &mut state, &live, &after_all);
                            apply_after_effect(
                                effect, &after_all, &mut state, &windows, &quit, &log,
                            );
                        }
                        state.maybe_update_tooltip(&after_all, true, Instant::now());
                    }
                    if let Reply::Settings { settings } = manager.handle(Command::GetSettings).await
                    {
                        live.apply(&settings);
                        state.maybe_update_tooltip(&after_all, true, Instant::now());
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

fn screen_busy() -> bool {
    notify::full_screen_busy(notify::desktop_state())
}

fn apply_after_effect(
    effect: AfterEffect,
    after_all: &AfterAll,
    state: &mut WatchState,
    windows: &WindowLauncher,
    quit: &QuitSignal,
    log: &Arc<Log>,
) {
    match effect {
        AfterEffect::None => {}
        AfterEffect::StartCountdown => {
            let action = after_all.status().action;
            let (title, body) = match action {
                AfterAction::Sleep => (
                    words::t("下载已完成", "Downloads complete"),
                    words::t(
                        "所有下载已完成，将在 60 秒后睡眠。",
                        "All downloads finished. Sleeping in 60 seconds.",
                    ),
                ),
                AfterAction::Shutdown => (
                    words::t("下载已完成", "Downloads complete"),
                    words::t(
                        "所有下载已完成，将在 60 秒后关机。",
                        "All downloads finished. Shutting down in 60 seconds.",
                    ),
                ),
                AfterAction::None => return,
            };
            notify_tray(title, body, None);
            windows.after_all();
        }
        AfterEffect::Execute(action) => {
            execute_after_action(action, state, quit, log);
        }
    }
}

fn execute_after_action(
    action: AfterAction,
    state: &mut WatchState,
    quit: &QuitSignal,
    log: &Arc<Log>,
) {
    if action == AfterAction::None {
        return;
    }
    // Release the Awake power request before asking Windows to sleep or shut down.
    state.awake.release();
    let quit = quit.clone();
    let log = Arc::clone(log);
    tokio::spawn(async move {
        let outcome =
            tokio::task::spawn_blocking(move || crate::after_all::execute_system(action)).await;
        match outcome {
            Ok(Ok(())) => {
                log.info(&format!("after-all: executed {action:?}"));
                if action == AfterAction::Shutdown {
                    // Use SessionEnds so we flush manager state without leaving a `stopped` marker.
                    quit.request(Why::SessionEnds);
                }
            }
            Ok(Err(err)) => {
                log.error(&format!("after-all: cannot execute {action:?}: {err}"));
            }
            Err(err) => {
                log.error(&format!("after-all: power task failed: {err}"));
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
    limit: Arc<Mutex<tray_win::Limit>>,
    notices: Notices,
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
        *self.limit.lock().unwrap_or_else(|e| e.into_inner()) = tray_win::Limit::of(settings);
        if !settings.notify_done && !settings.done_window {
            self.notices.forget_downloads();
        }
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
    notices: Notices,
    log: Arc<Log>,
) -> Arc<dyn Fn(Capture) + Send + Sync> {
    Arc::new(move |capture| {
        let manager = manager.clone();
        let progress = progress.clone();
        let (notices, log) = (notices.clone(), Arc::clone(&log));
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
                let notice = Notice {
                    id: None,
                    outcome: Outcome::Refused,
                    title,
                    body: words::reason(&error),
                    name: String::new(),
                    window: false,
                };
                announce(&notices, notice, &log);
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
    /// Active tasks (`Running | Probing | Merging`) mapped to their latest speed in B/s.
    active_bps: HashMap<TaskId, u64>,
    /// When the tray tooltip was last refreshed.
    last_tip_at: Option<Instant>,
    /// Last `AfterStatus` pushed to the tray tooltip.
    last_after_status: Option<AfterStatus>,
    awake: Awake,
    journal: Journal,
}

fn is_tooltip_active(state: &TaskState) -> bool {
    matches!(
        state,
        TaskState::Running | TaskState::Probing | TaskState::Merging
    )
}

fn should_update_tooltip(
    last_tip_at: Option<Instant>,
    last_after: Option<AfterStatus>,
    current_after: AfterStatus,
    force: bool,
    now: Instant,
) -> bool {
    if force || last_after != Some(current_after) {
        return true;
    }
    last_tip_at.is_none_or(|at| now.saturating_duration_since(at) >= TIP_THROTTLE)
}

impl WatchState {
    fn no_question(&mut self, id: TaskId) {
        if self.confirm_opened.remove(&id) {
            self.questions.answered(id);
        }
    }

    fn sync_active_all(&mut self, tasks: &[TaskView]) -> bool {
        let prev_count = self.active_bps.len();
        self.active_bps.clear();
        for task in tasks {
            if is_tooltip_active(&task.state) {
                self.active_bps.insert(task.id, task.bytes_per_sec);
            }
        }
        self.active_bps.len() != prev_count
    }

    fn sync_active_task(&mut self, task: &TaskView) -> bool {
        let prev_count = self.active_bps.len();
        let prev_total = self.total_bps();
        if is_tooltip_active(&task.state) {
            self.active_bps.insert(task.id, task.bytes_per_sec);
        } else {
            self.active_bps.remove(&task.id);
        }
        self.active_bps.len() != prev_count || (prev_total == 0) != (self.total_bps() == 0)
    }

    fn remove_active(&mut self, id: TaskId) -> bool {
        self.active_bps.remove(&id).is_some()
    }

    fn total_bps(&self) -> u64 {
        self.active_bps
            .values()
            .copied()
            .fold(0u64, u64::saturating_add)
    }

    fn maybe_update_tooltip(&mut self, after_all: &AfterAll, force: bool, now: Instant) {
        let status = after_all.status();
        if !should_update_tooltip(self.last_tip_at, self.last_after_status, status, force, now) {
            return;
        }
        self.last_after_status = Some(status);
        self.last_tip_at = Some(now);
        let tip = tray_win::format_tooltip(
            self.active_bps.len(),
            self.total_bps(),
            status.action,
            status.countdown_secs,
        );
        set_tray_tooltip(&tip);
    }
}

fn handle_task_event(
    task: TaskView,
    log: &Arc<Log>,
    state: &mut WatchState,
    live: &Live,
    after_all: &AfterAll,
) -> AfterEffect {
    if let Some(line) = state.journal.line(&task) {
        log.info(&line);
    }
    if task.state.is_active() {
        live.notices.forget(task.id);
        state.under_way.insert(task.id);
    }
    let mut newly_done = false;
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
                return after_all.on_task(&task, false, screen_busy());
            }
            newly_done = true;
            let path = task.dir.join(&task.file_name);
            mark_finished(&path, log);
            if !live.progress.shows(task.id) {
                let window = live.done_window.load(Ordering::SeqCst);
                if window || live.notify_done.load(Ordering::SeqCst) {
                    let notice = Notice {
                        id: Some(task.id),
                        outcome: Outcome::Finished,
                        title: words::t("下载完成", "Download complete"),
                        body: words::saved(&task.file_name, &task.dir),
                        name: words::short_name(&task.file_name),
                        window,
                    };
                    announce(&live.notices, notice, log);
                }
            }
        }
        TaskState::Failed { error } => {
            state.no_question(task.id);
            if state.under_way.remove(&task.id)
                && !live.progress.shows(task.id)
                && live.notify_done.load(Ordering::SeqCst)
            {
                let name = words::short_name(&task.file_name);
                let notice = Notice {
                    id: Some(task.id),
                    outcome: Outcome::Failed,
                    title: words::t("下载失败", "Download failed"),
                    body: format!("{name}\n{}", words::reason(error)),
                    name,
                    window: false,
                };
                announce(&live.notices, notice, log);
            }
        }
        _ => {
            state.no_question(task.id);
        }
    }
    after_all.on_task(&task, newly_done, screen_busy())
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

/// Notifications and finished windows, which stay away from games and films.
fn notices(windows: WindowLauncher) -> Notices {
    let free = || notify::may_announce(notify::desktop_state());
    Notices::new(ANNOUNCE_AGAIN, free, move |say| match say {
        Say::Window(id) => windows.done(id),
        Say::Text { title, body, focus } => notify_tray(&title, &body, focus),
    })
}

fn announce(notices: &Notices, notice: Notice, log: &Arc<Log>) {
    let (notices, log) = (notices.clone(), Arc::clone(log));
    tokio::spawn(async move {
        let what = if notice.window {
            "finished window"
        } else {
            "notification"
        };
        if !notices.add(notice).await {
            log.info(&format!(
                "{what} held back: full-screen program or quiet time"
            ));
        }
    });
}

/// What the service finds around it, and what it can prepare there.
struct Computer {
    home: PathBuf,
    exe: PathBuf,
    exe_dir: Option<PathBuf>,
    program_dir: Option<PathBuf>,
    /// There once the browser extension has called.
    mark: PathBuf,
    extension: AtomicBool,
    log: Arc<Log>,
}

impl Computer {
    fn new(
        home: &std::path::Path,
        exe_dir: Option<PathBuf>,
        program_dir: Option<PathBuf>,
        log: Arc<Log>,
    ) -> Self {
        let mark = home.join("extension-seen");
        Self {
            home: home.to_path_buf(),
            exe: std::env::current_exe().unwrap_or_default(),
            exe_dir,
            program_dir,
            extension: AtomicBool::new(mark.exists()),
            mark,
            log,
        }
    }

    fn extension_root(&self) -> PathBuf {
        crate::extension::root_dir(
            &self.home,
            self.exe_dir.as_deref(),
            self.program_dir.as_deref(),
        )
    }

    fn found(&self, after_all: &AfterAll) -> Surroundings {
        let root = self.extension_root();
        Surroundings {
            startup: crate::startup::now(&self.exe),
            ffmpeg: crate::tools::find_ffmpeg(self.exe_dir.as_deref()).is_some(),
            extension: self.extension.load(Ordering::SeqCst),
            extension_dir: Some(crate::extension::folder(&root)),
            extension_version: crate::extension::current_version(&root),
            after: after_all.status(),
        }
    }

    fn unpack_extension(&self) -> Result<()> {
        let root = self.extension_root();
        crate::extension::unpack_embedded(&root, crate::update::VERSION)
            .map_err(|e| Error::new(ErrorKind::Io, format!("无法解压浏览器扩展：{e}")))?;
        // Write `com.wazixuan.sluice.json` into `program_dir` only for installed copies;
        // non-installed copies keep it in `home` so `exe_dir` is never mistaken for `INSTALLED`.
        let host_exe = self
            .exe_dir
            .as_ref()
            .map(|d| d.join("sluice-host.exe"))
            .filter(|p| p.is_file());
        if let Some(host_exe) = host_exe {
            let manifest_dir = self.program_dir.as_deref().unwrap_or(&self.home);
            if let Err(e) = crate::host_file::ensure(manifest_dir, &host_exe) {
                self.log
                    .warn(&format!("cannot register native messaging host: {e}"));
            }
        } else {
            self.log.warn(
                "sluice-host.exe not found beside sluice.exe; skipped native host registration",
            );
        }
        self.log.info(&format!(
            "unpacked browser extension {} to {}",
            crate::update::VERSION,
            crate::extension::folder(&root).display()
        ));
        Ok(())
    }

    fn set_startup(&self, on: bool) -> Result<()> {
        if crate::startup::now(&self.exe) == Startup::Unavailable {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法更改开机启动：当前运行方式不支持",
            ));
        }
        crate::startup::set(&self.exe, on)
            .map_err(|e| Error::new(ErrorKind::Io, format!("无法更改开机启动：{e}")))
    }

    fn extension_here(&self) -> Result<()> {
        if !self.extension.swap(true, Ordering::SeqCst) {
            // Without the mark it is found again after the next start.
            let _ = std::fs::write(&self.mark, b"");
        }
        Ok(())
    }
}

async fn tray_loop(
    mut rx: mpsc::UnboundedReceiver<tray_win::TrayEvent>,
    manager: Manager,
    windows: WindowLauncher,
    quit: QuitSignal,
    capture: Arc<Mutex<CaptureMode>>,
    after: AfterControl,
    log: Arc<Log>,
) {
    while let Some(event) = rx.recv().await {
        match event {
            tray_win::TrayEvent::Open => windows.show(),
            tray_win::TrayEvent::OpenTask(id) => windows.show_task(id),
            tray_win::TrayEvent::PauseAll => pause_all(&manager, &log).await,
            tray_win::TrayEvent::ResumeAll => resume_all(&manager, &log).await,
            tray_win::TrayEvent::SetCapture(mode) => {
                set_capture(&manager, &capture, mode, &log).await
            }
            tray_win::TrayEvent::SetAfterAction(action) => after.set(action),
            tray_win::TrayEvent::ToggleLimit => toggle_limit(&manager, &log).await,
            tray_win::TrayEvent::Quit => {
                quit.request(Why::Asked);
                break;
            }
            tray_win::TrayEvent::SessionEnding => {
                quit.request(Why::SessionEnds);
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

async fn toggle_limit(manager: &Manager, log: &Arc<Log>) {
    let Reply::Settings { mut settings } = manager.handle(Command::GetSettings).await else {
        return;
    };
    let limit = tray_win::Limit::of(&settings);
    settings.speed_limit = if limit.on { 0 } else { limit.value };
    let only = Some(vec!["speed_limit".into()]);
    let change = Command::SetSettings { settings, only };
    if let Reply::Error { error } = manager.handle(change).await {
        log.warn(&format!("cannot save the speed limit: {}", error.message));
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
    computer: Arc<Computer>,
    after: AfterControl,
    power_tx: mpsc::UnboundedSender<AfterAction>,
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
            command @ (Command::Surroundings
            | Command::UnpackExtension
            | Command::SetStartup { .. }
            | Command::SetAfterAction { .. }
            | Command::RunAfterActionNow
            | Command::ExtensionHere) => {
                let computer = Arc::clone(&self.computer);
                let after = self.after.clone();
                let power_tx = self.power_tx.clone();
                Box::pin(async move {
                    let look = move || {
                        match command {
                            Command::UnpackExtension => computer.unpack_extension(),
                            Command::SetStartup { on } => computer.set_startup(on),
                            Command::SetAfterAction { action } => {
                                after.set(action);
                                Ok(())
                            }
                            Command::RunAfterActionNow => {
                                if let Some(action) = after.run_now() {
                                    let _ = power_tx.send(action);
                                }
                                Ok(())
                            }
                            Command::ExtensionHere => computer.extension_here(),
                            _ => Ok(()),
                        }
                        .map(|()| computer.found(&after.all))
                    };
                    match tokio::task::spawn_blocking(look).await {
                        Ok(Ok(found)) => Reply::Surroundings { found },
                        Ok(Err(error)) => Reply::Error { error },
                        Err(e) => Reply::Error {
                            error: Error::new(ErrorKind::Internal, e.to_string()),
                        },
                    }
                })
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

    #[test]
    fn watch_state_tracks_active_speeds_and_throttles_tooltip_updates() {
        use crate::journal::tests::task;

        let mut state = WatchState::default();
        let mut t1 = task(1, TaskState::Running);
        t1.bytes_per_sec = 1000;
        let mut t2 = task(2, TaskState::Probing);
        t2.bytes_per_sec = 250;
        let mut t3 = task(3, TaskState::Merging);
        t3.bytes_per_sec = 500;
        let mut queued = task(4, TaskState::Queued);
        queued.bytes_per_sec = 9999;

        assert!(state.sync_active_all(&[t1.clone(), t2.clone(), t3, queued]));
        assert_eq!(state.active_bps.len(), 3);
        assert_eq!(state.total_bps(), 1750);

        // Speed change without count change returns false.
        t1.bytes_per_sec = 2000;
        assert!(!state.sync_active_task(&t1));
        assert_eq!(state.total_bps(), 2750);

        // Transitioning to Paused changes count and drops speed.
        t2.state = TaskState::Paused;
        assert!(state.sync_active_task(&t2));
        assert_eq!(state.active_bps.len(), 2);
        assert_eq!(state.total_bps(), 2500);

        assert!(state.remove_active(TaskId(1)));
        assert!(!state.remove_active(TaskId(1)));
        assert_eq!(state.active_bps.len(), 1);
        assert_eq!(state.total_bps(), 500);

        let idle = AfterStatus {
            action: AfterAction::None,
            countdown_secs: None,
        };
        let sleep = AfterStatus {
            action: AfterAction::Sleep,
            countdown_secs: None,
        };
        let t0 = Instant::now();
        assert!(should_update_tooltip(None, None, idle, false, t0));
        assert!(!should_update_tooltip(
            Some(t0),
            Some(idle),
            idle,
            false,
            t0 + Duration::from_millis(1999)
        ));
        assert!(should_update_tooltip(
            Some(t0),
            Some(idle),
            idle,
            false,
            t0 + TIP_THROTTLE
        ));
        assert!(should_update_tooltip(
            Some(t0),
            Some(idle),
            idle,
            true,
            t0 + Duration::from_millis(100)
        ));
        assert!(should_update_tooltip(
            Some(t0),
            Some(idle),
            sleep,
            false,
            t0 + Duration::from_millis(100)
        ));
    }
}
