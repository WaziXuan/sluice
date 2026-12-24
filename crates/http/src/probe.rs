//! Looking at a link before downloading: GET with `Range: bytes=0-0`, file name,
//! resumability, total size and whether the payload is an HLS playlist.

use std::time::Duration;

use sluice_core::{Error, ErrorKind, ProbeInfo, RequestSpec, Result, TaskKind};
use url::Url;

use crate::client::{header_string, send_get, status_error};
use crate::name::{choose_file_name, is_m3u8_content_type};
use crate::source::{HttpSource, Mirror, parse_url};

/// Enough bytes to see `#EXTM3U` at the start of a playlist.
const SNIFF_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentRange {
    pub start: u64,
    pub end: u64,
    pub total: Option<u64>,
}

/// The facts a probe response gives about the resource, before sniffing.
struct Observed {
    content_type: Option<String>,
    etag: Option<String>,
    last_modified: Option<String>,
    disposition: Option<Vec<u8>>,
    final_url: Url,
    total: Option<u64>,
    resumable: bool,
}

/// Also returns where the link led, if it redirects.
pub(crate) async fn probe(
    client: &reqwest::Client,
    request: &RequestSpec,
) -> Result<(ProbeInfo, Option<Mirror>)> {
    let url = parse_url(&request.url)?;
    if url.scheme() == "ftp" {
        return Ok((crate::ftp::probe(&url).await?, None));
    }
    let source = HttpSource::new(client, url, request);
    let info = probe_http(&source).await?;
    Ok((info, source.mirror()))
}

async fn probe_http(source: &HttpSource) -> Result<ProbeInfo> {
    let response = send_get(source, Some("bytes=0-0")).await?;
    let status = response.status().as_u16();
    let observed = match status {
        206 => {
            let observed = observe(&response, true);
            drop(response);
            observed
        }
        200..=299 => {
            let mut response = response;
            let observed = observe(&response, false);
            if wants_sniff(&observed)
                && observed.total != Some(0)
                && let Some(prefix) = read_prefix(&mut response).await
                && is_m3u8_prefix(&prefix)
            {
                drop(response);
                return Ok(finish(observed, TaskKind::Hls));
            }
            drop(response);
            observed
        }
        416 => {
            // A zero-byte file rejects `bytes=0-0`; confirm it is empty, then probe
            // again without a Range.
            let zero_length = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(content_range_total)
                .is_some_and(|total| total == 0);
            drop(response);
            if !zero_length {
                return Err(Error::new(
                    ErrorKind::HttpStatus,
                    "无法下载：服务器拒绝了下载请求（416）",
                ));
            }
            let plain = send_get(source, None).await?;
            let plain_status = plain.status().as_u16();
            if !(200..=299).contains(&plain_status) {
                return Err(status_error(plain_status));
            }
            let observed = observe(&plain, false);
            drop(plain);
            let kind = other_kind(&observed);
            return Ok(finish(observed, kind));
        }
        other => return Err(status_error(other)),
    };

    let mut kind = other_kind(&observed);
    if kind == TaskKind::Http
        && (looks_like_m3u8_url(&observed.final_url) || wants_sniff(&observed))
        && sniff_is_m3u8(source).await
    {
        kind = TaskKind::Hls;
    }
    Ok(finish(observed, kind))
}

fn observe(response: &reqwest::Response, partial: bool) -> Observed {
    let headers = response.headers();
    let content_type = header_string(headers, "content-type");
    let etag = header_string(headers, "etag");
    let last_modified = header_string(headers, "last-modified");
    let disposition = headers
        .get("content-disposition")
        .map(|value| value.as_bytes().to_vec());
    let status = response.status().as_u16();

    let (total, resumable) = if partial {
        match headers
            .get("content-range")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
        {
            // Only a correct `bytes 0-0/total` answer proves ranges work.
            Some(range)
                if range.start == 0 && range.end == 0 && range.total.is_some_and(|t| t >= 1) =>
            {
                (range.total, true)
            }
            _ => (None, false),
        }
    } else {
        let total = if status == 204 {
            Some(0)
        } else {
            header_string(headers, "content-length").and_then(|v| v.parse::<u64>().ok())
        };
        (total, false)
    };

    Observed {
        content_type,
        etag,
        last_modified,
        disposition,
        final_url: response.url().clone(),
        total,
        resumable,
    }
}

fn other_kind(observed: &Observed) -> TaskKind {
    if observed
        .content_type
        .as_deref()
        .is_some_and(is_m3u8_content_type)
    {
        TaskKind::Hls
    } else {
        TaskKind::Http
    }
}

fn finish(observed: Observed, kind: TaskKind) -> ProbeInfo {
    let file_name = choose_file_name(
        &observed.final_url,
        observed.disposition.as_deref(),
        observed.content_type.as_deref(),
    );
    ProbeInfo {
        kind,
        file_name,
        total: observed.total,
        resumable: observed.resumable,
        content_type: observed.content_type,
        etag: observed.etag,
        last_modified: observed.last_modified,
        variants: Vec::new(),
    }
}

async fn sniff_is_m3u8(source: &HttpSource) -> bool {
    let Ok(mut response) = send_get(source, Some("bytes=0-1023")).await else {
        return false;
    };
    if !(200..300).contains(&response.status().as_u16()) {
        return false;
    }
    match read_prefix(&mut response).await {
        Some(prefix) => is_m3u8_prefix(&prefix),
        None => false,
    }
}

/// Reads at most a kilobyte from the start of a body. The rest is abandoned.
async fn read_prefix(response: &mut reqwest::Response) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while out.len() < SNIFF_BYTES {
        match tokio::time::timeout(Duration::from_secs(5), response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let take = (SNIFF_BYTES - out.len()).min(chunk.len());
                out.extend_from_slice(&chunk[..take]);
            }
            _ => break,
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

pub(crate) fn is_m3u8_prefix(prefix: &[u8]) -> bool {
    let text = String::from_utf8_lossy(prefix);
    let text = text.trim_start_matches('\u{feff}');
    text.trim_start().starts_with("#EXTM3U")
}

fn looks_like_m3u8_url(url: &Url) -> bool {
    url.path().to_ascii_lowercase().ends_with(".m3u8")
}

fn wants_sniff(observed: &Observed) -> bool {
    let name = observed.final_url.path();
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".m3u8") || lower.ends_with(".m3u") {
        return false;
    }
    match observed.content_type.as_deref() {
        Some(ct) => {
            let base = ct
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if base.starts_with("video/")
                || base.starts_with("image/")
                || base.starts_with("audio/")
                || base == "application/pdf"
                || base == "application/zip"
            {
                return false;
            }
            if base.is_empty() {
                return true;
            }
            // A generic type on a path that already names a file is almost never a
            // playlist; only sniff when the URL gives no extension to go on.
            matches!(
                base.as_str(),
                "application/octet-stream"
                    | "binary/octet-stream"
                    | "application/unknown"
                    | "text/plain"
                    | "application/mpegurl"
                    | "application/x-mpegurl"
            ) && !has_extension(name)
        }
        None => true,
    }
}

fn has_extension(path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or("");
    match last.rfind('.') {
        Some(idx) if idx > 0 => !last[idx + 1..].is_empty(),
        _ => false,
    }
}

/// Total from `bytes */total`, the form a 416 answer uses.
fn content_range_total(value: &str) -> Option<u64> {
    let value = value.trim();
    let (unit, rest) = value.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (_, total) = rest.trim().split_once('/')?;
    total.trim().parse::<u64>().ok()
}

/// Parses `bytes start-end/total`, `bytes start-end/*` or `bytes */total`.
pub(crate) fn parse_content_range(value: &str) -> Option<ContentRange> {
    let value = value.trim();
    let (unit, rest) = value.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let rest = rest.trim_start();
    let (span, total) = rest.split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        text => Some(text.parse::<u64>().ok()?),
    };
    let span = span.trim();
    if span == "*" {
        return None;
    }
    let (start, end) = span.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    Some(ContentRange { start, end, total })
}

/// 416 on a range request means the range starts past the end of the file.
pub(crate) fn unexpected_status(status: u16) -> Error {
    if status == 416 {
        Error::new(ErrorKind::RemoteChanged, "无法下载：服务器上的文件变小了")
    } else {
        status_error(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_table() {
        assert_eq!(
            parse_content_range("bytes 0-0/64"),
            Some(ContentRange {
                start: 0,
                end: 0,
                total: Some(64)
            })
        );
        assert_eq!(
            parse_content_range("Bytes 10-19/*"),
            Some(ContentRange {
                start: 10,
                end: 19,
                total: None
            })
        );
        assert_eq!(parse_content_range("bytes */0"), None);
        assert_eq!(parse_content_range("bytes 5-4/10"), None);
        assert_eq!(parse_content_range("bytes 0-1"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range(""), None);
    }

    #[test]
    fn m3u8_prefix_detection() {
        assert!(is_m3u8_prefix(b"#EXTM3U\n#EXT-X-VERSION:3\n"));
        assert!(is_m3u8_prefix(b"\xef\xbb\xbf#EXTM3U\n"));
        assert!(is_m3u8_prefix(b"\n  #EXTM3U\n"));
        assert!(!is_m3u8_prefix(b"#EXT-X-VERSION:3\n"));
        assert!(!is_m3u8_prefix(b"\x00\x01\x02"));
        assert!(!is_m3u8_prefix(b""));
    }
}
