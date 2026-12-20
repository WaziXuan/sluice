//! Two languages for the window: Chinese and English, chosen by the `language` setting.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// `setting` is `Settings::language`: "zh-CN", "en" or "" to follow Windows.
    pub fn pick(setting: &str, system_zh: bool) -> Lang {
        match setting {
            "en" => Lang::En,
            "zh-CN" => Lang::Zh,
            _ => {
                if system_zh {
                    Lang::Zh
                } else {
                    Lang::En
                }
            }
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        match code {
            "zh-CN" | "zh" => Some(Lang::Zh),
            "en" => Some(Lang::En),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-CN",
            Lang::En => "en",
        }
    }

    /// Pick the Chinese or English text.
    pub fn t(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            Lang::Zh => zh,
            Lang::En => en,
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn is_zh(self) -> bool {
        matches!(self, Lang::Zh)
    }
}

/// Windows LANGID: the primary language id 0x04 covers every Chinese region.
pub fn langid_is_chinese(lang_id: u16) -> bool {
    lang_id & 0x03ff == 0x0004
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_setting_wins_over_system() {
        assert_eq!(Lang::pick("en", true), Lang::En);
        assert_eq!(Lang::pick("zh-CN", false), Lang::Zh);
    }

    #[test]
    fn empty_setting_follows_system() {
        assert_eq!(Lang::pick("", true), Lang::Zh);
        assert_eq!(Lang::pick("", false), Lang::En);
        // An unknown code is treated like "follow the system".
        assert_eq!(Lang::pick("fr", false), Lang::En);
        assert_eq!(Lang::pick("fr", true), Lang::Zh);
    }

    #[test]
    fn codes_round_trip() {
        for lang in [Lang::Zh, Lang::En] {
            assert_eq!(Lang::from_code(lang.code()), Some(lang));
        }
        assert_eq!(Lang::from_code(""), None);
    }

    #[test]
    fn chinese_langids() {
        assert!(langid_is_chinese(0x0804)); // zh-CN
        assert!(langid_is_chinese(0x0404)); // zh-TW
        assert!(langid_is_chinese(0x0c04)); // zh-HK
        assert!(!langid_is_chinese(0x0409)); // en-US
    }
}
