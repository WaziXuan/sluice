//! Native Windows OLE file drag-out (`CF_HDROP` via `SHDoDragDrop`).
//!
//! Only `DROPEFFECT_COPY` is ever offered so dropping into Explorer never moves
//! a downloaded file away.

use std::path::{Path, PathBuf};

/// Strip Windows verbatim prefixes (`\\?\` and `\\?\UNC\`) for `CF_HDROP`.
pub fn strip_verbatim(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\"))
        {
            return format!(r"\\{}", &rest[4..]);
        }
        return rest.to_string();
    }
    s.into_owned()
}

/// Serialize file paths as a `DROPFILES` + double-NUL UTF-16LE `CF_HDROP` payload.
pub fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::with_capacity(22 + paths.len() * 64);
    // DROPFILES header (20 bytes): pFiles=20, pt=(0,0), fNC=0, fWide=1.
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide
    for path in paths {
        let s = strip_verbatim(path);
        if s.is_empty() {
            continue;
        }
        for unit in s.encode_utf16().filter(|&u| u != 0) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    // Final terminating NUL (double-NUL after the last path).
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragError {
    NoWindow,
    WrongApartment,
    OleInit(i32),
    Failed(i32),
}

impl std::fmt::Display for DragError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DragError::NoWindow => write!(f, "no window handle"),
            DragError::WrongApartment => write!(f, "COM apartment is incompatible with OLE"),
            DragError::OleInit(hr) => write!(f, "OleInitialize failed: 0x{:08X}", *hr as u32),
            DragError::Failed(hr) => write!(f, "SHDoDragDrop failed: 0x{:08X}", *hr as u32),
        }
    }
}

impl std::error::Error for DragError {}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Mutex, OnceLock};

    use eframe::egui;
    use windows_sys::Win32::Foundation::{
        DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DV_E_FORMATETC, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL,
        E_OUTOFMEMORY, GlobalFree, HWND, LPARAM, LRESULT, OLE_E_ADVISENOTSUPPORTED,
        RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
    use windows_sys::Win32::System::Com::{
        DATADIR_GET, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::{
        CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, OleInitialize, OleUninitialize,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, RemoveWindowSubclass, SHCreateStdEnumFmtEtc, SHDoDragDrop,
        SetWindowSubclass,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PostMessageW, WM_APP, WM_NCDESTROY, WM_NULL,
    };
    use windows_sys::core::{GUID, HRESULT, IID_IUnknown};

    use super::{DragError, hdrop_bytes};

    const IID_IDATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
    const WM_APP_DRAG: u32 = WM_APP + 0x412;
    const SUBCLASS_ID: usize = 0x534C_4452; // "SLDR"

    fn guid_eq(a: &GUID, b: &GUID) -> bool {
        a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
    }

    fn hdrop_formatetc() -> FORMATETC {
        FORMATETC {
            cfFormat: CF_HDROP,
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        }
    }

    fn is_hdrop_format(fmt: &FORMATETC) -> bool {
        fmt.cfFormat == CF_HDROP
            && fmt.dwAspect == DVASPECT_CONTENT
            && (fmt.lindex == -1 || fmt.lindex == 0)
            && (fmt.tymed & (TYMED_HGLOBAL as u32)) != 0
    }

    #[repr(C)]
    struct IDataObjectVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_data:
            unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
        get_data_here:
            unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
        query_get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC) -> HRESULT,
        get_canonical_format_etc:
            unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut FORMATETC) -> HRESULT,
        set_data: unsafe extern "system" fn(
            *mut c_void,
            *const FORMATETC,
            *const STGMEDIUM,
            i32,
        ) -> HRESULT,
        enum_format_etc: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
        d_advise: unsafe extern "system" fn(
            *mut c_void,
            *const FORMATETC,
            u32,
            *mut c_void,
            *mut u32,
        ) -> HRESULT,
        d_unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
        enum_d_advise: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    pub(super) struct HdropDataObject {
        vtbl: *const IDataObjectVtbl,
        refs: AtomicU32,
        payload: Vec<u8>,
    }

    static DATA_OBJECT_VTBL: IDataObjectVtbl = IDataObjectVtbl {
        query_interface,
        add_ref,
        release,
        get_data,
        get_data_here,
        query_get_data,
        get_canonical_format_etc,
        set_data,
        enum_format_etc,
        d_advise,
        d_unadvise,
        enum_d_advise,
    };

    impl HdropDataObject {
        pub(super) fn new_raw(payload: Vec<u8>) -> *mut HdropDataObject {
            Box::into_raw(Box::new(HdropDataObject {
                vtbl: &DATA_OBJECT_VTBL,
                refs: AtomicU32::new(1),
                payload,
            }))
        }
    }

    unsafe extern "system" fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: caller gave a valid non-null output pointer.
        unsafe { *out = ptr::null_mut() };
        if this.is_null() || iid.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is a live `HdropDataObject` and `iid` is non-null.
        let iid = unsafe { &*iid };
        if guid_eq(iid, &IID_IUnknown) || guid_eq(iid, &IID_IDATA_OBJECT) {
            // SAFETY: caller owns the returned interface reference.
            unsafe {
                *out = this;
                add_ref(this);
            }
            S_OK
        } else {
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: `this` points to a live `HdropDataObject`.
        let obj = unsafe { &*(this as *const HdropDataObject) };
        obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: `this` points to a live `HdropDataObject` allocated with `Box::into_raw`.
        let obj = unsafe { &*(this as *const HdropDataObject) };
        let prev = obj.refs.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            // SAFETY: reference count dropped to zero, no other references exist.
            unsafe { drop(Box::from_raw(this as *mut HdropDataObject)) };
            0
        } else {
            prev - 1
        }
    }

    unsafe extern "system" fn get_data(
        this: *mut c_void,
        fmt: *const FORMATETC,
        medium: *mut STGMEDIUM,
    ) -> HRESULT {
        if this.is_null() || fmt.is_null() || medium.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `medium` is non-null; zero it before any early return.
        unsafe { *medium = STGMEDIUM::default() };
        // SAFETY: `fmt` and `this` are non-null and valid for the duration of the call.
        let fmt = unsafe { &*fmt };
        if !is_hdrop_format(fmt) {
            return DV_E_FORMATETC;
        }
        let obj = unsafe { &*(this as *const HdropDataObject) };
        let len = obj.payload.len();
        // SAFETY: allocates movable global memory for `STGMEDIUM`; ownership transfers to caller
        // on `S_OK` (with `pUnkForRelease = null`), or is freed immediately if locking fails.
        unsafe {
            let hmem = GlobalAlloc(GMEM_MOVEABLE, len);
            if hmem.is_null() {
                return E_OUTOFMEMORY;
            }
            let dst = GlobalLock(hmem);
            if dst.is_null() {
                GlobalFree(hmem);
                return E_OUTOFMEMORY;
            }
            ptr::copy_nonoverlapping(obj.payload.as_ptr(), dst.cast::<u8>(), len);
            GlobalUnlock(hmem);
            (*medium).tymed = TYMED_HGLOBAL as u32;
            (*medium).u.hGlobal = hmem;
            (*medium).pUnkForRelease = ptr::null_mut();
        }
        S_OK
    }

    unsafe extern "system" fn get_data_here(
        _this: *mut c_void,
        _fmt: *const FORMATETC,
        _medium: *mut STGMEDIUM,
    ) -> HRESULT {
        E_NOTIMPL
    }

    unsafe extern "system" fn query_get_data(_this: *mut c_void, fmt: *const FORMATETC) -> HRESULT {
        if fmt.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `fmt` is non-null.
        if is_hdrop_format(unsafe { &*fmt }) {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    unsafe extern "system" fn get_canonical_format_etc(
        _this: *mut c_void,
        _in_fmt: *const FORMATETC,
        out_fmt: *mut FORMATETC,
    ) -> HRESULT {
        if !out_fmt.is_null() {
            // SAFETY: `out_fmt` is non-null.
            unsafe { (*out_fmt).ptd = ptr::null_mut() };
        }
        E_NOTIMPL
    }

    unsafe extern "system" fn set_data(
        _this: *mut c_void,
        _fmt: *const FORMATETC,
        _medium: *const STGMEDIUM,
        _release: i32,
    ) -> HRESULT {
        E_NOTIMPL
    }

    unsafe extern "system" fn enum_format_etc(
        _this: *mut c_void,
        direction: u32,
        out: *mut *mut c_void,
    ) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `out` is non-null.
        unsafe { *out = ptr::null_mut() };
        if direction != DATADIR_GET as u32 {
            return E_NOTIMPL;
        }
        let fmt = hdrop_formatetc();
        // SAFETY: `fmt` lives across the call and `out` is valid.
        unsafe { SHCreateStdEnumFmtEtc(1, &fmt, out) }
    }

    unsafe extern "system" fn d_advise(
        _this: *mut c_void,
        _fmt: *const FORMATETC,
        _advf: u32,
        _sink: *mut c_void,
        _conn: *mut u32,
    ) -> HRESULT {
        OLE_E_ADVISENOTSUPPORTED
    }

    unsafe extern "system" fn d_unadvise(_this: *mut c_void, _conn: u32) -> HRESULT {
        OLE_E_ADVISENOTSUPPORTED
    }

    unsafe extern "system" fn enum_d_advise(_this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
        if !out.is_null() {
            // SAFETY: `out` is non-null.
            unsafe { *out = ptr::null_mut() };
        }
        OLE_E_ADVISENOTSUPPORTED
    }

    /// Calls `OleUninitialize` on drop only when `OleInitialize` returned `S_OK` or `S_FALSE`.
    struct OleGuard {
        uninit: bool,
    }

    impl OleGuard {
        fn init() -> Result<Self, DragError> {
            // SAFETY: null reserved parameter as required by OleInitialize.
            let hr = unsafe { OleInitialize(ptr::null()) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self { uninit: true })
            } else if hr == RPC_E_CHANGED_MODE {
                // Do NOT call OleUninitialize when the thread is already in a different apartment.
                Err(DragError::WrongApartment)
            } else {
                Err(DragError::OleInit(hr))
            }
        }
    }

    impl Drop for OleGuard {
        fn drop(&mut self) {
            if self.uninit {
                // SAFETY: paired with a successful S_OK / S_FALSE OleInitialize on this thread.
                unsafe { OleUninitialize() };
            }
        }
    }

    pub fn start_drag(paths: &[PathBuf]) -> Result<bool, DragError> {
        if paths.is_empty() {
            return Ok(false);
        }
        let hwnd = crate::win::own_window().ok_or(DragError::NoWindow)?;
        let _ole = OleGuard::init()?;
        let data_obj = HdropDataObject::new_raw(hdrop_bytes(paths)) as *mut c_void;
        let mut effect: DROPEFFECT = 0;
        // SAFETY: `hwnd` belongs to this process's UI thread, `data_obj` is a valid COM
        // `IDataObject` with refcount 1, and only `DROPEFFECT_COPY` is allowed.
        let hr = unsafe {
            ReleaseCapture();
            let hr = SHDoDragDrop(
                hwnd,
                data_obj,
                ptr::null_mut(),
                DROPEFFECT_COPY,
                &mut effect,
            );
            release(data_obj);
            hr
        };
        if hr == DRAGDROP_S_DROP {
            Ok((effect & DROPEFFECT_COPY) != 0)
        } else if hr == DRAGDROP_S_CANCEL {
            Ok(false)
        } else if hr < 0 {
            Err(DragError::Failed(hr))
        } else {
            Ok(false)
        }
    }

    struct PendingDrag {
        paths: Vec<PathBuf>,
        ctx: egui::Context,
    }

    thread_local! {
        static SCHEDULED: RefCell<Option<PendingDrag>> = const { RefCell::new(None) };
        static SUBCLASSED: RefCell<isize> = const { RefCell::new(0) };
        static MAIN_CTX: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
    }

    fn last_error() -> &'static Mutex<Option<DragError>> {
        static ERR: OnceLock<Mutex<Option<DragError>>> = OnceLock::new();
        ERR.get_or_init(|| Mutex::new(None))
    }

    pub fn take_last_error() -> Option<DragError> {
        last_error().lock().ok()?.take()
    }

    fn ensure_subclass(hwnd: HWND) -> bool {
        let raw = hwnd as isize;
        SUBCLASSED.with(|cur| {
            if *cur.borrow() == raw {
                return true;
            }
            // SAFETY: `hwnd` is this thread's own window; `subclass_proc` forwards all
            // unrelated messages via `DefSubclassProc`.
            let ok = unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0) } != 0;
            if ok {
                *cur.borrow_mut() = raw;
            }
            ok
        })
    }

    /// Install the main window subclass on startup so cross-instance `Sluice.FocusTask`
    /// messages are received from frame 1.
    pub fn install_for_main_window(ctx: egui::Context) {
        let Some(hwnd) = crate::win::own_window() else {
            return;
        };
        if ensure_subclass(hwnd) {
            MAIN_CTX.with(|slot| {
                *slot.borrow_mut() = Some(ctx);
            });
        }
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            SCHEDULED.with(|slot| {
                slot.borrow_mut().take();
            });
            MAIN_CTX.with(|slot| {
                slot.borrow_mut().take();
            });
            SUBCLASSED.with(|cur| {
                if *cur.borrow() == hwnd as isize {
                    *cur.borrow_mut() = 0;
                }
            });
            // SAFETY: removes our own subclass while forwarding WM_NCDESTROY cleanly.
            unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) };
            // SAFETY: forwards WM_NCDESTROY to the default subclass chain.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_APP_DRAG {
            let pending = SCHEDULED.with(|slot| slot.borrow_mut().take());
            if let Some(pending) = pending {
                if let Err(err) = start_drag(&pending.paths)
                    && let Ok(mut slot) = last_error().lock()
                {
                    *slot = Some(err);
                }
                crate::win::post_lbutton_up();
                pending.ctx.request_repaint();
            }
            return 0;
        }
        let focus_msg = crate::win::focus_task_msg();
        if focus_msg != 0 && msg == focus_msg {
            let id = crate::win::decode_focus_params(wparam, lparam);
            crate::win::set_focused_task(id);
            // SAFETY: `hwnd` is this window's handle; invalidating and posting WM_NULL wakes
            // the event loop so `App::logic` reveals the focused task immediately.
            unsafe {
                InvalidateRect(hwnd, ptr::null(), 0);
                PostMessageW(hwnd, WM_NULL, 0, 0);
            }
            MAIN_CTX.with(|slot| {
                if let Some(ctx) = slot.borrow().as_ref() {
                    ctx.request_repaint();
                }
            });
            return 0;
        }
        // SAFETY: forwards all other messages to the default subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// Defer `SHDoDragDrop` to a posted `WM_APP` message so it runs outside `winit`'s
    /// `RedrawRequested` callback (avoiding re-entrant event-handler panics on `WM_PAINT`).
    pub fn schedule_drag(paths: Vec<PathBuf>, ctx: egui::Context) {
        let Some(hwnd) = crate::win::own_window() else {
            return;
        };
        if !ensure_subclass(hwnd) {
            if let Ok(mut slot) = last_error().lock() {
                *slot = Some(DragError::Failed(-1));
            }
            crate::win::post_lbutton_up();
            ctx.request_repaint();
            return;
        }
        SCHEDULED.with(|slot| {
            *slot.borrow_mut() = Some(PendingDrag { paths, ctx });
        });
        // SAFETY: posts our private `WM_APP_DRAG` message to our own window queue.
        unsafe { PostMessageW(hwnd, WM_APP_DRAG, 0, 0) };
    }

    #[cfg(test)]
    pub(super) mod tests {
        use super::*;
        use windows_sys::Win32::System::Ole::ReleaseStgMedium;
        use windows_sys::Win32::UI::Shell::DROPFILES;

        #[test]
        fn dropfiles_struct_size_is_20_bytes() {
            assert_eq!(std::mem::size_of::<DROPFILES>(), 20);
        }

        #[test]
        fn data_object_com_contract() {
            let payload = hdrop_bytes(&[PathBuf::from(r"C:\Downloads\a.zip")]);
            let obj = HdropDataObject::new_raw(payload.clone()) as *mut c_void;
            // SAFETY: tests our local `HdropDataObject` COM vtable directly.
            unsafe {
                let mut queried: *mut c_void = ptr::null_mut();
                assert_eq!(query_interface(obj, &IID_IUnknown, &mut queried), S_OK);
                assert_eq!(queried, obj);
                assert_eq!(release(queried), 1);

                assert_eq!(query_interface(obj, &IID_IDATA_OBJECT, &mut queried), S_OK);
                assert_eq!(queried, obj);
                assert_eq!(release(queried), 1);

                let bad_iid = GUID::from_u128(0x12345678_1234_1234_1234_1234567890ab);
                assert_eq!(query_interface(obj, &bad_iid, &mut queried), E_NOINTERFACE);
                assert!(queried.is_null());

                let fmt = hdrop_formatetc();
                assert_eq!(query_get_data(obj, &fmt), S_OK);
                let mut wrong = fmt;
                wrong.cfFormat = 1; // CF_TEXT
                assert_eq!(query_get_data(obj, &wrong), DV_E_FORMATETC);

                let mut medium = STGMEDIUM::default();
                assert_eq!(get_data(obj, &fmt, &mut medium), S_OK);
                assert_eq!(medium.tymed, TYMED_HGLOBAL as u32);
                assert!(medium.pUnkForRelease.is_null());
                let ptr = GlobalLock(medium.u.hGlobal) as *const u8;
                assert!(!ptr.is_null());
                let got = std::slice::from_raw_parts(ptr, payload.len());
                assert_eq!(got, payload.as_slice());
                GlobalUnlock(medium.u.hGlobal);
                ReleaseStgMedium(&mut medium);

                assert_eq!(get_data(obj, &wrong, &mut medium), DV_E_FORMATETC);
                assert_eq!(release(obj), 0);
            }
        }

        #[test]
        fn simulated_drop_target_reads_real_files_via_drag_query_file() {
            use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};

            let base = std::env::temp_dir().join(format!(
                "sluice-drag-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let sub = base.join("子目录 with spaces");
            std::fs::create_dir_all(&sub).unwrap();
            let f1 = sub.join("演示报告 v1.txt");
            let f2 = base.join("plain-second.bin");
            let b1 = "你好 Sluice 拖出测试".as_bytes();
            let b2 = vec![0x42u8; 512];
            std::fs::write(&f1, b1).unwrap();
            std::fs::write(&f2, &b2).unwrap();

            // Canonicalized paths exercise real `\\?\` verbatim prefixes on Windows.
            let c1 = std::fs::canonicalize(&f1).unwrap();
            let c2 = std::fs::canonicalize(&f2).unwrap();
            let expected_contents = [b1, b2.as_slice()];

            let raw = HdropDataObject::new_raw(hdrop_bytes(&[c1, c2]));
            let obj = raw as *mut c_void;
            // SAFETY: `raw` is a live `HdropDataObject` with refcount 1; queried & released once.
            unsafe {
                let fmt = hdrop_formatetc();
                assert_eq!(query_get_data(obj, &fmt), S_OK);

                let mut enum_ptr: *mut c_void = ptr::null_mut();
                assert_eq!(
                    enum_format_etc(obj, DATADIR_GET as u32, &mut enum_ptr),
                    S_OK
                );
                assert!(!enum_ptr.is_null());
                let evtbl = *(enum_ptr as *const *const usize);
                let e_release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(*evtbl.add(2));
                let _ = e_release(enum_ptr);

                let mut medium = STGMEDIUM::default();
                assert_eq!(get_data(obj, &fmt, &mut medium), S_OK);
                assert_eq!(medium.tymed, TYMED_HGLOBAL as u32);
                let hdrop = medium.u.hGlobal as HDROP;
                assert_eq!(DragQueryFileW(hdrop, u32::MAX, ptr::null_mut(), 0), 2);

                for (i, want) in expected_contents.iter().enumerate() {
                    let needed = DragQueryFileW(hdrop, i as u32, ptr::null_mut(), 0);
                    assert!(needed > 0);
                    let mut buf = vec![0u16; needed as usize + 1];
                    let copied =
                        DragQueryFileW(hdrop, i as u32, buf.as_mut_ptr(), buf.len() as u32);
                    assert_eq!(copied, needed);
                    let decoded = String::from_utf16_lossy(&buf[..copied as usize]);
                    assert!(
                        !decoded.starts_with(r"\\?\"),
                        "verbatim prefix leaked: {decoded}"
                    );
                    assert_eq!(std::fs::read(&decoded).unwrap().as_slice(), *want);
                }

                ReleaseStgMedium(&mut medium);
                assert_eq!(release(obj), 0);
            }
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use imp::start_drag;
#[cfg(windows)]
pub use imp::{install_for_main_window, schedule_drag, take_last_error};

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn start_drag(_paths: &[PathBuf]) -> Result<bool, DragError> {
    Err(DragError::NoWindow)
}

#[cfg(not(windows))]
pub fn install_for_main_window(_ctx: eframe::egui::Context) {}

#[cfg(not(windows))]
pub fn schedule_drag(_paths: Vec<PathBuf>, _ctx: eframe::egui::Context) {}

#[cfg(not(windows))]
pub fn take_last_error() -> Option<DragError> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hdrop(bytes: &[u8]) -> (u32, i32, i32, i32, i32, Vec<String>) {
        assert!(bytes.len() >= 22);
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let i32_at = |i: usize| i32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let p_files = u32_at(0);
        let pt_x = i32_at(4);
        let pt_y = i32_at(8);
        let f_nc = i32_at(12);
        let f_wide = i32_at(16);
        let tail = &bytes[20..];
        assert_eq!(tail.len() % 2, 0);
        let units: Vec<u16> = tail
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let mut paths = Vec::new();
        let mut start = 0;
        while start < units.len() && units[start] != 0 {
            let end = units[start..]
                .iter()
                .position(|&u| u == 0)
                .expect("missing NUL")
                + start;
            paths.push(String::from_utf16(&units[start..end]).unwrap());
            start = end + 1;
        }
        assert_eq!(units.last(), Some(&0));
        (p_files, pt_x, pt_y, f_nc, f_wide, paths)
    }

    #[test]
    fn strip_verbatim_handles_local_and_unc() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\C:\Downloads\file.zip")),
            r"C:\Downloads\file.zip"
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\server\share\dir\file.iso")),
            r"\\server\share\dir\file.iso"
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\unc\nas\media\a.mp4")),
            r"\\nas\media\a.mp4"
        );
        assert_eq!(strip_verbatim(Path::new(r"D:\plain.txt")), r"D:\plain.txt");
        assert_eq!(strip_verbatim(Path::new(r"\\?\中文.zip")), "中文.zip");
        assert_eq!(strip_verbatim(Path::new(r"\\?\ab中文.zip")), "ab中文.zip");
    }

    #[test]
    fn hdrop_single_ascii_path() {
        let b = hdrop_bytes(&[PathBuf::from(r"C:\Downloads\test.zip")]);
        let (p_files, x, y, f_nc, f_wide, paths) = decode_hdrop(&b);
        assert_eq!((p_files, x, y, f_nc, f_wide), (20, 0, 0, 0, 1));
        assert_eq!(paths, vec![r"C:\Downloads\test.zip"]);
        assert_eq!(&b[b.len() - 4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn hdrop_chinese_cjk_path() {
        let p = r"D:\下载\演示视频-第一集.mp4";
        let b = hdrop_bytes(&[PathBuf::from(p)]);
        let (_, _, _, _, f_wide, paths) = decode_hdrop(&b);
        assert_eq!(f_wide, 1);
        assert_eq!(paths, vec![p]);
    }

    #[test]
    fn hdrop_path_with_spaces() {
        let p = r"C:\Users\Alice Smith\My Downloads\report final v2.pdf";
        let b = hdrop_bytes(&[PathBuf::from(p)]);
        let (_, _, _, _, _, paths) = decode_hdrop(&b);
        assert_eq!(paths, vec![p]);
    }

    #[test]
    fn hdrop_multiple_paths() {
        let input = vec![
            PathBuf::from(r"C:\a\one.bin"),
            PathBuf::from(r"D:\中文 目录\two.zip"),
            PathBuf::from(r"E:\three file.mp4"),
        ];
        let b = hdrop_bytes(&input);
        let (_, _, _, _, _, paths) = decode_hdrop(&b);
        assert_eq!(
            paths,
            vec![
                r"C:\a\one.bin",
                r"D:\中文 目录\two.zip",
                r"E:\three file.mp4"
            ]
        );
        assert_eq!(&b[b.len() - 4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn hdrop_verbatim_and_unc_paths() {
        let input = vec![
            PathBuf::from(r"\\?\C:\Very\Long\Path.bin"),
            PathBuf::from(r"\\?\UNC\server\share\file name.zip"),
        ];
        let b = hdrop_bytes(&input);
        let (_, _, _, _, _, paths) = decode_hdrop(&b);
        assert_eq!(
            paths,
            vec![r"C:\Very\Long\Path.bin", r"\\server\share\file name.zip"]
        );
    }

    #[test]
    fn hdrop_empty_slice() {
        let b = hdrop_bytes(&[]);
        assert_eq!(b.len(), 22);
        let (p_files, x, y, f_nc, f_wide, paths) = decode_hdrop(&b);
        assert_eq!((p_files, x, y, f_nc, f_wide), (20, 0, 0, 0, 1));
        assert!(paths.is_empty());
    }
}
