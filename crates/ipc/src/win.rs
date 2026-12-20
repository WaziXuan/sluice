//! Windows API wrappers: SIDs, security descriptor, pipe error classification.
//! Every `unsafe` call lives here with a `// SAFETY:` note.

use std::ffi::c_void;
use std::io;
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    EqualSid, GetLengthSid, GetTokenInformation, IsValidSid, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// `SECURITY_IDENTIFICATION`: the server may identify us but never impersonate.
pub const SECURITY_IDENTIFICATION_FLAG: u32 =
    windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
/// `CreateFile` failed because no pipe instance exists or the owner differs.
pub const ERROR_ACCESS_DENIED_CODE: i32 = ERROR_ACCESS_DENIED as i32;

fn os_error() -> io::Error {
    io::Error::last_os_error()
}

fn raw(e: &io::Error) -> Option<i32> {
    e.raw_os_error()
}

pub fn is_pipe_busy(e: &io::Error) -> bool {
    raw(e) == Some(ERROR_PIPE_BUSY as i32)
}

pub fn is_not_found(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || raw(e) == Some(ERROR_FILE_NOT_FOUND as i32)
}

/// `FILE_FLAG_FIRST_PIPE_INSTANCE` collision shows up as access denied.
pub fn is_pipe_owned(e: &io::Error) -> bool {
    raw(e) == Some(ERROR_ACCESS_DENIED_CODE)
}

/// `ConnectNamedPipe` raced with a client that already connected.
pub fn is_already_connected(e: &io::Error) -> bool {
    raw(e) == Some(ERROR_PIPE_CONNECTED as i32)
}

/// One UTF-16 string with a terminating NUL for `PCWSTR` parameters.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn token_user_sid(token: *mut c_void) -> io::Result<Vec<u8>> {
    let mut len = 0u32;
    // SAFETY: a null buffer with zero length is the documented size query.
    unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(os_error());
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: buf is writable for `len` bytes and lives through this call.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast::<c_void>(),
            len,
            &mut len,
        )
    };
    if ok == 0 {
        return Err(os_error());
    }
    // SAFETY: TOKEN_USER sits at the start of the returned buffer.
    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    // SAFETY: the SID pointer points inside `buf`, which outlives this copy.
    let sid_len = unsafe { GetLengthSid(user.User.Sid) } as usize;
    // SAFETY: `sid_len` bytes start at the SID pointer inside `buf`.
    let bytes = unsafe { std::slice::from_raw_parts(user.User.Sid.cast::<u8>(), sid_len) };
    Ok(bytes.to_vec())
}

/// The current process user's SID as raw bytes.
pub fn current_user_sid() -> io::Result<Vec<u8>> {
    let mut token: *mut c_void = ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo handle that must not be closed;
    // the token handle written here is closed below.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(os_error());
    }
    let sid = token_user_sid(token);
    // SAFETY: token is a valid handle opened above and owned here.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(token) };
    sid
}

/// String form (`S-1-5-21-...`) of the current user's SID.
pub fn current_user_sid_string() -> io::Result<String> {
    let bytes = current_user_sid()?;
    let mut raw: *mut u16 = ptr::null_mut();
    // SAFETY: `bytes` is a valid SID copied from a token; raw is written by the API.
    let ok =
        unsafe { ConvertSidToStringSidW(bytes.as_ptr() as *mut c_void, &mut raw as *mut *mut u16) };
    if ok == 0 {
        return Err(os_error());
    }
    let mut n = 0usize;
    // SAFETY: raw is a NUL-terminated wide string allocated by the API.
    unsafe {
        while *raw.add(n) != 0 {
            n += 1;
        }
    }
    // SAFETY: n code units are readable before the terminator.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(raw, n) });
    // SAFETY: ConvertSidToStringSidW allocates with LocalAlloc; LocalFree releases it.
    unsafe { LocalFree(raw as *mut c_void) };
    Ok(s)
}

/// A security descriptor that grants only the current user, plus the matching
/// `SECURITY_ATTRIBUTES`. The descriptor stays alive as long as this value.
pub struct UserOnlySecurity {
    sd: *mut c_void,
    pub attrs: SECURITY_ATTRIBUTES,
}

impl UserOnlySecurity {
    pub fn new() -> io::Result<Self> {
        let sid = current_user_sid_string()?;
        // D:P = protected DACL, no inherited ACEs; A = allow, only this SID.
        // Everyone else is denied by omission.
        let sddl = wide(&format!("D:P(A;;GA;;;{sid})"));
        let mut sd: *mut c_void = ptr::null_mut();
        // SAFETY: sddl is a valid NUL-terminated wide string; sd is written by the API.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(os_error());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        Ok(Self { sd, attrs })
    }

    /// Raw pointer for `create_with_security_attributes_raw`.
    pub fn attrs_ptr(&mut self) -> *mut c_void {
        (&mut self.attrs as *mut SECURITY_ATTRIBUTES).cast()
    }
}

impl Drop for UserOnlySecurity {
    fn drop(&mut self) {
        if !self.sd.is_null() {
            // SAFETY: sd came from ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.sd) };
        }
    }
}

// The descriptor is only read by CreateNamedPipeW on one thread at a time.
unsafe impl Send for UserOnlySecurity {}

/// PID of the server process behind a connected pipe handle.
pub fn server_pid(pipe: *mut c_void) -> io::Result<u32> {
    let mut pid = 0u32;
    // SAFETY: pipe is a valid connected pipe handle.
    let ok = unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) };
    if ok == 0 {
        return Err(os_error());
    }
    Ok(pid)
}

fn process_user_sid(pid: u32) -> io::Result<Vec<u8>> {
    // SAFETY: pid is a plain number; the returned handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(os_error());
    }
    let mut token: *mut c_void = ptr::null_mut();
    // SAFETY: process is a valid handle opened above.
    let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    if ok == 0 {
        let e = os_error();
        // SAFETY: process is a valid handle owned here.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(process) };
        return Err(e);
    }
    let sid = token_user_sid(token);
    // SAFETY: both handles were opened above and are owned here.
    unsafe {
        windows_sys::Win32::Foundation::CloseHandle(token);
        windows_sys::Win32::Foundation::CloseHandle(process);
    }
    sid
}

fn sids_equal(a: &[u8], b: &[u8]) -> bool {
    // SAFETY: both slices are candidate SIDs; IsValidSid checks before EqualSid.
    unsafe {
        IsValidSid(a.as_ptr() as *mut c_void) != 0
            && IsValidSid(b.as_ptr() as *mut c_void) != 0
            && EqualSid(a.as_ptr() as *mut c_void, b.as_ptr() as *mut c_void) != 0
    }
}

/// True if the server process behind `pipe` runs as the same user as `my_sid`.
pub fn server_is_same_user(pipe: *mut c_void, my_sid: &[u8]) -> io::Result<bool> {
    let pid = server_pid(pipe)?;
    let their_sid = process_user_sid(pid)?;
    Ok(sids_equal(&their_sid, my_sid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_sid_is_readable_and_has_sddl_form() {
        let s = current_user_sid_string().unwrap();
        assert!(s.starts_with("S-1-"), "{s}");
        let bytes = current_user_sid().unwrap();
        assert!(sids_equal(&bytes, &bytes));
    }

    #[test]
    fn user_only_security_builds() {
        let mut sec = UserOnlySecurity::new().unwrap();
        assert!(!sec.attrs_ptr().is_null());
    }

    #[test]
    fn classifies_pipe_errors() {
        let busy = io::Error::from_raw_os_error(ERROR_PIPE_BUSY as i32);
        assert!(is_pipe_busy(&busy));
        let missing = io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32);
        assert!(is_not_found(&missing));
        let owned = io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32);
        assert!(is_pipe_owned(&owned));
        let race = io::Error::from_raw_os_error(ERROR_PIPE_CONNECTED as i32);
        assert!(is_already_connected(&race));
    }
}
