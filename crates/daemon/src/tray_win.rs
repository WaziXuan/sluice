//! Windows tray icon: a hidden top-level window (so Explorer restart and
//! session-end messages reach us), a popup menu, and balloon notifications.
//! Every `unsafe` call lives in this file with a `// SAFETY:` note.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sluice_core::CaptureMode;

use crate::words::t;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, IDI_APPLICATION, IMAGE_ICON, LR_SHARED, LoadIconW, LoadImageW, MF_CHECKED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SetForegroundWindow,
    SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ENDSESSION, WM_LBUTTONUP,
    WM_NCCREATE, WM_NULL, WM_QUERYENDSESSION, WM_QUIT, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

/// What the tray asks the daemon to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    PauseAll,
    ResumeAll,
    SetCapture(CaptureMode),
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

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], text: &str) {
    let encoded = wide(text);
    let take = encoded.len().min(N);
    dst[..take].copy_from_slice(&encoded[..take]);
    if take == N {
        dst[N - 1] = 0;
    }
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
    taskbar_created: AtomicU32,
}

fn action_for(id: u32) -> Option<(TrayEvent, Option<CaptureMode>)> {
    match id {
        MENU_OPEN => Some((TrayEvent::Open, None)),
        MENU_PAUSE_ALL => Some((TrayEvent::PauseAll, None)),
        MENU_RESUME_ALL => Some((TrayEvent::ResumeAll, None)),
        MENU_CAPTURE_ASK => Some((
            TrayEvent::SetCapture(CaptureMode::Ask),
            Some(CaptureMode::Ask),
        )),
        MENU_CAPTURE_DIRECT => Some((
            TrayEvent::SetCapture(CaptureMode::Direct),
            Some(CaptureMode::Direct),
        )),
        MENU_CAPTURE_OFF => Some((
            TrayEvent::SetCapture(CaptureMode::Off),
            Some(CaptureMode::Off),
        )),
        MENU_QUIT => Some((TrayEvent::Quit, None)),
        _ => None,
    }
}

/// Handle to a running tray icon. Dropping it does not stop the thread; call
/// [`TrayHandle::stop`] then [`TrayHandle::join`] for an orderly shutdown.
pub struct TrayHandle {
    stop: Arc<AtomicBool>,
    hwnd_bits: Arc<AtomicUsize>,
    saved: Arc<Saved>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl TrayHandle {
    /// Adds the icon on its own thread. `capture` is the shared menu state.
    pub fn spawn(cb: Callback, capture: Arc<Mutex<CaptureMode>>) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let hwnd_bits = Arc::new(AtomicUsize::new(0));
        let stop_thread = Arc::clone(&stop);
        let hwnd_thread = Arc::clone(&hwnd_bits);
        let saved = Arc::<Saved>::default();
        let shared = TrayShared {
            cb,
            saved: Arc::clone(&saved),
            capture,
            taskbar_created: AtomicU32::new(0),
        };
        let join = std::thread::Builder::new()
            .name("sluice-tray".to_string())
            .spawn(move || run_loop(shared, stop_thread, hwnd_thread))?;
        Ok(Self {
            stop,
            hwnd_bits,
            saved,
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

    /// Shows a balloon from the tray icon. Safe to call from any thread.
    pub fn notify(&self, title: &str, body: &str) {
        let hwnd = self.hwnd_bits.load(Ordering::SeqCst) as HWND;
        if hwnd.is_null() {
            return;
        }
        let mut data = icon_data(hwnd);
        data.uFlags = NIF_INFO | NIF_ICON | NIF_TIP;
        copy_wide(&mut data.szInfoTitle, title);
        copy_wide(&mut data.szInfo, body);
        data.dwInfoFlags = NIIF_INFO;
        copy_wide(&mut data.szTip, "Sluice");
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
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    copy_wide(&mut data.szTip, "Sluice");
    // SAFETY: `data` is a valid NOTIFYICONDATAW for our hidden window.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    if added != 0 {
        // v3 callbacks use NIN_SELECT instead of raw mouse messages.
        data.Anonymous.uVersion = NOTIFYICON_VERSION;
        // SAFETY: same valid structure, version field updated.
        unsafe {
            Shell_NotifyIconW(NIM_SETVERSION, &data);
        }
    } else {
        let _ = shared;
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

fn show_menu(shared: &TrayShared, hwnd: HWND) {
    let capture = *shared.capture.lock().unwrap_or_else(|e| e.into_inner());
    let check = |mode: CaptureMode| {
        if capture == mode {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING | MF_UNCHECKED
        }
    };
    let open = wide(t("打开", "Open"));
    let pause = wide(t("全部暂停", "Pause all"));
    let resume = wide(t("全部继续", "Resume all"));
    let capture_label = wide(t("接管方式", "Browser downloads"));
    let ask = wide(t("先确认", "Ask first"));
    let direct = wide(t("直接开始", "Start at once"));
    let off = wide(t("不接管", "Leave to the browser"));
    let quit = wide(t("退出", "Quit"));
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: all handles are created and destroyed on this thread; the
    // strings outlive their use in AppendMenuW.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, MENU_OPEN as usize, open.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_PAUSE_ALL as usize, pause.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_RESUME_ALL as usize, resume.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let sub = CreatePopupMenu();
        if !sub.is_null() {
            AppendMenuW(
                sub,
                check(CaptureMode::Ask),
                MENU_CAPTURE_ASK as usize,
                ask.as_ptr(),
            );
            AppendMenuW(
                sub,
                check(CaptureMode::Direct),
                MENU_CAPTURE_DIRECT as usize,
                direct.as_ptr(),
            );
            AppendMenuW(
                sub,
                check(CaptureMode::Off),
                MENU_CAPTURE_OFF as usize,
                off.as_ptr(),
            );
            AppendMenuW(menu, MF_POPUP, sub as usize, capture_label.as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, MENU_QUIT as usize, quit.as_ptr());
        GetCursorPos(&mut point);
        // Required so the popup menu closes when the user clicks elsewhere.
        SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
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
        if let Some((event, mode)) = action_for(chosen as u32) {
            if let Some(mode) = mode {
                *shared.capture.lock().unwrap_or_else(|e| e.into_inner()) = mode;
            }
            (shared.cb)(event);
        }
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
            let event = (lparam as u32) & 0xFFFF;
            if event == WM_LBUTTONUP || event == NIN_SELECT || event == NIN_KEYSELECT {
                (shared.cb)(TrayEvent::Open);
            } else if event == WM_RBUTTONUP {
                show_menu(shared, hwnd);
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as u32;
            if let Some((event, mode)) = action_for(id) {
                if let Some(mode) = mode {
                    *shared.capture.lock().unwrap_or_else(|e| e.into_inner()) = mode;
                }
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
                Some(CaptureMode::Off)
            ))
        );
        assert_eq!(action_for(MENU_QUIT), Some((TrayEvent::Quit, None)));
        assert_eq!(action_for(9999), None);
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
            taskbar_created: AtomicU32::new(0),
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
    }
}
