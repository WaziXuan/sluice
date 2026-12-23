//! Takes downloads from the Neat Download Manager browser extension.
//!
//! That extension talks to a WebSocket on 127.0.0.1:10007. Sluice listens on the same
//! port, so the extension works with Sluice without knowing the difference. The
//! extension cancels the browser's own download before it tells us, so every message
//! counts as "the user wants this": size and type filters do not apply.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sluice_core::protocol::{BridgeStatus, Capture};
use sluice_core::{RequestSpec, Settings, TaskKind};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_util::sync::CancellationToken;

use crate::logs::Log;

const DEFAULT_PORT: u16 = 10007;
const SUBPROTOCOL: &str = "neatextension.v1";
/// The extension in the Chrome and in the Edge store.
const EXTENSIONS: [&str; 2] = [
    "chrome-extension://cpcifbdmkopohnnofedkjghjiclmhdah",
    "chrome-extension://pbghcbaeehloijjcebiflemhcebmlnke",
];
const POST_MARK: &str = "__0NeatPostData9__:";
/// The extension itself stops at about 119 000 characters.
const MAX_MESSAGE: usize = 512 * 1024;
const MAX_BROWSERS: u32 = 16;
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(5);
/// How often to look again when another program holds the port.
const RETRY: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub on: bool,
    /// Whether the extension shows its button on pages with video.
    pub panel: bool,
}

impl From<&Settings> for Options {
    fn from(settings: &Settings) -> Self {
        Self {
            on: settings.ndm_bridge,
            panel: settings.ndm_panel,
        }
    }
}

/// Which port to use; `None` = not at all. Test instances have a pipe of their own and
/// must not take the port away from the program the user works with.
pub fn port() -> Option<u16> {
    match std::env::var("SLUICE_NDM_PORT") {
        Ok(text) => text.trim().parse().ok().filter(|port| *port != 0),
        Err(_) if std::env::var_os("SLUICE_PIPE").is_some() => None,
        Err(_) => Some(DEFAULT_PORT),
    }
}

type Sink = Arc<dyn Fn(Capture) + Send + Sync>;

#[derive(Clone)]
pub struct Bridge {
    options: watch::Sender<Options>,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    listening: Mutex<BridgeStatus>,
    browsers: AtomicU32,
}

impl Bridge {
    pub fn start(
        port: Option<u16>,
        options: Options,
        sink: Sink,
        stop: CancellationToken,
        log: Arc<Log>,
    ) -> Self {
        let (sender, receiver) = watch::channel(options);
        let state = Arc::new(State::default());
        if let Some(port) = port {
            tokio::spawn(listen(port, receiver, Arc::clone(&state), sink, stop, log));
        }
        Self {
            options: sender,
            state,
        }
    }

    pub fn set(&self, options: Options) {
        self.options.send_if_modified(|old| {
            let changed = *old != options;
            *old = options;
            changed
        });
    }

    pub fn status(&self) -> BridgeStatus {
        match *self.state.lock() {
            BridgeStatus::Listening { .. } => BridgeStatus::Listening {
                browsers: self.state.browsers.load(Ordering::Relaxed),
            },
            other => other,
        }
    }
}

impl State {
    fn lock(&self) -> std::sync::MutexGuard<'_, BridgeStatus> {
        self.listening.lock().unwrap_or_else(|e| e.into_inner())
    }
}

async fn listen(
    port: u16,
    mut options: watch::Receiver<Options>,
    state: Arc<State>,
    sink: Sink,
    stop: CancellationToken,
    log: Arc<Log>,
) {
    let mut told_busy = false;
    loop {
        if !options.borrow_and_update().on {
            *state.lock() = BridgeStatus::Off;
            tokio::select! {
                _ = stop.cancelled() => return,
                changed = options.changed() => if changed.is_err() { return },
            }
            continue;
        }
        let listener = match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => listener,
            Err(err) => {
                *state.lock() = BridgeStatus::Busy;
                if !told_busy {
                    told_busy = true;
                    log.warn(&format!(
                        "cannot listen for the NDM extension on port {port}: {err}; will keep trying"
                    ));
                }
                tokio::select! {
                    _ = stop.cancelled() => return,
                    changed = options.changed() => if changed.is_err() { return },
                    _ = tokio::time::sleep(RETRY) => {}
                }
                continue;
            }
        };
        told_busy = false;
        *state.lock() = BridgeStatus::Listening { browsers: 0 };
        log.info(&format!("listening for the NDM extension on port {port}"));
        let connections = stop.child_token();
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                changed = options.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    if !options.borrow().on {
                        break;
                    }
                }
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        if state.browsers.load(Ordering::Relaxed) < MAX_BROWSERS {
                            tokio::spawn(serve(
                                stream,
                                options.clone(),
                                Arc::clone(&state),
                                Arc::clone(&sink),
                                connections.child_token(),
                                Arc::clone(&log),
                            ));
                        }
                    }
                    // For example out of handles: do not spin.
                    Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                },
            }
        }
        connections.cancel();
    }
}

/// Web pages can open WebSockets to this computer too; only the extension may.
/// A program without an Origin is not a page and could start downloads anyway.
fn origin_allowed(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(origin) => {
            let origin = origin.trim_end_matches('/');
            EXTENSIONS.contains(&origin) || origin.starts_with("moz-extension://")
        }
    }
}

/// Counts a connected browser for as long as it lives.
struct Browser(Arc<State>);

impl Browser {
    fn new(state: Arc<State>) -> Self {
        state.browsers.fetch_add(1, Ordering::Relaxed);
        Self(state)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.0.browsers.fetch_sub(1, Ordering::Relaxed);
    }
}

fn panel_message(panel: bool) -> Message {
    Message::text(if panel {
        "ShowPanelChrome=1"
    } else {
        "ShowPanelChrome=0"
    })
}

async fn serve(
    stream: TcpStream,
    mut options: watch::Receiver<Options>,
    state: Arc<State>,
    sink: Sink,
    stop: CancellationToken,
    log: Arc<Log>,
) {
    let _browser = Browser::new(state);
    let mut user_agent = None;
    // The size of the error type is tungstenite's choice.
    #[allow(clippy::result_large_err)]
    let check = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        let text = |name| request.headers().get(name).and_then(|v| v.to_str().ok());
        if !origin_allowed(text(header::ORIGIN)) {
            let mut refused = ErrorResponse::new(None);
            *refused.status_mut() = StatusCode::FORBIDDEN;
            return Err(refused);
        }
        user_agent = text(header::USER_AGENT).map(str::to_string);
        if text(header::SEC_WEBSOCKET_PROTOCOL)
            .is_some_and(|all| all.split(',').any(|one| one.trim() == SUBPROTOCOL))
        {
            response.headers_mut().insert(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static(SUBPROTOCOL),
            );
        }
        Ok(response)
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let accepted = tokio::time::timeout(
        HANDSHAKE_LIMIT,
        accept_hdr_async_with_config(stream, check, Some(config)),
    );
    let Ok(Ok(mut socket)) = accepted.await else {
        return;
    };
    let mut panel = options.borrow_and_update().panel;
    // "nowaiting": send the link at once, we ask the server for the size ourselves.
    for message in [Message::text("nowaiting"), panel_message(panel)] {
        if socket.send(message).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            _ = stop.cancelled() => {
                let _ = socket.close(None).await;
                return;
            }
            changed = options.changed() => {
                if changed.is_err() {
                    return;
                }
                let wanted = options.borrow_and_update().panel;
                if wanted == panel {
                    continue;
                }
                panel = wanted;
                if socket.send(panel_message(panel)).await.is_err() {
                    return;
                }
            }
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => match parse(&text, user_agent.as_deref()) {
                    Some(capture) => sink(capture),
                    None => log.warn("the NDM extension sent a message without a usable link"),
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

/// Reads one message: lines of `name:value`, then for a form the raw body.
fn parse(text: &str, user_agent: Option<&str>) -> Option<Capture> {
    let (head, body) = match text.find(POST_MARK) {
        Some(at) => (&text[..at], Some(&text[at + POST_MARK.len()..])),
        None => (text, None),
    };
    let mut method = "";
    let mut url = "";
    let mut kind = "";
    let mut title = "";
    let mut origin = "";
    let mut form_type = "";
    let mut size = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in head.split(['\r', '\n']) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() || value.chars().any(char::is_control) {
            continue;
        }
        match name {
            "1" => method = value,
            "2" => url = value,
            "4" => title = value,
            "6" => kind = value,
            "7" => size = value.parse::<u64>().ok().filter(|size| *size > 0),
            "8" => form_type = value,
            "Origin" => origin = value,
            "Cookie" | "Referer" => headers.push((name.to_string(), value.to_string())),
            _ if name.len() > 2 && name.is_char_boundary(2) && is_extra_header(name) => {
                headers.push((name.to_string(), value.to_string()));
            }
            _ => {}
        }
    }
    if url.is_empty() {
        return None;
    }
    let post = method.eq_ignore_ascii_case("post");
    let media = matches!(kind, "media" | "hls");
    if !origin.is_empty() && (media || post) {
        headers.push(("Origin".into(), origin.into()));
    }
    if let Some(agent) = user_agent {
        headers.push(("User-Agent".into(), agent.into()));
    }
    let mut request = RequestSpec::new(url);
    if post {
        if !form_type.is_empty() {
            headers.push(("Content-Type".into(), form_type.into()));
        }
        // For a form, line 7 is the size of what is sent, not of the file.
        size = None;
        request.post = Some(body.map(body_bytes).unwrap_or_default());
    }
    request.headers = headers;
    let title = (!title.is_empty()).then(|| title.to_string());
    Some(Capture {
        request,
        kind: (kind == "hls").then_some(TaskKind::Hls),
        // A page title names a video, but says nothing about an ordinary file.
        file_name: if media { title.clone() } else { None },
        size,
        page_title: title,
        site: None,
        site_mode: None,
        quiet: false,
        relink: None,
        correlation: None,
        save_anyway: false,
        variant: None,
        track: None,
        explicit: true,
    })
}

fn is_extra_header(name: &str) -> bool {
    name[..2].eq_ignore_ascii_case("x-")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The extension turns bytes into characters of the same number; text with other
/// characters was text to begin with.
fn body_bytes(body: &str) -> Vec<u8> {
    body.chars()
        .map(|c| u8::try_from(u32::from(c)).ok())
        .collect::<Option<Vec<u8>>>()
        .unwrap_or_else(|| body.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header<'a>(capture: &'a Capture, name: &str) -> Option<&'a str> {
        capture
            .request
            .headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn an_ordinary_download_keeps_its_sign_in() {
        let text = "1:GET\r\n2:https://a.test/f.zip?k=1\r\n6:normal\r\n4:Some page\r\nOrigin: https://a.test\r\nReferer: https://a.test/page\r\n5:https://a.test/page\r\nCookie: sid=1; b=2:3\r\nX-Token: abc\r\n7:1234\r\n";
        let capture = parse(text, Some("Browser/1")).unwrap();
        assert_eq!(capture.request.url, "https://a.test/f.zip?k=1");
        assert_eq!(capture.request.post, None);
        assert_eq!(header(&capture, "Cookie"), Some("sid=1; b=2:3"));
        assert_eq!(header(&capture, "Referer"), Some("https://a.test/page"));
        assert_eq!(header(&capture, "X-Token"), Some("abc"));
        assert_eq!(header(&capture, "User-Agent"), Some("Browser/1"));
        // A browser does not send Origin with a plain download either.
        assert_eq!(header(&capture, "Origin"), None);
        assert_eq!(capture.size, Some(1234));
        assert_eq!(capture.file_name, None);
        assert_eq!(capture.page_title.as_deref(), Some("Some page"));
        assert!(capture.explicit);
    }

    #[test]
    fn a_stream_is_named_after_its_page() {
        let text =
            "1:GET\r\n2:https://a.test/v.m3u8\r\n6:hls\r\n4:第一集\r\nOrigin: https://p.test\r\n";
        let capture = parse(text, None).unwrap();
        assert_eq!(capture.kind, Some(TaskKind::Hls));
        assert_eq!(capture.file_name.as_deref(), Some("第一集"));
        assert_eq!(header(&capture, "Origin"), Some("https://p.test"));
    }

    #[test]
    fn a_form_keeps_its_body_byte_for_byte() {
        let text = "1:POST\r\n2:https://a.test/export\r\n6:normal\r\n7:9\r\n8:application/x-www-form-urlencoded\r\n__0NeatPostData9__:a=1\r\nb=\u{e9}\u{0}";
        let capture = parse(text, None).unwrap();
        assert_eq!(
            capture.request.post.as_deref(),
            Some(&b"a=1\r\nb=\xe9\x00"[..])
        );
        assert_eq!(
            header(&capture, "Content-Type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(capture.size, None);
        let text = "1:POST\r\n2:https://a.test/x\r\n__0NeatPostData9__:名字";
        assert_eq!(
            parse(text, None).unwrap().request.post.as_deref(),
            Some("名字".as_bytes())
        );
    }

    #[test]
    fn junk_is_not_a_download() {
        for text in ["", "hello", "1:GET\r\n", "2:\r\n", ":::\r\n2"] {
            assert!(parse(text, None).is_none(), "{text:?}");
        }
        let odd = parse("2:https://a.test/\r\nX-Bad Name: 1\r\n€x: 2\r\n", None).unwrap();
        assert!(odd.request.headers.is_empty());
    }

    #[test]
    fn web_pages_are_turned_away() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some(EXTENSIONS[0])));
        assert!(origin_allowed(Some("moz-extension://5f0c")));
        for origin in [
            "https://evil.test",
            "http://127.0.0.1:10007",
            "null",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(!origin_allowed(Some(origin)), "{origin}");
        }
    }
}
