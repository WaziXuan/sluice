//! Formatting shared by the list, the details panel and the confirm window.

use sluice_core::{TaskState, TaskView, Variant};

use crate::i18n::Lang;

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

/// 0 -> "0 B", 1536 -> "1.5 KB", 15 MiB -> "16 MB".
pub fn fmt_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// 0 means no transfer: shown as a dash.
pub fn fmt_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        "—".to_string()
    } else {
        format!("{}/s", fmt_size(bytes_per_sec))
    }
}

/// The speed of everything together: nothing yet is "0 B/s" there.
pub fn total_speed(bytes_per_sec: u64) -> String {
    format!("{}/s", fmt_size(bytes_per_sec))
}

pub fn fmt_eta(lang: Lang, eta_secs: Option<u64>) -> String {
    let Some(secs) = eta_secs else {
        return "—".to_string();
    };
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    match lang {
        Lang::Zh => {
            if secs < 60 {
                format!("{s} 秒")
            } else if secs < 3600 {
                if s == 0 {
                    format!("{m} 分")
                } else {
                    format!("{m} 分 {s} 秒")
                }
            } else if m == 0 {
                format!("{h} 小时")
            } else {
                format!("{h} 小时 {m} 分")
            }
        }
        Lang::En => {
            if secs < 60 {
                format!("{s} s")
            } else if secs < 3600 {
                if s == 0 {
                    format!("{m} min")
                } else {
                    format!("{m} min {s} s")
                }
            } else if m == 0 {
                format!("{h} h")
            } else {
                format!("{h} h {m} min")
            }
        }
    }
}

/// 0..=1 for the thin bar under a row.
pub fn progress_fraction(view: &TaskView) -> f32 {
    if matches!(view.state, TaskState::Done) {
        return 1.0;
    }
    if let Some(total) = view.total.filter(|t| *t > 0) {
        return (view.done as f64 / total as f64).clamp(0.0, 1.0) as f32;
    }
    if let Some((done, all)) = view.pieces_done.filter(|(_, all)| *all > 0) {
        return ((done as f32) / (all as f32)).clamp(0.0, 1.0);
    }
    0.0
}

/// Progress column: a percentage, or finished/all pieces for HLS.
pub fn percent_text(view: &TaskView) -> String {
    if matches!(view.state, TaskState::Done) {
        return "100%".to_string();
    }
    if view.total.is_some_and(|t| t > 0) {
        return format!("{:.0}%", progress_fraction(view) * 100.0);
    }
    if let Some((done, all)) = view.pieces_done.filter(|(_, all)| *all > 0) {
        return format!("{done}/{all}");
    }
    "—".to_string()
}

/// The percentage of a row; none while it cannot be known.
pub fn row_percent(view: &TaskView) -> Option<String> {
    let known = view.total.is_some_and(|t| t > 0) || view.pieces_done.is_some_and(|(_, n)| n > 0);
    known.then(|| format!("{:.0}%", progress_fraction(view) * 100.0))
}

/// Size column: total size, or bytes downloaded so far when the total is unknown.
pub fn size_text(view: &TaskView) -> String {
    match view.total {
        Some(total) => fmt_size(total),
        None if view.done > 0 => fmt_size(view.done),
        None => "—".to_string(),
    }
}

/// One quality of an HLS master playlist: "1080p · 4.8 Mbps".
pub fn variant_label(v: &Variant) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some((w, h)) = v.resolution {
        if h > 0 {
            parts.push(format!("{h}p"));
        } else if w > 0 {
            parts.push(format!("{w}px"));
        }
    }
    if v.bandwidth > 0 {
        parts.push(format!("{:.1} Mbps", v.bandwidth as f64 / 1_000_000.0));
    }
    if parts.is_empty() {
        "—".to_string()
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::{TaskId, TaskKind};
    use std::path::PathBuf;

    fn view(state: TaskState, total: Option<u64>, done: u64) -> TaskView {
        TaskView {
            id: TaskId(1),
            kind: TaskKind::Http,
            url: "https://example.test/x".into(),
            dir: PathBuf::from(r"C:\Downloads"),
            file_name: "x.bin".into(),
            state,
            total,
            done,
            pieces_done: None,
            bytes_per_sec: 0,
            eta_secs: None,
            connections: 4,
            speed_limit: 0,
            resumable: true,
            pieces: Vec::new(),
            variants: Vec::new(),
            created_unix: 0,
            finished_unix: None,
            retry: None,
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(fmt_size(0), "0 B");
        assert_eq!(fmt_size(1023), "1023 B");
        assert_eq!(fmt_size(1024), "1.0 KB");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(10 * 1024), "10 KB");
        assert_eq!(fmt_size(23 * 1024 * 1024 + 512 * 1024), "24 MB");
        assert_eq!(fmt_size(1024 * 1024 * 1024), "1.0 GB");
        assert_eq!(fmt_size(5 * 1024u64.pow(4)), "5.0 TB");
    }

    #[test]
    fn speeds() {
        assert_eq!(fmt_speed(0), "—");
        assert_eq!(fmt_speed(1024), "1.0 KB/s");
        assert_eq!(fmt_speed(3 * 1024 * 1024), "3.0 MB/s");
    }

    #[test]
    fn eta_in_both_languages() {
        assert_eq!(fmt_eta(Lang::Zh, None), "—");
        assert_eq!(fmt_eta(Lang::Zh, Some(0)), "0 秒");
        assert_eq!(fmt_eta(Lang::Zh, Some(45)), "45 秒");
        assert_eq!(fmt_eta(Lang::Zh, Some(60)), "1 分");
        assert_eq!(fmt_eta(Lang::Zh, Some(125)), "2 分 5 秒");
        assert_eq!(fmt_eta(Lang::Zh, Some(3600)), "1 小时");
        assert_eq!(fmt_eta(Lang::Zh, Some(7500)), "2 小时 5 分");
        assert_eq!(fmt_eta(Lang::En, None), "—");
        assert_eq!(fmt_eta(Lang::En, Some(45)), "45 s");
        assert_eq!(fmt_eta(Lang::En, Some(60)), "1 min");
        assert_eq!(fmt_eta(Lang::En, Some(125)), "2 min 5 s");
        assert_eq!(fmt_eta(Lang::En, Some(7500)), "2 h 5 min");
    }

    #[test]
    fn progress_and_percent() {
        let running = view(TaskState::Running, Some(200), 50);
        assert!((progress_fraction(&running) - 0.25).abs() < 1e-6);
        assert_eq!(percent_text(&running), "25%");

        let done = view(TaskState::Done, Some(200), 200);
        assert_eq!(progress_fraction(&done), 1.0);
        assert_eq!(percent_text(&done), "100%");

        let unknown = view(TaskState::Running, None, 5000);
        assert_eq!(progress_fraction(&unknown), 0.0);
        assert_eq!(percent_text(&unknown), "—");
        assert_eq!(size_text(&unknown), fmt_size(5000));
        assert_eq!(size_text(&running), "200 B");

        let mut hls = view(TaskState::Running, None, 10);
        hls.pieces_done = Some((3, 12));
        assert!((progress_fraction(&hls) - 0.25).abs() < 1e-6);
        assert_eq!(percent_text(&hls), "3/12");
        assert_eq!(row_percent(&hls).as_deref(), Some("25%"));
        assert_eq!(row_percent(&unknown), None);

        // A zero total must not divide by zero.
        let zero = view(TaskState::Running, Some(0), 0);
        assert_eq!(progress_fraction(&zero), 0.0);
        assert_eq!(percent_text(&zero), "—");
    }

    #[test]
    fn variant_labels() {
        let v = Variant {
            id: "a".into(),
            bandwidth: 4_800_000,
            resolution: Some((1920, 1080)),
            codecs: None,
        };
        assert_eq!(variant_label(&v), "1080p · 4.8 Mbps");
        let audio = Variant {
            id: "b".into(),
            bandwidth: 128_000,
            resolution: None,
            codecs: None,
        };
        assert_eq!(variant_label(&audio), "0.1 Mbps");
        let empty = Variant {
            id: "c".into(),
            bandwidth: 0,
            resolution: None,
            codecs: None,
        };
        assert_eq!(variant_label(&empty), "—");
    }
}
