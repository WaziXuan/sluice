//! Words of the tray menu and the notifications, in Chinese or English.

use std::sync::atomic::{AtomicBool, Ordering};

use sluice_core::{Error, ErrorKind};

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// `setting` is `Settings::language`: "zh-CN", "en" or "" to follow Windows.
pub fn follow(setting: &str) {
    ENGLISH.store(english(setting, windows_is_chinese), Ordering::SeqCst);
}

fn english(setting: &str, windows_is_chinese: impl Fn() -> bool) -> bool {
    match setting {
        "en" => true,
        "zh-CN" => false,
        _ => !windows_is_chinese(),
    }
}

pub fn t(zh: &'static str, en: &'static str) -> &'static str {
    if ENGLISH.load(Ordering::SeqCst) {
        en
    } else {
        zh
    }
}

/// Why something failed. The messages of the engines are Chinese.
pub fn reason(error: &Error) -> String {
    if ENGLISH.load(Ordering::SeqCst) {
        english_reason(error)
    } else {
        error.message.clone()
    }
}

fn english_reason(error: &Error) -> String {
    let text = match error.kind {
        ErrorKind::Network | ErrorKind::Timeout if error.message.starts_with("无法连接代理") => {
            "Couldn't reach the proxy. Check that it is running"
        }
        ErrorKind::Network => "Couldn't connect: network error",
        ErrorKind::Timeout => "Couldn't connect: timed out",
        ErrorKind::LinkExpired => "The link or its sign-in has expired",
        ErrorKind::HttpStatus => "The server refused the download",
        ErrorKind::RemoteChanged => "The file on the server has changed",
        ErrorKind::DiskFull => "Couldn't save: the disk is full",
        ErrorKind::Io => "Couldn't read or write the file",
        ErrorKind::Protected => "The video is protected",
        ErrorKind::InvalidInput => "The link or a setting is not valid",
        ErrorKind::NotFound => "The file was not found",
        ErrorKind::Cancelled => "Cancelled",
        ErrorKind::Internal => "Internal error",
    };
    match error.status {
        Some(status) => format!("{text} ({status})"),
        None => text.to_owned(),
    }
}

/// Windows' display language.
#[cfg(windows)]
fn windows_is_chinese() -> bool {
    // SAFETY: no parameters, no pointers.
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    // The primary language covers every Chinese region.
    id & 0x03ff == 0x0004
}

#[cfg(not(windows))]
fn windows_is_chinese() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_wins_over_windows() {
        for windows in [true, false] {
            assert!(english("en", || windows));
            assert!(!english("zh-CN", || windows));
            assert_eq!(english("", || windows), !windows);
        }
    }

    #[test]
    fn an_english_reason_has_no_chinese_in_it() {
        let error = Error::new(ErrorKind::HttpStatus, "无法下载").with_status(403);
        assert_eq!(
            english_reason(&error),
            "The server refused the download (403)"
        );
        let proxy = Error::new(ErrorKind::Network, "无法连接代理：请确认代理程序已启动");
        assert!(english_reason(&proxy).contains("proxy"));
    }

    /// Test programs share the language, so this is the only test that sets it.
    #[test]
    fn words_follow_the_setting() {
        follow("en");
        assert_eq!(t("退出", "Quit"), "Quit");
        follow("zh-CN");
        assert_eq!(t("退出", "Quit"), "退出");
        let error = Error::new(ErrorKind::DiskFull, "无法保存：磁盘已满");
        assert_eq!(reason(&error), "无法保存：磁盘已满");
    }
}
