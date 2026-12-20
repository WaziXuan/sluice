//! Client helpers for the test server tests. Raw std TcpStream only, no HTTP crate.

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use sluice_testserver::TestServer;

pub const IO_TIMEOUT: Duration = Duration::from_secs(10);

pub fn addr_of(server: &TestServer) -> SocketAddr {
    let url = server.url("/");
    let host = url
        .strip_prefix("http://")
        .expect("url has http scheme")
        .trim_end_matches('/');
    host.parse().expect("url has a socket address")
}

pub struct Client {
    pub stream: TcpStream,
    pub buf: Vec<u8>,
}

impl Client {
    pub fn connect(server: &TestServer) -> Self {
        Self::connect_addr(addr_of(server))
    }

    pub fn connect_addr(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).expect("connect to test server");
        stream.set_read_timeout(Some(IO_TIMEOUT)).expect("timeout");
        stream.set_write_timeout(Some(IO_TIMEOUT)).expect("timeout");
        stream.set_nodelay(true).expect("nodelay");
        Self {
            stream,
            buf: Vec::new(),
        }
    }

    pub fn send(&mut self, method: &str, path: &str, headers: &[(&str, &str)]) {
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: test\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        self.stream
            .write_all(request.as_bytes())
            .expect("write request");
    }

    fn fill(&mut self) -> io::Result<usize> {
        let mut chunk = [0u8; 8192];
        let read = self.stream.read(&mut chunk)?;
        self.buf.extend_from_slice(&chunk[..read]);
        Ok(read)
    }

    pub fn read_head(&mut self) -> Head {
        loop {
            if let Some(pos) = self.buf.windows(4).position(|window| window == b"\r\n\r\n") {
                let text = String::from_utf8(self.buf[..pos].to_vec()).expect("utf8 head");
                self.buf.drain(..pos + 4);
                return Head::parse(&text);
            }
            let read = self.fill().expect("read response head");
            assert!(read > 0, "connection closed before response head");
        }
    }

    pub fn read_response(&mut self, method: &str) -> Response {
        let head = self.read_head();
        let body = if method == "HEAD" || head.status == 204 || head.status == 304 {
            Vec::new()
        } else if head
            .header("transfer-encoding")
            .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
        {
            self.read_chunked()
        } else if let Some(length) = head.header("content-length") {
            let length: usize = length.parse().expect("content-length number");
            self.take(length)
        } else {
            self.read_until_close().0
        };
        Response {
            status: head.status,
            headers: head.headers,
            body,
        }
    }

    pub fn read_body(&mut self, head: &Head, method: &str) -> Vec<u8> {
        if method == "HEAD" || head.status == 204 || head.status == 304 {
            return Vec::new();
        }
        if head
            .header("transfer-encoding")
            .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
        {
            return self.read_chunked();
        }
        let length: usize = head
            .header("content-length")
            .expect("content-length")
            .parse()
            .expect("content-length number");
        self.take(length)
    }

    fn take(&mut self, count: usize) -> Vec<u8> {
        while self.buf.len() < count {
            let read = self.fill().expect("read body bytes");
            assert!(read > 0, "connection closed during body");
        }
        let body: Vec<u8> = self.buf.drain(..count).collect();
        body
    }

    fn read_line(&mut self) -> String {
        loop {
            if let Some(pos) = self.buf.windows(2).position(|window| window == b"\r\n") {
                let line = String::from_utf8(self.buf[..pos].to_vec()).expect("utf8 line");
                self.buf.drain(..pos + 2);
                return line;
            }
            let read = self.fill().expect("read line");
            assert!(read > 0, "connection closed inside chunk header");
        }
    }

    fn read_chunked(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let line = self.read_line();
            let size = usize::from_str_radix(line.trim(), 16).expect("chunk size");
            if size == 0 {
                // Trailer section ends with an empty line.
                loop {
                    if self.read_line().is_empty() {
                        break;
                    }
                }
                return out;
            }
            let data = self.take(size);
            out.extend_from_slice(&data);
            let crlf = self.take(2);
            assert_eq!(crlf, b"\r\n", "chunk must end with CRLF");
        }
    }

    /// Reads until EOF or a socket error. Returns the bytes received and the error, if any.
    pub fn read_until_close(&mut self) -> (Vec<u8>, Option<io::Error>) {
        let mut out = std::mem::take(&mut self.buf);
        loop {
            let mut chunk = [0u8; 8192];
            match self.stream.read(&mut chunk) {
                Ok(0) => return (out, None),
                Ok(read) => out.extend_from_slice(&chunk[..read]),
                Err(err) => return (out, Some(err)),
            }
        }
    }
}

pub struct Head {
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl Head {
    fn parse(text: &str) -> Self {
        let mut lines = text.split("\r\n");
        let status_line = lines.next().expect("status line");
        let rest = status_line
            .strip_prefix("HTTP/1.1 ")
            .unwrap_or_else(|| panic!("bad status line: {status_line}"));
        let status: u16 = rest
            .split(' ')
            .next()
            .expect("status code")
            .parse()
            .expect("status number");
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (name, value) = line.split_once(':').expect("header line");
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
        Self { status, headers }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}
