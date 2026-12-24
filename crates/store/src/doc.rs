//! Format version handling shared by `settings.json` and task files.

use std::path::Path;

use sluice_core::{Error, ErrorKind, Result};

/// Format version written by this build. A file with a higher number was made
/// by a newer Sluice and must not be rewritten.
pub(crate) const FORMAT_VERSION: u64 = 1;

pub(crate) enum Doc {
    /// Known version, with the parsed JSON object.
    Current(serde_json::Value),
    /// Newer than this build understands.
    Future(u64),
    /// Not JSON, not an object, or no usable version number.
    Damaged,
}

/// Parses raw file bytes and classifies them by format version.
pub(crate) fn classify(bytes: &[u8]) -> Doc {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Doc::Damaged;
    };
    let Some(object) = value.as_object() else {
        return Doc::Damaged;
    };
    let Some(version) = object.get("version").and_then(|v| v.as_u64()) else {
        return Doc::Damaged;
    };
    if version > FORMAT_VERSION {
        Doc::Future(version)
    } else if version == FORMAT_VERSION {
        Doc::Current(value)
    } else {
        Doc::Damaged
    }
}

/// Serializes a document of the current format version.
pub(crate) fn encode(fields: serde_json::Map<String, serde_json::Value>) -> Result<Vec<u8>> {
    let mut object = serde_json::Map::with_capacity(fields.len() + 1);
    object.insert(
        "version".to_string(),
        serde_json::Value::from(FORMAT_VERSION),
    );
    object.extend(fields);
    serde_json::to_vec(&serde_json::Value::Object(object))
        .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化数据：{e}")))
}

/// Prints a one-line notice about a skipped newer file (no secrets involved).
pub(crate) fn report_future(path: &Path, version: u64) {
    sluice_core::note(&format!(
        "跳过 {}：格式版本 {version} 比当前支持的 {FORMAT_VERSION} 新，未改动该文件",
        path.display()
    ));
}
