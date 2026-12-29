//! Small Windows wrappers: single instance, foreground, mica, fonts, shell.
//! All `unsafe` calls live here, one wrapper per API.

use std::path::{Path, PathBuf};

use crate::place::Area;

/// UTF-16 with a terminating zero, for the Win32 wide APIs.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// User's Downloads folder (or the profile folder when that does not exist).
pub fn default_download_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    if let Some(home) = home {
        let downloads = home.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        return home;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Windows' display language is Chinese.
#[cfg(windows)]
pub fn system_lang_zh() -> bool {
    // SAFETY: no parameters, no pointers.
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    crate::i18n::langid_is_chinese(id)
}

#[cfg(not(windows))]
pub fn system_lang_zh() -> bool {
    false
}

/// Named mutex that lives as long as the returned handle is kept (or the process ends).
#[cfg(windows)]
pub struct InstanceLock {
    handle: isize,
}

#[cfg(windows)]
impl InstanceLock {
    /// `None` when another window already holds the name.
    pub fn acquire(name: &str) -> Option<InstanceLock> {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let w = wide(&format!("Local\\{name}"));
        // SAFETY: valid NUL-terminated UTF-16 name, null attributes, no borrow escapes.
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 1, w.as_ptr());
            if h.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                windows_sys::Win32::Foundation::CloseHandle(h);
                return None;
            }
            Some(InstanceLock { handle: h as isize })
        }
    }
}

#[cfg(windows)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe {
            CloseHandle(self.handle as HANDLE);
        }
    }
}

/// Bring the Sluice window (class "Window Class", the winit class) to the front.
#[cfg(windows)]
#[allow(dead_code)]
pub fn show_existing_window(title: &str) -> bool {
    focus_existing_window(title, None)
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn show_existing_window(title: &str) -> bool {
    focus_existing_window(title, None)
}

/// Custom Win32 message posted to an existing main window to reveal a task by id.
#[cfg(windows)]
pub fn focus_task_msg() -> u32 {
    static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MSG.get_or_init(|| {
        let name = wide("Sluice.FocusTask");
        // SAFETY: NUL-terminated UTF-16 string outlives the call.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(name.as_ptr())
        }
    })
}

#[cfg(not(windows))]
pub fn focus_task_msg() -> u32 {
    0
}

pub const NO_FOCUSED_TASK: u64 = u64::MAX;
static FOCUSED_TASK: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(NO_FOCUSED_TASK);

pub fn encode_focus_params(id: u64) -> (usize, isize) {
    let wparam = (id & 0xFFFF_FFFF) as usize;
    let lparam = ((id >> 32) & 0xFFFF_FFFF) as isize;
    (wparam, lparam)
}

pub fn decode_focus_params(wparam: usize, lparam: isize) -> u64 {
    (wparam as u64 & 0xFFFF_FFFF) | ((lparam as u64) << 32)
}

pub fn set_focused_task(id: u64) {
    if id != NO_FOCUSED_TASK {
        FOCUSED_TASK.store(id, std::sync::atomic::Ordering::Release);
    }
}

pub fn take_focused_task() -> Option<sluice_core::TaskId> {
    let raw = FOCUSED_TASK.swap(NO_FOCUSED_TASK, std::sync::atomic::Ordering::AcqRel);
    (raw != NO_FOCUSED_TASK).then_some(sluice_core::TaskId(raw))
}

/// Bring the existing main window to the front and optionally ask it to reveal `focus`.
#[cfg(windows)]
pub fn focus_existing_window(title: &str, focus: Option<sluice_core::TaskId>) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, PostMessageW, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    let class = wide("Window Class");
    let title = wide(title);
    // SAFETY: both strings outlive the call and are NUL-terminated.
    unsafe {
        let h = FindWindowW(class.as_ptr(), title.as_ptr());
        if h.is_null() {
            return false;
        }
        let cmd = if IsIconic(h) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        ShowWindow(h, cmd);
        SetForegroundWindow(h);
        if let Some(id) = focus
            && id.0 != NO_FOCUSED_TASK
        {
            let msg = focus_task_msg();
            if msg != 0 {
                let (wparam, lparam) = encode_focus_params(id.0);
                PostMessageW(h, msg, wparam, lparam);
            }
        }
        true
    }
}

#[cfg(not(windows))]
pub fn focus_existing_window(_title: &str, _focus: Option<sluice_core::TaskId>) -> bool {
    false
}

/// The window handle stored for DWM calls, 0 when unknown.
static HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn set_hwnd(raw: isize) {
    HWND.store(raw, std::sync::atomic::Ordering::Relaxed);
}

pub fn has_hwnd() -> bool {
    HWND.load(std::sync::atomic::Ordering::Relaxed) != 0
}

/// Windows 11 22H2 and newer, with transparency effects turned on.
#[cfg(windows)]
pub fn mica_available() -> bool {
    let build = reg_string(
        windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )
    .and_then(|s| s.trim().parse::<u32>().ok())
    .unwrap_or(0);
    let transparency = reg_dword(
        windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "EnableTransparency",
    )
    .unwrap_or(1);
    build >= 22621 && transparency != 0
}

#[cfg(not(windows))]
pub fn mica_available() -> bool {
    false
}

/// Reads a REG_SZ value; `None` when missing or unreadable.
#[cfg(windows)]
fn reg_string(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::RRF_RT_REG_SZ;
    let sub = wide(subkey);
    let val = wide(value);
    let mut buf = [0u16; 128];
    let mut len = std::mem::size_of_val(&buf) as u32;
    // SAFETY: buffers are valid for their stated sizes; RegGetValueW writes at most `len` bytes.
    let rc = unsafe {
        windows_sys::Win32::System::Registry::RegGetValueW(
            hkey,
            sub.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    let chars = (len as usize / 2).min(buf.len());
    // The returned length includes the terminating zero.
    Some(String::from_utf16_lossy(&buf[..chars.saturating_sub(1)]))
}

/// Reads a REG_DWORD value; `None` when missing or unreadable.
#[cfg(windows)]
fn reg_dword(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value: &str,
) -> Option<u32> {
    use windows_sys::Win32::System::Registry::RRF_RT_REG_DWORD;
    let sub = wide(subkey);
    let val = wide(value);
    let mut data: u32 = 0;
    let mut len = 4u32;
    // SAFETY: `data` is a valid 4-byte buffer, `len` states its size.
    let rc = unsafe {
        windows_sys::Win32::System::Registry::RegGetValueW(
            hkey,
            sub.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut len,
        )
    };
    (rc == 0).then_some(data)
}

/// Mica behind the whole window, title bar included.
#[cfg(windows)]
pub fn set_mica() {
    use windows_sys::Win32::Foundation::HWND as HWND_T;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea,
        DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, InvalidateRect};
    use windows_sys::Win32::UI::Controls::MARGINS;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GCLP_HBRBACKGROUND, SetClassLongPtrW};
    let raw = HWND.load(std::sync::atomic::Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = raw as HWND_T;
    // SAFETY: hwnd was created by this process's window; structs outlive the calls.
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        DwmExtendFrameIntoClientArea(hwnd, &margins);
        // Windows paints a fresh window white; black is treated as see-through.
        let brush = GetStockObject(BLACK_BRUSH);
        SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush as isize);
        InvalidateRect(hwnd, std::ptr::null(), 1);
        let kind = DWMSBT_MAINWINDOW;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            (&kind as *const i32).cast(),
            4,
        );
    }
}

#[cfg(not(windows))]
pub fn set_mica() {}

/// The title bar follows the app's light or dark theme.
#[cfg(windows)]
pub fn set_dark_titlebar(dark: bool) {
    use windows_sys::Win32::Foundation::HWND as HWND_T;
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let raw = HWND.load(std::sync::atomic::Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let on: i32 = i32::from(dark);
    // SAFETY: valid hwnd of this process; `on` is a 4-byte BOOL.
    unsafe {
        DwmSetWindowAttribute(
            raw as HWND_T,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&on as *const i32).cast(),
            4,
        );
    }
}

#[cfg(not(windows))]
pub fn set_dark_titlebar(_dark: bool) {}

/// Marks the small windows, so that they can find each other.
#[cfg(windows)]
const SMALL: &str = "Sluice.Small";

#[cfg(windows)]
pub(crate) fn own_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    let raw = HWND.load(std::sync::atomic::Ordering::Relaxed);
    (raw != 0).then_some(raw as _)
}

/// Posts `WM_LBUTTONUP` at the current cursor position so `winit`/`egui` clears
/// primary-button state after an OLE modal drag loop consumes the real release.
#[cfg(windows)]
pub fn post_lbutton_up() {
    use windows_sys::Win32::Foundation::{LPARAM, POINT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW, WM_LBUTTONUP};
    let Some(hwnd) = own_window() else { return };
    let mut pt = POINT::default();
    // SAFETY: `hwnd` is this process's window and `pt` is valid for the calls.
    unsafe {
        let lparam: LPARAM = if GetCursorPos(&mut pt) != 0 && ScreenToClient(hwnd, &mut pt) != 0 {
            let lo = (pt.x as i16 as u16) as isize;
            let hi = (pt.y as i16 as u16) as isize;
            lo | (hi << 16)
        } else {
            0
        };
        PostMessageW(hwnd, WM_LBUTTONUP, 0, lparam);
    }
}

#[cfg(not(windows))]
pub fn post_lbutton_up() {}

#[cfg(windows)]
fn area_of(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<Area> {
    use windows_sys::Win32::Foundation::RECT;
    let mut r = RECT::default();
    // SAFETY: writes one RECT; a window that is gone only makes it fail.
    let ok =
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r) } != 0;
    ok.then_some([r.left, r.top, r.right, r.bottom])
}

/// Where this window is.
#[cfg(windows)]
pub fn area() -> Option<Area> {
    area_of(own_window()?)
}

/// Where this window is when it is not maximized or minimized, and whether it is maximized.
#[cfg(windows)]
pub fn area_to_keep() -> (Option<Area>, bool) {
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, IsIconic, IsZoomed, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
    };
    let Some(hwnd) = own_window() else {
        return (None, false);
    };
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: a window of this process and one struct that states its size.
    unsafe {
        let (zoomed, iconic) = (IsZoomed(hwnd) != 0, IsIconic(hwnd) != 0);
        if !zoomed && !iconic {
            return (area_of(hwnd), false);
        }
        if GetWindowPlacement(hwnd, &mut p) == 0 {
            return (None, zoomed);
        }
        // This place counts from the corner that the taskbar leaves free.
        let (x, y) = screen(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))
            .map_or((0, 0), |(whole, work)| {
                (work[0] - whole[0], work[1] - whole[1])
            });
        let r = p.rcNormalPosition;
        let maximized = zoomed || p.flags & WPF_RESTORETOMAXIMIZED != 0;
        let area = [r.left + x, r.top + y, r.right + x, r.bottom + y];
        (Some(area), maximized)
    }
}

/// The whole of a monitor, and what the taskbar leaves of it.
#[cfg(windows)]
fn screen(monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<(Area, Area)> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: one struct that states its size; an invalid monitor only makes it fail.
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let area = |r: windows_sys::Win32::Foundation::RECT| [r.left, r.top, r.right, r.bottom];
    Some((area(info.rcMonitor), area(info.rcWork)))
}

#[cfg(windows)]
fn screens() -> Vec<Area> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> i32 {
        // SAFETY: `list` is the vector below, borrowed for the length of the call.
        let list = unsafe { &mut *(list as *mut Vec<Area>) };
        list.extend(screen(m).map(|(_, work)| work));
        1
    }
    let mut list: Vec<Area> = Vec::new();
    // SAFETY: the callback runs only during this call, with this vector.
    unsafe {
        let to = &mut list as *mut Vec<Area> as LPARAM;
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(add), to);
    }
    list
}

/// Twice, because on a screen with another scale the window first changes its size.
#[cfg(windows)]
fn move_to(hwnd: windows_sys::Win32::Foundation::HWND, a: Area) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    for _ in 0..2 {
        let flags = SWP_NOACTIVATE | SWP_NOZORDER;
        let none = std::ptr::null_mut();
        // SAFETY: a window of this process, no pointers.
        unsafe { SetWindowPos(hwnd, none, a[0], a[1], a[2] - a[0], a[3] - a[1], flags) };
    }
}

/// Puts the main window where it was left, if there is still a screen.
#[cfg(windows)]
pub fn move_back(area: Area) {
    if let (Some(hwnd), Some(area)) = (own_window(), crate::place::visible(area, &screens())) {
        move_to(hwnd, area);
    }
}

/// A window's edges for resizing reach further than what is seen of it, but not at the top.
#[cfg(windows)]
fn unseen(hwnd: windows_sys::Win32::Foundation::HWND) -> i32 {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SM_CXPADDEDBORDER, SM_CXSIZEFRAME};
    // SAFETY: a window and plain numbers; one that is gone has a DPI of 0.
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        // All but the line that is drawn.
        GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
            - 1
    }
}

/// What is seen of a window that has this area, or the other way round with `-unseen`.
#[cfg(windows)]
fn seen(a: Area, unseen: i32) -> Area {
    [a[0] + unseen, a[1], a[2] - unseen, a[3] - unseen]
}

/// Where the other small windows are, also those that are about to open.
#[cfg(windows)]
fn other_small() -> Vec<Area> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetPropW};
    unsafe extern "system" fn add(hwnd: HWND, list: LPARAM) -> i32 {
        let name = wide(SMALL);
        // SAFETY: `list` is the vector below, borrowed for the length of the call.
        unsafe {
            if own_window() != Some(hwnd) && !GetPropW(hwnd, name.as_ptr()).is_null() {
                let area = area_of(hwnd).map(|a| seen(a, unseen(hwnd)));
                (*(list as *mut Vec<Area>)).extend(area);
            }
        }
        1
    }
    let mut taken: Vec<Area> = Vec::new();
    // SAFETY: the vector outlives the call.
    unsafe { EnumWindows(Some(add), &mut taken as *mut Vec<Area> as LPARAM) };
    taken
}

/// Several can open at once; each has to see where the one before went.
#[cfg(windows)]
fn one_at_a_time(place: impl FnOnce()) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
    let name = wide("Local\\Sluice.Corner");
    // SAFETY: the name outlives the call; the handle is released and closed once.
    unsafe {
        let lock = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if !lock.is_null() {
            WaitForSingleObject(lock, 1000);
        }
        place();
        if !lock.is_null() {
            ReleaseMutex(lock);
            CloseHandle(lock);
        }
    }
}

/// From the edge of the screen and between two small windows, in pixels of this window.
#[cfg(windows)]
fn spaces(hwnd: windows_sys::Win32::Foundation::HWND) -> [i32; 2] {
    // SAFETY: a window of this process.
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } as i32;
    [16, 12].map(|points| points * dpi / 96)
}

#[cfg(windows)]
fn size_of_area(a: Area) -> [i32; 2] {
    [a[2] - a[0], a[3] - a[1]]
}

/// After a new size: the lower right corner is where it was. `fresh`: it has only just
/// opened and may still make room for others.
#[cfg(windows)]
pub fn keep_corner(before: Area, fresh: bool) {
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    let Some((hwnd, now)) = own_window().zip(area()) else {
        return;
    };
    // SAFETY: a window of this process.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let Some((_, work)) = screen(monitor) else {
        return;
    };
    let edge = unseen(hwnd);
    let (before, size) = (seen(before, edge), size_of_area(seen(now, edge)));
    if fresh {
        let [margin, gap] = spaces(hwnd);
        one_at_a_time(|| {
            let others = other_small();
            let spot = crate::place::settled(work, before, size, &others, margin, gap);
            move_to(hwnd, seen(spot, -edge));
        });
    } else {
        let spot = crate::place::resized(work, before, size);
        move_to(hwnd, seen(spot, -edge));
    }
}

/// Puts a small window into the lower right corner of the screen with the mouse, above
/// the ones that are there.
#[cfg(windows)]
pub fn move_to_corner() {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetPropW, SetWindowPos,
    };
    let Some(hwnd) = own_window() else { return };
    let mark = wide(SMALL);
    let mut mouse = POINT::default();
    one_at_a_time(|| {
        // SAFETY: a window of this process; the point and the string outlive the calls.
        unsafe {
            GetCursorPos(&mut mouse);
            let monitor = MonitorFromPoint(mouse, MONITOR_DEFAULTTOPRIMARY);
            let Some((_, work)) = screen(monitor) else {
                return;
            };
            // First onto the screen, because its scale decides the size.
            let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE;
            SetWindowPos(hwnd, std::ptr::null_mut(), work[0], work[1], 0, 0, flags);
            if let Some(now) = area() {
                let edge = unseen(hwnd);
                let [margin, gap] = spaces(hwnd);
                let size = size_of_area(seen(now, edge));
                let spot = crate::place::corner(work, size, &other_small(), margin, gap);
                move_to(hwnd, seen(spot, -edge));
                SetPropW(hwnd, mark.as_ptr(), 1 as _);
            }
        }
    });
}

#[cfg(windows)]
pub fn system_fonts_dir() -> PathBuf {
    std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts")
}

/// A read-only view of a system font file for the life of the process.
/// The CJK fonts are tens of megabytes; mapping avoids reading them whole.
#[cfg(windows)]
pub fn map_file(path: &Path) -> Option<&'static [u8]> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
    };
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len() as usize;
    if len == 0 {
        return None;
    }
    // SAFETY: the handle is open for reading; the view lives until the process exits,
    // and the mapping object is closed right after the view is created.
    unsafe {
        let mapping = CreateFileMappingW(
            file.as_raw_handle() as HANDLE,
            std::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            std::ptr::null(),
        );
        if mapping.is_null() {
            return None;
        }
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        CloseHandle(mapping);
        let ptr = view.Value as *const u8;
        if ptr.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(ptr, len))
    }
}

/// Open a downloaded file with its default program. Windows keeps whatever security
/// prompts and Mark of the Web checks it applies to the file.
#[cfg(windows)]
pub fn shell_open(path: &Path) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let op = wide("open");
    let file = wide(&path.to_string_lossy());
    // SAFETY: all strings are NUL-terminated and live across the call; hwnd is unused.
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    (rc as isize) > 32
}

#[cfg(not(windows))]
pub fn shell_open(_path: &Path) -> bool {
    false
}

/// Open Explorer with the file selected. Falls back to opening the folder itself.
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
pub fn show_in_folder(path: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let arg = format!("/select,\"{}\"", path.display());
    let mut cmd = std::process::Command::new("explorer.exe");
    cmd.raw_arg(arg);
    cmd.creation_flags(CREATE_NO_WINDOW);
    if cmd.spawn().is_err() {
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(path.parent().unwrap_or(path).display().to_string())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

#[cfg(not(windows))]
#[cfg_attr(test, allow(dead_code))]
pub fn show_in_folder(_path: &Path) {}

/// Start the background process next to this executable, without a console window.
pub fn daemon_beside_exe() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("sluice.exe").is_file()))
        .unwrap_or(false)
}

pub fn spawn_daemon() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| format!("无法启动后台：{e}"))?;
    let daemon = exe
        .parent()
        .map(|d| d.join("sluice.exe"))
        .ok_or_else(|| "无法启动后台：找不到 sluice.exe".to_string())?;
    if !daemon.is_file() {
        return Err("无法启动后台：找不到 sluice.exe".to_string());
    }
    let mut cmd = std::process::Command::new(&daemon);
    // Without this the service would open a second window.
    cmd.arg("--background").creation_flags(0x0800_0000);
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("无法启动后台：{e}"))
}

/// Windows' "Animation effects" setting.
#[cfg(windows)]
pub fn animations_on() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut on: i32 = 1;
    // SAFETY: this query writes one BOOL into `on`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut on as *mut i32).cast(),
            0,
        )
    };
    ok == 0 || on != 0
}

#[cfg(not(windows))]
pub fn animations_on() -> bool {
    true
}

/// Opens a web page in the default browser; anything that isn't a web address is refused.
pub fn open_page(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")) && shell_open(Path::new(url))
}

/// Year, month, day, hour and minute in local time.
#[cfg(windows)]
pub fn local_time(unix: u64) -> [u16; 5] {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = unix
        .saturating_add(11_644_473_600)
        .saturating_mul(10_000_000);
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: plain structs, valid for the two calls.
    unsafe {
        let (mut utc, mut local) = (
            std::mem::zeroed::<SYSTEMTIME>(),
            std::mem::zeroed::<SYSTEMTIME>(),
        );
        if FileTimeToSystemTime(&file, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
        {
            return [1970, 1, 1, 0, 0];
        }
        [
            local.wYear,
            local.wMonth,
            local.wDay,
            local.wHour,
            local.wMinute,
        ]
    }
}

#[cfg(not(windows))]
pub fn local_time(_unix: u64) -> [u16; 5] {
    [1970, 1, 1, 0, 0]
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn now() -> [u16; 5] {
    local_time(now_unix())
}

/// Free bytes available to the current user on the volume holding `path` (or its
/// nearest existing ancestor directory).
#[cfg(windows)]
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let target = path
        .ancestors()
        .find(|p| !p.as_os_str().is_empty() && p.exists())?;
    let w: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    // SAFETY: `w` is NUL-terminated UTF-16 and outlives the call; `avail` is a valid out-pointer.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            w.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(avail)
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn free_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_ends_with_zero() {
        let w = wide("ab");
        assert_eq!(w, vec![b'a' as u16, b'b' as u16, 0]);
    }

    #[test]
    fn default_download_dir_is_absolute() {
        let d = default_download_dir();
        assert!(d.is_absolute(), "{}", d.display());
    }

    #[test]
    fn only_web_pages_are_opened() {
        for bad in ["calc.exe", "file:///C:/x", "ms-settings:", "javascript:1"] {
            assert!(!open_page(bad));
        }
    }

    #[test]
    fn local_time_is_within_a_day_of_utc() {
        let [y, m, d, ..] = local_time(1_766_232_000);
        assert_eq!((y, m), (2025, 12));
        assert!((19..=21).contains(&d));
    }

    #[test]
    fn focus_params_round_trip_full_64_bit_ids() {
        for id in [
            0u64,
            1,
            42,
            u32::MAX as u64,
            (u32::MAX as u64) + 1,
            0x8000_0000_0000_0001,
            0xDEAD_BEEF_CAFE_BABE,
            u64::MAX - 1,
        ] {
            let (w, l) = encode_focus_params(id);
            assert_eq!(decode_focus_params(w, l), id);
        }
    }
}
