//! Shared reqwest client setup, request header handling and retry helpers.

use std::time::{Duration, SystemTime};

use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
};
use sluice_core::{Error, ErrorKind, ProxySetting, RequestSpec, Result};

use crate::local_proxy::LocalProxy;
use crate::page::PageResolver;
use crate::range::Failure;
use crate::run::cancelled_error;
use crate::source::HttpSource;
use crate::system_proxy::SystemProxy;

/// Generic desktop browser User-Agent; carries no machine or version details of ours.
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MAX_REDIRECTS: usize = 10;
/// Upper bound for waiting on a server's `Retry-After`.
pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);
/// Retries an idempotent probe request makes on 429/5xx/network errors.
pub(crate) const PROBE_RETRIES: u32 = 3;

/// Headers the engine sets itself; anything under these names from a `RequestSpec`
/// is dropped so the caller cannot break framing, ranges or decompression.
const ENGINE_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "te",
    "upgrade",
    "expect",
    "range",
    "if-range",
    "accept-encoding",
    "proxy-connection",
    "proxy-authorization",
];

pub(crate) fn build_client(proxy: &ProxySetting, fallback: bool) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        // Offsets are only valid against the undecoded representation.
        .gzip(false)
        .brotli(false)
        .redirect(redirect_policy());
    finish(builder, proxy, fallback)
}

/// For `HttpEngine`, which follows redirects itself.
pub(crate) fn build_file_client(proxy: &ProxySetting, fallback: bool) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .gzip(false)
        .brotli(false)
        .redirect(Policy::none());
    finish(builder, proxy, fallback)
}

pub(crate) fn page_client(
    proxy: &ProxySetting,
    fallback: bool,
    names: PageResolver,
) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .dns_resolver(std::sync::Arc::new(names));
    finish(builder, proxy, fallback)
}

fn finish(
    builder: reqwest::ClientBuilder,
    proxy: &ProxySetting,
    fallback: bool,
) -> Result<reqwest::Client> {
    let builder = builder
        // HTTP/2 would multiplex every range onto one connection, defeating the point.
        .http1_only()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .tcp_nodelay(true)
        .user_agent(USER_AGENT);
    let builder = match proxy {
        ProxySetting::None => builder.no_proxy(),
        // reqwest would read it only once.
        ProxySetting::System => {
            let system = SystemProxy::new(fallback);
            builder.proxy(reqwest::Proxy::custom(move |url| system.proxy_for(url)))
        }
        ProxySetting::Manual { url } => {
            let address = reqwest::Url::parse(url).ok().map(names_by_proxy);
            let proxy = address
                .as_ref()
                .map_or(url.as_str(), |address| address.as_str());
            let proxy = reqwest::Proxy::all(proxy)
                .map_err(|_| Error::new(ErrorKind::InvalidInput, "无法设置代理：代理地址无效"))?;
            let local = address
                .filter(|_| fallback)
                .and_then(|address| Some((LocalProxy::new(url)?, address)));
            builder.proxy(match local {
                Some((local, url)) => {
                    reqwest::Proxy::custom(move |_| local.is_up().then(|| url.clone()))
                }
                None => proxy,
            })
        }
    };
    builder
        .build()
        .map_err(|_| Error::new(ErrorKind::Internal, "无法创建 HTTP 客户端"))
}

/// Lets a SOCKS5 proxy look up the names, as Chrome does: this computer may get wrong
/// answers for them, and would show its DNS server what is asked for.
pub(crate) fn names_by_proxy(mut proxy: reqwest::Url) -> reqwest::Url {
    if proxy.scheme() == "socks5" {
        let _ = proxy.set_scheme("socks5h");
    }
    proxy
}

fn redirect_policy() -> Policy {
    Policy::custom(|attempt| {
        match follow_decision(
            attempt.previous().last().map(|url| url.scheme()),
            attempt.url().scheme(),
            attempt.previous().len(),
        ) {
            RedirectStep::Follow => attempt.follow(),
            RedirectStep::Stop => attempt.stop(),
            RedirectStep::TooMany => attempt.error("too many redirects"),
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RedirectStep {
    Follow,
    Stop,
    TooMany,
}

/// Decides what to do with one redirect hop. `previous_scheme` is the scheme of the
/// URL being redirected, `next_scheme` the target's, `hops` how many redirects came
/// before this one.
pub(crate) fn follow_decision(
    previous_scheme: Option<&str>,
    next_scheme: &str,
    hops: usize,
) -> RedirectStep {
    if hops > MAX_REDIRECTS {
        return RedirectStep::TooMany;
    }
    // A downgrade could carry sign-in headers in clear text; stop and let the caller
    // treat the remaining 3xx as a refusal.
    if previous_scheme == Some("https") && next_scheme != "https" {
        return RedirectStep::Stop;
    }
    if next_scheme != "http" && next_scheme != "https" {
        return RedirectStep::Stop;
    }
    RedirectStep::Follow
}

/// Builds the request headers: keeps the caller's headers (Cookie, Referer, ...)
/// except the ones the engine owns, and supplies a generic browser User-Agent.
pub(crate) fn request_headers(request: &RequestSpec) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut has_user_agent = false;
    for (name, value) in &request.headers {
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty() || ENGINE_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        let Ok(name) = HeaderName::from_bytes(lower.as_bytes()) else {
            continue;
        };
        let Ok(value) = HeaderValue::from_str(value.trim()) else {
            continue;
        };
        if name == reqwest::header::USER_AGENT {
            has_user_agent = true;
        }
        headers.append(name, value);
    }
    if !has_user_agent {
        headers.insert(
            reqwest::header::USER_AGENT,
            HeaderValue::from_static(USER_AGENT),
        );
    }
    headers
}

/// Maps a reqwest failure to a user-facing error. The original error is not
/// embedded because it can carry the full URL, including its query string.
pub(crate) fn map_request_error(err: &reqwest::Error) -> Error {
    if err.is_timeout() {
        Error::new(ErrorKind::Timeout, "无法下载：等待服务器响应超时")
    } else if err.is_redirect() {
        Error::new(
            ErrorKind::InvalidInput,
            "无法下载：链接跳转次数过多或跳到了不支持的地址",
        )
    } else if err.is_builder() {
        Error::new(ErrorKind::Internal, "无法下载：请求无法发出")
    } else {
        Error::new(ErrorKind::Network, "无法下载：网络连接失败")
    }
}

/// Error for an HTTP status the caller cannot use.
pub(crate) fn status_error(status: u16) -> Error {
    let error = match status {
        401 => Error::new(
            ErrorKind::LinkExpired,
            "无法下载：HTTP 401，需要登录或重新验证身份",
        ),
        403 => Error::new(
            ErrorKind::LinkExpired,
            "无法下载：HTTP 403，服务器拒绝访问，请检查权限或换用其他镜像",
        ),
        410 => Error::new(
            ErrorKind::LinkExpired,
            "无法下载：HTTP 410，资源已移除，请更换链接",
        ),
        404 => Error::new(ErrorKind::NotFound, "无法下载：服务器上找不到这个文件"),
        429 => Error::new(
            ErrorKind::HttpStatus,
            "无法下载：服务器返回 429（请求过于频繁）",
        ),
        300..=399 => Error::new(
            ErrorKind::InvalidInput,
            "无法下载：服务器要求跳转到不安全的 http 地址",
        ),
        status => Error::new(
            ErrorKind::HttpStatus,
            format!("无法下载：服务器返回了 {status}"),
        ),
    };
    error.with_status(status)
}

pub(crate) fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Parses `Retry-After` (delta seconds or HTTP date), capped at 60 s.
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if value.is_empty() {
        return None;
    }
    let wait = match value.parse::<u64>() {
        Ok(secs) => Duration::from_secs(secs),
        Err(_) => match httpdate::parse_http_date(value) {
            Ok(when) => when
                .duration_since(SystemTime::now())
                .unwrap_or(Duration::ZERO),
            Err(_) => return None,
        },
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

/// Exponential backoff with jitter for retry number `retry` (0-based).
pub(crate) fn backoff(retry: u32) -> Duration {
    let base_ms = 20u64.saturating_mul(1u64 << retry.min(10));
    let capped_ms = base_ms.min(1000);
    let jitter = 1.0 + crate::state::jitter_fraction() * 0.5;
    Duration::from_secs_f64(capped_ms as f64 * jitter / 1000.0)
}

/// The wait before retry number `retry`: what the server asks for, but never less than
/// without its wish. `Retry-After: 0` would use up all tries at once.
pub(crate) fn retry_wait(asked: Option<Duration>, retry: u32) -> Duration {
    backoff(retry).max(asked.unwrap_or_default())
}

/// Sends the request with an optional Range, retrying 429/5xx
/// and transient network errors a few times. Any other status is returned as is.
pub(crate) async fn send_get(
    source: &HttpSource,
    range: Option<&str>,
) -> Result<reqwest::Response> {
    let mut retries = 0u32;
    loop {
        match source.ask(range, None, Ok).await {
            Ok(response) => {
                let status = response.status().as_u16();
                if (status == 429 || (500..600).contains(&status)) && retries < PROBE_RETRIES {
                    let wait = retry_wait(retry_after(response.headers()), retries);
                    tokio::time::sleep(wait).await;
                    retries += 1;
                    continue;
                }
                return Ok(response);
            }
            Err(Failure::Retry { .. }) if retries < PROBE_RETRIES => {
                tokio::time::sleep(backoff(retries)).await;
                retries += 1;
            }
            Err(Failure::Retry { err, .. } | Failure::Fatal(err) | Failure::Refused(err)) => {
                return Err(err);
            }
            Err(Failure::Cancelled) => return Err(cancelled_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_drop_engine_owned_and_keep_the_rest() {
        let mut request = RequestSpec::new("http://127.0.0.1:1/file");
        request.headers = vec![
            ("Host".into(), "evil.example".into()),
            ("Content-Length".into(), "99".into()),
            ("Range".into(), "bytes=10-".into()),
            ("Connection".into(), "close".into()),
            ("Accept-Encoding".into(), "gzip, br".into()),
            ("Transfer-Encoding".into(), "chunked".into()),
            ("If-Range".into(), "\"x\"".into()),
            ("Cookie".into(), "a=b".into()),
            ("Authorization".into(), "Bearer t".into()),
            ("Referer".into(), "http://ref.example/".into()),
        ];
        let headers = request_headers(&request);
        assert!(headers.get("host").is_none());
        assert!(headers.get("content-length").is_none());
        assert!(headers.get("range").is_none());
        assert!(headers.get("connection").is_none());
        assert!(headers.get("accept-encoding").is_none());
        assert!(headers.get("transfer-encoding").is_none());
        assert!(headers.get("if-range").is_none());
        assert_eq!(
            headers.get("cookie").and_then(|v| v.to_str().ok()),
            Some("a=b")
        );
        assert_eq!(
            headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer t")
        );
        assert_eq!(
            headers.get("referer").and_then(|v| v.to_str().ok()),
            Some("http://ref.example/")
        );
        assert_eq!(
            headers.get("user-agent").and_then(|v| v.to_str().ok()),
            Some(USER_AGENT)
        );
    }

    #[test]
    fn explicit_user_agent_is_kept() {
        let mut request = RequestSpec::new("http://127.0.0.1:1/file");
        request.headers = vec![("User-Agent".into(), "MyBrowser/1.0".into())];
        let headers = request_headers(&request);
        assert_eq!(
            headers.get("user-agent").and_then(|v| v.to_str().ok()),
            Some("MyBrowser/1.0")
        );
    }

    #[test]
    fn urls_are_limited_to_http_https_and_ftp() {
        use crate::source::parse_url;
        assert!(parse_url("http://127.0.0.1/x").is_ok());
        assert!(parse_url("https://example.com/x").is_ok());
        assert!(parse_url("ftp://example.com/x").is_ok());
        for bad in ["gopher://example.com/x", "file:///C:/x", "not a url", ""] {
            let err = parse_url(bad).expect_err("scheme or text must be rejected");
            assert_eq!(err.kind, ErrorKind::InvalidInput);
            assert!(!err.message.contains("example"), "{}", err.message);
        }
    }

    #[test]
    fn status_errors_map_to_actionable_kinds() {
        for status in [401, 403, 410] {
            assert_eq!(status_error(status).kind, ErrorKind::LinkExpired);
        }
        assert_eq!(status_error(404).kind, ErrorKind::NotFound);
        assert_eq!(status_error(500).kind, ErrorKind::HttpStatus);
        assert_eq!(status_error(302).kind, ErrorKind::InvalidInput);
        assert_eq!(status_error(418).kind, ErrorKind::HttpStatus);
    }

    #[test]
    fn retry_after_parses_seconds_and_dates() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("5"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(5)));
        headers.insert("retry-after", HeaderValue::from_static("999"));
        assert_eq!(retry_after(&headers), Some(MAX_RETRY_AFTER));
        headers.insert("retry-after", HeaderValue::from_static("garbage"));
        assert_eq!(retry_after(&headers), None);
        headers.remove("retry-after");
        assert_eq!(retry_after(&headers), None);
        let future = SystemTime::now() + Duration::from_secs(30);
        let value = httpdate::fmt_http_date(future);
        headers.insert("retry-after", HeaderValue::from_str(&value).expect("date"));
        let parsed = retry_after(&headers).expect("date parses");
        assert!(parsed <= Duration::from_secs(31));
        let past = httpdate::fmt_http_date(SystemTime::now() - Duration::from_secs(30));
        headers.insert("retry-after", HeaderValue::from_str(&past).expect("date"));
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
    }

    #[test]
    fn timeout_constants_match_the_spec() {
        assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(15));
        assert_eq!(READ_TIMEOUT, Duration::from_secs(30));
        assert_eq!(MAX_REDIRECTS, 10);
        assert_eq!(MAX_RETRY_AFTER, Duration::from_secs(60));
    }

    #[test]
    fn proxy_settings_build_and_reject_bad_urls() {
        use sluice_core::ProxySetting;
        assert!(build_client(&ProxySetting::None, true).is_ok());
        assert!(build_client(&ProxySetting::System, true).is_ok());
        assert!(
            build_client(
                &ProxySetting::Manual {
                    url: "http://127.0.0.1:7890".into()
                },
                true
            )
            .is_ok()
        );
        assert!(
            build_client(
                &ProxySetting::Manual {
                    url: "socks5://127.0.0.1:7891".into()
                },
                true
            )
            .is_ok()
        );
        let bad = build_client(
            &ProxySetting::Manual {
                url: "not a proxy".into(),
            },
            true,
        )
        .expect_err("invalid proxy url must be rejected");
        assert_eq!(bad.kind, ErrorKind::InvalidInput);
        assert!(!bad.message.contains("not a proxy"));
    }

    #[test]
    fn redirect_rules_stop_downgrades_and_loops() {
        assert_eq!(
            follow_decision(Some("http"), "https", 1),
            RedirectStep::Follow
        );
        assert_eq!(
            follow_decision(Some("https"), "https", 1),
            RedirectStep::Follow
        );
        assert_eq!(
            follow_decision(Some("https"), "http", 1),
            RedirectStep::Stop
        );
        assert_eq!(follow_decision(Some("http"), "ftp", 1), RedirectStep::Stop);
        assert_eq!(
            follow_decision(Some("http"), "http", MAX_REDIRECTS),
            RedirectStep::Follow
        );
        assert_eq!(
            follow_decision(Some("http"), "http", MAX_REDIRECTS + 1),
            RedirectStep::TooMany
        );
    }

    #[test]
    fn backoff_grows_and_stays_bounded() {
        let first = backoff(0);
        assert!(first >= Duration::from_millis(20));
        assert!(first <= Duration::from_millis(30));
        let later = backoff(5);
        assert!(later >= Duration::from_millis(640));
        assert!(later <= Duration::from_millis(960));
        let capped = backoff(30);
        assert!(capped >= Duration::from_secs(1));
        assert!(capped <= Duration::from_millis(1500));
    }
}
