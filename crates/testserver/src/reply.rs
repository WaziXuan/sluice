//! Building replies: routing, ranges, failures, redirects and paced body transfer.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    time::{Duration as TokioDuration, Instant},
};

use crate::{ActiveGuard, Inner, RouteState, SendingGuard, http::Request};

/// Largest body piece written at once when not throttled.
const WRITE_MAX: u64 = 16 * 1024;

pub(crate) enum Reply {
    /// A complete small response held in memory (errors, redirects).
    Bytes {
        bytes: Vec<u8>,
        keep_alive: bool,
        _active: Option<ActiveGuard>,
    },
    /// A route body, streamed with optional pacing, stall and abort.
    Body(BodyReply),
}

pub(crate) struct BodyReply {
    head: Vec<u8>,
    body: Bytes,
    chunked: bool,
    head_only: bool,
    /// Abort the connection after this many body bytes instead of ending normally.
    drop_after: Option<u64>,
    stall: Option<Duration>,
    bytes_per_sec: Option<u64>,
    state: Arc<RouteState>,
    _active: Option<ActiveGuard>,
}

pub(crate) fn respond(request: &Request, inner: &Inner) -> Reply {
    let head_only = request.method == "HEAD";
    let keep_alive = request.keep_alive();
    let post = request.method == "POST"
        && inner
            .route(&request.path)
            .is_some_and(|state| state.route.accept_post);
    if request.method != "GET" && request.method != "HEAD" && !post {
        // Other methods may carry a body in a form we do not parse: close.
        return simple_reply(
            405,
            head_only,
            false,
            &[("Allow", "GET, HEAD")],
            "method not allowed\n",
            None,
        );
    }
    let Some(state) = inner.route(&request.path) else {
        return simple_reply(404, head_only, keep_alive, &[], "not found\n", None);
    };
    let route = &state.route;

    if let Some((name, want)) = &route.require_header {
        let lower = name.to_ascii_lowercase();
        if request.header(&lower) != Some(want.as_str()) {
            return simple_reply(403, head_only, keep_alive, &[], "forbidden\n", None);
        }
    }

    // fail_first is counted before drop_times: a request answered with fail_status
    // does not also use up a drop slot.
    if state.take_fail() {
        return simple_reply(
            route.fail_status,
            head_only,
            keep_alive,
            &[],
            "failed as configured\n",
            None,
        );
    }

    let active = match route.max_parallel {
        Some(max) => match state.try_enter(max) {
            Some(guard) => Some(guard),
            None => {
                return simple_reply(
                    route.busy_status,
                    head_only,
                    keep_alive,
                    &[],
                    "too many parallel requests\n",
                    None,
                );
            }
        },
        None => None,
    };

    if let Some(location) = &route.redirect_to {
        let redirect_status = if (300..400).contains(&route.status) {
            route.status
        } else {
            302
        };
        return simple_reply(
            redirect_status,
            head_only,
            keep_alive,
            &[("Location", location.as_str())],
            "redirect\n",
            active,
        );
    }

    let etag = route
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("etag"))
        .map(|(_, value)| value.as_str());

    let mut status = route.status;
    let mut body = route.body.clone();
    let mut content_range: Option<String> = None;

    if route.ranges
        && route.status == 200
        && let Some(range_header) = request.header("range")
    {
        let honour_range = match (etag, request.header("if-range")) {
            // RFC 9110 13.1.5: a weak ETag never matches here.
            (Some(etag), Some(if_range)) => etag.trim() == if_range && !if_range.starts_with("W/"),
            _ => true,
        };
        if honour_range {
            match parse_range(range_header, route.body.len() as u64) {
                RangeResult::Partial { start, end } => {
                    let total = route.body.len() as u64;
                    body = route.body.slice(start as usize..=end as usize);
                    status = 206;
                    content_range = Some(format!("bytes {start}-{end}/{total}"));
                }
                RangeResult::Unsatisfiable => {
                    let total = route.body.len();
                    let value = format!("bytes */{total}");
                    return simple_reply(
                        416,
                        head_only,
                        keep_alive,
                        &[("Content-Range", value.as_str())],
                        "range not satisfiable\n",
                        active,
                    );
                }
                RangeResult::Ignore => {}
            }
        }
    }

    // Every response, including HEAD, consumes one of the drop slots.
    let drop_after = if route.drop_after.is_some() && state.take_drop() {
        route.drop_after
    } else {
        None
    };

    let mut head = format!("HTTP/1.1 {status} {}\r\n", status_text(status));
    let mut has_content_type = false;
    let mut has_accept_ranges = false;
    for (name, value) in &route.headers {
        if name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
            || name.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        if content_range.is_some() && name.eq_ignore_ascii_case("content-range") {
            continue;
        }
        if name.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        if name.eq_ignore_ascii_case("accept-ranges") {
            has_accept_ranges = true;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(value) = &content_range {
        head.push_str(&format!("Content-Range: {value}\r\n"));
    }
    if !has_content_type {
        head.push_str("Content-Type: application/octet-stream\r\n");
    }
    if !has_accept_ranges {
        head.push_str(&format!(
            "Accept-Ranges: {}\r\n",
            if route.ranges { "bytes" } else { "none" }
        ));
    }
    let chunked = !route.send_length;
    if chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    } else {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str(&format!(
        "Connection: {}\r\n\r\n",
        if keep_alive { "keep-alive" } else { "close" }
    ));

    Reply::Body(BodyReply {
        head: head.into_bytes(),
        body,
        chunked,
        head_only,
        drop_after,
        stall: route.stall,
        bytes_per_sec: route.bytes_per_sec,
        state: Arc::clone(&state),
        _active: active,
    })
}

fn simple_reply(
    status: u16,
    head_only: bool,
    keep_alive: bool,
    extra: &[(&str, &str)],
    body: &str,
    active: Option<ActiveGuard>,
) -> Reply {
    let mut head = format!("HTTP/1.1 {status} {}\r\n", status_text(status));
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Content-Type: text/plain; charset=utf-8\r\n");
    head.push_str(&format!(
        "Connection: {}\r\n\r\n",
        if keep_alive { "keep-alive" } else { "close" }
    ));
    let mut bytes = head.into_bytes();
    if !head_only {
        bytes.extend_from_slice(body.as_bytes());
    }
    Reply::Bytes {
        bytes,
        keep_alive,
        _active: active,
    }
}

enum RangeResult {
    Partial { start: u64, end: u64 },
    Unsatisfiable,
    Ignore,
}

fn parse_range(value: &str, total: u64) -> RangeResult {
    let Some((unit, spec)) = value.split_once('=') else {
        return RangeResult::Ignore;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return RangeResult::Ignore;
    }
    let spec = spec.trim();
    if spec.contains(',') {
        return RangeResult::Ignore;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return RangeResult::Ignore;
    };
    let first = first.trim();
    let last = last.trim();
    if first.is_empty() {
        let Ok(suffix) = last.parse::<u64>() else {
            return RangeResult::Ignore;
        };
        if suffix == 0 || total == 0 {
            return RangeResult::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix);
        return RangeResult::Partial {
            start,
            end: total - 1,
        };
    }
    let Ok(start) = first.parse::<u64>() else {
        return RangeResult::Ignore;
    };
    if start >= total {
        return RangeResult::Unsatisfiable;
    }
    let end = if last.is_empty() {
        total - 1
    } else {
        let Ok(end) = last.parse::<u64>() else {
            return RangeResult::Ignore;
        };
        if end < start {
            return RangeResult::Ignore;
        }
        end.min(total - 1)
    };
    RangeResult::Partial { start, end }
}

impl BodyReply {
    /// Sends the reply and reports how the connection should end.
    pub(crate) async fn send(mut self, stream: &mut TcpStream) -> std::io::Result<SendEnd> {
        if self.head_only {
            stream.write_all(&self.head).await?;
            return Ok(if self.drop_after.is_some() {
                SendEnd::Close
            } else {
                SendEnd::Keep
            });
        }
        let _sending: SendingGuard = self.state.enter_sending();
        stream.write_all(&self.head).await?;
        if let Some(stall) = self.stall {
            tokio::time::sleep(stall).await;
        }
        if self.chunked {
            self.send_chunked(stream).await
        } else {
            self.send_plain(stream).await
        }
    }

    async fn send_plain(&mut self, stream: &mut TcpStream) -> std::io::Result<SendEnd> {
        let total = self.body.len() as u64;
        let limit = self.drop_after.unwrap_or(u64::MAX);
        let piece_cap = chunk_cap(self.bytes_per_sec);
        let started = Instant::now();
        let mut sent: u64 = 0;
        while sent < total {
            if sent >= limit {
                return Ok(SendEnd::Reset);
            }
            let piece = (total - sent).min(limit - sent).min(piece_cap) as usize;
            let start = sent as usize;
            stream.write_all(&self.body[start..start + piece]).await?;
            sent += piece as u64;
            if sent < total && sent < limit {
                pace(self.bytes_per_sec, sent, started).await;
            }
        }
        // A body that ended up fully sent still closes the connection instead of
        // being reused, but it is not cut off mid-body.
        Ok(match self.drop_after {
            Some(_) => SendEnd::Close,
            None => SendEnd::Keep,
        })
    }

    async fn send_chunked(&mut self, stream: &mut TcpStream) -> std::io::Result<SendEnd> {
        let total = self.body.len() as u64;
        let limit = self.drop_after.unwrap_or(u64::MAX);
        let piece_cap = chunk_cap(self.bytes_per_sec);
        let started = Instant::now();
        let mut sent: u64 = 0;
        while sent < total {
            if sent >= limit {
                return Ok(SendEnd::Reset);
            }
            let piece = (total - sent).min(limit - sent).min(piece_cap) as usize;
            let start = sent as usize;
            let size_line = format!("{piece:x}\r\n");
            stream.write_all(size_line.as_bytes()).await?;
            stream.write_all(&self.body[start..start + piece]).await?;
            stream.write_all(b"\r\n").await?;
            sent += piece as u64;
            if sent < total && sent < limit {
                pace(self.bytes_per_sec, sent, started).await;
            }
        }
        if self.drop_after.is_some() {
            return Ok(SendEnd::Close);
        }
        stream.write_all(b"0\r\n\r\n").await?;
        Ok(SendEnd::Keep)
    }
}

/// How a connection ends after a body reply.
pub(crate) enum SendEnd {
    /// Reply complete; keep-alive may continue.
    Keep,
    /// Reply complete, but the connection closes without a reset.
    Close,
    /// Body cut short; abort the connection with a TCP reset.
    Reset,
}

fn chunk_cap(rate: Option<u64>) -> u64 {
    match rate {
        Some(rate) if rate > 0 => (rate / 20).clamp(1, WRITE_MAX),
        _ => WRITE_MAX,
    }
}

async fn pace(rate: Option<u64>, sent: u64, started: Instant) {
    let Some(rate) = rate else { return };
    if rate == 0 {
        return;
    }
    let due = TokioDuration::from_secs_f64(sent as f64 / rate as f64);
    let elapsed = started.elapsed();
    if let Some(wait) = due.checked_sub(elapsed)
        && !wait.is_zero()
    {
        tokio::time::sleep(wait).await;
    }
}

fn status_text(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        410 => "Gone",
        416 => "Range Not Satisfiable",
        418 => "I'm a teapot",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}
