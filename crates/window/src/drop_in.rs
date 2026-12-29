//! Drag-and-drop into the main window: bounded file inspection and calm hover feedback.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use eframe::egui::{self, FontId, Id, Rect, Stroke, StrokeKind, pos2, vec2};
use serde_json::Value;

use crate::i18n::Lang;
use crate::model;
use crate::theme::*;

/// Maximum bytes read from a dropped text/playlist/shortcut file (+1 sentinel byte).
pub const MAX_TEXT_BYTES: u64 = 512 * 1024;
/// Maximum bytes read from a dropped JSON file (+1 sentinel byte).
pub const MAX_JSON_BYTES: u64 = 256 * 1024;

/// Result of classifying one dropped item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropOutcome {
    Links(Vec<String>),
    SettingsJson(String),
    LinkRule(String),
    TorrentUnsupported,
    Unsupported,
}

/// Aggregated result of classifying all files in a single drop gesture.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BatchDrop {
    pub links: Vec<String>,
    pub settings_json: Option<String>,
    pub link_rule: Option<String>,
    pub saw_torrent: bool,
    pub saw_unsupported: bool,
}

impl BatchDrop {
    pub fn has_actionable(&self) -> bool {
        !self.links.is_empty() || self.settings_json.is_some() || self.link_rule.is_some()
    }
}

/// Coarse extension-only classification for hover frames (never reads disk).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoverKind {
    Links,
    Json,
    Torrent,
    Other,
}

fn extension_of(path: Option<&Path>, name: &str) -> String {
    let ext = path
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .or_else(|| Path::new(name).extension().and_then(|e| e.to_str()))
        .unwrap_or("");
    ext.to_ascii_lowercase()
}

fn is_link_list_ext(ext: &str) -> bool {
    matches!(ext, "url" | "txt" | "links" | "lst" | "md" | "m3u8" | "m3u")
}

/// Classify hovered files purely by extension (zero disk I/O).
pub fn classify_hover<'a>(
    items: impl IntoIterator<Item = (Option<&'a Path>, &'a str)>,
) -> Option<HoverKind> {
    let (mut has_any, mut has_links, mut has_json, mut has_torrent) = (false, false, false, false);
    for (path, name) in items {
        has_any = true;
        let ext = extension_of(path, name);
        if is_link_list_ext(&ext) {
            has_links = true;
        } else if ext == "json" {
            has_json = true;
        } else if ext == "torrent" {
            has_torrent = true;
        }
    }
    if !has_any {
        None
    } else if has_links {
        Some(HoverKind::Links)
    } else if has_json {
        Some(HoverKind::Json)
    } else if has_torrent {
        Some(HoverKind::Torrent)
    } else {
        Some(HoverKind::Other)
    }
}

/// Read at most `limit + 1` bytes from `path`. Returns `(bytes, truncated)`.
pub fn read_bounded(path: &Path, limit: u64) -> Option<(Vec<u8>, bool)> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    let truncated = (buf.len() as u64) > limit;
    if truncated {
        buf.truncate(limit as usize);
    }
    Some((buf, truncated))
}

fn slice_bounded(bytes: &[u8], limit: u64) -> (&[u8], bool) {
    let max = limit as usize;
    if bytes.len() > max {
        (&bytes[..max], true)
    } else {
        (bytes, false)
    }
}

/// Decode UTF-8 (with optional BOM) or UTF-16LE / UTF-16BE (with BOM) bytes to `String`.
pub fn decode_bytes(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]));
        let decoded: String = char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        return Some(decoded);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]));
        let decoded: String = char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        return Some(decoded);
    }
    let raw = std::str::from_utf8(bytes).ok()?;
    Some(raw.strip_prefix('\u{feff}').unwrap_or(raw).to_string())
}

fn text_from_bytes(bytes: &[u8], truncated: bool) -> String {
    let owned = decode_bytes(bytes).unwrap_or_else(|| {
        let lossy = String::from_utf8_lossy(bytes);
        lossy.strip_prefix('\u{feff}').unwrap_or(&lossy).to_string()
    });
    let trimmed = owned.strip_prefix('\u{feff}').unwrap_or(&owned);
    if truncated {
        // Drop the trailing possibly-cut line so no truncated URL leaks through.
        if let Some(pos) = trimmed.rfind('\n') {
            trimmed[..pos].to_string()
        } else {
            String::new()
        }
    } else {
        trimmed.to_string()
    }
}

/// Parse a Windows `.url` Internet Shortcut file for its `URL=...` entry.
pub fn parse_url_shortcut(text: &str) -> Vec<String> {
    let mut in_section = false;
    let mut saw_any_section = false;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            saw_any_section = true;
            in_section = section.trim().eq_ignore_ascii_case("InternetShortcut");
            continue;
        }
        if !in_section && saw_any_section {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("url")
        {
            let url = value.trim();
            if model::looks_like_url(url) && seen.insert(url.to_string()) {
                out.push(url.to_string());
            }
        }
    }
    out
}

fn strip_wrapping_punct(token: &str) -> &str {
    let had_open_paren = token.starts_with('(');
    let had_open_bracket = token.starts_with('[');
    let mut s = token.trim_start_matches(['<', '(', '[', '"', '\'']);
    loop {
        if let Some(rest) = s.strip_suffix(['.', ',', ';', '>', '"', '\'']) {
            s = rest;
            continue;
        }
        if let Some(rest) = s.strip_suffix(')') {
            let opens = rest.bytes().filter(|&b| b == b'(').count();
            let closes = rest.bytes().filter(|&b| b == b')').count();
            if had_open_paren || closes >= opens {
                s = rest;
                continue;
            }
        }
        if let Some(rest) = s.strip_suffix(']') {
            let opens = rest.bytes().filter(|&b| b == b'[').count();
            let closes = rest.bytes().filter(|&b| b == b']').count();
            if had_open_bracket || closes >= opens {
                s = rest;
                continue;
            }
        }
        break;
    }
    s
}

/// Extract HTTP/HTTPS/FTP URLs from text/playlist/markdown content, preserving order.
pub fn extract_links(text: &str, playlist: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || (playlist && trimmed.starts_with('#')) {
            continue;
        }
        for raw in trimmed.split_whitespace() {
            if let Some(start) = raw.find("](") {
                let inner = strip_wrapping_punct(&raw[start + 2..]);
                if model::looks_like_url(inner) && seen.insert(inner.to_string()) {
                    out.push(inner.to_string());
                    continue;
                }
            }
            let candidate = strip_wrapping_punct(raw);
            if model::looks_like_url(candidate) && seen.insert(candidate.to_string()) {
                out.push(candidate.to_string());
            }
        }
    }
    out
}

pub fn is_settings_value(value: &Value) -> bool {
    value.get("schema").and_then(Value::as_str) == Some("sluice.settings")
        || (value.get("app").and_then(Value::as_str) == Some(sluice_core::portable::PORTABLE_APP)
            && value.get("settings").is_some_and(Value::is_object))
}

/// Classify a JSON payload using schema checks (never auto-installs rules).
pub fn classify_json(text: &str) -> DropOutcome {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return DropOutcome::Unsupported;
    };
    if is_settings_value(&value) {
        return DropOutcome::SettingsJson(text.to_string());
    }
    if let Some(obj) = value.as_object()
        && obj.get("id").and_then(Value::as_str).is_some()
        && obj.get("from").and_then(Value::as_str).is_some()
        && obj.get("to").and_then(Value::as_str).is_some()
    {
        let pretty = serde_json::to_string_pretty(&value).unwrap_or_else(|_| text.to_string());
        return DropOutcome::LinkRule(pretty);
    }
    DropOutcome::Unsupported
}

/// Pure classifier for one dropped file (path and/or in-memory bytes).
pub fn classify_item(path: Option<&Path>, name: &str, bytes: Option<&[u8]>) -> DropOutcome {
    let ext = extension_of(path, name);
    if ext == "torrent" {
        return DropOutcome::TorrentUnsupported;
    }
    if ext == "json" {
        let (buf, truncated) = match bytes {
            Some(b) => {
                let (s, t) = slice_bounded(b, MAX_JSON_BYTES);
                (s.to_vec(), t)
            }
            None => match path.and_then(|p| read_bounded(p, MAX_JSON_BYTES)) {
                Some(pair) => pair,
                None => return DropOutcome::Unsupported,
            },
        };
        if truncated {
            return DropOutcome::Unsupported;
        }
        let Some(text) = decode_bytes(&buf) else {
            return DropOutcome::Unsupported;
        };
        return classify_json(&text);
    }
    if is_link_list_ext(&ext) {
        let (buf, truncated) = match bytes {
            Some(b) => {
                let (s, t) = slice_bounded(b, MAX_TEXT_BYTES);
                (s.to_vec(), t)
            }
            None => match path.and_then(|p| read_bounded(p, MAX_TEXT_BYTES)) {
                Some(pair) => pair,
                None => return DropOutcome::Unsupported,
            },
        };
        let text = text_from_bytes(&buf, truncated);
        let links = if ext == "url" {
            parse_url_shortcut(&text)
        } else {
            extract_links(&text, matches!(ext.as_str(), "m3u8" | "m3u"))
        };
        return if links.is_empty() {
            DropOutcome::Unsupported
        } else {
            DropOutcome::Links(links)
        };
    }
    DropOutcome::Unsupported
}

/// Classify an entire `DroppedFile` batch from egui.
pub fn classify_dropped_files(files: &[egui::DroppedFile]) -> BatchDrop {
    let mut batch = BatchDrop::default();
    let mut seen_links = HashSet::new();
    for file in files {
        let outcome = classify_item(file.path.as_deref(), &file.name, file.bytes.as_deref());
        match outcome {
            DropOutcome::Links(links) => {
                for url in links {
                    if seen_links.insert(url.clone()) {
                        batch.links.push(url);
                    }
                }
            }
            DropOutcome::SettingsJson(raw) => {
                batch.settings_json = Some(raw);
            }
            DropOutcome::LinkRule(pretty) => {
                batch.link_rule = Some(pretty);
            }
            DropOutcome::TorrentUnsupported => {
                batch.saw_torrent = true;
            }
            DropOutcome::Unsupported => {
                batch.saw_unsupported = true;
            }
        }
    }
    batch
}

/// Paint a calm inset drop ring and centered floating pill over `panel_rect`.
pub fn paint_hover_overlay(
    ctx: &egui::Context,
    panel_rect: Rect,
    lang: Lang,
    hovered: &[egui::HoveredFile],
) {
    let kind = classify_hover(hovered.iter().map(|f| (f.path.as_deref(), f.mime.as_str())));
    let Some(kind) = kind else {
        return;
    };
    let (stroke_color, tint, icon, label) = match kind {
        HoverKind::Links => (
            accent(),
            accent().gamma_multiply(0.05),
            I_ADD,
            lang.t("松开以添加链接", "Drop to add links"),
        ),
        HoverKind::Json => (
            accent(),
            accent().gamma_multiply(0.05),
            I_INFO,
            lang.t("松开以导入设置或规则", "Drop to import settings or rule"),
        ),
        HoverKind::Torrent => (
            warning(),
            warning().gamma_multiply(0.05),
            I_WARN,
            lang.t("不支持种子文件", "Torrent files aren't supported"),
        ),
        HoverKind::Other => (
            border_strong(),
            raised().gamma_multiply(0.35),
            I_INFO,
            lang.t(
                "可拖入链接文本、.url 或 .json",
                "Drop links, a .url shortcut, or .json",
            ),
        ),
    };
    let layer = egui::LayerId::new(egui::Order::Foreground, Id::new("drop-in-overlay"));
    let p = ctx.layer_painter(layer).with_clip_rect(panel_rect);
    let ring = panel_rect.shrink(8.0);
    p.rect(
        ring,
        10,
        tint,
        Stroke::new(1.5, stroke_color),
        StrokeKind::Inside,
    );

    let icon_galley = p.layout_no_wrap(icon.to_string(), FontId::new(18.0, icons()), stroke_color);
    let text_galley = p.layout_no_wrap(label.to_owned(), FontId::new(13.0, semibold()), text());
    let gap = 8.0;
    let pad = vec2(16.0, 10.0);
    let content_w = icon_galley.size().x + gap + text_galley.size().x;
    let content_h = icon_galley.size().y.max(text_galley.size().y);
    let pill_rect = Rect::from_center_size(ring.center(), vec2(content_w, content_h) + pad * 2.0);
    p.add(shadow(6, 18, 36, 90).as_shape(pill_rect, 10));
    p.rect(
        pill_rect,
        10,
        popup(),
        Stroke::new(1.0, stroke_color.gamma_multiply(0.55)),
        StrokeKind::Inside,
    );
    let left = pill_rect.left() + pad.x;
    let cy = pill_rect.center().y;
    p.galley(
        pos2(left, cy - icon_galley.size().y / 2.0),
        icon_galley.clone(),
        stroke_color,
    );
    p.galley(
        pos2(
            left + icon_galley.size().x + gap,
            cy - text_galley.size().y / 2.0,
        ),
        text_galley,
        text(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sluice-drop-in-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn url_shortcut_parsing_handles_case_and_crlf() {
        let raw = "\u{feff}[{000214A0-0000-0000-C000-000000000046}]\r\nProp3=19,11\r\n[InternetShortcut]\r\nURL=https://example.test/archive.zip\r\nIDList=\r\n[Other]\r\nURL=https://ignored.test/x\r\n";
        assert_eq!(
            parse_url_shortcut(raw),
            vec!["https://example.test/archive.zip"]
        );
        let lower = "[internetshortcut]\nurl = http://example.test/a.bin\n";
        assert_eq!(parse_url_shortcut(lower), vec!["http://example.test/a.bin"]);
        assert!(parse_url_shortcut("[InternetShortcut]\nURL=javascript:alert(1)\n").is_empty());
    }

    #[test]
    fn extract_links_dedups_and_handles_markdown_and_playlists() {
        let md = "See [file](https://a.test/one_(1).zip) and <https://a.test/two.mp4>.\nBare: https://a.test/three_(x).iso\nDuplicate: https://a.test/one_(1).zip\n";
        assert_eq!(
            extract_links(md, false),
            vec![
                "https://a.test/one_(1).zip",
                "https://a.test/two.mp4",
                "https://a.test/three_(x).iso",
            ]
        );
        let m3u = "#EXTM3U\n#EXTINF:10,https://comment.test/ignore.ts\nhttps://cdn.test/seg1.ts\nhttps://cdn.test/seg2.ts\n";
        assert_eq!(
            extract_links(m3u, true),
            vec!["https://cdn.test/seg1.ts", "https://cdn.test/seg2.ts"]
        );
    }

    #[test]
    fn classify_item_handles_torrent_settings_rule_and_unknown() {
        assert_eq!(
            classify_item(Some(Path::new("ubuntu.TORRENT")), "", None),
            DropOutcome::TorrentUnsupported
        );
        let settings_json = br#"{"schema":"sluice.settings","settings":{}}"#;
        let path = Path::new(r"C:\tmp\backup.json");
        assert_eq!(
            classify_item(Some(path), "", Some(settings_json)),
            DropOutcome::SettingsJson(String::from_utf8_lossy(settings_json).into_owned())
        );
        assert_eq!(
            classify_item(None, "backup.json", Some(settings_json)),
            DropOutcome::SettingsJson(String::from_utf8_lossy(settings_json).into_owned())
        );
        let (portable_json, _) =
            sluice_core::portable::export_json(&sluice_core::Settings::default()).unwrap();
        let mut bom_portable = vec![0xEF, 0xBB, 0xBF];
        bom_portable.extend_from_slice(portable_json.as_bytes());
        assert_eq!(
            classify_item(Some(path), "", Some(&bom_portable)),
            DropOutcome::SettingsJson(portable_json)
        );
        // UTF-16LE BOM `.url` shortcut
        let mut utf16_url = vec![0xFF, 0xFE];
        for unit in "[InternetShortcut]\r\nURL=https://example.test/utf16.zip\r\n".encode_utf16() {
            utf16_url.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            classify_item(Some(Path::new("shortcut.url")), "", Some(&utf16_url)),
            DropOutcome::Links(vec!["https://example.test/utf16.zip".into()])
        );
        let rule_json = br#"{"id":"gh-raw","from":"https://github.com/a/b/blob/","to":"https://raw.githubusercontent.com/a/b/"}"#;
        match classify_item(Some(Path::new("rule.json")), "", Some(rule_json)) {
            DropOutcome::LinkRule(pretty) => {
                assert!(pretty.contains('\n'));
                assert!(pretty.contains("\"gh-raw\""));
            }
            other => panic!("expected LinkRule, got {other:?}"),
        }
        assert_eq!(
            classify_item(Some(Path::new("random.json")), "", Some(br#"{"foo":1}"#)),
            DropOutcome::Unsupported
        );
        assert_eq!(
            classify_item(Some(Path::new("movie.mkv")), "", None),
            DropOutcome::Unsupported
        );
    }

    #[test]
    fn read_bounded_caps_large_files_and_drops_partial_line() {
        let dir = temp_dir("bounded");
        let path = dir.join("huge.txt");
        let line = "https://example.test/item.bin\n";
        let mut content = String::new();
        while content.len() < (MAX_TEXT_BYTES as usize) + 1024 {
            content.push_str(line);
        }
        std::fs::write(&path, &content).unwrap();
        let (buf, truncated) = read_bounded(&path, MAX_TEXT_BYTES).unwrap();
        assert!(truncated);
        assert_eq!(buf.len() as u64, MAX_TEXT_BYTES);
        let text = text_from_bytes(&buf, truncated);
        let links = extract_links(&text, false);
        assert_eq!(links, vec!["https://example.test/item.bin"]);

        let json_path = dir.join("huge.json");
        let big_json = format!(
            "{{\"schema\":\"sluice.settings\",\"pad\":\"{}\"}}",
            "x".repeat((MAX_JSON_BYTES as usize) + 64)
        );
        std::fs::write(&json_path, big_json).unwrap();
        assert_eq!(
            classify_item(Some(&json_path), "", None),
            DropOutcome::Unsupported
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_dropped_files_combines_multiple_url_shortcuts() {
        let files = vec![
            egui::DroppedFile {
                name: "one.url".into(),
                bytes: Some(Arc::from(
                    b"[InternetShortcut]\nURL=https://a.test/1.zip\n".as_slice(),
                )),
                ..Default::default()
            },
            egui::DroppedFile {
                name: "two.url".into(),
                bytes: Some(Arc::from(
                    b"[InternetShortcut]\nURL=https://a.test/2.zip\n".as_slice(),
                )),
                ..Default::default()
            },
            egui::DroppedFile {
                name: "dup.url".into(),
                bytes: Some(Arc::from(
                    b"[InternetShortcut]\nURL=https://a.test/1.zip\n".as_slice(),
                )),
                ..Default::default()
            },
        ];
        let batch = classify_dropped_files(&files);
        assert_eq!(
            batch.links,
            vec!["https://a.test/1.zip", "https://a.test/2.zip"]
        );
        assert!(!batch.saw_torrent);
        assert!(!batch.saw_unsupported);
    }

    #[test]
    fn hover_classification_uses_extension_priority() {
        assert_eq!(classify_hover([]), None);
        assert_eq!(
            classify_hover([(Some(Path::new("a.torrent")), "")]),
            Some(HoverKind::Torrent)
        );
        assert_eq!(
            classify_hover([(Some(Path::new("backup.json")), "")]),
            Some(HoverKind::Json)
        );
        assert_eq!(
            classify_hover([
                (Some(Path::new("a.torrent")), ""),
                (Some(Path::new("links.url")), ""),
            ]),
            Some(HoverKind::Links)
        );
        assert_eq!(
            classify_hover([(Some(Path::new("photo.png")), "")]),
            Some(HoverKind::Other)
        );
    }
}
