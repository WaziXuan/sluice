//! Windows helpers: DPAPI (current user) and the system Downloads folder.

use std::path::PathBuf;

use sluice_core::{Error, ErrorKind, Result};

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Hex-encodes bytes as lower-case ASCII.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_DIGITS[(b >> 4) as usize] as char);
        out.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decodes lower/upper-case ASCII hex. Rejects odd lengths and other characters.
pub(crate) fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_value(pair[0])?;
        let lo = hex_value(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_value(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Encrypts `plain` with DPAPI for the current user and returns lower-case hex.
#[cfg(windows)]
pub(crate) fn protect(plain: &[u8]) -> Result<String> {
    let len = u32::try_from(plain.len())
        .map_err(|_| Error::new(ErrorKind::Internal, "无法加密任务请求：内容过大"))?;
    Ok(hex_encode(&dpapi_protect(plain, len)?))
}

#[cfg(windows)]
fn dpapi_protect(plain: &[u8], len: u32) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: plain.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `input` points to `plain` for its whole length and stays alive for
    // the call; `output` is a valid out-parameter; optional arguments are null;
    // UI_FORBIDDEN keeps any prompt off the desktop.
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(Error::new(ErrorKind::Internal, "无法加密任务请求"));
    }

    // SAFETY: on success DPAPI allocated `output.pbData` with `output.cbData` bytes.
    let encrypted =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    // SAFETY: `output.pbData` came from a LocalAlloc-family allocator inside DPAPI.
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(encrypted)
}

/// Reverses `protect`, accepting the hex string written to disk.
#[cfg(windows)]
pub(crate) fn unprotect(encoded: &str) -> Result<Vec<u8>> {
    let blob = hex_decode(encoded)
        .ok_or_else(|| Error::new(ErrorKind::Internal, "无法解密任务请求：密文格式不正确"))?;
    let len = u32::try_from(blob.len())
        .map_err(|_| Error::new(ErrorKind::Internal, "无法解密任务请求：密文过大"))?;
    dpapi_unprotect(&blob, len)
}

#[cfg(windows)]
fn dpapi_unprotect(blob: &[u8], len: u32) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: blob.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `input` points to `blob` for its whole length and stays alive for
    // the call; the description out-pointer and optional arguments are null;
    // UI_FORBIDDEN keeps any prompt off the desktop.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(Error::new(
            ErrorKind::Internal,
            "无法解密任务请求：只有创建它的 Windows 用户可以解开",
        ));
    }

    // SAFETY: on success DPAPI allocated `output.pbData` with `output.cbData` bytes.
    let plain =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    // SAFETY: `output.pbData` came from a LocalAlloc-family allocator inside DPAPI.
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(plain)
}

#[cfg(not(windows))]
pub(crate) fn protect(_plain: &[u8]) -> Result<String> {
    Err(Error::new(
        ErrorKind::Internal,
        "无法加密任务请求：仅支持 Windows DPAPI",
    ))
}

#[cfg(not(windows))]
pub(crate) fn unprotect(_encoded: &str) -> Result<Vec<u8>> {
    Err(Error::new(
        ErrorKind::Internal,
        "无法解密任务请求：仅支持 Windows DPAPI",
    ))
}

/// The user's Downloads folder: known folder first, then `%USERPROFILE%\Downloads`.
pub(crate) fn default_download_dir() -> PathBuf {
    if let Some(dir) = known_downloads() {
        return dir;
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let base = PathBuf::from(profile);
        if !base.as_os_str().is_empty() {
            return base.join("Downloads");
        }
    }
    PathBuf::from("Downloads")
}

#[cfg(windows)]
fn known_downloads() -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath};

    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: `FOLDERID_Downloads` is a static GUID; flags are plain 0; the
    // token is null (current user); `raw` is a valid out-pointer that receives
    // a CoTaskMem-allocated null-terminated string on success.
    let hr =
        unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut raw) };
    if hr < 0 || raw.is_null() {
        return None;
    }

    let mut len = 0usize;
    // SAFETY: on success `raw` is a null-terminated UTF-16 string owned by us.
    while unsafe { *raw.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: we just measured `len` UTF-16 code units starting at `raw`.
    let text = unsafe { std::slice::from_raw_parts(raw, len) };
    let path = String::from_utf16(text).ok().map(PathBuf::from);
    // SAFETY: `raw` was allocated by SHGetKnownFolderPath with CoTaskMemAlloc.
    unsafe {
        CoTaskMemFree(raw.cast());
    }
    path.filter(|p| !p.as_os_str().is_empty())
}

#[cfg(not(windows))]
fn known_downloads() -> Option<PathBuf> {
    None
}
