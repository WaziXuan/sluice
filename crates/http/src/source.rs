//! Where the bytes come from: one HTTP(S) or FTP address, opened once per range.
//! Checks each answer, so the code above only sees a stream of the right bytes.

use std::sync::Mutex;

use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderValue};
use sluice_core::{Error, ErrorKind, RequestSpec, Result};
use url::Url;

use crate::auth::{Challenge, Login};
use crate::client::{request_headers, retry_after, status_error};
use crate::ftp;
use crate::probe::{parse_content_range, unexpected_status};
use crate::range::{Failure, Meta, classify_chunk_error, classify_send_error};
use crate::run::remote_changed;
use crate::single::unexpected_html_for_target;

pub(crate) enum Source {
    Http(HttpSource),
    Ftp(Url),
}

pub(crate) struct HttpSource {
    client: reqwest::Client,
    headers: HeaderMap,
    post: Option<Bytes>,
    login: Option<Login>,
    state: Mutex<HttpState>,
}

struct HttpState {
    /// Without the sign-in part. Moves along a redirect once a login is needed there.
    url: Url,
    challenge: Option<Challenge>,
}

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
            Self::Http(HttpSource::new(client, url, request))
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
        let (url, login) = Login::take_from(url);
        Self {
            client: client.clone(),
            headers: request_headers(request),
            post: request.post.clone().map(Bytes::from),
            login,
            state: Mutex::new(HttpState {
                url,
                challenge: None,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HttpState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One request; answers a login challenge when the link carries a sign-in.
    pub(crate) async fn send(
        &self,
        range: Option<&str>,
        if_range: Option<&HeaderValue>,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        let mut answered = false;
        loop {
            let (url, authorization) = {
                let mut state = self.state();
                let method = if self.post.is_some() { "POST" } else { "GET" };
                let url = state.url.clone();
                let header = match (&self.login, &mut state.challenge) {
                    (Some(login), Some(challenge)) => challenge.answer(login, method, &url),
                    _ => None,
                };
                (url, header)
            };
            let mut builder = match &self.post {
                Some(body) => self.client.post(url.clone()).body(body.clone()),
                None => self.client.get(url.clone()),
            }
            .headers(self.headers.clone());
            if let Some(value) = authorization {
                builder = builder.header(reqwest::header::AUTHORIZATION, value);
            }
            if let Some(range) = range {
                builder = builder.header(reqwest::header::RANGE, range);
            }
            if let Some(value) = if_range {
                builder = builder.header(reqwest::header::IF_RANGE, value.clone());
            }
            let response = builder.send().await?;
            // The second 401 can be an expired nonce; a third one is a wrong password.
            if response.status() == reqwest::StatusCode::UNAUTHORIZED
                && self.login.is_some()
                && !answered
                && response.url().origin() == url.origin()
                && let Some(challenge) = Challenge::best(response.headers())
            {
                answered = true;
                let mut state = self.state();
                state.url = response.url().clone();
                state.challenge = Some(challenge);
                continue;
            }
            return Ok(response);
        }
    }

    async fn open_range(
        &self,
        start: u64,
        end: u64,
        meta: &Meta,
    ) -> std::result::Result<Body, Failure> {
        let range = format!("bytes={}-{}", start, end - 1);
        let response = self
            .send(Some(&range), meta.if_range.as_ref())
            .await
            .map_err(|err| classify_send_error(&err))?;
        let status = response.status().as_u16();
        let headers = response.headers();
        match status {
            206 => {
                if unexpected_html_for_target(
                    meta.content_type.as_deref(),
                    Some(&meta.target),
                    headers,
                ) {
                    return Err(Failure::Fatal(login_page()));
                }
                let valid = headers
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_content_range)
                    .is_some_and(|range| {
                        range.start == start
                            && range.end == end - 1
                            && range.total == Some(meta.total)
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
            // this body at an offset would corrupt the file. Report an HTML login wall
            // distinctly so the user knows to sign in instead of blaming file changes.
            200 => {
                if unexpected_html_for_target(
                    meta.content_type.as_deref(),
                    Some(&meta.target),
                    headers,
                ) {
                    Err(Failure::Fatal(login_page()))
                } else {
                    Err(Failure::Fatal(remote_changed()))
                }
            }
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
