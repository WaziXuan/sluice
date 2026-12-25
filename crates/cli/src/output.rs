//! Output helpers: sanitizing tasks and formatting them for people.

use sluice_core::protocol::Reply;
use sluice_core::{Error, ErrorKind, ProbeInfo, RequestSpec, TaskKind, TaskState, TaskView};

use crate::lang::{chinese, pick, say};

/// URL without query or fragment, safe to print or return.
pub fn safe_url(url: &str) -> String {
    RequestSpec::new(url).safe_url()
}

/// Copy of `task` whose URL carries no query or fragment.
pub fn sanitize_task(mut task: TaskView) -> TaskView {
    task.url = safe_url(&task.url);
    task
}

/// Copy of a reply with every task URL sanitized.
pub fn sanitize_reply(reply: Reply) -> Reply {
    match reply {
        Reply::Task { task } => Reply::Task {
            task: Box::new(sanitize_task(*task)),
        },
        Reply::Tasks { tasks } => Reply::Tasks {
            tasks: tasks.into_iter().map(sanitize_task).collect(),
        },
        Reply::CaptureResult {
            correlation,
            disposition,
            task,
            reused,
            possible_duplicate,
            candidate,
            reason,
        } => Reply::CaptureResult {
            correlation,
            disposition,
            task: task.map(|mut task| {
                task.url.clear();
                task.dir.clear();
                task.variants.clear();
                task.file_name = crate::native::sanitize_name(
                    task.file_name.split(['?', '#']).next().unwrap_or_default(),
                );
                task.retry = None;
                if let TaskState::Failed { error } = &mut task.state {
                    error.message = "下载失败，请在 Sluice 中查看".into();
                }
                task
            }),
            reused,
            possible_duplicate,
            candidate,
            reason,
        },
        other => other,
    }
}

pub fn state_label(state: &TaskState) -> &'static str {
    match state {
        TaskState::AwaitingConfirm => pick("等待确认", "waiting for you"),
        TaskState::Queued => pick("排队中", "waiting"),
        TaskState::Probing => pick("探测中", "checking"),
        TaskState::Running => pick("下载中", "downloading"),
        TaskState::Merging => pick("合并中", "merging"),
        TaskState::Paused => pick("已暂停", "paused"),
        TaskState::Done => pick("已完成", "done"),
        TaskState::Failed { .. } => pick("失败", "failed"),
    }
}

fn task_state(task: &TaskView) -> &'static str {
    if task.retry.is_some() {
        pick(
            "等待网络，稍后自动重试",
            "waiting for the network, tries again by itself",
        )
    } else {
        state_label(&task.state)
    }
}

pub fn kind_label(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Http => "HTTP",
        TaskKind::Hls => "HLS",
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn percent(done: u64, total: Option<u64>) -> Option<u32> {
    let total = total?;
    if total == 0 {
        return None;
    }
    Some(((u128::from(done.min(total)) * 100) / u128::from(total)) as u32)
}

/// One line for `sluicectl list`.
pub fn task_line(task: &TaskView) -> String {
    let progress = match percent(task.done, task.total) {
        Some(p) => format!("{p}%"),
        None => format_bytes(task.done),
    };
    format!(
        "#{}  {}  {}  {}  {}",
        task.id,
        task_state(task),
        task.file_name,
        progress,
        safe_url(&task.url)
    )
}

fn row(zh: &'static str, en: &'static str, value: impl std::fmt::Display) -> String {
    say!("{zh}：{value}", "{en}: {value}")
}

fn yes_no(yes: bool) -> &'static str {
    if yes {
        pick("可以", "yes")
    } else {
        pick("不可以", "no")
    }
}

/// Detail block for `sluicectl show`.
pub fn task_detail(task: &TaskView) -> String {
    let mut lines = vec![
        format!("{} #{}", pick("任务", "Task"), task.id),
        row("  名称", "  Name", &task.file_name),
        row("  类型", "  Type", kind_label(task.kind)),
        row("  状态", "  State", task_state(task)),
    ];
    if let Some(retry) = &task.retry {
        lines.push(row("  原因", "  Reason", reason(&retry.error)));
    }
    if let TaskState::Failed { error } = &task.state {
        lines.push(row("  原因", "  Reason", reason(error)));
    }
    let progress = match task.total {
        Some(total) => format!(
            "{} / {} ({}%)",
            format_bytes(task.done),
            format_bytes(total),
            percent(task.done, Some(total)).unwrap_or(0)
        ),
        None => format_bytes(task.done),
    };
    lines.push(row("  进度", "  Progress", progress));
    let speed = format!("{}/s", format_bytes(task.bytes_per_sec));
    lines.push(row("  速度", "  Speed", speed));
    if let Some(eta) = task.eta_secs {
        lines.push(say!("  剩余：{eta} 秒", "  Time left: {eta} s"));
    }
    lines.push(row("  连接", "  Connections", task.connections));
    if task.speed_limit > 0 {
        let limit = format!("{}/s", format_bytes(task.speed_limit));
        lines.push(row("  限速", "  Speed limit", limit));
    }
    lines.push(row("  续传", "  Can resume", yes_no(task.resumable)));
    lines.push(row("  文件夹", "  Folder", task.dir.display()));
    lines.push(row("  地址", "  Address", safe_url(&task.url)));
    lines.join("\n")
}

/// Detail block for `sluicectl probe`.
pub fn probe_detail(info: &ProbeInfo) -> String {
    let mut lines = vec![
        row("名称", "Name", &info.file_name),
        row("类型", "Type", kind_label(info.kind)),
    ];
    if let Some(kind) = &info.content_type {
        lines.push(row("内容类型", "Content type", kind));
    }
    let size = info.total.map_or(say!("未知", "unknown"), format_bytes);
    lines.push(row("大小", "Size", size));
    lines.push(row("续传", "Can resume", yes_no(info.resumable)));
    for variant in &info.variants {
        let (width, height) = variant.resolution.unwrap_or_default();
        let kbps = variant.bandwidth / 1000;
        lines.push(row(
            "清晰度",
            "Quality",
            format!("{width}x{height}, {kbps} kbit/s"),
        ));
    }
    lines.join("\n")
}

/// Message for the user: prefers the text of the service, prefixes technical ones.
pub fn user_message(error: &Error) -> String {
    let reason = reason(error);
    if ["无法", "Cannot "]
        .iter()
        .any(|start| reason.starts_with(start))
    {
        reason
    } else {
        say!("无法完成操作：{reason}", "Cannot do this: {reason}")
    }
}

/// Why something failed. The service writes Chinese, so English is made from the kind.
fn reason(error: &Error) -> String {
    let is_chinese = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
    if chinese() || !error.message.contains(is_chinese) {
        return error.message.clone();
    }
    english(error)
}

fn english(error: &Error) -> String {
    if error.message.starts_with("无法连接代理") {
        return "Cannot reach the proxy. Check that it is running.".into();
    }
    if error.message.starts_with("无法更换链接") {
        return "Cannot replace the link: the task has to be paused or failed, and the new link has to lead to the same file".into();
    }
    let text = match error.kind {
        ErrorKind::Network => "Cannot connect: network error",
        ErrorKind::Timeout => "Cannot connect: no answer in time",
        ErrorKind::LinkExpired => "Cannot download: the link has expired or needs a sign-in",
        ErrorKind::HttpStatus => "Cannot download: the server refused",
        ErrorKind::RemoteChanged => "Cannot go on: the file on the server has changed",
        ErrorKind::DiskFull => "Cannot save the file: the disk is full",
        ErrorKind::Io => "Cannot read or write a file, or reach Sluice",
        ErrorKind::Protected => "Cannot download: the file is protected",
        ErrorKind::InvalidInput => "Cannot do this with this task or these values",
        ErrorKind::NotFound => "Cannot find the task or the file",
        ErrorKind::Cancelled => "Cancelled",
        ErrorKind::Internal => "Cannot do this: something went wrong in Sluice",
    };
    match error.status {
        Some(status) => format!("{text} (HTTP {status})"),
        None => text.into(),
    }
}

pub fn unexpected_reply(reply: &Reply) -> Error {
    let what = match reply {
        Reply::Hello { .. } => "hello",
        Reply::Ok => "ok",
        Reply::Probe { .. } => "probe",
        Reply::Task { .. } => "task",
        Reply::Tasks { .. } => "tasks",
        Reply::Declined => "declined",
        Reply::CaptureResult { .. } => "capture_result",
        Reply::QueuePriorities { .. } => "queue_priorities",
        Reply::QueuePrioritySet { .. } => "queue_priority_set",
        Reply::BatchRow { .. } => "batch_row",
        Reply::Settings { .. } => "settings",
        Reply::AwaitingLink { .. } => "awaiting_link",
        Reply::Bridge { .. } => "bridge",
        Reply::Surroundings { .. } => "surroundings",
        Reply::Update { .. } => "update",
        Reply::Plugins { .. } => "plugins",
        Reply::Plugin { .. } => "plugin",
        Reply::Resolved { .. } => "resolved",
        Reply::NeedsSites { .. } => "needs_sites",
        Reply::Error { .. } => "error",
    };
    Error::new(
        ErrorKind::Internal,
        say!(
            "无法完成操作：后台返回了意外的回复（{what}）",
            "Cannot do this: Sluice gave an unexpected answer ({what})"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_formatted_with_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn percent_handles_missing_and_zero_totals() {
        assert_eq!(percent(50, Some(100)), Some(50));
        assert_eq!(percent(150, Some(100)), Some(100));
        assert_eq!(percent(50, None), None);
        assert_eq!(percent(50, Some(0)), None);
    }

    #[test]
    fn safe_url_strips_query_and_fragment() {
        assert_eq!(
            safe_url("https://example.test/a/b.mp4?token=secret#frag"),
            "https://example.test/a/b.mp4"
        );
    }

    #[test]
    fn english_reasons_come_from_the_kind_and_the_status() {
        let mut error = Error::new(ErrorKind::HttpStatus, "无法下载：服务器说请求太多");
        error.status = Some(429);
        assert_eq!(
            english(&error),
            "Cannot download: the server refused (HTTP 429)"
        );
        let error = Error::new(ErrorKind::RemoteChanged, "无法更换链接：无法确认原文件版本");
        assert!(english(&error).starts_with("Cannot replace the link"));
    }
}
