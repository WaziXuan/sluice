use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong, in terms the UI can act on. `retryable()` drives automatic retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Network,
    Timeout,
    /// 401/403/410: the link or its sign-in expired; a fresh link is needed.
    LinkExpired,
    HttpStatus,
    /// The file on the server is no longer the one we started (ETag/Last-Modified/size).
    RemoteChanged,
    DiskFull,
    Io,
    /// Playlist uses encryption or DRM, which Sluice does not handle.
    Protected,
    InvalidInput,
    NotFound,
    Cancelled,
    Internal,
}

/// The whole message of the error for something that only ffmpeg can do, when it is not
/// on this computer. See `Error::is_needs_ffmpeg`.
pub const NEEDS_FFMPEG: &str = "无法完成：这需要 ffmpeg，但电脑上没有找到，请安装后重试";

/// How the message of an error begins when a server lacks pieces of a video; their number
/// follows. The window shows it as it is.
pub const PIECES_MISSING: &str = "无法下载完整：服务器缺少 ";

/// `message` must never contain cookies, Authorization values or URL query strings.
#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("{kind:?}: {message}")]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    /// What a web server answered, when that is the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            status: None,
        }
    }
    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }
    pub fn needs_ffmpeg() -> Self {
        Self::new(ErrorKind::InvalidInput, NEEDS_FFMPEG)
    }
    pub fn is_needs_ffmpeg(&self) -> bool {
        self.message == NEEDS_FFMPEG
    }
    pub fn retryable(&self) -> bool {
        matches!(self.kind, ErrorKind::Network | ErrorKind::Timeout)
    }
    /// The server is busy or broken for now.
    pub fn server_trouble(&self) -> bool {
        matches!(self.status, Some(429 | 500..=599))
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        let kind = match e.kind() {
            std::io::ErrorKind::StorageFull => ErrorKind::DiskFull,
            std::io::ErrorKind::TimedOut => ErrorKind::Timeout,
            _ => ErrorKind::Io,
        };
        Self::new(kind, e.to_string())
    }
}
