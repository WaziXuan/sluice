//! Output helpers: sanitizing tasks and formatting them for people.

use sluice_core::protocol::Reply;
use sluice_core::{Error, ErrorKind, ProbeInfo, RequestSpec, TaskKind, TaskState, TaskView};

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
        TaskState::AwaitingConfirm => "等待确认",
        TaskState::Queued => "排队中",
        TaskState::Probing => "探测中",
        TaskState::Running => "下载中",
        TaskState::Merging => "合并中",
        TaskState::Paused => "已暂停",
        TaskState::Done => "已完成",
        TaskState::Failed { .. } => "失败",
    }
}

fn task_state(task: &TaskView) -> &'static str {
    if task.retry.is_some() {
        "等待网络，稍后自动重试"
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

/// Detail block for `sluicectl show`.
pub fn task_detail(task: &TaskView) -> String {
    let mut lines = vec![
        format!("任务 #{}", task.id),
        format!("  名称：{}", task.file_name),
        format!("  类型：{}", kind_label(task.kind)),
        format!("  状态：{}", task_state(task)),
    ];
    if let Some(retry) = &task.retry {
        lines.push(format!("  原因：{}", retry.error.message));
    }
    if let TaskState::Failed { error } = &task.state {
        lines.push(format!("  原因：{}", error.message));
    }
    let progress = match task.total {
        Some(total) => format!(
            "{} / {}（{}%）",
            format_bytes(task.done),
            format_bytes(total),
            percent(task.done, Some(total)).unwrap_or(0)
        ),
        None => format_bytes(task.done),
    };
    lines.push(format!("  进度：{progress}"));
    lines.push(format!("  速度：{}/s", format_bytes(task.bytes_per_sec)));
    if let Some(eta) = task.eta_secs {
        lines.push(format!("  剩余：{eta} 秒"));
    }
    lines.push(format!("  连接：{}", task.connections));
    if task.speed_limit > 0 {
        lines.push(format!("  限速：{}/s", format_bytes(task.speed_limit)));
    }
    lines.push(format!(
        "  续传：{}",
        if task.resumable {
            "可以"
        } else {
            "不可以"
        }
    ));
    lines.push(format!("  文件夹：{}", task.dir.display()));
    lines.push(format!("  地址：{}", safe_url(&task.url)));
    lines.join("\n")
}

/// Detail block for `sluicectl probe`.
pub fn probe_detail(info: &ProbeInfo) -> String {
    let mut lines = vec![
        format!("名称：{}", info.file_name),
        format!("类型：{}", kind_label(info.kind)),
    ];
    if let Some(kind) = &info.content_type {
        lines.push(format!("内容类型：{kind}"));
    }
    let size = info.total.map_or("未知".to_string(), format_bytes);
    lines.push(format!("大小：{size}"));
    let resumable = if info.resumable {
        "可以"
    } else {
        "不可以"
    };
    lines.push(format!("续传：{resumable}"));
    for variant in &info.variants {
        let (width, height) = variant.resolution.unwrap_or_default();
        let kbps = variant.bandwidth / 1000;
        lines.push(format!("清晰度：{width}x{height}，{kbps} kbit/s"));
    }
    lines.join("\n")
}

/// Message for the user: prefers the daemon's Chinese text, prefixes technical ones.
pub fn user_message(error: &Error) -> String {
    if error.message.starts_with("无法") {
        error.message.clone()
    } else {
        format!("无法完成操作：{}", error.message)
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
        Reply::Update { .. } => "update",
        Reply::Plugins { .. } => "plugins",
        Reply::Plugin { .. } => "plugin",
        Reply::Resolved { .. } => "resolved",
        Reply::NeedsSites { .. } => "needs_sites",
        Reply::Error { .. } => "error",
    };
    Error::new(
        ErrorKind::Internal,
        format!("无法完成操作：后台返回了意外的回复（{what}）"),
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
}
