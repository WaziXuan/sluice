//! Connection handling: read request heads, keep the connection alive, hand off replies.

use std::sync::Arc;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

use crate::{
    Inner, Seen,
    reply::{Reply, SendEnd, respond},
};

const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 1024 * 1024;
const READ_SIZE: usize = 8192;

pub(crate) async fn accept_loop(
    listener: TcpListener,
    inner: Arc<Inner>,
    stop: oneshot::Receiver<()>,
) {
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => break,
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    let inner = Arc::clone(&inner);
                    tokio::spawn(async move {
                        serve_connection(stream, inner).await;
                    });
                }
            }
        }
    }
}

async fn serve_connection(mut stream: TcpStream, inner: Arc<Inner>) {
    let _ = stream.set_nodelay(true);
    let mut buffer = Vec::new();
    loop {
        let head = match read_head(&mut stream, &mut buffer).await {
            Some(head) => head,
            None => return,
        };
        let Some(request) = Request::parse(&head) else {
            let _ = write_bad_request(&mut stream).await;
            return;
        };
        let keep_alive = request.keep_alive();
        let Some(body) = read_body(&mut stream, &mut buffer, &request).await else {
            return;
        };
        inner.push_seen(Seen {
            method: request.method.clone(),
            path: request.path.clone(),
            headers: request.headers.clone(),
            body,
        });
        match respond(&request, &inner) {
            Reply::Bytes {
                bytes, keep_alive, ..
            } => {
                if stream.write_all(&bytes).await.is_err() || !keep_alive {
                    return;
                }
            }
            Reply::Body(body) => match body.send(&mut stream).await {
                Ok(SendEnd::Keep) => {
                    if !keep_alive {
                        return;
                    }
                }
                Ok(SendEnd::Close) => return,
                Ok(SendEnd::Reset) => {
                    // Give the bytes already handed to the kernel a moment to reach
                    // the peer, then reset so it sees a broken connection.
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    let _ = stream.set_zero_linger();
                    return;
                }
                Err(_) => return,
            },
        }
    }
}

/// Reads until the CRLFCRLF that ends a request head. `None` means close the connection.
async fn read_head(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    loop {
        if let Some(end) = find_head_end(buffer) {
            let head = buffer[..end].to_vec();
            buffer.drain(..end);
            return Some(head);
        }
        if buffer.len() > MAX_HEAD {
            return None;
        }
        let mut chunk = [0u8; READ_SIZE];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
}

/// Reads the body announced by Content-Length; `None` means close the connection.
async fn read_body(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    request: &Request,
) -> Option<Vec<u8>> {
    let length = match request.header("content-length") {
        Some(text) => text.parse::<usize>().ok().filter(|n| *n <= MAX_BODY)?,
        None => 0,
    };
    while buffer.len() < length {
        let mut chunk = [0u8; READ_SIZE];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
    Some(buffer.drain(..length).collect())
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
    version: String,
}

impl Request {
    fn parse(head: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(head).ok()?;
        let mut lines = text.split("\r\n");
        let mut parts = lines.next()?.split(' ');
        let method = parts.next()?;
        let target = parts.next()?;
        let version = parts.next()?;
        if parts.next().is_some() || method.is_empty() || target.is_empty() {
            return None;
        }
        if !version.starts_with("HTTP/") {
            return None;
        }
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':')?;
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
        Some(Self {
            method: method.to_string(),
            path: target.to_string(),
            headers,
            version: version.to_string(),
        })
    }

    /// Looks up a header by its lower-case name.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn keep_alive(&self) -> bool {
        match self.header("connection") {
            Some(value) if value.eq_ignore_ascii_case("close") => false,
            Some(value) if value.eq_ignore_ascii_case("keep-alive") => true,
            _ => self.version != "HTTP/1.0",
        }
    }
}

async fn write_bad_request(stream: &mut TcpStream) -> std::io::Result<()> {
    let body = "400 Bad Request\n";
    let head = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await
}
