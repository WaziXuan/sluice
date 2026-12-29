//! Windows tray icon: a hidden top-level window (so Explorer restart and
//! session-end messages reach us), a popup menu, and balloon notifications.
//! Every `unsafe` call lives in this file with a `// SAFETY:` note.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sluice_core::protocol::AfterAction;
use sluice_core::{CaptureMode, Settings, TaskId};

use crate::words::t;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION, NIN_BALLOONUSERCLICK, NIN_SELECT, NOTIFYICON_VERSION, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuRadioItem, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, HMENU, IDI_APPLICATION, IMAGE_ICON, LR_SHARED, LoadIconW, LoadImageW,
    MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON,
    SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_ENDSESSION, WM_LBUTTONUP, WM_NCCREATE, WM_NULL,
    WM_QUERYENDSESSION, WM_QUIT, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// What the tray asks the daemon to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    OpenTask(TaskId),
    PauseAll,
    ResumeAll,
    SetCapture(CaptureMode),
    SetAfterAction(AfterAction),
    /// Turns the speed limit on or off.
    ToggleLimit,
    Quit,
    /// Windows is ending the session; finish shutdown quickly.
    SessionEnding,
}

type Callback = Arc<dyn Fn(TrayEvent) + Send + Sync + 'static>;

const WM_TRAY: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
/// `NIN_KEYSELECT` is not exported by every windows-sys version; it is WM_USER + 1.
const NIN_KEYSELECT: u32 = 0x0401;

/// How long Windows waits for us at the end of the session. It ends programs that take
/// 5 s, and as soon as they answered.
const SAVE_WAIT: Duration = Duration::from_millis(4500);

const MENU_OPEN: u32 = 101;
const MENU_PAUSE_ALL: u32 = 102;
const MENU_RESUME_ALL: u32 = 103;
const MENU_CAPTURE_ASK: u32 = 104;
const MENU_CAPTURE_DIRECT: u32 = 105;
const MENU_CAPTURE_OFF: u32 = 106;
const MENU_QUIT: u32 = 107;
const MENU_LIMIT: u32 = 108;
const MENU_AFTER_NONE: u32 = 109;
const MENU_AFTER_SLEEP: u32 = 110;
const MENU_AFTER_SHUTDOWN: u32 = 111;

/// The speed limit in the menu, in bytes per second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub on: bool,
    /// The one now, or the one that a click brings back.
    pub value: u64,
}

impl Limit {
    const FIRST: u64 = 1024 * 1024;

    pub fn of(settings: &Settings) -> Self {
        let known = [settings.speed_limit, settings.last_limit];
        Self {
            on: settings.speed_limit > 0,
            value: known.into_iter().find(|v| *v > 0).unwrap_or(Self::FIRST),
        }
    }

    fn text(self) -> String {
        let kb = self.value / 1024;
        let speed = match kb {
            0..1024 => format!("{} KB/s", kb.max(1)),
            _ if kb.is_multiple_of(1024) => format!("{} MB/s", kb / 1024),
            _ => format!("{:.1} MB/s", kb as f64 / 1024.0),
        };
        t("限速 ({speed})(&L)", "&Limit speed ({speed})").replace("{speed}", &speed)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], text: &str) {
    let mut at = 0;
    for c in text.chars() {
        // Half of a character that takes two places would be shown as a box.
        if at + c.len_utf16() >= N {
            break;
        }
        at += c.encode_utf16(&mut dst[at..]).len();
    }
    dst[at] = 0;
}

/// Set once every download has stopped and is saved.
#[derive(Default)]
struct Saved {
    yes: Mutex<bool>,
    changed: Condvar,
}

impl Saved {
    fn set(&self) {
        *self.yes.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }

    fn wait(&self, limit: Duration) {
        let yes = self.yes.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.changed.wait_timeout_while(yes, limit, |yes| !*yes);
    }
}

struct TrayShared {
    cb: Callback,
    saved: Arc<Saved>,
    capture: Arc<Mutex<CaptureMode>>,
    limit: Arc<Mutex<Limit>>,
    after: Arc<Mutex<AfterAction>>,
    tip: Arc<Mutex<String>>,
    balloon_task: Arc<Mutex<Option<TaskId>>>,
    taskbar_created: AtomicU32,
    menu_open: AtomicBool,
}

fn format_speed(bps: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let v = bps as f64;
    if v >= GB || (v / MB * 10.0).round() >= 10240.0 {
        format!("{:.1} GB/s", (v / GB).max(1.0))
    } else if v >= MB || (v / KB).round() >= 1024.0 {
        format!("{:.1} MB/s", (v / MB).max(1.0))
    } else {
        format!("{:.0} KB/s", (v / KB).max(1.0))
    }
}

fn update_stored_tip(stored: &Mutex<String>, tip: &str) -> bool {
    let mut current = stored.lock().unwrap_or_else(|e| e.into_inner());
    if *current == tip {
        return false;
    }
    current.clear();
    current.push_str(tip);
    true
}

/// Formats the tray hover tooltip for the current activity and post-download state.
pub fn format_tooltip(
    active_count: usize,
    total_bps: u64,
    after: AfterAction,
    countdown_secs: Option<u8>,
) -> String {
    let mut tip = match (active_count, total_bps) {
        (0, _) => "Sluice".to_string(),
        (n, 0) => t("Sluice · {n} 个进行中", "Sluice · {n} active").replace("{n}", &n.to_string()),
        (n, bps) => t(
            "Sluice · {speed} · {n} 个进行中",
            "Sluice · {speed} · {n} active",
        )
        .replace("{speed}", &format_speed(bps))
        .replace("{n}", &n.to_string()),
    };
    let after_text = match (after, countdown_secs) {
        (AfterAction::None, _) => None,
        (AfterAction::Sleep, Some(secs)) => {
            Some(t("{s} 秒后睡眠", "Sleep in {s} s").replace("{s}", &secs.to_string()))
        }
        (AfterAction::Shutdown, Some(secs)) => {
            Some(t("{s} 秒后关机", "Shut down in {s} s").replace("{s}", &secs.to_string()))
        }
        (AfterAction::Sleep, None) => Some(t("完成后睡眠", "Sleep when done").to_string()),
        (AfterAction::Shutdown, None) => Some(t("完成后关机", "Shut down when done").to_string()),
    };
    if let Some(after_text) = after_text {
        tip.push_str(" · ");
        tip.push_str(&after_text);
    }
    tip
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuChoice {
    Capture(CaptureMode),
    After(AfterAction),
}

fn action_for(id: u32) -> Option<(TrayEvent, Option<MenuChoice>)> {
    match id {
        MENU_OPEN => Some((TrayEvent::Open, None)),
        MENU_PAUSE_ALL => Some((TrayEvent::PauseAll, None)),
        MENU_RESUME_ALL => Some((TrayEvent::ResumeAll, None)),
        MENU_CAPTURE_ASK => Some((
            TrayEvent::SetCapture(CaptureMode::Ask),
            Some(MenuChoice::Capture(CaptureMode::Ask)),
        )),
        MENU_CAPTURE_DIRECT => Some((
            TrayEvent::SetCapture(CaptureMode::Direct),
            Some(MenuChoice::Capture(CaptureMode::Direct)),
        )),
        MENU_CAPTURE_OFF => Some((
            TrayEvent::SetCapture(CaptureMode::Off),
            Some(MenuChoice::Capture(CaptureMode::Off)),
        )),
        MENU_AFTER_NONE => Some((
            TrayEvent::SetAfterAction(AfterAction::None),
            Some(MenuChoice::After(AfterAction::None)),
        )),
        MENU_AFTER_SLEEP => Some((
            TrayEvent::SetAfterAction(AfterAction::Sleep),
            Some(MenuChoice::After(AfterAction::Sleep)),
        )),
        MENU_AFTER_SHUTDOWN => Some((
            TrayEvent::SetAfterAction(AfterAction::Shutdown),
            Some(MenuChoice::After(AfterAction::Shutdown)),
        )),
        MENU_LIMIT => Some((TrayEvent::ToggleLimit, None)),
        MENU_QUIT => Some((TrayEvent::Quit, None)),
        _ => None,
    }
}

fn apply_choice(shared: &TrayShared, choice: Option<MenuChoice>) {
    match choice {
        Some(MenuChoice::Capture(mode)) => {
            *shared.capture.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        }
        Some(MenuChoice::After(action)) => {
            *shared.after.lock().unwrap_or_else(|e| e.into_inner()) = action;
        }
        None => {}
    }
}

/// Handle to a running tray icon. Dropping it does not stop the thread; call
/// [`TrayHandle::stop`] then [`TrayHandle::join`] for an orderly shutdown.
pub struct TrayHandle {
    stop: Arc<AtomicBool>,
    hwnd_bits: Arc<AtomicUsize>,
    saved: Arc<Saved>,
    tip: Arc<Mutex<String>>,
    balloon_task: Arc<Mutex<Option<TaskId>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl TrayHandle {
    /// Adds the icon on its own thread. `capture`, `limit` and `after` are the shared menu state.
    pub fn spawn(
        cb: Callback,
        capture: Arc<Mutex<CaptureMode>>,
        limit: Arc<Mutex<Limit>>,
        after: Arc<Mutex<AfterAction>>,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let hwnd_bits = Arc::new(AtomicUsize::new(0));
        let stop_thread = Arc::clone(&stop);
        let hwnd_thread = Arc::clone(&hwnd_bits);
        let saved = Arc::<Saved>::default();
        let tip = Arc::new(Mutex::new("Sluice".to_string()));
        let balloon_task = Arc::new(Mutex::new(None));
        let shared = TrayShared {
            cb,
            saved: Arc::clone(&saved),
            capture,
            limit,
            after,
            tip: Arc::clone(&tip),
            balloon_task: Arc::clone(&balloon_task),
            taskbar_created: AtomicU32::new(0),
            menu_open: AtomicBool::new(false),
        };
        let join = std::thread::Builder::new()
            .name("sluice-tray".to_string())
            .spawn(move || run_loop(shared, stop_thread, hwnd_thread))?;
        Ok(Self {
            stop,
            hwnd_bits,
            saved,
            tip,
            balloon_task,
            join: Mutex::new(Some(join)),
        })
    }

    /// Everything is saved: Windows may end the session.
    pub fn saved(&self) {
        self.saved.set();
    }

    /// Asks the tray thread to remove the icon and exit.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let hwnd = self.hwnd_bits.load(Ordering::SeqCst) as HWND;
        if !hwnd.is_null() {
            // SAFETY: the HWND belongs to the tray thread's live window; WM_CLOSE
            // is posted, never sent, so no cross-thread reentrancy happens.
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
    }

    /// Waits for the tray thread to finish after `stop`.
    pub fn join(&self) {
        let handle = self.join.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    /// Updates the tray icon hover tooltip when the text changed.
    pub fn set_tooltip(&self, tip: &str) {
        if !update_stored_tip(&self.tip, tip) {
            return;
        }
        let hwnd = self.hwnd_bits.load(Ordering::SeqCst) as HWND;
        if hwnd.is_null() {
            return;
        }
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        copy_wide(&mut data.szTip, tip);
        // SAFETY: `data` is fully initialized and names our own icon.
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// Shows a balloon from the tray icon. Safe to call from any thread.
    pub fn notify(&self, title: &str, body: &str, focus: Option<TaskId>) {
        *self.balloon_task.lock().unwrap_or_else(|e| e.into_inner()) = focus;
        let hwnd = self.hwnd_bits.load(Ordering::SeqCst) as HWND;
        if hwnd.is_null() {
            return;
        }
        let tip = self.tip.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut data = icon_data(hwnd);
        data.uFlags = NIF_INFO | NIF_ICON | NIF_TIP;
        copy_wide(&mut data.szInfoTitle, title);
        copy_wide(&mut data.szInfo, body);
        data.dwInfoFlags = NIIF_INFO;
        copy_wide(&mut data.szTip, &tip);
        // SAFETY: `data` is fully initialized and names our own icon.
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    // SAFETY: the exe's own icon is resource 1 (see build.rs); a shared icon is owned by the
    // system, and so is the stock one that stands in where the exe has none.
    data.hIcon = unsafe {
        let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let exe = GetModuleHandleW(std::ptr::null());
        let own = LoadImageW(
            exe,
            std::ptr::without_provenance(1),
            IMAGE_ICON,
            w,
            h,
            LR_SHARED,
        );
        if own.is_null() {
            LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
        } else {
            own
        }
    };
    data
}

fn add_icon(shared: &TrayShared, hwnd: HWND) {
    let tip = shared.tip.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    copy_wide(&mut data.szTip, &tip);
    // SAFETY: `data` is a valid NOTIFYICONDATAW for our hidden window.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    if added != 0 {
        // v3 callbacks use NIN_SELECT instead of raw mouse messages.
        data.Anonymous.uVersion = NOTIFYICON_VERSION;
        // SAFETY: same valid structure, version field updated.
        unsafe {
            Shell_NotifyIconW(NIM_SETVERSION, &data);
        }
    }
}

fn remove_icon(hwnd: HWND) {
    let data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    // SAFETY: `data` names the icon added for this window.
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

#[derive(Debug, PartialEq)]
enum Item {
    /// What a click on the symbol does as well, in bold.
    Main(u32, &'static str),
    Do(u32, &'static str),
    /// Something that is on or off.
    Check(u32, String, bool),
    Line,
    /// One of these is chosen: the first number, the last and the one now.
    Choice(&'static str, [(u32, &'static str); 3], u32),
}

/// The same words as in the window. The letter after `&` picks the line on the keyboard.
fn menu(capture: CaptureMode, limit: Limit, after: AfterAction) -> [Item; 10] {
    let now = match capture {
        CaptureMode::Ask => MENU_CAPTURE_ASK,
        CaptureMode::Direct => MENU_CAPTURE_DIRECT,
        CaptureMode::Off => MENU_CAPTURE_OFF,
    };
    let ways = [
        (MENU_CAPTURE_ASK, t("先询问(&A)", "&Ask first")),
        (MENU_CAPTURE_DIRECT, t("直接下载(&D)", "Start &right away")),
        (MENU_CAPTURE_OFF, t("不接管(&L)", "&Leave to the browser")),
    ];
    let after_now = match after {
        AfterAction::None => MENU_AFTER_NONE,
        AfterAction::Sleep => MENU_AFTER_SLEEP,
        AfterAction::Shutdown => MENU_AFTER_SHUTDOWN,
    };
    let after_ways = [
        (MENU_AFTER_NONE, t("无(&N)", "&None")),
        (MENU_AFTER_SLEEP, t("睡眠(&S)", "&Sleep")),
        (MENU_AFTER_SHUTDOWN, t("关机(&D)", "Shut &down")),
    ];
    [
        Item::Main(MENU_OPEN, t("打开主窗口(&O)", "&Open Sluice")),
        Item::Line,
        Item::Do(MENU_RESUME_ALL, t("全部继续(&R)", "&Resume all")),
        Item::Do(MENU_PAUSE_ALL, t("全部暂停(&P)", "&Pause all")),
        Item::Line,
        Item::Check(MENU_LIMIT, limit.text(), limit.on),
        Item::Choice(t("接管浏览器下载(&B)", "&Browser downloads"), ways, now),
        Item::Choice(
            t("下载完成后(&A)", "&After downloads finish"),
            after_ways,
            after_now,
        ),
        Item::Line,
        Item::Do(MENU_QUIT, t("退出(&X)", "E&xit")),
    ]
}

/// The menu for Windows. Whoever gets it destroys it.
fn build_menu(items: &[Item]) -> Option<HMENU> {
    // SAFETY: the menus are made here, and each text outlives the call that copies it.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        let add = |menu, flags, id: usize, text: &str| {
            AppendMenuW(menu, flags, id, wide(text).as_ptr());
        };
        for item in items {
            match item {
                Item::Line => {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                }
                Item::Do(id, text) => add(menu, MF_STRING, *id as usize, text),
                Item::Check(id, text, on) => {
                    let tick = if *on { MF_CHECKED } else { 0 };
                    add(menu, MF_STRING | tick, *id as usize, text);
                }
                Item::Main(id, text) => {
                    add(menu, MF_STRING, *id as usize, text);
                    SetMenuDefaultItem(menu, *id, 0);
                }
                Item::Choice(text, ways, now) => {
                    let sub = CreatePopupMenu();
                    if sub.is_null() {
                        continue;
                    }
                    for (id, text) in ways {
                        add(sub, MF_STRING, *id as usize, text);
                    }
                    let (first, last) = (ways[0].0, ways[2].0);
                    CheckMenuRadioItem(sub, first, last, *now, MF_BYCOMMAND);
                    if AppendMenuW(menu, MF_POPUP, sub as usize, wide(text).as_ptr()) == 0 {
                        DestroyMenu(sub);
                    }
                }
            }
        }
        Some(menu)
    }
}

/// Where the menu opens: at the mouse, or at the symbol when the keyboard asked for it.
fn menu_place(hwnd: HWND, by_keyboard: bool) -> POINT {
    let mut point = POINT { x: 0, y: 0 };
    let symbol = NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    let mut r = RECT::default();
    // SAFETY: structs that are valid for the calls and state their size.
    unsafe {
        if by_keyboard && Shell_NotifyIconGetRect(&symbol, &mut r) >= 0 {
            return POINT {
                x: (r.left + r.right) / 2,
                y: r.top,
            };
        }
        GetCursorPos(&mut point);
    }
    point
}

fn show_menu(shared: &TrayShared, hwnd: HWND, by_keyboard: bool) {
    // Its own loop goes on giving messages to this window.
    if shared.menu_open.swap(true, Ordering::SeqCst) {
        return;
    }
    let capture = *shared.capture.lock().unwrap_or_else(|e| e.into_inner());
    let limit = *shared.limit.lock().unwrap_or_else(|e| e.into_inner());
    let after = *shared.after.lock().unwrap_or_else(|e| e.into_inner());
    let mut chosen = 0;
    if let Some(menu) = build_menu(&menu(capture, limit, after)) {
        let point = menu_place(hwnd, by_keyboard);
        // SAFETY: the menu was made on this thread and is destroyed once.
        unsafe {
            // Required so the popup menu closes when the user clicks elsewhere.
            SetForegroundWindow(hwnd);
            chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                point.x,
                point.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
        }
    }
    shared.menu_open.store(false, Ordering::SeqCst);
    if let Some((event, choice)) = action_for(chosen as u32) {
        apply_choice(shared, choice);
        (shared.cb)(event);
    }
}

/// What a message from the symbol asks for.
#[derive(Debug, PartialEq)]
enum Wish {
    Open,
    BalloonClick,
    Menu { by_keyboard: bool },
}

fn wish(event: u32) -> Option<Wish> {
    match event {
        WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => Some(Wish::Open),
        // A click on a notification opens the referenced task when one is attached.
        NIN_BALLOONUSERCLICK => Some(Wish::BalloonClick),
        WM_RBUTTONUP => Some(Wish::Menu { by_keyboard: false }),
        WM_CONTEXTMENU => Some(Wish::Menu { by_keyboard: true }),
        _ => None,
    }
}

fn balloon_event(balloon_task: &Mutex<Option<TaskId>>) -> TrayEvent {
    match balloon_task
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        Some(id) => TrayEvent::OpenTask(id),
        None => TrayEvent::Open,
    }
}

/// The hidden window that gets the messages. `shared` must outlive it.
fn create_window(shared: *mut TrayShared) -> HWND {
    let class_name = wide("SluiceTrayWindow");
    let title = wide("Sluice");
    let instance: windows_sys::Win32::Foundation::HINSTANCE = std::ptr::null_mut();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    // SAFETY: the class name and struct are valid for this call. Re-registering
    // an existing class is harmless.
    unsafe {
        RegisterClassExW(&wc);
    }
    // SAFETY: `shared` stays alive for as long as the window; CreateWindowExW only
    // stores the pointer. A message-only popup is never shown on screen.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            shared.cast::<core::ffi::c_void>(),
        )
    }
}

fn run_loop(shared: TrayShared, stop: Arc<AtomicBool>, hwnd_bits: Arc<AtomicUsize>) {
    let shared = Box::into_raw(Box::new(shared));
    let hwnd = create_window(shared);
    if hwnd.is_null() {
        // SAFETY: the pointer came from Box::into_raw above and was not stored.
        unsafe {
            drop(Box::from_raw(shared));
        }
        return;
    }
    hwnd_bits.store(hwnd as usize, Ordering::SeqCst);
    // SAFETY: `shared` is alive for as long as this loop runs.
    let shared_ref = unsafe { &*shared };
    let taskbar_msg = wide("TaskbarCreated");
    // SAFETY: the string is NUL-terminated and only read during this call.
    let registered = unsafe { RegisterWindowMessageW(taskbar_msg.as_ptr()) };
    shared_ref
        .taskbar_created
        .store(registered, Ordering::SeqCst);
    add_icon(shared_ref, hwnd);
    if !stop.load(Ordering::SeqCst) {
        let mut msg = MSG::default();
        loop {
            // SAFETY: `msg` is a valid out pointer for GetMessageW.
            let result = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
            if result == 0 || result == -1 {
                break;
            }
            // SAFETY: `msg` was filled by GetMessageW for this thread.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if msg.message == WM_QUIT || stop.load(Ordering::SeqCst) {
                break;
            }
        }
    }
    remove_icon(hwnd);
    // SAFETY: window and payload belong to this thread.
    unsafe {
        DestroyWindow(hwnd);
        drop(Box::from_raw(shared));
    }
    hwnd_bits.store(0, Ordering::SeqCst);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: WM_NCCREATE passes a valid CREATESTRUCTW pointer as lparam.
        let create = unsafe {
            &*(lparam as *const windows_sys::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        // SAFETY: storing the payload pointer for later messages on this window.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        return 1;
    }
    // SAFETY: the pointer was set in WM_NCCREATE and lives until after DestroyWindow.
    let shared = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const TrayShared;
    if shared.is_null() {
        // SAFETY: default handling before the payload exists.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: the payload outlives every message dispatched to this window.
    let shared = unsafe { &*shared };
    let taskbar_created = shared.taskbar_created.load(Ordering::SeqCst);
    if taskbar_created != 0 && msg == taskbar_created {
        // Explorer restarted: the old icon is gone, add it again.
        remove_icon(hwnd);
        add_icon(shared, hwnd);
        return 0;
    }
    match msg {
        WM_TRAY => {
            match wish((lparam as u32) & 0xFFFF) {
                Some(Wish::Open) => (shared.cb)(TrayEvent::Open),
                Some(Wish::BalloonClick) => (shared.cb)(balloon_event(&shared.balloon_task)),
                Some(Wish::Menu { by_keyboard }) => show_menu(shared, hwnd, by_keyboard),
                None => {}
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as u32;
            if let Some((event, choice)) = action_for(id) {
                apply_choice(shared, choice);
                (shared.cb)(event);
            }
            0
        }
        // Only a question: another program may still say no, and then nothing ends.
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                (shared.cb)(TrayEvent::SessionEnding);
                shared.saved.wait(SAVE_WAIT);
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: ends this thread's message loop via WM_QUIT.
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        WM_DESTROY => 0,
        _ => {
            // SAFETY: default handling for unhandled messages.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(action_for(MENU_OPEN), Some((TrayEvent::Open, None)));
        assert_eq!(
            action_for(MENU_PAUSE_ALL),
            Some((TrayEvent::PauseAll, None))
        );
        assert_eq!(
            action_for(MENU_RESUME_ALL),
            Some((TrayEvent::ResumeAll, None))
        );
        assert_eq!(
            action_for(MENU_CAPTURE_OFF),
            Some((
                TrayEvent::SetCapture(CaptureMode::Off),
                Some(MenuChoice::Capture(CaptureMode::Off))
            ))
        );
        assert_eq!(
            action_for(MENU_AFTER_SLEEP),
            Some((
                TrayEvent::SetAfterAction(AfterAction::Sleep),
                Some(MenuChoice::After(AfterAction::Sleep))
            ))
        );
        assert_eq!(action_for(MENU_QUIT), Some((TrayEvent::Quit, None)));
        assert_eq!(action_for(9999), None);
    }

    #[test]
    fn the_menu_is_built_as_it_is_described() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetMenuDefaultItem, GetMenuItemCount, GetMenuState, GetSubMenu,
        };
        let mut limit = Limit {
            on: false,
            value: 1536 * 1024,
        };
        for ((mode, now), (after, after_now)) in [
            (CaptureMode::Ask, MENU_CAPTURE_ASK),
            (CaptureMode::Direct, MENU_CAPTURE_DIRECT),
            (CaptureMode::Off, MENU_CAPTURE_OFF),
        ]
        .into_iter()
        .zip([
            (AfterAction::None, MENU_AFTER_NONE),
            (AfterAction::Sleep, MENU_AFTER_SLEEP),
            (AfterAction::Shutdown, MENU_AFTER_SHUTDOWN),
        ]) {
            // Never shown.
            let built = build_menu(&menu(mode, limit, after)).expect("menu");
            // SAFETY: a menu of this thread, destroyed once.
            unsafe {
                assert_eq!(GetMenuItemCount(built), 10);
                assert_eq!(GetMenuDefaultItem(built, 0, 0), MENU_OPEN);
                let ticked = GetMenuState(built, MENU_LIMIT, MF_BYCOMMAND) & MF_CHECKED != 0;
                assert_eq!(ticked, limit.on);
                let ways = GetSubMenu(built, 6);
                for id in MENU_CAPTURE_ASK..=MENU_CAPTURE_OFF {
                    let on = GetMenuState(ways, id, MF_BYCOMMAND) & MF_CHECKED != 0;
                    assert_eq!(on, id == now, "{mode:?} {id}");
                }
                let after_ways = GetSubMenu(built, 7);
                for id in MENU_AFTER_NONE..=MENU_AFTER_SHUTDOWN {
                    let on = GetMenuState(after_ways, id, MF_BYCOMMAND) & MF_CHECKED != 0;
                    assert_eq!(on, id == after_now, "{after:?} {id}");
                }
                DestroyMenu(built);
            }
            limit.on = !limit.on;
        }
    }

    #[test]
    fn a_letter_picks_one_line_and_every_line_does_something() {
        let limit = Limit::of(&Settings::default());
        let items = menu(CaptureMode::Ask, limit, AfterAction::None);
        let letter = |text: &str| {
            let (_, after) = text.split_once('&').expect(text);
            after.chars().next().unwrap().to_ascii_lowercase()
        };
        let different = |texts: &[&str]| {
            let mut letters: Vec<_> = texts.iter().map(|t| letter(t)).collect();
            letters.sort_unstable();
            letters.dedup();
            assert_eq!(letters.len(), texts.len(), "{texts:?}");
        };
        let mut top = Vec::new();
        for item in &items {
            match item {
                Item::Line => {}
                Item::Main(id, text) | Item::Do(id, text) => {
                    assert!(action_for(*id).is_some());
                    top.push(*text);
                }
                Item::Check(id, text, _) => {
                    assert!(action_for(*id).is_some());
                    top.push(text);
                }
                Item::Choice(text, ways, _) => {
                    top.push(*text);
                    assert!(ways.iter().all(|(id, _)| action_for(*id).is_some()));
                    different(&ways.map(|(_, text)| text));
                }
            }
        }
        different(&top);
    }

    #[test]
    fn the_limit_offers_what_was_last_used() {
        let of = |speed_limit, last_limit| {
            Limit::of(&Settings {
                speed_limit,
                last_limit,
                ..Settings::default()
            })
        };
        let mb = 1024 * 1024;
        for (now, last, on, value, text) in [
            (0, 0, false, mb, "1 MB/s"),
            (0, 512 * 1024, false, 512 * 1024, "512 KB/s"),
            (3 * mb / 2, mb, true, 3 * mb / 2, "1.5 MB/s"),
        ] {
            let limit = of(now, last);
            assert_eq!(limit, Limit { on, value });
            assert!(limit.text().contains(text), "{}", limit.text());
        }
    }

    #[test]
    fn keys_and_notifications_are_answered_too() {
        assert_eq!(wish(WM_LBUTTONUP), Some(Wish::Open));
        assert_eq!(wish(NIN_SELECT), Some(Wish::Open));
        assert_eq!(wish(NIN_KEYSELECT), Some(Wish::Open));
        assert_eq!(wish(NIN_BALLOONUSERCLICK), Some(Wish::BalloonClick));
        assert_eq!(wish(WM_CONTEXTMENU), Some(Wish::Menu { by_keyboard: true }));
        assert_eq!(wish(WM_RBUTTONUP), Some(Wish::Menu { by_keyboard: false }));
        // Moves of the mouse and a notification that only went away.
        assert_eq!(wish(0x0200), None);
        assert_eq!(wish(0x0404), None);

        let task = Mutex::new(Some(TaskId(42)));
        assert_eq!(balloon_event(&task), TrayEvent::OpenTask(TaskId(42)));
        assert_eq!(balloon_event(&task), TrayEvent::Open);
        let none = Mutex::new(None);
        assert_eq!(balloon_event(&none), TrayEvent::Open);
    }

    #[test]
    fn tooltip_formats_all_states_within_win32_limit() {
        assert_eq!(format_tooltip(0, 0, AfterAction::None, None), "Sluice");
        assert_eq!(
            format_tooltip(0, 1024 * 1024, AfterAction::None, None),
            "Sluice"
        );

        let active_no_speed = format_tooltip(2, 0, AfterAction::None, None);
        assert!(
            active_no_speed.starts_with("Sluice · ")
                && active_no_speed.contains('2')
                && !active_no_speed.contains("/s"),
            "{active_no_speed}"
        );

        let kb = format_tooltip(1, 512 * 1024, AfterAction::None, None);
        assert!(kb.contains("512 KB/s") && kb.contains('1'), "{kb}");

        let tiny = format_tooltip(1, 100, AfterAction::None, None);
        assert!(tiny.contains("1 KB/s"), "{tiny}");

        // Boundary rounding promotes cleanly instead of showing "1024 KB/s" or "1024.0 MB/s".
        assert_eq!(format_speed(1023 * 1024 + 900), "1.0 MB/s");
        assert_eq!(format_speed(1_073_700_000), "1.0 GB/s");

        let stored = Mutex::new("Sluice".to_string());
        assert!(!update_stored_tip(&stored, "Sluice"));
        assert!(update_stored_tip(&stored, "Sluice · 1 active"));
        assert!(!update_stored_tip(&stored, "Sluice · 1 active"));
        assert_eq!(*stored.lock().unwrap(), "Sluice · 1 active");

        let mb = format_tooltip(3, 5 * 1024 * 1024 / 2, AfterAction::Sleep, None);
        assert!(mb.contains("2.5 MB/s") && mb.contains('3'), "{mb}");
        assert!(
            mb.contains("睡眠") || mb.contains("Sleep when done"),
            "{mb}"
        );

        let gb = format_tooltip(12, 2 * 1024 * 1024 * 1024, AfterAction::Shutdown, Some(45));
        assert!(gb.contains("2.0 GB/s") && gb.contains("12"), "{gb}");
        assert!(
            gb.contains("45 秒后关机") || gb.contains("Shut down in 45 s"),
            "{gb}"
        );

        let sleep_countdown = format_tooltip(0, 0, AfterAction::Sleep, Some(9));
        assert!(
            sleep_countdown.contains("9 秒后睡眠") || sleep_countdown.contains("Sleep in 9 s"),
            "{sleep_countdown}"
        );

        let shutdown_armed = format_tooltip(0, 0, AfterAction::Shutdown, None);
        assert!(
            shutdown_armed.contains("完成后关机") || shutdown_armed.contains("Shut down when done"),
            "{shutdown_armed}"
        );

        for tip in [
            active_no_speed,
            kb,
            tiny,
            mb,
            gb,
            sleep_countdown,
            shutdown_armed,
        ] {
            let mut buf = [0u16; 128];
            copy_wide(&mut buf, &tip);
            let units = tip.encode_utf16().count();
            assert!(units < buf.len(), "tooltip too long ({units}): {tip}");
        }
    }

    fn send(hwnd: HWND, msg: u32, wparam: WPARAM) -> LRESULT {
        // SAFETY: the window belongs to this thread and is alive.
        unsafe { SendMessageW(hwnd, msg, wparam, 0) }
    }

    /// On a hidden window without an icon, as Windows does it.
    #[test]
    fn the_end_of_the_session_waits_until_everything_is_saved() {
        let saved = Arc::<Saved>::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (later, seen) = (Arc::clone(&saved), Arc::clone(&order));
        let cb = move |event| {
            assert_eq!(event, TrayEvent::SessionEnding);
            let (later, seen) = (Arc::clone(&later), Arc::clone(&seen));
            seen.lock().unwrap().push("asked");
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                seen.lock().unwrap().push("saved");
                later.set();
            });
        };
        let mut shared = TrayShared {
            cb: Arc::new(cb),
            saved,
            capture: Arc::new(Mutex::new(CaptureMode::Ask)),
            limit: Arc::new(Mutex::new(Limit::of(&Settings::default()))),
            after: Arc::new(Mutex::new(AfterAction::None)),
            tip: Arc::new(Mutex::new("Sluice".to_string())),
            balloon_task: Arc::new(Mutex::new(None)),
            taskbar_created: AtomicU32::new(0),
            menu_open: AtomicBool::new(false),
        };
        let hwnd = create_window(&mut shared);
        assert!(!hwnd.is_null());
        // Asked, and then another program says no.
        assert_eq!(send(hwnd, WM_QUERYENDSESSION, 0), 1);
        send(hwnd, WM_ENDSESSION, 0);
        assert!(order.lock().unwrap().is_empty());
        // The real end.
        assert_eq!(send(hwnd, WM_QUERYENDSESSION, 0), 1);
        send(hwnd, WM_ENDSESSION, 1);
        order.lock().unwrap().push("answered");
        assert_eq!(*order.lock().unwrap(), ["asked", "saved", "answered"]);
        // SAFETY: created above on this thread.
        unsafe {
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn tray_window_routes_balloon_click_to_focused_task_and_icon_click_to_open() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = Arc::clone(&seen);
        let balloon_task = Arc::new(Mutex::new(Some(TaskId(99))));
        let mut shared = TrayShared {
            cb: Arc::new(move |event| seen_cb.lock().unwrap().push(event)),
            saved: Arc::default(),
            capture: Arc::new(Mutex::new(CaptureMode::Ask)),
            limit: Arc::new(Mutex::new(Limit::of(&Settings::default()))),
            after: Arc::new(Mutex::new(AfterAction::None)),
            tip: Arc::new(Mutex::new("Sluice".to_string())),
            balloon_task: Arc::clone(&balloon_task),
            taskbar_created: AtomicU32::new(0),
            menu_open: AtomicBool::new(false),
        };
        let hwnd = create_window(&mut shared);
        assert!(!hwnd.is_null());
        // SAFETY: window belongs to this thread and is alive.
        unsafe {
            SendMessageW(hwnd, WM_TRAY, 0, NIN_SELECT as LPARAM);
            SendMessageW(hwnd, WM_TRAY, 0, NIN_BALLOONUSERCLICK as LPARAM);
            SendMessageW(hwnd, WM_TRAY, 0, NIN_BALLOONUSERCLICK as LPARAM);
            DestroyWindow(hwnd);
        }
        assert_eq!(
            *seen.lock().unwrap(),
            [
                TrayEvent::Open,
                TrayEvent::OpenTask(TaskId(99)),
                TrayEvent::Open,
            ]
        );
    }

    #[test]
    fn a_download_that_does_not_stop_cannot_hold_the_session() {
        let start = std::time::Instant::now();
        Saved::default().wait(Duration::from_millis(50));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn wide_text_is_terminated_and_bounded() {
        let mut buf = [7u16; 4];
        copy_wide(&mut buf, "ab");
        assert_eq!(buf[0], 'a' as u16);
        assert_eq!(buf[1], 'b' as u16);
        assert_eq!(buf[2], 0);
        let mut small = [9u16; 3];
        copy_wide(&mut small, "abcdef");
        assert_eq!(small, ['a' as u16, 'b' as u16, 0]);
        copy_wide(&mut small, "a😀");
        assert_eq!(small[..2], ['a' as u16, 0]);
    }
}
