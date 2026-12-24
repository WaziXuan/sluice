//! Where the bytes come from: one HTTP(S) or FTP address, opened once per range.
//! Checks each answer, so the code above only sees a stream of the right bytes.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderValue};
use sluice_core::{Error, ErrorKind, RequestSpec, Result};
use url::Url;

use crate::auth::{Challenge, Login};
use crate::client::{RedirectStep, follow_decision, request_headers, retry_after, status_error};
use crate::ftp;
use crate::probe::{parse_content_range, unexpected_status};
use crate::range::{Failure, Meta, classify_chunk_error, classify_send_error};
use crate::run::remote_changed;
use crate::single::unexpected_html_for_target;

pub(crate) enum Source {
    Http(Box<HttpSource>),
    Ftp(Url),
}

pub(crate) struct HttpSource {
    client: reqwest::Client,
    headers: HeaderMap,
    post: Option<Bytes>,
    login: Option<Login>,
    /// Without the sign-in part.
    link: Url,
    state: Mutex<HttpState>,
    /// When the link itself was last asked for another mirror, and why it gave none.
    /// Held while asking.
    asked: tokio::sync::Mutex<Option<(Instant, Option<Error>)>>,
}

#[derive(Default)]
struct HttpState {
    challenge: Option<Challenge>,
    mirror: Option<Mirror>,
    /// Since when the mirror has only failed.
    failing: Option<Instant>,
}

/// Where the redirects of a link ended. All ranges come from there: the next redirect
/// could lead to another server with another version of the file. The address can hold a
/// signature, so it stays in memory.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Mirror {
    url: Url,
    post: bool,
}

/// A mirror that only fails for this long is given up, if the link leads to another one.
const MIRROR_DOWN: Duration = Duration::from_secs(2);
/// The link is not asked for another mirror more often than this.
const ASK_AGAIN: Duration = Duration::from_secs(1);

/// An open download. `chunk` is safe to drop and call again.
pub(crate) enum Body {
    Http(reqwest::Response),
    Ftp(Box<ftp::Transfer>),
}

impl Body {
    pub(crate) async fn chunk(&mut self) -> std::result::Result<Option<Bytes>, Failure> {
        match self {
            Self::Http(response) => response
                .chunk()
                .await
                .map_err(|err| classify_chunk_error(&err)),
            Self::Ftp(transfer) => transfer.chunk().await,
        }
    }
}

impl Source {
    pub(crate) fn new(client: &reqwest::Client, url: Url, request: &RequestSpec) -> Self {
        if url.scheme() == "ftp" {
            Self::Ftp(url)
        } else {
            Self::Http(Box::new(HttpSource::new(client, url, request)))
        }
    }

    /// Opens bytes `start..end` of a file whose size and version are in `meta`.
    pub(crate) async fn open_range(
        &self,
        start: u64,
        end: u64,
        meta: &Meta,
    ) -> std::result::Result<Body, Failure> {
        match self {
            Self::Http(http) => http.open_range(start, end, meta).await,
            Self::Ftp(url) => Ok(Body::Ftp(Box::new(ftp::open(url, start).await?))),
        }
    }
}

impl HttpSource {
    pub(crate) fn new(client: &reqwest::Client, url: Url, request: &RequestSpec) -> Self {
        let (link, login) = Login::take_from(url);
        Self {
            client: client.clone(),
            headers: request_headers(request),
            post: request.post.clone().map(Bytes::from),
            login,
            link,
            state: Mutex::default(),
            asked: tokio::sync::Mutex::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HttpState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where the link led, if it redirects.
    pub(crate) fn mirror(&self) -> Option<Mirror> {
        self.state().mirror.clone()
    }

    pub(crate) fn use_mirror(&self, mirror: Option<Mirror>) {
        let mut state = self.state();
        state.mirror = mirror;
        state.failing = None;
    }

    /// Asks the link itself and follows its redirects.
    pub(crate) async fn ask_link(
        &self,
        range: Option<&str>,
        if_range: Option<&HeaderValue>,
    ) -> std::result::Result<(reqwest::Response, Mirror), Failure> {
        let link = Mirror {
            url: self.link.clone(),
            post: self.post.is_some(),
        };
        self.follow(link, range, if_range).await
    }

    /// Asks the known mirror, else the link, and takes the answer if `check` accepts it.
    pub(crate) async fn ask<T>(
        &self,
        range: Option<&str>,
        if_range: Option<&HeaderValue>,
        check: impl Fn(reqwest::Response) -> std::result::Result<T, Failure>,
    ) -> std::result::Result<T, Failure> {
        let Some(mirror) = self.mirror() else {
            return self.ask_for_mirror(range, if_range, &check).await;
        };
        let answer = self.follow(mirror.clone(), range, if_range).await;
        let failure = match answer.and_then(|(response, _)| check(response)) {
            Ok(out) => {
                self.state().failing = None;
                return Ok(out);
            }
            Err(failure) => failure,
        };
        let give_up = match &failure {
            Failure::Refused(_) => true,
            Failure::Retry { .. } => {
                let mut state = self.state();
                let since = *state.failing.get_or_insert_with(Instant::now);
                since.elapsed() >= MIRROR_DOWN
            }
            _ => false,
        };
        if !give_up {
            return Err(failure);
        }
        // Signed addresses expire: the link may lead to a fresh one.
        let mut asked = self.asked.lock().await;
        if self.mirror().as_ref() != Some(&mirror) {
            let retry = |err| Failure::Retry {
                err,
                reduce: false,
                retry_after: None,
            };
            // Somebody else has just found it.
            return Err(match failure {
                Failure::Refused(err) => retry(err),
                other => other,
            });
        }
        if let Some((at, reason)) = &*asked
            && at.elapsed() < ASK_AGAIN
        {
            return Err(match (failure, reason) {
                (Failure::Refused(_), Some(reason)) => Failure::Refused(reason.clone()),
                (failure, _) => failure,
            });
        }
        *asked = Some((Instant::now(), None));
        match (self.ask_for_mirror(range, if_range, &check).await, failure) {
            (Ok(out), _) => Ok(out),
            // The mirror may still serve others, or come back.
            (Err(Failure::Fatal(err) | Failure::Refused(err)), Failure::Refused(_)) => {
                *asked = Some((Instant::now(), Some(err.clone())));
                Err(Failure::Refused(err))
            }
            (Err(Failure::Cancelled), _) => Err(Failure::Cancelled),
            (_, failure) => Err(failure),
        }
    }

    async fn ask_for_mirror<T>(
        &self,
        range: Option<&str>,
        if_range: Option<&HeaderValue>,
        check: impl Fn(reqwest::Response) -> std::result::Result<T, Failure>,
    ) -> std::result::Result<T, Failure> {
        let (response, place) = self.ask_link(range, if_range).await?;
        let good = response.status().is_success();
        let out = check(response)?;
        if good {
            self.use_mirror(Some(place).filter(|place| place.url != self.link));
        }
        Ok(out)
    }

    /// One request with its redirects; answers a login challenge when the link carries a
    /// sign-in. Followed here and not by the client, which would send headers such as
    /// `X-Token` along to any host.
    async fn follow(
        &self,
        mut place: Mirror,
        range: Option<&str>,
        if_range: Option<&HeaderValue>,
    ) -> std::result::Result<(reqwest::Response, Mirror), Failure> {
        let mut answered = false;
        let mut hops = 0;
        loop {
            let response = self
                .request(&place, range, if_range)
                .send()
                .await
                .map_err(|err| classify_send_error(&err))?;
            place.url = response.url().clone();
            // The second 401 can be an expired nonce; a third one is a wrong password.
            if response.status() == reqwest::StatusCode::UNAUTHORIZED
                && self.login.is_some()
                && !answered
                && self.asks_for_login(&place.url)
                && let Some(challenge) = Challenge::best(response.headers())
            {
                answered = true;
                self.state().challenge = Some(challenge);
                continue;
            }
            let Some(next) = redirect_target(&response) else {
                return Ok((response, place));
            };
            hops += 1;
            match follow_decision(Some(place.url.scheme()), next.scheme(), hops) {
                RedirectStep::Follow => {}
                RedirectStep::Stop => return Ok((response, place)),
                RedirectStep::TooMany => return Err(Failure::Fatal(too_many_redirects())),
            }
            // As browsers do: only 307 and 308 repeat a form.
            place.post &= matches!(response.status().as_u16(), 307 | 308);
            place.url = next;
        }
    }

    /// The password is only for the server in the link.
    fn asks_for_login(&self, url: &Url) -> bool {
        url.origin() == self.link.origin()
    }

    fn request(
        &self,
        place: &Mirror,
        range: Option<&str>,
        if_range: Option<&HeaderValue>,
    ) -> reqwest::RequestBuilder {
        let url = &place.url;
        let mut headers = self.headers.clone();
        if !same_host(&self.link, url) {
            headers = headers_that_travel(&headers);
        }
        let mut builder = match self.post.as_ref().filter(|_| place.post) {
            Some(body) => self.client.post(url.clone()).body(body.clone()),
            None => {
                if self.post.is_some() {
                    headers.remove(reqwest::header::CONTENT_TYPE);
                }
                self.client.get(url.clone())
            }
        }
        .headers(headers);
        if self.asks_for_login(url)
            && let (Some(login), Some(challenge)) = (&self.login, &mut self.state().challenge)
            && let Some(value) =
                challenge.answer(login, if place.post { "POST" } else { "GET" }, url)
        {
            builder = builder.header(reqwest::header::AUTHORIZATION, value);
        }
        if let Some(range) = range {
            builder = builder.header(reqwest::header::RANGE, range);
        }
        if let Some(value) = if_range {
            builder = builder.header(reqwest::header::IF_RANGE, value.clone());
        }
        builder
    }

    async fn open_range(
        &self,
        start: u64,
        end: u64,
        meta: &Meta,
    ) -> std::result::Result<Body, Failure> {
        let range = format!("bytes={}-{}", start, end - 1);
        self.ask(Some(&range), meta.if_range.as_ref(), |response| {
            check_range(response, start, end, meta)
        })
        .await
    }
}

/// Lets only the wanted bytes of the right version pass.
fn check_range(
    response: reqwest::Response,
    start: u64,
    end: u64,
    meta: &Meta,
) -> std::result::Result<Body, Failure> {
    let status = response.status().as_u16();
    let headers = response.headers();
    let web_page =
        unexpected_html_for_target(meta.content_type.as_deref(), Some(&meta.target), headers);
    match status {
        // A login page: the link or its sign-in is no longer valid.
        200 | 206 if web_page => Err(Failure::Refused(login_page())),
        206 => {
            let valid = headers
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .is_some_and(|range| {
                    range.start == start && range.end == end - 1 && range.total == Some(meta.total)
                });
            let other_version = meta.weak_etag.as_deref().is_some_and(|known| {
                headers
                    .get(reqwest::header::ETAG)
                    .is_some_and(|etag| etag.as_bytes() != known.as_bytes())
            });
            if !valid || other_version {
                return Err(Failure::Fatal(remote_changed()));
            }
            if headers
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .is_some_and(|length| length != end - start)
            {
                return Err(Failure::Fatal(remote_changed()));
            }
            Ok(Body::Http(response))
        }
        // The server ignored the Range or the file changed under If-Range; writing
        // this body at an offset would corrupt the file.
        200 => Err(Failure::Fatal(remote_changed())),
        416 => Err(Failure::Fatal(unexpected_status(416))),
        429 | 500..=599 => Err(Failure::Retry {
            err: status_error(status),
            reduce: true,
            retry_after: retry_after(headers),
        }),
        401 | 403 | 404 | 410 => Err(Failure::Refused(status_error(status))),
        other => Err(Failure::Fatal(status_error(other))),
    }
}

/// The address a redirect names. Its bytes can be in any encoding.
fn redirect_target(response: &reqwest::Response) -> Option<Url> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = response.headers().get(reqwest::header::LOCATION)?;
    let mut text = String::new();
    for &byte in location.as_bytes() {
        match byte.is_ascii() {
            true => text.push(byte as char),
            false => text.push_str(&format!("%{byte:02X}")),
        }
    }
    response.url().join(&text).ok()
}

/// Whether what was meant for the host of `link` may go to `url`: the same server, or the
/// same one with encryption.
fn same_host(link: &Url, url: &Url) -> bool {
    let ports = (link.port_or_known_default(), url.port_or_known_default());
    link.host_str() == url.host_str()
        && (ports.0 == ports.1
            || (link.scheme() == "http"
                && url.scheme() == "https"
                && ports == (Some(80), Some(443))))
}

fn headers_that_travel(headers: &HeaderMap) -> HeaderMap {
    headers
        .iter()
        .filter(|(name, _)| sluice_core::headers::travels(name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

fn too_many_redirects() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "无法下载：链接跳转次数过多或跳到了不支持的地址",
    )
}

pub(crate) fn login_page() -> Error {
    Error::new(
        ErrorKind::LinkExpired,
        "无法下载：服务器返回了网页而不是目标文件，请确认链接是否需要登录",
    )
}

/// Only `http`, `https` and `ftp` links can be opened.
pub(crate) fn parse_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw.trim())
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "无法下载：链接格式不正确"))?;
    match url.scheme() {
        "http" | "https" | "ftp" => Ok(url),
        _ => Err(Error::new(
            ErrorKind::InvalidInput,
            "无法下载：只支持 http、https 和 ftp 链接",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_headers_stay_with_their_host() {
        let link = Url::parse("http://a.test/f").unwrap();
        for (url, same) in [
            ("http://a.test/other?x=1", true),
            ("http://a.test:80/", true),
            ("https://a.test/", true),
            ("https://a.test:8443/", false),
            ("http://a.test:8080/", false),
            ("http://b.test/f", false),
            ("http://a.test.b.test/f", false),
            ("http://www.a.test/f", false),
        ] {
            assert_eq!(same_host(&link, &Url::parse(url).unwrap()), same, "{url}");
        }
        let secure = Url::parse("https://a.test/f").unwrap();
        assert!(!same_host(&secure, &link));
    }
}
