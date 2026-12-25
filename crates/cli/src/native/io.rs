//! Chrome native messaging framing and command forwarding for `sluice-host`.

use std::io::{self, Read};

use serde_json::Value;
use sluice_core::protocol::{Capture, Command, Envelope, PROTOCOL_VERSION, Reply};
use sluice_core::{Error, ErrorKind, TaskId};
use sluice_ipc::Client;

use crate::backend;
use crate::ids::EXTENSION_IDS;
use crate::native::Disposition;
use crate::output;

/// Largest message we send to Chrome.
pub const MAX_OUTGOING: usize = 1024 * 1024;
/// Largest message we accept from Chrome.
pub const MAX_INCOMING: usize = 4 * 1024 * 1024;
/// Explicit capabilities implemented and forwarded by this `sluice-host` binary.
/// Only list features genuinely handled here so extensions can gate safely.
pub const HOST_FEATURES: &[&str] = &[
    "hello",
    "capture",
    "get",
    "show_window",
    "summary",
    "summaries",
    "task_action",
    "diag",
];

/// Reads one native-messaging frame from stdin:
/// 4 native-endian length bytes followed by that many UTF-8 JSON bytes.
/// Returns `None` at end of stream, on a truncated frame, or when the
/// declared length exceeds `MAX_INCOMING`.
pub fn read_frame() -> Option<Vec<u8>> {
    read_frame_from(&mut io::stdin().lock())
}

pub fn read_frame_from<R: Read>(reader: &mut R) -> Option<Vec<u8>> {
    let mut header = [0u8; 4];
    if !read_exact_or_eof(reader, &mut header) {
        return None;
    }
    let len = u32::from_ne_bytes(header) as usize;
    if len == 0 || len > MAX_INCOMING {
        return None;
    }
    let mut body = vec![0u8; len];
    if !read_exact_or_eof(reader, &mut body) {
        return None;
    }
    Some(body)
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> bool {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => return false,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}

/// Writes one frame; refuses anything above `MAX_OUTGOING`.
pub fn write_frame<W: io::Write>(writer: &mut W, body: &[u8]) -> io::Result<()> {
    if body.is_empty() || body.len() > MAX_OUTGOING {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message exceeds the 1 MiB limit",
        ));
    }
    writer.write_all(&(body.len() as u32).to_ne_bytes())?;
    writer.write_all(body)
}

/// Frames `value` as JSON; `None` if serialization fails or the body would
/// exceed `MAX_OUTGOING`.
pub fn encode_json<T: serde::Serialize>(value: &T) -> Option<Vec<u8>> {
    let body = serde_json::to_vec(value).ok()?;
    if body.is_empty() || body.len() > MAX_OUTGOING {
        return None;
    }
    Some(body)
}

/// True when the first command-line argument names one of our extensions:
/// `chrome-extension://<ID>/` or the bare `<ID>`.
pub fn origin_allowed(origin: &str) -> bool {
    if let Some(rest) = origin.strip_prefix("chrome-extension://") {
        let id = rest.strip_suffix('/').unwrap_or(rest);
        return EXTENSION_IDS.contains(&id);
    }
    EXTENSION_IDS.contains(&origin)
}

fn reply_error(seq: u64, error: Error) -> Value {
    let envelope = Envelope {
        seq,
        body: Reply::Error { error },
    };
    serde_json::to_value(envelope).unwrap_or(Value::Null)
}

fn rejected(seq: u64, message: &str) -> Value {
    reply_error(
        seq,
        Error::new(ErrorKind::InvalidInput, format!("拒绝执行：{message}")),
    )
}

/// True for an `http(s)://host...` address without spaces or control characters.
pub fn safe_http_url(url: &str) -> bool {
    let rest = strip_scheme(url, "https://").or_else(|| strip_scheme(url, "http://"));
    let Some(rest) = rest else {
        return false;
    };
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    !rest[..host_end].is_empty() && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn strip_scheme<'a>(url: &'a str, prefix: &str) -> Option<&'a str> {
    let head = url.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &url[prefix.len()..])
}

/// One native-messaging session: parses frames, enforces the command
/// whitelist and forwards allowed commands to one handshaken `ipc::Client`.
pub struct Host {
    client: Option<Client>,
    /// The service knows that the extension is there.
    introduced: bool,
}

/// What to do when Sluice is not running.
#[derive(Clone, Copy, PartialEq)]
enum Start {
    No,
    /// For a download, unless it was ended on purpose.
    ForDownload,
    /// The user asks for it.
    Yes,
}

impl Default for Host {
    fn default() -> Self {
        Self::new()
    }
}

impl Host {
    pub fn new() -> Self {
        Self {
            client: None,
            introduced: false,
        }
    }

    async fn connected(&mut self) -> Result<&Client, Error> {
        self.connected_or(Start::No).await
    }

    async fn connected_or(&mut self, start: Start) -> Result<&Client, Error> {
        if self.client.is_none() {
            let client = match start {
                Start::No => backend::connect_direct().await?,
                Start::ForDownload => backend::connect_for_download().await?,
                Start::Yes => backend::connect_with_autostart().await?,
            };
            self.client = Some(client);
        }
        match self.client.as_ref() {
            Some(client) => Ok(client),
            None => Err(backend::not_running_error()),
        }
    }

    pub(super) async fn forward(&mut self, command: Command) -> Result<Reply, Error> {
        let result = match self.connected().await {
            Ok(client) => client.request(command).await,
            Err(error) => Err(error),
        };
        if let Err(error) = &result
            && error.kind == ErrorKind::Io
        {
            self.client = None;
        }
        result
    }

    pub(super) async fn supports(&mut self, feature: &str) -> bool {
        self.connected()
            .await
            .is_ok_and(|client| client.supports(feature))
    }

    /// Handles one frame received from Chrome. Never panics on bad input.
    pub async fn handle_frame(&mut self, frame: &[u8]) -> Disposition {
        let Ok(text) = std::str::from_utf8(frame) else {
            return Disposition::Silent;
        };
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Disposition::Silent;
        };
        let Some(object) = value.as_object() else {
            return Disposition::Silent;
        };
        let seq = object.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let Some(cmd) = object.get("cmd").and_then(Value::as_str) else {
            return encode_disposition(&rejected(seq, "缺少命令类型"));
        };
        let result: Result<Reply, Error> = match cmd {
            "hello" => {
                let version = object.get("version").and_then(Value::as_u64).unwrap_or(0);
                if version != u64::from(PROTOCOL_VERSION) {
                    return encode_error(
                        seq,
                        Error::new(
                            ErrorKind::InvalidInput,
                            format!(
                                "无法连接：协议版本 {version} 不受支持，需要 {PROTOCOL_VERSION}"
                            ),
                        ),
                    );
                }
                if object.get("start").and_then(Value::as_bool) == Some(true)
                    && let Err(error) = self.connected_or(Start::ForDownload).await
                {
                    return encode_error(seq, error);
                }
                let hello = self
                    .forward(Command::Hello {
                        version: PROTOCOL_VERSION,
                    })
                    .await;
                if hello.is_ok() && !self.introduced {
                    // A service before 0.3.6 does not know this and says so.
                    self.introduced = self.forward(Command::ExtensionHere).await.is_ok();
                }
                hello
            }
            "capture" => match serde_json::from_value::<Capture>(
                object.get("capture").cloned().unwrap_or(Value::Null),
            ) {
                Ok(capture)
                    if safe_http_url(&capture.request.url)
                        && capture
                            .request
                            .sound_link()
                            .is_none_or(|link| safe_http_url(&link.url)) =>
                {
                    self.forward(Command::Capture { capture }).await
                }
                Ok(_) => Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法使用这个链接：只支持 http 和 https 的完整地址",
                )),
                Err(_) => Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法执行：capture 格式不正确",
                )),
            },
            "get" => match object.get("id").and_then(Value::as_u64) {
                Some(id) => self.forward(Command::Get { id: TaskId(id) }).await,
                None => Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法执行：缺少任务编号",
                )),
            },
            "show_window" => {
                // A click of the user.
                if let Err(error) = self.connected_or(Start::Yes).await {
                    return encode_error(seq, error);
                }
                self.forward(Command::ShowWindow).await
            }
            "summary" => return crate::native::summary::handle_summary(self, seq, object).await,
            "summaries" => {
                return crate::native::summary::handle_summaries(self, seq, object).await;
            }
            "task_action" => return crate::native::summary::handle_action(self, seq, object).await,
            "diag" => return crate::native::diag::handle_diag(seq, object).await,
            _ => {
                return encode_disposition(&rejected(seq, "不支持的命令"));
            }
        };
        match result {
            Ok(reply) => encode_reply(seq, output::sanitize_reply(reply)),
            Err(error) => encode_error(seq, error),
        }
    }
}

fn encode_reply(seq: u64, reply: Reply) -> Disposition {
    let features = if let Reply::Hello { features, .. } = &reply {
        Some(
            HOST_FEATURES
                .iter()
                .copied()
                .chain(
                    sluice_core::protocol::CAPTURE_FEATURES
                        .iter()
                        .copied()
                        .filter(|feature| features.iter().any(|advertised| advertised == feature)),
                )
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    match serde_json::to_value(Envelope { seq, body: reply }) {
        Ok(mut value) => {
            if let Some(features) = features
                && let Some(obj) = value.as_object_mut()
            {
                obj.insert(
                    "features".to_string(),
                    serde_json::to_value(features).unwrap_or(Value::Array(Vec::new())),
                );
            }
            encode_disposition(&value)
        }
        Err(_) => Disposition::Silent,
    }
}

#[cfg(test)]
pub(crate) fn encode_reply_for_test(seq: u64, reply: Reply) -> Disposition {
    encode_reply(seq, reply)
}

pub(super) fn encode_error(seq: u64, error: Error) -> Disposition {
    encode_disposition(&reply_error(seq, error))
}

pub(super) fn encode_disposition(value: &Value) -> Disposition {
    match encode_json(value) {
        Some(bytes) => Disposition::Reply(bytes),
        None => Disposition::Fatal("回复超过 1 MiB，无法发送".to_string()),
    }
}
