//! The language of what `sluicectl` says: Chinese on a Chinese Windows, English elsewhere.

use std::sync::OnceLock;

fn chosen(name: Option<&str>) -> Option<bool> {
    let name = name?.trim().to_ascii_lowercase();
    match name.split(['-', '_']).next()? {
        "zh" => Some(true),
        "en" => Some(false),
        _ => None,
    }
}

/// `SLUICE_LANG` (`zh` or `en`) wins over the language of Windows.
pub fn chinese() -> bool {
    static CHINESE: OnceLock<bool> = OnceLock::new();
    *CHINESE.get_or_init(|| {
        chosen(std::env::var("SLUICE_LANG").ok().as_deref()).unwrap_or_else(windows_is_chinese)
    })
}

#[cfg(windows)]
fn windows_is_chinese() -> bool {
    // SAFETY: takes no arguments and only reads a setting.
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    // The low ten bits are the primary language; 4 is Chinese.
    id & 0x3ff == 4
}

#[cfg(not(windows))]
fn windows_is_chinese() -> bool {
    false
}

/// The Chinese or the English text.
pub fn pick(zh: &'static str, en: &'static str) -> &'static str {
    if chinese() { zh } else { en }
}

/// Like [`pick`], as a `String`; both texts can name variables, as in `format!`.
macro_rules! say {
    ($zh:literal, $en:literal $(,)?) => {
        if $crate::lang::chinese() {
            format!($zh)
        } else {
            format!($en)
        }
    };
}
pub(crate) use say;

#[cfg(test)]
mod tests {
    use super::chosen;

    #[test]
    fn only_known_names_choose_a_language() {
        assert_eq!(chosen(Some("zh")), Some(true));
        assert_eq!(chosen(Some("zh-TW")), Some(true));
        assert_eq!(chosen(Some("EN_us")), Some(false));
        for other in [None, Some(""), Some("fr")] {
            assert_eq!(chosen(other), None);
        }
    }
}
