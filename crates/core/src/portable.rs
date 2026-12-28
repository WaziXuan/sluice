//! Portable JSON export and import for Sluice settings and site rules.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::{Error, ErrorKind, ProxySetting, Result, Settings};

pub const PORTABLE_APP: &str = "sluice";
pub const PORTABLE_FORMAT: u32 = 1;

const MAX_CONNECTIONS: u8 = 32;
const MAX_ACTIVE: u8 = 16;
const MAX_CAPTURE_MIN_BYTES: u64 = 10_000 * 1024 * 1024;
const PROXY_SCHEMES: [&str; 4] = ["http", "https", "socks5", "socks5h"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableSettings {
    pub app: String,
    pub format: u32,
    pub settings: Settings,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportNote {
    pub stripped_proxy_auth: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportNote {
    pub reset_missing_dir: bool,
    pub clamped_values: bool,
}

/// Export `settings` as pretty-printed UTF-8 JSON wrapped in [`PortableSettings`].
///
/// Clears ephemeral runtime state (`last_limit`) and strips username/password
/// credentials from manual proxy URLs so secrets never leave the machine.
pub fn export_json(settings: &Settings) -> Result<(String, ExportNote)> {
    let mut out = settings.clone();
    let mut note = ExportNote::default();
    out.last_limit = 0;

    if let ProxySetting::Manual { url } = &mut out.proxy {
        let (clean, stripped) = strip_proxy_auth(url);
        if stripped {
            *url = clean;
            note.stripped_proxy_auth = true;
        }
    }

    let bundle = PortableSettings {
        app: PORTABLE_APP.into(),
        format: PORTABLE_FORMAT,
        settings: out,
    };
    let json = serde_json::to_string_pretty(&bundle)
        .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化设置：{e}")))?;
    Ok((json, note))
}

/// Import settings from either a wrapped [`PortableSettings`] JSON document or
/// a bare [`Settings`] JSON object, checking whether the `download_dir` root exists.
pub fn import_json(raw: &str) -> Result<(Settings, ImportNote)> {
    import_json_with(raw, |root| root.exists())
}

/// Like [`import_json`], with a caller-supplied root existence check for tests.
pub fn import_json_with(
    raw: &str,
    root_exists: impl Fn(&Path) -> bool,
) -> Result<(Settings, ImportNote)> {
    let value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("无法解析设置文件：{e}")))?;
    let obj = value.as_object().ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidInput,
            "无法导入：设置文件必须是 JSON 对象",
        )
    })?;

    let is_envelope =
        obj.contains_key("app") || obj.contains_key("format") || obj.contains_key("settings");
    let mut settings: Settings = if is_envelope {
        let app = obj.get("app").and_then(|v| v.as_str()).ok_or_else(|| {
            Error::new(ErrorKind::InvalidInput, "无法导入：缺少或无效的 app 字段")
        })?;
        if app != PORTABLE_APP {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("无法导入：不支持的应用标识 “{app}”"),
            ));
        }

        let format = obj
            .get("format")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidInput,
                    "无法导入：缺少或无效的 format 字段",
                )
            })?;
        if format == 0 || format > PORTABLE_FORMAT {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("无法导入：不支持的设置文件版本 {format}"),
            ));
        }

        let inner = obj
            .get("settings")
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "无法导入：缺少 settings 字段"))?;
        if !inner.is_object() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法导入：settings 字段必须是 JSON 对象",
            ));
        }
        serde_json::from_value(inner.clone())
            .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("无法导入设置内容：{e}")))?
    } else {
        serde_json::from_value(value)
            .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("无法导入设置内容：{e}")))?
    };

    let mut note = ImportNote::default();

    // Validate manual proxy URL before accepting the settings.
    if let ProxySetting::Manual { url } = &settings.proxy {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            validate_manual_proxy(trimmed)?;
        }
    }

    // Clamp numeric limits.
    let connections = settings.connections.clamp(1, MAX_CONNECTIONS);
    if connections != settings.connections {
        settings.connections = connections;
        note.clamped_values = true;
    }

    let max_active = settings.max_active.clamp(1, MAX_ACTIVE);
    if max_active != settings.max_active {
        settings.max_active = max_active;
        note.clamped_values = true;
    }

    let capture_min = settings.capture_min_bytes.min(MAX_CAPTURE_MIN_BYTES);
    if capture_min != settings.capture_min_bytes {
        settings.capture_min_bytes = capture_min;
        note.clamped_values = true;
    }

    // Normalize capture_skip_ext: trim, strip leading '.', lowercase, drop empties, dedup.
    let normalized_ext = normalize_skip_ext(&settings.capture_skip_ext);
    if normalized_ext != settings.capture_skip_ext {
        settings.capture_skip_ext = normalized_ext;
        note.clamped_values = true;
    }

    // Normalize language code.
    if !matches!(settings.language.as_str(), "" | "zh-CN" | "en") {
        settings.language.clear();
        note.clamped_values = true;
    }

    // Check download_dir root/drive existence.
    if !settings.download_dir.as_os_str().is_empty() {
        let root_ok = settings
            .download_dir
            .ancestors()
            .last()
            .is_some_and(|root| !root.as_os_str().is_empty() && root_exists(root));
        if !root_ok {
            settings.download_dir = PathBuf::new();
            note.reset_missing_dir = true;
        }
    }

    // Ephemeral runtime value.
    settings.last_limit = 0;

    Ok((settings, note))
}

fn validate_manual_proxy(raw: &str) -> Result<()> {
    let parsed = Url::parse(raw)
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "无法导入：代理地址无效"))?;
    if !PROXY_SCHEMES.contains(&parsed.scheme()) || !parsed.has_host() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法导入：不支持的代理地址（支持 http、https、socks5、socks5h）",
        ));
    }
    Ok(())
}

fn strip_proxy_auth(raw: &str) -> (String, bool) {
    if raw.contains("://")
        && let Ok(mut parsed) = Url::parse(raw)
    {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let had_trailing_slash = raw.ends_with('/');
            if parsed.set_username("").is_ok() && parsed.set_password(None).is_ok() {
                let mut clean = parsed.to_string();
                if !had_trailing_slash
                    && parsed.path() == "/"
                    && parsed.query().is_none()
                    && parsed.fragment().is_none()
                {
                    clean.pop();
                }
                return (clean, true);
            }
            return strip_proxy_auth_raw(raw);
        }
        return (raw.to_string(), false);
    }
    strip_proxy_auth_raw(raw)
}

fn strip_proxy_auth_raw(raw: &str) -> (String, bool) {
    if let Some((scheme, rest)) = raw.split_once("://") {
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(authority_end);
        if let Some((_, host)) = authority.rsplit_once('@') {
            return (format!("{scheme}://{host}{tail}"), true);
        }
        return (raw.to_string(), false);
    }
    let authority_end = raw.find(['/', '?', '#']).unwrap_or(raw.len());
    let (authority, tail) = raw.split_at(authority_end);
    if let Some((_, host)) = authority.rsplit_once('@') {
        return (format!("{host}{tail}"), true);
    }
    (raw.to_string(), false)
}

fn normalize_skip_ext(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let clean = item.trim().trim_start_matches('.').to_ascii_lowercase();
        if !clean.is_empty() && seen.insert(clean.clone()) {
            out.push(clean);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CaptureMode, SiteCaptureRule};
    use std::collections::BTreeMap;

    fn rich_settings() -> Settings {
        let mut rules = BTreeMap::new();
        rules.insert("cdn.example.test".into(), SiteCaptureRule::Direct);
        rules.insert("login.example.test".into(), SiteCaptureRule::Browser);
        rules.insert("docs.example.test".into(), SiteCaptureRule::Ask);
        Settings {
            download_dir: PathBuf::from(r"C:\Downloads"),
            connections: 8,
            max_active: 4,
            speed_limit: 5 * 1024 * 1024,
            last_limit: 1024 * 1024,
            capture: CaptureMode::Direct,
            capture_min_bytes: 2 * 1024 * 1024,
            capture_skip_ext: vec!["exe".into(), "msi".into()],
            capture_site_rules: Some(rules),
            proxy: ProxySetting::Manual {
                url: "http://127.0.0.1:7890".into(),
            },
            proxy_fallback: false,
            remux_mp4: false,
            notify_done: false,
            progress_window: false,
            done_window: true,
            category_folders: true,
            server_date: true,
            user_agent: "SluiceTest/1.0".into(),
            ndm_bridge: false,
            ndm_panel: false,
            auto_update: true,
            language: "en".into(),
        }
    }

    #[test]
    fn round_trip_preserves_settings_and_resets_last_limit() {
        let original = rich_settings();
        let (json, export_note) = export_json(&original).unwrap();
        assert!(!export_note.stripped_proxy_auth);

        let envelope: PortableSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(envelope.app, PORTABLE_APP);
        assert_eq!(envelope.format, PORTABLE_FORMAT);
        assert_eq!(envelope.settings.last_limit, 0);

        let (imported, import_note) = import_json_with(&json, |_| true).unwrap();
        assert!(!import_note.reset_missing_dir);
        assert!(!import_note.clamped_values);

        let mut expected = original;
        expected.last_limit = 0;
        assert_eq!(imported, expected);
    }

    #[test]
    fn export_strips_proxy_credentials() {
        let cases = [
            (
                "http://alice:s3cr3t@127.0.0.1:8080",
                "http://127.0.0.1:8080",
                &["alice", "s3cr3t"][..],
            ),
            (
                "socks5://user%40name:p%3Ass@proxy.local:1080",
                "socks5://proxy.local:1080",
                &["user%40name", "p%3Ass"][..],
            ),
            (
                "https://onlyuser@proxy.local:8443",
                "https://proxy.local:8443",
                &["onlyuser"][..],
            ),
            (
                "http://:onlypass@proxy.local:8080",
                "http://proxy.local:8080",
                &["onlypass"][..],
            ),
            (
                "http://baduser:p@ss@proxy.local:8080/path",
                "http://proxy.local:8080/path",
                &["baduser", "p@ss"][..],
            ),
            (
                "rawuser:rawpass@127.0.0.1:9000",
                "127.0.0.1:9000",
                &["rawuser", "rawpass"][..],
            ),
        ];
        for (raw_url, expected_url, secrets) in cases {
            let settings = Settings {
                proxy: ProxySetting::Manual {
                    url: raw_url.into(),
                },
                ..Settings::default()
            };
            let (json, note) = export_json(&settings).unwrap();
            assert!(note.stripped_proxy_auth, "expected stripped for {raw_url}");
            for secret in secrets {
                assert!(!json.contains(secret), "leaked {secret:?} in {json}");
            }
            let envelope: PortableSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(
                envelope.settings.proxy,
                ProxySetting::Manual {
                    url: expected_url.into(),
                }
            );
        }
    }

    #[test]
    fn accepts_bare_settings_object() {
        let mut settings = rich_settings();
        settings.last_limit = 0;
        let bare = serde_json::to_string(&settings).unwrap();
        let (imported, note) = import_json_with(&bare, |_| true).unwrap();
        assert_eq!(imported, settings);
        assert!(!note.reset_missing_dir);
        assert!(!note.clamped_values);
    }

    #[test]
    fn rejects_unknown_app_and_bad_format() {
        let wrong_app = r#"{"app":"other","format":1,"settings":{}}"#;
        assert_eq!(
            import_json_with(wrong_app, |_| true).unwrap_err().kind,
            ErrorKind::InvalidInput
        );

        let future_format = format!(
            r#"{{"app":"sluice","format":{},"settings":{{}}}}"#,
            PORTABLE_FORMAT + 1
        );
        assert_eq!(
            import_json_with(&future_format, |_| true).unwrap_err().kind,
            ErrorKind::InvalidInput
        );

        let zero_format = r#"{"app":"sluice","format":0,"settings":{}}"#;
        assert_eq!(
            import_json_with(zero_format, |_| true).unwrap_err().kind,
            ErrorKind::InvalidInput
        );

        let missing_settings = r#"{"app":"sluice","format":1}"#;
        assert_eq!(
            import_json_with(missing_settings, |_| true)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidInput
        );
    }

    #[test]
    fn rejects_malformed_json_and_invalid_proxy() {
        for bad in [
            "{not json",
            "[]",
            "\"hello\"",
            r#"{"proxy":{"mode":"manual","url":"ftp://127.0.0.1:21"}}"#,
            r#"{"proxy":{"mode":"manual","url":"not a url"}}"#,
            r#"{"proxy":{"mode":"manual","url":"127.0.0.1:8080"}}"#,
            r#"{"proxy":{"mode":"manual","url":"http://"}}"#,
        ] {
            let err = import_json_with(bad, |_| true).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidInput, "input: {bad}");
        }

        // Empty manual proxy URL and valid proxy schemes are accepted.
        for ok in [
            r#"{"proxy":{"mode":"manual","url":""}}"#,
            r#"{"proxy":{"mode":"manual","url":"http://127.0.0.1:8080"}}"#,
            r#"{"proxy":{"mode":"manual","url":"https://proxy.example:443"}}"#,
            r#"{"proxy":{"mode":"manual","url":"socks5://127.0.0.1:1080"}}"#,
            r#"{"proxy":{"mode":"manual","url":"socks5h://127.0.0.1:1080"}}"#,
        ] {
            assert!(import_json_with(ok, |_| true).is_ok(), "input: {ok}");
        }
    }

    #[test]
    fn missing_root_resets_download_dir_and_existing_root_keeps_it() {
        let settings = Settings {
            download_dir: PathBuf::from(r"G:\Downloads\Sluice"),
            ..Settings::default()
        };
        let (json, _) = export_json(&settings).unwrap();

        let (imported_missing, note_missing) =
            import_json_with(&json, |root| root != Path::new(r"G:\")).unwrap();
        assert!(note_missing.reset_missing_dir);
        assert!(imported_missing.download_dir.as_os_str().is_empty());

        let (imported_present, note_present) =
            import_json_with(&json, |root| root == Path::new(r"G:\")).unwrap();
        assert!(!note_present.reset_missing_dir);
        assert_eq!(
            imported_present.download_dir,
            PathBuf::from(r"G:\Downloads\Sluice")
        );
    }

    #[test]
    fn normalizes_and_clamps_out_of_range_values() {
        let raw = r#"{
            "connections": 99,
            "max_active": 0,
            "capture_min_bytes": 999999999999999,
            "capture_skip_ext": [" .ISO ", "iso", "..ZIP", "", "  ", "Tar"],
            "language": "fr-FR",
            "last_limit": 50000
        }"#;
        let (imported, note) = import_json_with(raw, |_| true).unwrap();
        assert!(note.clamped_values);
        assert!(!note.reset_missing_dir);
        assert_eq!(imported.connections, 32);
        assert_eq!(imported.max_active, 1);
        assert_eq!(imported.capture_min_bytes, MAX_CAPTURE_MIN_BYTES);
        assert_eq!(imported.capture_skip_ext, vec!["iso", "zip", "tar"]);
        assert_eq!(imported.language, "");
        assert_eq!(imported.last_limit, 0);

        let low = r#"{"connections": 0, "max_active": 50}"#;
        let (imported, note) = import_json_with(low, |_| true).unwrap();
        assert!(note.clamped_values);
        assert_eq!(imported.connections, 1);
        assert_eq!(imported.max_active, 16);
    }
}
