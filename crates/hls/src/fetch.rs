//! Shared HTTP helpers for the HLS engine: header rules, retries, error mapping.
//! Messages never include cookies, Authorization values or URL query strings.

use std::{
    io::Read,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use sluice_core::{Error, ErrorKind, RequestSpec, Result};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{local, playlist::MAX_PLAYLIST_BYTES};

/// Generic desktop browser UA; carries no information about this machine.
pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub const MAX_ATTEMPTS: u32 = 8;
const BACKOFF_BASE_MS: u64 = 250;
const BACKOFF_CAP_MS: u64 = 10_000;
const RETRY_AFTER_CAP_SECS: u64 = 60;

/// A complete small response held in memory.
pub struct Fetched {
    pub body: Vec<u8>,
    pub final_url: Url,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    encoding: Option<String>,
}

struct AttemptFail {
    error: Error,
    retryable: bool,
    retry_after: Option<Duration>,
}

impl AttemptFail {
    fn cancelled() -> Self {
        Self {
            error: cancelled_error(),
            retryable: false,
            retry_after: None,
        }
    }
    fn from_reqwest(e: reqwest::Error, safe: &str) -> Self {
        let error = map_reqwest_error(e, safe);
        let retryable = error.retryable();
        Self {
            error,
            retryable,
            retry_after: None,
        }
    }
}

/// Parses an absolute URL and rejects anything that is not http or https.
pub fn parse_url(input: &str) -> Result<Url> {
    let url = Url::parse(input).map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("无法解析地址（{}）", safe_url(input)),
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法处理地址：只支持 http 和 https",
        ));
    }
    Ok(url)
}

/// The URL without query or fragment, safe for logs and error messages.
pub fn safe_url(input: &str) -> &str {
    input.split(['?', '#']).next().unwrap_or("")
}

/// The URL without query or fragment, safe for logs and error messages.
pub fn safe_url_of(url: &Url) -> String {
    let mut clean = url.clone();
    clean.set_query(None);
    clean.set_fragment(None);
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    clean.to_string()
}

/// The address and headers of a request. A sign-in in the link becomes an
/// `Authorization` header, which `build_headers` only sends to the same host.
pub fn origin_of(request: &RequestSpec) -> Result<(Url, Vec<(String, String)>)> {
    let mut url = parse_url(&request.url)?;
    let mut headers = request.headers.clone();
    if !url.username().is_empty() || url.password().is_some() {
        let decode = |text: &str| {
            percent_encoding::percent_decode_str(text)
                .decode_utf8_lossy()
                .into_owned()
        };
        let login = format!(
            "{}:{}",
            decode(url.username()),
            decode(url.password().unwrap_or(""))
        );
        headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
        headers.push((
            "Authorization".into(),
            format!("Basic {}", STANDARD.encode(login)),
        ));
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    Ok((url, headers))
}

fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "content-length"
            | "range"
            | "if-range"
            | "connection"
            | "accept-encoding"
            | "transfer-encoding"
            | "keep-alive"
            | "upgrade"
            | "te"
            | "trailer"
            | "proxy-connection"
    )
}

/// Cookie, Authorization and unknown headers go only to the playlist's own host; an https
/// to http downgrade on the same host does not get them either.
pub fn same_host_for_secrets(origin: &Url, target: &Url) -> bool {
    let (Some(oh), Some(th)) = (origin.host_str(), target.host_str()) else {
        return false;
    };
    if !oh.eq_ignore_ascii_case(th) {
        return false;
    }
    // The same site, now encrypted.
    let is_upgrade = (origin.scheme(), target.scheme()) == ("http", "https")
        && origin.port().is_none()
        && target.port().is_none();
    if is_upgrade {
        return true;
    }
    if origin.port_or_known_default() != target.port_or_known_default() {
        return false;
    }
    !(origin.scheme() == "https" && target.scheme() == "http")
}

/// Turns the browser's headers into the ones for one request. Those that may hold a
/// sign-in are kept only when `origin` allows it; Referer and User-Agent may go
/// anywhere. Headers the engine controls itself are dropped.
pub fn build_headers(
    spec: &[(String, String)],
    target: &Url,
    origin: Option<&Url>,
    default_referer: Option<&str>,
) -> Vec<(String, String)> {
    let allow_secrets = origin.is_some_and(|origin| same_host_for_secrets(origin, target));
    let mut out = Vec::new();
    let mut has_ua = false;
    let mut has_referer = false;
    for (name, value) in spec {
        let lower = name.to_ascii_lowercase();
        if is_hop_by_hop_header(&lower) {
            continue;
        }
        if !allow_secrets && !sluice_core::headers::travels(name) {
            continue;
        }
        if lower == "user-agent" {
            has_ua = true;
        }
        if lower == "referer" {
            has_referer = true;
        }
        out.push((name.clone(), value.clone()));
    }
    if !has_ua {
        out.push(("User-Agent".to_string(), DEFAULT_UA.to_string()));
    }
    if !has_referer && let Some(referer) = default_referer {
        out.push(("Referer".to_string(), referer.to_string()));
    }
    out
}

pub fn header_map(headers: &[(String, String)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            map.append(name, value);
        }
    }
    map
}

/// `what` failed. A full disk keeps its own kind, so that the window can say so.
pub fn io_error(what: &str, e: std::io::Error) -> Error {
    let cause = Error::from(e);
    match cause.kind {
        ErrorKind::DiskFull => disk_full(what),
        kind => Error::new(kind, format!("{what}：{}", cause.message)),
    }
}

pub fn disk_full(what: &str) -> Error {
    Error::new(ErrorKind::DiskFull, format!("{what}：磁盘空间不足"))
}

pub fn cancelled_error() -> Error {
    Error::new(ErrorKind::Cancelled, "已取消")
}

pub async fn sleep_or_cancel(cancel: &CancellationToken, delay: Duration) -> Result<()> {
    tokio::select! {
        _ = cancel.cancelled() => Err(cancelled_error()),
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}

static JITTER_COUNTER: AtomicU64 = AtomicU64::new(0);

fn jitter_bits() -> u64 {
    let counter = JITTER_COUNTER.fetch_add(1, Ordering::Relaxed);
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = clock ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x
}

/// Exponential backoff with up to 50% jitter. `failures` starts at 1.
pub fn backoff_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(10);
    let base = (BACKOFF_BASE_MS << exponent).min(BACKOFF_CAP_MS);
    let half = base / 2;
    let extra = if half == 0 {
        0
    } else {
        jitter_bits() % (half + 1)
    };
    Duration::from_millis(base + extra)
}

/// Parses `Retry-After` seconds; capped at 60 s. HTTP-date values are ignored
/// and fall back to exponential backoff.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    value
        .trim()
        .parse::<u64>()
        .ok()
        .map(|secs| Duration::from_secs(secs.min(RETRY_AFTER_CAP_SECS)))
}

pub fn retry_after_from_headers(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_retry_after)
}

/// Error for a non-success HTTP status; `safe` must already lack any query.
pub fn status_error(status: u16, safe: &str) -> Error {
    let kind = match status {
        401 | 403 | 410 => ErrorKind::LinkExpired,
        404 => ErrorKind::NotFound,
        _ => ErrorKind::HttpStatus,
    };
    Error::new(kind, format!("无法获取 {safe}：服务器返回 HTTP {status}")).with_status(status)
}

/// Maps a reqwest error without leaking the request URL's query.
pub fn map_reqwest_error(e: reqwest::Error, safe: &str) -> Error {
    let kind = if e.is_timeout() {
        ErrorKind::Timeout
    } else {
        ErrorKind::Network
    };
    let detail = e.without_url();
    Error::new(kind, format!("无法连接 {safe}：{detail}"))
}

/// Fetches a small resource into memory with retries. `limit` caps the body;
/// `what` names the resource in the error (e.g. "播放列表").
pub async fn fetch_bytes(
    client: &reqwest::Client,
    url: &Url,
    headers: &[(String, String)],
    limit: usize,
    what: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Fetched> {
    let map = raw_header_map(headers);
    let safe = safe_url_of(url);
    with_retries(cancel, || {
        fetch_once(client, url, &map, &safe, limit, what, cancel)
    })
    .await
}

/// Fetches a playlist. Some servers store and send them compressed, asked or not.
pub async fn fetch_playlist(
    client: &reqwest::Client,
    url: &Url,
    headers: &[(String, String)],
    cancel: Option<&CancellationToken>,
) -> Result<Fetched> {
    let what = "播放列表";
    let mut fetched = fetch_bytes(client, url, headers, MAX_PLAYLIST_BYTES, what, cancel).await?;
    let encoding = fetched.encoding.as_deref().unwrap_or_default().trim();
    if let Some(body) = unpack(&fetched.body, encoding)? {
        fetched.body = body;
    }
    Ok(fetched)
}

/// The content of a compressed playlist; `None` when it is not compressed. A few bytes
/// can unpack to gigabytes, so the limit holds for the result too.
fn unpack(body: &[u8], encoding: &str) -> Result<Option<Vec<u8>>> {
    let limit = MAX_PLAYLIST_BYTES as u64 + 1;
    let mut out = Vec::new();
    let read = if body.starts_with(&[0x1f, 0x8b]) {
        let unpacked = flate2::read::MultiGzDecoder::new(body);
        unpacked.take(limit).read_to_end(&mut out)
    } else if encoding.eq_ignore_ascii_case("br") && !body.starts_with(b"#EXTM3U") {
        let unpacked = brotli_decompressor::Decompressor::new(body, 4096);
        unpacked.take(limit).read_to_end(&mut out)
    } else {
        return Ok(None);
    };
    let problem = if read.is_err() {
        "无法读取播放列表：压缩的内容已损坏"
    } else if out.len() > MAX_PLAYLIST_BYTES {
        "无法读取播放列表：内容超过大小上限"
    } else {
        return Ok(Some(out));
    };
    Err(Error::new(ErrorKind::InvalidInput, problem))
}

/// The size of what is at `url`, as the server says it.
pub async fn remote_size(
    client: &reqwest::Client,
    url: &Url,
    headers: &[(String, String)],
    cancel: &CancellationToken,
) -> Result<Option<u64>> {
    let mut map = raw_header_map(headers);
    map.insert(
        reqwest::header::RANGE,
        HeaderValue::from_static("bytes=0-0"),
    );
    let safe = safe_url_of(url);
    let response = with_retries(Some(cancel), || {
        send(client, url, &map, &safe, Some(cancel))
    })
    .await?;
    let name = match response.status().as_u16() {
        206 => "content-range",
        _ => "content-length",
    };
    let value = header_string(response.headers(), name);
    // "bytes 0-0/1234", or the number alone.
    Ok(value.and_then(|value| value.rsplit('/').next()?.trim().parse().ok()))
}

/// Asks for the raw bytes: a client with decompression enabled would
/// otherwise decode bodies and break offsets and piece sizes.
fn raw_header_map(headers: &[(String, String)]) -> HeaderMap {
    let mut map = header_map(headers);
    map.insert(
        reqwest::header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    map
}

async fn with_retries<T, F>(
    cancel: Option<&CancellationToken>,
    mut attempt: impl FnMut() -> F,
) -> Result<T>
where
    F: Future<Output = std::result::Result<T, AttemptFail>>,
{
    let mut failures: u32 = 0;
    loop {
        if cancel.is_some_and(|c| c.is_cancelled()) {
            return Err(cancelled_error());
        }
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(fail) if fail.retryable => {
                failures += 1;
                if failures >= MAX_ATTEMPTS {
                    return Err(fail.error);
                }
                let delay = fail.retry_after.unwrap_or_else(|| backoff_delay(failures));
                match cancel {
                    Some(token) => sleep_or_cancel(token, delay).await?,
                    None => tokio::time::sleep(delay).await,
                }
            }
            Err(fail) => return Err(fail.error),
        }
    }
}

const MAX_REDIRECTS: usize = 10;

/// One request. Follows redirects itself when the client does not: headers that may hold
/// a sign-in stay on their host, and no public address leads into the home network.
pub async fn open(
    client: &reqwest::Client,
    url: &Url,
    headers: &HeaderMap,
) -> Result<reqwest::Response> {
    let safe = safe_url_of(url);
    let (mut url, mut headers) = (url.clone(), headers.clone());
    for _ in 0..=MAX_REDIRECTS {
        let request = client.get(url.clone()).headers(headers.clone());
        let response = request.send().await;
        let response = response.map_err(|e| map_reqwest_error(e, &safe))?;
        let from = response.url().clone();
        let Some(next) = redirect_target(&response, &from) else {
            return Ok(response);
        };
        local::check(&from, &next)?;
        if !same_host_for_secrets(&from, &next) {
            let names: Vec<HeaderName> = headers.keys().cloned().collect();
            for name in names {
                if !sluice_core::headers::travels(name.as_str()) {
                    headers.remove(name);
                }
            }
        }
        url = next;
    }
    Err(Error::new(
        ErrorKind::InvalidInput,
        format!("无法获取 {safe}：跳转次数过多"),
    ))
}

/// Where a redirect leads, unless it gives up encryption; that one counts as a refusal.
fn redirect_target(response: &reqwest::Response, from: &Url) -> Option<Url> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let next = from
        .join(&header_string(response.headers(), "location")?)
        .ok()?;
    let is_allowed = next.scheme() == "https" || next.scheme() == "http" && from.scheme() == "http";
    is_allowed.then_some(next)
}

/// Like `open`, but anything but a success is an error.
async fn send(
    client: &reqwest::Client,
    url: &Url,
    headers: &HeaderMap,
    safe: &str,
    cancel: Option<&CancellationToken>,
) -> std::result::Result<reqwest::Response, AttemptFail> {
    let send = open(client, url, headers);
    let resp = match cancel {
        Some(token) => tokio::select! {
            _ = token.cancelled() => return Err(AttemptFail::cancelled()),
            result = send => result,
        },
        None => send.await,
    };
    let resp = resp.map_err(|error| AttemptFail {
        retryable: error.retryable(),
        error,
        retry_after: None,
    })?;
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(resp);
    }
    Err(AttemptFail {
        error: status_error(status, safe),
        retryable: status == 429 || (500..=599).contains(&status),
        retry_after: retry_after_from_headers(resp.headers()),
    })
}

async fn fetch_once(
    client: &reqwest::Client,
    url: &Url,
    headers: &HeaderMap,
    safe: &str,
    limit: usize,
    what: &str,
    cancel: Option<&CancellationToken>,
) -> std::result::Result<Fetched, AttemptFail> {
    let resp = send(client, url, headers, safe, cancel).await?;
    let final_url = resp.url().clone();
    let content_type = header_string(resp.headers(), "content-type");
    let etag = header_string(resp.headers(), "etag");
    let last_modified = header_string(resp.headers(), "last-modified");
    let encoding = header_string(resp.headers(), "content-encoding");
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    loop {
        let next = match cancel {
            Some(token) => tokio::select! {
                _ = token.cancelled() => return Err(AttemptFail::cancelled()),
                item = stream.next() => item,
            },
            None => stream.next().await,
        };
        match next {
            None => break,
            Some(Ok(chunk)) => {
                if body.len().saturating_add(chunk.len()) > limit {
                    return Err(AttemptFail {
                        error: Error::new(
                            ErrorKind::InvalidInput,
                            format!("无法读取{what}：内容超过大小上限"),
                        ),
                        retryable: false,
                        retry_after: None,
                    });
                }
                body.extend_from_slice(&chunk);
            }
            Some(Err(e)) => return Err(AttemptFail::from_reqwest(e, safe)),
        }
    }
    Ok(Fetched {
        body,
        final_url,
        content_type,
        etag,
        last_modified,
        encoding,
    })
}

fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_is_capped_at_sixty_seconds() {
        assert_eq!(parse_retry_after(" 5 "), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after("0"), Some(Duration::from_secs(0)));
        assert_eq!(parse_retry_after("3600"), Some(Duration::from_secs(60)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-3"), None);
    }

    #[test]
    fn backoff_grows_and_stays_bounded() {
        let first = backoff_delay(1);
        assert!(first >= Duration::from_millis(250));
        assert!(first <= Duration::from_millis(375));
        let later = backoff_delay(5);
        assert!(later >= Duration::from_millis(4000));
        assert!(later <= Duration::from_millis(6000));
        let far = backoff_delay(50);
        assert!(far <= Duration::from_millis(15_000));
    }

    fn parse(s: &str) -> Url {
        Url::parse(s).expect("test url")
    }

    #[test]
    fn secrets_go_only_to_the_same_host() {
        let origin = parse("http://127.0.0.1:8080/master.m3u8?token=x");
        let same = parse("http://127.0.0.1:8080/seg.ts");
        let other_host = parse("http://localhost:8080/seg.ts");
        let other_port = parse("http://127.0.0.1:8081/seg.ts");
        let https_origin = parse("https://example.test/a");
        let downgrade = parse("http://example.test/a");
        assert!(same_host_for_secrets(&origin, &same));
        assert!(!same_host_for_secrets(&origin, &other_host));
        assert!(!same_host_for_secrets(&origin, &other_port));
        assert!(!same_host_for_secrets(&https_origin, &downgrade));
        assert!(same_host_for_secrets(
            &https_origin,
            &parse("https://example.test/b")
        ));
    }

    #[test]
    fn build_headers_filters_and_defaults() {
        let spec = vec![
            ("Cookie".to_string(), "sid=secret".to_string()),
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("Referer".to_string(), "https://page.test/watch".to_string()),
            ("User-Agent".to_string(), "TestUA/1.0".to_string()),
            ("Range".to_string(), "bytes=0-1".to_string()),
            ("Host".to_string(), "evil.test".to_string()),
            ("Accept-Encoding".to_string(), "br".to_string()),
            ("Connection".to_string(), "close".to_string()),
            ("X-Extra".to_string(), "1".to_string()),
        ];
        let origin = parse("http://127.0.0.1:8080/master.m3u8");
        let same = build_headers(
            &spec,
            &parse("http://127.0.0.1:8080/a.ts"),
            Some(&origin),
            Some("http://127.0.0.1:8080/"),
        );
        let find = |list: &[(String, String)], name: &str| {
            list.iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        assert_eq!(find(&same, "Cookie").as_deref(), Some("sid=secret"));
        assert_eq!(
            find(&same, "Authorization").as_deref(),
            Some("Bearer secret")
        );
        assert_eq!(
            find(&same, "Referer").as_deref(),
            Some("https://page.test/watch")
        );
        assert_eq!(find(&same, "User-Agent").as_deref(), Some("TestUA/1.0"));
        assert_eq!(find(&same, "X-Extra").as_deref(), Some("1"));
        assert!(find(&same, "Range").is_none());
        assert!(find(&same, "Host").is_none());
        assert!(find(&same, "Accept-Encoding").is_none());
        assert!(find(&same, "Connection").is_none());

        let cross = build_headers(
            &spec,
            &parse("http://localhost:8080/a.ts"),
            Some(&origin),
            Some("http://127.0.0.1:8080/"),
        );
        assert!(find(&cross, "Cookie").is_none());
        assert!(find(&cross, "Authorization").is_none());
        assert_eq!(
            find(&cross, "Referer").as_deref(),
            Some("https://page.test/watch")
        );
        assert_eq!(find(&cross, "User-Agent").as_deref(), Some("TestUA/1.0"));

        let bare = build_headers(
            &[("Cookie".to_string(), "sid=1".to_string())],
            &parse("http://localhost:8080/a.ts"),
            Some(&origin),
            Some("http://127.0.0.1:8080/"),
        );
        assert_eq!(find(&bare, "User-Agent").as_deref(), Some(DEFAULT_UA));
        assert_eq!(
            find(&bare, "Referer").as_deref(),
            Some("http://127.0.0.1:8080/")
        );

        // No usable origin (playlist redirected to another host): no secrets anywhere.
        let none = build_headers(&spec, &parse("http://127.0.0.1:8080/a.ts"), None, None);
        assert!(find(&none, "Cookie").is_none());
        assert!(find(&none, "Authorization").is_none());
    }

    #[test]
    fn safe_urls_drop_queries() {
        assert_eq!(
            safe_url("http://host/a.ts?token=secret#frag"),
            "http://host/a.ts"
        );
        assert_eq!(
            safe_url_of(&parse("http://host/a.ts?token=secret")),
            "http://host/a.ts"
        );
    }

    #[test]
    fn compressed_playlists_are_unpacked_within_the_limit() {
        use std::io::Write;
        let gzip = |data: &[u8]| {
            let mut out = flate2::write::GzEncoder::new(Vec::new(), Default::default());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        };
        let list = b"#EXTM3U\n";
        assert_eq!(unpack(&gzip(list), "gzip"), Ok(Some(list.to_vec())));
        assert_eq!(unpack(&gzip(list), ""), Ok(Some(list.to_vec())));
        assert_eq!(unpack(list, "gzip"), Ok(None));
        assert_eq!(unpack(list, "br"), Ok(None));
        // An uncompressed block of brotli: 8 bytes, then the end.
        let brotli = [b"\x8b\x03\x80".as_slice(), list, b"\x03"].concat();
        assert_eq!(unpack(&brotli, "br"), Ok(Some(list.to_vec())));
        assert!(unpack(&brotli[..6], "br").is_err());
        let bomb = gzip(&vec![b'#'; MAX_PLAYLIST_BYTES + 1]);
        assert!(bomb.len() < 100_000);
        assert!(unpack(&bomb, "gzip").is_err());
    }

    #[test]
    fn a_full_disk_is_told_apart() {
        // ERROR_DISK_FULL
        #[cfg(windows)]
        let full = std::io::Error::from_raw_os_error(112);
        #[cfg(not(windows))]
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert_eq!(io_error("无法写入片段", full).kind, ErrorKind::DiskFull);
        let other = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(io_error("无法写入片段", other).kind, ErrorKind::Io);
    }

    #[test]
    fn status_errors_map_kinds() {
        assert_eq!(status_error(403, "u").kind, ErrorKind::LinkExpired);
        assert_eq!(status_error(410, "u").kind, ErrorKind::LinkExpired);
        assert_eq!(status_error(404, "u").kind, ErrorKind::NotFound);
        assert_eq!(status_error(500, "u").kind, ErrorKind::HttpStatus);
        assert!(status_error(403, "u").message.starts_with("无法"));
    }
}
