//! Words of the tray menu and the notifications, in Chinese or English.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use sluice_core::error::PIECES_MISSING;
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

/// A long name keeps its start and its ending, so that there is room for what follows.
pub fn short_name(name: &str) -> String {
    const START: usize = 56;
    const END: usize = 16;
    let count = name.chars().count();
    if count <= START + END + 1 {
        return name.to_owned();
    }
    let start = name.chars().take(START);
    let end = name.chars().skip(count - END);
    start.chain(['…']).chain(end).collect()
}

/// Which file, and in which folder it is now.
pub fn saved(name: &str, dir: &Path) -> String {
    let to = t("已保存到", "Saved to");
    format!("{}\n{to} {}", short_name(name), dir.display())
}

/// Why something failed. The messages of the engines are Chinese.
pub fn reason(error: &Error) -> String {
    if ENGLISH.load(Ordering::SeqCst) {
        english_reason(error).to_owned()
    } else {
        error.message.clone()
    }
}

/// In the words of the window, see `error_text` there; a test compares them.
fn english_reason(error: &Error) -> &'static str {
    match error.kind {
        ErrorKind::Network | ErrorKind::Timeout if error.message.starts_with("无法连接代理") => {
            "Couldn't reach the proxy. Check that it is running."
        }
        ErrorKind::Network => "Couldn't connect: network error",
        ErrorKind::Timeout => "Couldn't connect: timed out",
        ErrorKind::LinkExpired => "Couldn't download. Check your sign-in or paste a new link.",
        ErrorKind::HttpStatus if error.status == Some(429) => {
            "The server says there are too many requests"
        }
        ErrorKind::HttpStatus if error.server_trouble() => "The server has a problem right now",
        ErrorKind::HttpStatus => "Couldn't download: the server returned an error",
        ErrorKind::RemoteChanged => "Couldn't continue: the file on the server changed",
        ErrorKind::DiskFull => "Couldn't save: the disk is full",
        ErrorKind::Io => "Couldn't read or write the file",
        ErrorKind::Protected => "Couldn't download: this encryption or protection isn't supported",
        ErrorKind::InvalidInput => "Couldn't download: the link or setting is invalid",
        ErrorKind::NotFound if error.message.starts_with(PIECES_MISSING) => {
            "Couldn't download all of it: the server lacks some pieces"
        }
        ErrorKind::NotFound => "The file is no longer on the server. Paste a new link.",
        ErrorKind::Cancelled => "Cancelled",
        ErrorKind::Internal => "Couldn't finish: internal error",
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
            "Couldn't download: the server returned an error"
        );
        let proxy = Error::new(ErrorKind::Network, "无法连接代理：请确认代理程序已启动");
        assert!(english_reason(&proxy).contains("proxy"));
    }

    #[test]
    fn the_window_and_the_notifications_say_the_same() {
        let window = include_str!("../../window/src/model.rs");
        use ErrorKind::*;
        let kinds = [
            Network,
            Timeout,
            LinkExpired,
            HttpStatus,
            RemoteChanged,
            DiskFull,
            Io,
            Protected,
            InvalidInput,
            NotFound,
            Cancelled,
            Internal,
        ];
        for kind in kinds {
            for status in [403, 429, 503] {
                let text = english_reason(&Error::new(kind, "").with_status(status));
                assert!(window.contains(&format!("\"{text}\"")), "{kind:?}: {text}");
            }
        }
        let menu = include_str!("tray_win.rs");
        let texts = include_str!("../../window/src/text.rs");
        for (zh, en) in [
            ("接管浏览器下载", "Browser downloads"),
            ("先询问", "Ask first"),
            ("直接下载", "Start right away"),
            ("不接管", "Leave to the browser"),
            ("打开主窗口", "Open Sluice"),
            ("全部暂停", "Pause all"),
            ("全部继续", "Resume all"),
        ] {
            assert!(texts.contains(&format!("\"{zh}\", \"{en}\"")), "{en}");
            assert!(menu.contains(&format!("\"{zh}(&")), "{zh}");
            assert!(menu.replace('&', "").contains(&format!("\"{en}\"")), "{en}");
        }
    }

    #[test]
    fn a_long_name_leaves_room_for_the_folder() {
        let name = format!("{}-final.mp4", "课".repeat(230));
        let text = saved(&name, Path::new(r"D:\资料\录像"));
        assert!(text.encode_utf16().count() < 256);
        assert!(text.contains("-final.mp4\n") && text.ends_with(r"D:\资料\录像"));
        assert_eq!(short_name("a.pdf"), "a.pdf");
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
