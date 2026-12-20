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

/// `message` must never contain cookies, Authorization values or URL query strings.
#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("{kind:?}: {message}")]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    pub fn retryable(&self) -> bool {
        matches!(self.kind, ErrorKind::Network | ErrorKind::Timeout)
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
