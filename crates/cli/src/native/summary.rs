//! Read-only task summary projection and restricted task action handler
//! for `sluice-host`. Never exposes addresses, disk paths, headers, or raw IDs.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Map, Value, json};
use sluice_core::protocol::{Command, Reply};
use sluice_core::{Error, ErrorKind, TaskId, TaskState, TaskView};

use crate::native::Disposition;
use crate::native::io::{Host, encode_disposition, encode_error};

/// Maximum tasks queried in one `summaries` batch.
pub const MAX_BATCH: usize = 20;
/// Maximum display name length (in Unicode scalar values).
const MAX_NAME_CHARS: usize = 160;

/// Public summary sent to the extension UI. Matches the shared `TaskSummary` contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSummary {
    #[serde(rename = "ref")]
    pub ref_id: String,
    pub name: String,
    pub state: &'static str,
    pub received: u64,
    pub total: Option<u64>,
    pub speed: Option<u64>,
    pub eta: Option<u64>,
    pub actions: &'static [&'static str],
    pub rev: u64,
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Safe display name: basename only, no URL schemes, no control or bidi chars.
pub fn sanitize_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("ftp://")
        || lower.starts_with("blob:")
        || lower.starts_with("data:")
        || lower.starts_with("javascript:")
    {
        return "download".to_string();
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "download".to_string()
    } else {
        cleaned.to_string()
    }
}

fn sip_round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13);
    *v1 ^= *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16);
    *v3 ^= *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21);
    *v3 ^= *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17);
    *v1 ^= *v2;
    *v2 = v2.rotate_left(32);
}

fn siphash24_u64x2(k0: u64, k1: u64, id: u64, created_unix: u64) -> u64 {
    let mut v0 = k0 ^ 0x736f_6d65_7073_6575;
    let mut v1 = k1 ^ 0x646f_7261_6e64_6f6d;
    let mut v2 = k0 ^ 0x6c79_6765_6e65_7261;
    let mut v3 = k1 ^ 0x7465_6462_7974_6573;
    for m in [id, created_unix, 16u64 << 56] {
        v3 ^= m;
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }
    v2 ^= 0xff;
    for _ in 0..4 {
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    v0 ^ v1 ^ v2 ^ v3
}

/// Derives a deterministic opaque reference bound to `(task.id, task.created_unix)`.
/// Contains no URL, disk path, file name, or raw numeric ID.
pub fn derive_task_ref(task: &TaskView) -> String {
    let hi = siphash24_u64x2(
        0x736c_7569_6365_7230,
        0x6566_2d76_312d_6c30,
        task.id.0,
        task.created_unix,
    );
    let lo = siphash24_u64x2(
        0x736c_7569_6365_7231,
        0x6566_2d76_312d_6c31,
        task.id.0,
        task.created_unix,
    );
    format!("t_{hi:016x}{lo:016x}")
}

fn is_valid_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn state_name(state: &TaskState) -> &'static str {
    match state {
        TaskState::AwaitingConfirm => "awaiting",
        TaskState::Queued => "queued",
        TaskState::Probing => "probing",
        TaskState::Running => "running",
        TaskState::Merging => "merging",
        TaskState::Paused => "paused",
        TaskState::Failed { .. } => "failed",
        TaskState::Done => "done",
    }
}

/// Cancel is only offered before any data or file ownership exists: an unstarted
/// `AwaitingConfirm`/`Queued` task with zero bytes received. `Remove { delete_file: false }`
/// still deletes an owned `.part` for started tasks, so those only get pause/resume here and
/// must be removed from the desktop window instead.
fn can_cancel(state: &TaskState, done: u64) -> bool {
    done == 0 && matches!(state, TaskState::AwaitingConfirm | TaskState::Queued)
}

fn allowed_actions(state: &TaskState, done: u64) -> &'static [&'static str] {
    // `locate` is omitted because the frozen core Command enum has no Locate command.
    // `merging` disables unsupported actions.
    match state {
        TaskState::AwaitingConfirm if can_cancel(state, done) => &["confirm", "cancel"],
        TaskState::AwaitingConfirm => &["confirm"],
        TaskState::Queued if can_cancel(state, done) => &["pause", "cancel"],
        TaskState::Queued => &["pause"],
        TaskState::Probing | TaskState::Running => &["pause"],
        TaskState::Merging => &[],
        TaskState::Paused | TaskState::Failed { .. } => &["resume"],
        TaskState::Done => &[],
    }
}

/// Projects a daemon `TaskView` to a privacy-safe `TaskSummary`.
pub fn summary_from_task(task: &TaskView, ref_id: String, rev: u64) -> TaskSummary {
    let active = matches!(
        task.state,
        TaskState::Probing | TaskState::Running | TaskState::Merging
    );
    let total = task.total.filter(|&t| t > 0);
    let speed = active.then_some(task.bytes_per_sec);
    let eta = if active && total.is_some() {
        task.eta_secs
    } else {
        None
    };
    TaskSummary {
        ref_id,
        name: sanitize_name(&task.file_name),
        state: state_name(&task.state),
        received: task.done,
        total,
        speed,
        eta,
        actions: allowed_actions(&task.state, task.done),
        rev,
    }
}

fn check_keys(object: &Map<String, Value>, allowed: &[&str]) -> Result<(), Error> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "拒绝执行：不允许的字段".to_string(),
            ));
        }
    }
    Ok(())
}

fn parse_id_ref(object: &Map<String, Value>) -> Result<(TaskId, String), Error> {
    let Some(id) = object.get("id").and_then(Value::as_u64) else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法执行：缺少任务编号",
        ));
    };
    let Some(ref_id) = object.get("ref").and_then(Value::as_str) else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法执行：缺少任务引用",
        ));
    };
    if !is_valid_ref(ref_id) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法执行：任务引用格式不正确",
        ));
    }
    Ok((TaskId(id), ref_id.to_string()))
}

fn summary_reply(seq: u64, summary: &TaskSummary, outcome: Option<&str>) -> Disposition {
    let mut body = json!({
        "seq": seq,
        "reply": "summary",
        "summary": summary,
    });
    if let Some(outcome) = outcome {
        body["outcome"] = json!(outcome);
    }
    encode_disposition(&body)
}

pub(super) async fn handle_summary(
    host: &mut Host,
    seq: u64,
    object: &Map<String, Value>,
) -> Disposition {
    if let Err(err) = check_keys(object, &["seq", "cmd", "id", "ref"]) {
        return encode_error(seq, err);
    }
    let (id, ref_id) = match parse_id_ref(object) {
        Ok(pair) => pair,
        Err(err) => return encode_error(seq, err),
    };
    match host.forward(Command::Get { id }).await {
        Ok(Reply::Task { task }) if derive_task_ref(&task) == ref_id => {
            summary_reply(seq, &summary_from_task(&task, ref_id, 0), None)
        }
        Ok(Reply::Task { .. }) => {
            encode_error(seq, Error::new(ErrorKind::NotFound, "找不到对应任务"))
        }
        Ok(Reply::Error { error }) => encode_error(seq, error),
        Ok(_) => encode_error(
            seq,
            Error::new(
                ErrorKind::Internal,
                "无法读取任务摘要：后台返回了意外的回复",
            ),
        ),
        Err(error) => encode_error(seq, error),
    }
}

pub(super) async fn handle_summaries(
    host: &mut Host,
    seq: u64,
    object: &Map<String, Value>,
) -> Disposition {
    if let Err(err) = check_keys(object, &["seq", "cmd", "items"]) {
        return encode_error(seq, err);
    }
    let Some(raw_items) = object.get("items").and_then(Value::as_array) else {
        return encode_error(
            seq,
            Error::new(ErrorKind::InvalidInput, "无法执行：缺少任务引用列表"),
        );
    };
    if raw_items.len() > MAX_BATCH {
        return encode_error(
            seq,
            Error::new(
                ErrorKind::InvalidInput,
                "无法执行：单次查询任务数量超过上限",
            ),
        );
    }
    let mut parsed = Vec::with_capacity(raw_items.len());
    let mut seen = BTreeSet::new();
    for item in raw_items {
        let Some(obj) = item.as_object() else {
            return encode_error(
                seq,
                Error::new(ErrorKind::InvalidInput, "无法执行：任务引用项格式不正确"),
            );
        };
        if let Err(err) = check_keys(obj, &["id", "ref"]) {
            return encode_error(seq, err);
        }
        let (id, ref_id) = match parse_id_ref(obj) {
            Ok(pair) => pair,
            Err(err) => return encode_error(seq, err),
        };
        if seen.insert((id.0, ref_id.clone())) {
            parsed.push((id, ref_id));
        }
    }

    let mut summaries = Vec::with_capacity(parsed.len());
    let mut missing = Vec::new();
    let mut cache: BTreeMap<u64, Option<TaskView>> = BTreeMap::new();
    for (id, ref_id) in parsed {
        if let Some(entry) = cache.get(&id.0) {
            match entry {
                Some(task) if derive_task_ref(task) == ref_id => {
                    summaries.push(summary_from_task(task, ref_id, 0));
                }
                _ => missing.push(ref_id),
            }
            continue;
        }
        match host.forward(Command::Get { id }).await {
            Ok(Reply::Task { task }) => {
                let task = *task;
                if derive_task_ref(&task) == ref_id {
                    summaries.push(summary_from_task(&task, ref_id, 0));
                } else {
                    missing.push(ref_id);
                }
                cache.insert(id.0, Some(task));
            }
            Ok(Reply::Error { error }) if error.kind == ErrorKind::NotFound => {
                cache.insert(id.0, None);
                missing.push(ref_id);
            }
            Ok(Reply::Error { error }) => return encode_error(seq, error),
            Ok(_) => {
                return encode_error(
                    seq,
                    Error::new(
                        ErrorKind::Internal,
                        "无法读取任务摘要：后台返回了意外的回复",
                    ),
                );
            }
            Err(error) if error.kind == ErrorKind::NotFound => {
                cache.insert(id.0, None);
                missing.push(ref_id);
            }
            Err(error) => return encode_error(seq, error),
        }
    }
    encode_disposition(&json!({
        "seq": seq,
        "reply": "summaries",
        "summaries": summaries,
        "missing": missing,
    }))
}

pub(super) async fn handle_action(
    host: &mut Host,
    seq: u64,
    object: &Map<String, Value>,
) -> Disposition {
    if let Err(err) = check_keys(object, &["seq", "cmd", "id", "ref", "action"]) {
        return encode_error(seq, err);
    }
    let (id, ref_id) = match parse_id_ref(object) {
        Ok(pair) => pair,
        Err(err) => return encode_error(seq, err),
    };
    let Some(action) = object.get("action").and_then(Value::as_str) else {
        return encode_error(
            seq,
            Error::new(ErrorKind::InvalidInput, "拒绝执行：缺少操作类型"),
        );
    };
    if !matches!(
        action,
        "confirm" | "pause" | "resume" | "cancel" | "await_link"
    ) || (action == "await_link" && !host.supports("relink").await)
    {
        return encode_error(
            seq,
            Error::new(
                ErrorKind::InvalidInput,
                "拒绝执行：不支持的操作".to_string(),
            ),
        );
    }

    // Always inspect live state before dispatching any mutating command.
    let current = match host.forward(Command::Get { id }).await {
        Ok(Reply::Task { task }) => *task,
        Ok(Reply::Error { error }) => return encode_error(seq, error),
        Ok(_) => {
            return encode_error(
                seq,
                Error::new(
                    ErrorKind::Internal,
                    "无法确认当前状态：后台返回了意外的回复",
                ),
            );
        }
        Err(error) => return encode_error(seq, error),
    };

    if derive_task_ref(&current) != ref_id {
        return encode_disposition(&json!({
            "seq": seq,
            "reply": "task_action",
            "ref": ref_id,
            "outcome": "stale",
        }));
    }

    let current_summary = summary_from_task(&current, ref_id.clone(), 0);
    let command = match (action, &current.state) {
        ("await_link", TaskState::Paused | TaskState::Failed { .. }) => {
            Command::AwaitLink { id, on: true }
        }
        ("await_link", _) => return summary_reply(seq, &current_summary, Some("not_allowed")),
        ("confirm", TaskState::AwaitingConfirm) => Command::Confirm {
            id,
            dir: None,
            file_name: None,
            connections: None,
            variant: None,
        },
        ("confirm", _) => {
            return summary_reply(seq, &current_summary, Some("stale"));
        }
        ("pause", TaskState::Queued | TaskState::Probing | TaskState::Running) => {
            Command::Pause { id }
        }
        ("pause", TaskState::Done) => {
            return summary_reply(seq, &current_summary, Some("already_done"));
        }
        ("pause", TaskState::Paused) => {
            return summary_reply(seq, &current_summary, Some("unchanged"));
        }
        ("pause", _) => {
            return summary_reply(seq, &current_summary, Some("not_allowed"));
        }
        ("resume", TaskState::Paused | TaskState::Failed { .. }) => Command::Resume { id },
        ("resume", TaskState::Done) => {
            return summary_reply(seq, &current_summary, Some("already_done"));
        }
        ("resume", TaskState::Queued | TaskState::Probing | TaskState::Running) => {
            return summary_reply(seq, &current_summary, Some("unchanged"));
        }
        ("resume", _) => {
            return summary_reply(seq, &current_summary, Some("not_allowed"));
        }
        ("cancel", TaskState::Done) => {
            return summary_reply(seq, &current_summary, Some("already_done"));
        }
        // Only unstarted tasks without progress: Remove also deletes an owned `.part`
        // even with delete_file: false, so destroying partial data is never one click here.
        ("cancel", state) if can_cancel(state, current.done) => Command::Remove {
            id,
            delete_file: false,
        },
        ("cancel", _) => {
            return summary_reply(seq, &current_summary, Some("not_allowed"));
        }
        _ => unreachable!(),
    };

    match host.forward(command).await {
        Ok(Reply::AwaitingLink {
            session: Some(session),
            ..
        }) if action == "await_link"
            && (8..=64).contains(&session.len())
            && session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
        {
            encode_disposition(&json!({
                "seq": seq, "reply": "awaiting_link", "session": session,
            }))
        }
        Ok(Reply::Task { task }) => {
            summary_reply(seq, &summary_from_task(&task, ref_id, 0), Some("ok"))
        }
        Ok(Reply::Ok) if action == "cancel" => encode_disposition(&json!({
            "seq": seq,
            "reply": "task_action",
            "ref": ref_id,
            "outcome": "canceled",
        })),
        Ok(Reply::Error { error }) => encode_error(seq, error),
        Ok(_) => encode_error(
            seq,
            Error::new(ErrorKind::Internal, "无法完成操作：后台返回了意外的回复"),
        ),
        Err(error) => encode_error(seq, error),
    }
}
