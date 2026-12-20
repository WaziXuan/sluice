//! Free disk space check, and sparse `.part` files for downloads written in pieces.

use std::path::Path;

use sluice_core::{Error, ErrorKind, Result};

/// Free bytes available to the current user on the volume holding `path`.
/// `None` when the platform cannot tell or the path is invalid.
#[cfg(windows)]
pub(crate) fn available_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory_name: *const u16,
            free_bytes_available: *mut u64,
            total_number_of_bytes: *mut u64,
            total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut available: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call, and
    // the three out pointers refer to valid, aligned locals. The function only writes
    // to them.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 { None } else { Some(available) }
}

/// Marks `file` sparse, or ordinary again once every byte is written.
///
/// NTFS fills an ordinary file with zeros up to the furthest write. With sixteen pieces
/// that writes almost the whole file twice and blocks every connection meanwhile.
/// Best effort: FAT and some network drives can't do it, and only lose the speed.
#[cfg(windows)]
pub(crate) fn set_sparse(file: &std::fs::File, sparse: bool) -> bool {
    use std::os::windows::io::AsRawHandle;

    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut std::ffi::c_void,
            code: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }

    let on = u8::from(sparse);
    let mut returned = 0u32;
    // SAFETY: the handle belongs to `file`, which outlives the call; the input is one
    // readable byte (the layout of FILE_SET_SPARSE_BUFFER), there is no output buffer,
    // and `returned` is a valid out pointer. The handle is synchronous, so a null
    // OVERLAPPED is allowed.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            &on,
            1,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    ok != 0
}

#[cfg(not(windows))]
pub(crate) fn set_sparse(_file: &std::fs::File, _sparse: bool) -> bool {
    false
}

#[cfg(not(windows))]
pub(crate) fn available_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Fails with `ErrorKind::DiskFull` when the volume holding `path` cannot take
/// `needed` more bytes.
pub(crate) fn ensure_space(path: &Path, needed: u64) -> Result<()> {
    if needed == 0 {
        return Ok(());
    }
    match available_bytes(path) {
        Some(available) if available < needed => Err(disk_full()),
        _ => Ok(()),
    }
}

pub(crate) fn disk_full() -> Error {
    Error::new(
        ErrorKind::DiskFull,
        "无法下载：磁盘空间不足，请清理空间后重试",
    )
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::{FileExt, MetadataExt};

    #[test]
    fn a_sparse_file_becomes_ordinary_again_with_its_content() {
        const SPARSE: u32 = 0x200;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.part");
        let file = std::fs::File::create(&path).expect("create");
        if !set_sparse(&file, true) {
            return; // the temp folder is on a drive without sparse files
        }
        file.set_len(1 << 20).expect("len");
        assert_ne!(file.metadata().expect("meta").file_attributes() & SPARSE, 0);
        file.seek_write(&[7; 1 << 19], 1 << 19)
            .expect("second half");
        file.seek_write(&[5; 1 << 19], 0).expect("first half");
        assert!(set_sparse(&file, false));
        assert_eq!(file.metadata().expect("meta").file_attributes() & SPARSE, 0);
        let data = std::fs::read(&path).expect("read");
        assert_eq!(data.len(), 1 << 20);
        assert!(data[..1 << 19].iter().all(|b| *b == 5));
        assert!(data[1 << 19..].iter().all(|b| *b == 7));
    }

    #[test]
    fn reports_free_space_and_refuses_impossible_sizes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let available = available_bytes(dir.path()).expect("windows reports free space");
        assert!(available > 0);
        assert!(ensure_space(dir.path(), 1024).is_ok());
        let err = ensure_space(dir.path(), u64::MAX).expect_err("impossible size");
        assert_eq!(err.kind, ErrorKind::DiskFull);
        assert!(ensure_space(dir.path(), 0).is_ok());
    }
}
