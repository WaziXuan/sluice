//! Task file encoding: `request` encrypted with DPAPI, `view.url` cut to its path.

use std::path::Path;

use serde_json::{Map, Value};
use sluice_core::{Error, ErrorKind, RequestSpec, Result, TaskRecord, TaskState, TaskView};

use crate::atomic;
use crate::doc::{self, Doc};
use crate::dpapi;

/// Outcome of reading one task file.
pub(crate) enum Loaded {
    Task(Box<TaskRecord>),
    /// Newer format; the file is left untouched and skipped.
    Future(u64),
    /// Unreadable; the caller quarantines the file.
    Damaged,
}

/// Builds the on-disk form of a task with secrets encrypted.
pub(crate) fn encode(record: &TaskRecord, priority: bool) -> Result<Vec<u8>> {
    let request_json = serde_json::to_vec(&record.request)
        .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化任务请求：{e}")))?;
    let request_enc = dpapi::protect(&request_json)?;

    let mut view = record.view.clone();
    view.url = RequestSpec::new(&record.view.url).safe_url();

    let mut fields = Map::new();
    fields.insert(
        "view".to_string(),
        serde_json::to_value(view)
            .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化任务：{e}")))?,
    );
    fields.insert("request_enc".to_string(), Value::String(request_enc));
    fields.insert(
        "probe".to_string(),
        serde_json::to_value(&record.probe)
            .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化任务：{e}")))?,
    );
    fields.insert(
        "variant".to_string(),
        serde_json::to_value(&record.variant)
            .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化任务：{e}")))?,
    );
    fields.insert(
        "checkpoint".to_string(),
        record.checkpoint.clone().unwrap_or(Value::Null),
    );
    fields.insert(
        "wish".to_string(),
        serde_json::to_value(&record.wish)
            .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化任务：{e}")))?,
    );
    if priority {
        fields.insert("queue_priority".into(), Value::String("priority".into()));
    }
    doc::encode(fields)
}

/// Decodes task file bytes. Never fails: unreadable files are reported as
/// `Damaged`, and an undecryptable request degrades to `Failed(LinkExpired)`.
pub(crate) fn decode(bytes: &[u8]) -> Loaded {
    let value = match doc::classify(bytes) {
        Doc::Current(value) => value,
        Doc::Future(version) => return Loaded::Future(version),
        Doc::Damaged => return Loaded::Damaged,
    };

    let Some(view_value) = value.get("view") else {
        return Loaded::Damaged;
    };
    let Ok(mut view) = serde_json::from_value::<TaskView>(view_value.clone()) else {
        return Loaded::Damaged;
    };
    let Some(request_enc) = value.get("request_enc").and_then(Value::as_str) else {
        return Loaded::Damaged;
    };
    let Ok(probe) = serde_json::from_value(value.get("probe").cloned().unwrap_or(Value::Null))
    else {
        return Loaded::Damaged;
    };
    let Ok(variant) = serde_json::from_value(value.get("variant").cloned().unwrap_or(Value::Null))
    else {
        return Loaded::Damaged;
    };
    let Ok(checkpoint) = serde_json::from_value::<Option<Value>>(
        value.get("checkpoint").cloned().unwrap_or(Value::Null),
    ) else {
        return Loaded::Damaged;
    };

    // Files from before this field, or with a damaged one, still hold a usable task.
    let wish = value
        .get("wish")
        .and_then(|wish| serde_json::from_value(wish.clone()).ok())
        .unwrap_or_default();

    let request = dpapi::unprotect(request_enc)
        .ok()
        .and_then(|plain| serde_json::from_slice::<RequestSpec>(&plain).ok());

    let request = match request {
        Some(request) => {
            // The file only kept the URL up to its path; the encrypted copy has the whole link.
            view.url = request.url.clone();
            request
        }
        None => {
            // Made by another Windows user or computer: the link cannot be recovered,
            // but the task itself is still usable and can be given a new link.
            // A finished task has nothing to resume, so its state is left alone.
            if !matches!(view.state, TaskState::Done) {
                view.state = TaskState::Failed {
                    error: Error::new(
                        ErrorKind::LinkExpired,
                        "无法恢复任务请求：链接的签名或登录信息已无法解密，请换一个新链接",
                    ),
                };
            }
            RequestSpec::new(view.url.clone())
        }
    };

    Loaded::Task(Box::new(TaskRecord {
        view,
        request,
        probe,
        variant,
        checkpoint,
        wish,
    }))
}

/// Reads an already-stored checkpoint from a task file, if there is one.
pub(crate) fn stored_checkpoint(path: &Path) -> Result<Option<Value>> {
    let Some(bytes) = atomic::read_optional(path)? else {
        return Ok(None);
    };
    match doc::classify(&bytes) {
        Doc::Current(value) => Ok(value
            .get("checkpoint")
            .and_then(|c| serde_json::from_value::<Option<Value>>(c.clone()).ok())
            .flatten()),
        Doc::Future(version) => Err(Error::new(
            ErrorKind::Internal,
            format!(
                "无法读取 {}：它由更新版本的 Sluice 写入（格式版本 {version}）",
                path.display()
            ),
        )),
        Doc::Damaged => Ok(None),
    }
}

/// Returns a copy of a current task document with only its checkpoint replaced.
pub(crate) fn with_checkpoint(bytes: &[u8], data: &Value) -> Result<Vec<u8>> {
    let Doc::Current(mut value) = doc::classify(bytes) else {
        return Err(Error::new(
            ErrorKind::Internal,
            "无法保存检查点：任务文件已损坏",
        ));
    };
    let Some(object) = value.as_object_mut() else {
        return Err(Error::new(
            ErrorKind::Internal,
            "无法保存检查点：任务文件已损坏",
        ));
    };
    object.insert("checkpoint".to_string(), data.clone());
    serde_json::to_vec(&value)
        .map_err(|e| Error::new(ErrorKind::Internal, format!("无法序列化任务：{e}")))
}

/// Whether `path` currently holds a file we should not overwrite.
pub(crate) fn existing_state(path: &Path) -> Result<ExistingState> {
    let Some(bytes) = atomic::read_optional(path)? else {
        return Ok(ExistingState::Missing);
    };
    Ok(match doc::classify(&bytes) {
        Doc::Current(_) => ExistingState::Current,
        Doc::Future(version) => ExistingState::Future(version),
        Doc::Damaged => ExistingState::Damaged,
    })
}

pub(crate) enum ExistingState {
    Missing,
    Current,
    Future(u64),
    Damaged,
}

/// Format version of `existing_state`'s future file, for error messages.
pub(crate) fn future_error(path: &Path, version: u64) -> Error {
    Error::new(
        ErrorKind::Internal,
        format!(
            "无法覆盖 {}：它由更新版本的 Sluice 写入（格式版本 {version}）",
            path.display()
        ),
    )
}

pub(crate) fn stored_priority(path: &Path) -> bool {
    let Ok(Some(bytes)) = atomic::read_optional(path) else {
        return false;
    };
    matches!(doc::classify(&bytes), Doc::Current(value)
        if value.get("queue_priority").and_then(Value::as_str) == Some("priority"))
}
