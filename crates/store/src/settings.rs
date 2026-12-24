//! `settings.json`: defaults for missing fields, clamped bounds, versioned format.

use std::path::Path;

use serde_json::{Map, Value};
use sluice_core::{Error, ErrorKind, Result, Settings};

use crate::atomic;
use crate::doc::{self, Doc};
use crate::dpapi;

pub(crate) const CONNECTIONS_MIN: u8 = 1;
pub(crate) const CONNECTIONS_MAX: u8 = 32;
pub(crate) const MAX_ACTIVE_MIN: u8 = 1;
pub(crate) const MAX_ACTIVE_MAX: u8 = 16;

/// Applies the documented bounds and resolves an empty download folder.
fn normalize(settings: &mut Settings) {
    settings.connections = settings.connections.clamp(CONNECTIONS_MIN, CONNECTIONS_MAX);
    settings.max_active = settings.max_active.clamp(MAX_ACTIVE_MIN, MAX_ACTIVE_MAX);
    if settings.download_dir.as_os_str().is_empty() {
        settings.download_dir = dpapi::default_download_dir();
    }
}

/// A proxy address may carry a password, so such an address is kept encrypted:
/// `{"mode":"manual","url_enc":"…"}` instead of `url`.
fn hide_proxy(body: &mut Value) -> Result<()> {
    let Some(proxy) = body.get_mut("proxy").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let Some(url) = proxy.get("url").and_then(Value::as_str) else {
        return Ok(());
    };
    if url.contains('@') {
        let hidden = dpapi::protect(url.as_bytes())?;
        proxy.remove("url");
        proxy.insert("url_enc".to_string(), Value::String(hidden));
    }
    Ok(())
}

/// Undoes [`hide_proxy`]. An address another Windows user encrypted cannot be read:
/// the rest of the settings still loads, without a proxy.
fn reveal_proxy(body: &mut Value) {
    let Some(proxy) = body.get_mut("proxy").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(hidden) = proxy.remove("url_enc") {
        let url = hidden
            .as_str()
            .and_then(|text| dpapi::unprotect(text).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok());
        match url {
            Some(url) => proxy.insert("url".to_string(), Value::String(url)),
            None => proxy.insert("mode".to_string(), Value::String("none".to_string())),
        };
    }
}

/// Reads `settings.json`. Never fails because of bad content: damaged files are
/// quarantined and defaults returned; newer-format files are left untouched.
pub(crate) fn load(path: &Path) -> Result<Settings> {
    let Some(bytes) = atomic::read_patiently(path)? else {
        let mut settings = Settings::default();
        normalize(&mut settings);
        return Ok(settings);
    };
    match doc::classify(&bytes) {
        Doc::Future(version) => {
            doc::report_future(path, version);
            let mut settings = Settings::default();
            normalize(&mut settings);
            Ok(settings)
        }
        Doc::Damaged => {
            atomic::quarantine(path)?;
            let mut settings = Settings::default();
            normalize(&mut settings);
            Ok(settings)
        }
        Doc::Current(value) => {
            let mut body = value.get("settings").cloned().unwrap_or(Value::Null);
            reveal_proxy(&mut body);
            let parsed = if body.is_null() {
                Some(Settings::default())
            } else {
                serde_json::from_value::<Settings>(body).ok()
            };
            let Some(mut settings) = parsed else {
                // The version matches but the payload is unusable: keep a copy.
                atomic::quarantine(path)?;
                let mut settings = Settings::default();
                normalize(&mut settings);
                return Ok(settings);
            };
            normalize(&mut settings);
            Ok(settings)
        }
    }
}

/// Writes `settings.json` atomically, refusing to clobber a newer format.
pub(crate) fn save(path: &Path, settings: &Settings) -> Result<()> {
    let mut normalized = settings.clone();
    normalize(&mut normalized);

    if let Some(bytes) = atomic::read_optional(path)?
        && let Doc::Future(version) = doc::classify(&bytes)
    {
        return Err(Error::new(
            ErrorKind::Internal,
            format!(
                "无法覆盖 {}：它由更新版本的 Sluice 写入（格式版本 {version}）",
                path.display()
            ),
        ));
    }

    let mut body = serde_json::to_value(&normalized)
        .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化设置：{e}")))?;
    hide_proxy(&mut body)?;
    let mut fields = Map::new();
    fields.insert("settings".to_string(), body);
    let bytes = doc::encode(fields)?;
    atomic::write_atomic(path, &bytes)
}
