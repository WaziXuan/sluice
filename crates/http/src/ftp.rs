//! Plain FTP (RFC 959, 2428, 3659): passive mode, binary, `REST` for ranges.
//! Every range opens its own control and data connection.

use std::{net::SocketAddr, time::Duration};

use bytes::{Bytes, BytesMut};
use sluice_core::{Error, ErrorKind, ProbeInfo, Result, TaskKind};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use url::Url;

use crate::auth::Login;
use crate::client::{CONNECT_TIMEOUT, READ_TIMEOUT};
use crate::name::choose_file_name;
use crate::range::Failure;

const MAX_LINE: usize = 4096;
const MAX_REPLY_LINES: usize = 200;
const BUFFER: usize = 64 * 1024;

struct Control {
    stream: BufReader<TcpStream>,
    peer: SocketAddr,
}

struct Reply {
    code: u16,
    text: String,
}

/// A running `RETR`.
pub(crate) struct Transfer {
    control: Control,
    data: TcpStream,
    buffer: BytesMut,
}

fn network(message: &str) -> Error {
    Error::new(ErrorKind::Network, message)
}

fn closed() -> Error {
    network("无法下载：FTP 服务器中断了连接")
}

async fn limited<T>(limit: Duration, work: impl Future<Output = std::io::Result<T>>) -> Result<T> {
    match timeout(limit, work).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) => Err(network("无法下载：网络连接失败")),
        Err(_) => Err(Error::new(
            ErrorKind::Timeout,
            "无法下载：等待服务器响应超时",
        )),
    }
}

impl Control {
    async fn connect(url: &Url) -> Result<Self> {
        let host = url
            .host()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "无法下载：链接缺少主机名"))?;
        let port = url.port().unwrap_or(21);
        let stream = limited(CONNECT_TIMEOUT, async {
            match host {
                url::Host::Domain(name) => TcpStream::connect((name, port)).await,
                url::Host::Ipv4(ip) => TcpStream::connect((ip, port)).await,
                url::Host::Ipv6(ip) => TcpStream::connect((ip, port)).await,
            }
        })
        .await?;
        let peer = stream.peer_addr()?;
        let mut control = Self {
            stream: BufReader::new(stream),
            peer,
        };
        let hello = control.reply().await?;
        if hello.code != 220 {
            return Err(refused(&hello));
        }
        Ok(control)
    }

    async fn login(url: &Url) -> Result<Self> {
        let mut control = Self::connect(url).await?;
        let mut login = Login::of(url);
        if login.user.is_empty() {
            login = Login {
                user: "anonymous".into(),
                password: "guest".into(),
            };
        }
        let mut reply = control.command("USER", &login.user).await?;
        if reply.code == 331 {
            reply = control.command("PASS", &login.password).await?;
        }
        if reply.code != 230 && reply.code != 202 {
            return Err(refused(&reply));
        }
        // Names are sent as UTF-8; servers without the option just say no.
        let _ = control.command("OPTS", "UTF8 ON").await?;
        let binary = control.command("TYPE", "I").await?;
        if binary.code != 200 {
            return Err(refused(&binary));
        }
        Ok(control)
    }

    async fn command(&mut self, verb: &str, argument: &str) -> Result<Reply> {
        // A line break in a name would smuggle in a second command.
        if argument.contains(['\r', '\n', '\0']) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法下载：FTP 链接含有不允许的字符",
            ));
        }
        let line = if argument.is_empty() {
            format!("{verb}\r\n")
        } else {
            format!("{verb} {argument}\r\n")
        };
        limited(
            READ_TIMEOUT,
            self.stream.get_mut().write_all(line.as_bytes()),
        )
        .await?;
        self.reply().await
    }

    async fn line(&mut self) -> Result<String> {
        let mut line = Vec::new();
        loop {
            let byte = limited(READ_TIMEOUT, self.stream.read_u8())
                .await
                .map_err(|e| {
                    if e.kind == ErrorKind::Timeout {
                        e
                    } else {
                        closed()
                    }
                })?;
            if byte == b'\n' {
                break;
            }
            line.push(byte);
            if line.len() > MAX_LINE {
                return Err(network("无法下载：FTP 服务器的回答无法识别"));
            }
        }
        Ok(String::from_utf8_lossy(&line).trim_end().to_string())
    }

    /// One reply, which can span lines: `123-first` ... `123 last`.
    async fn reply(&mut self) -> Result<Reply> {
        let first = self.line().await?;
        let code = first
            .get(..3)
            .and_then(|digits| digits.parse::<u16>().ok())
            .ok_or_else(|| network("无法下载：FTP 服务器的回答无法识别"))?;
        if first.as_bytes().get(3) == Some(&b'-') {
            let end = format!("{code} ");
            for _ in 0..MAX_REPLY_LINES {
                if self.line().await?.starts_with(&end) {
                    return Ok(Reply { code, text: first });
                }
            }
            return Err(network("无法下载：FTP 服务器的回答无法识别"));
        }
        Ok(Reply { code, text: first })
    }

    /// Opens the data connection. The address in a `PASV` answer is ignored: it is
    /// often a private one, and it must not make us connect to a third host.
    async fn passive(&mut self) -> Result<TcpStream> {
        let extended = self.command("EPSV", "").await?;
        let port = if extended.code == 229 {
            extended_port(&extended.text)
        } else {
            let passive = self.command("PASV", "").await?;
            if passive.code != 227 {
                return Err(refused(&passive));
            }
            passive_port(&passive.text)
        };
        let port = port.ok_or_else(|| network("无法下载：FTP 服务器的回答无法识别"))?;
        let address = SocketAddr::new(self.peer.ip(), port);
        limited(CONNECT_TIMEOUT, TcpStream::connect(address)).await
    }
}

fn extended_port(text: &str) -> Option<u16> {
    let inner = text.split_once('(')?.1.split_once(')')?.0;
    inner.trim_matches('|').rsplit('|').next()?.parse().ok()
}

fn passive_port(text: &str) -> Option<u16> {
    let numbers: Vec<u16> = text
        .get(3..)?
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    match numbers[..] {
        [.., _, _, _, _, high, low] if high < 256 && low < 256 => Some(high * 256 + low),
        _ => None,
    }
}

fn refused(reply: &Reply) -> Error {
    match reply.code {
        530 | 331 | 332 => Error::new(
            ErrorKind::LinkExpired,
            "无法下载：FTP 服务器需要用户名和密码，或者密码不对",
        ),
        550 => Error::new(ErrorKind::NotFound, "无法下载：服务器上找不到这个文件"),
        421 => network("无法下载：FTP 服务器的连接数已满"),
        code => Error::new(
            ErrorKind::HttpStatus,
            format!("无法下载：FTP 服务器返回了 {code}"),
        ),
    }
}

/// `RETR` argument: relative to the login folder, as RFC 1738 says.
fn path_of(url: &Url) -> Result<String> {
    let path = url.path().strip_prefix('/').unwrap_or(url.path());
    let path = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "无法下载：FTP 路径不是 UTF-8 编码"))?
        .into_owned();
    if path.is_empty() || path.ends_with('/') {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法下载：FTP 链接指向的是文件夹，不是文件",
        ));
    }
    Ok(path)
}

pub(crate) async fn probe(url: &Url) -> Result<ProbeInfo> {
    let path = path_of(url)?;
    let mut control = Control::login(url).await?;
    let size = control.command("SIZE", &path).await?;
    let total = match size.code {
        213 => size
            .text
            .get(4..)
            .and_then(|n| n.trim().parse::<u64>().ok()),
        550 => return Err(refused(&size)),
        _ => None,
    };
    let time = control.command("MDTM", &path).await?;
    let last_modified = (time.code == 213)
        .then(|| time.text.get(4..).map(|t| t.trim().to_string()))
        .flatten();
    let resumable = total.is_some() && control.command("REST", "1").await?.code == 350;
    Ok(ProbeInfo {
        kind: TaskKind::Http,
        file_name: choose_file_name(url, None, None),
        total,
        resumable,
        content_type: None,
        etag: None,
        last_modified,
        variants: Vec::new(),
    })
}

/// Starts the file at byte `start`.
pub(crate) async fn open(url: &Url, start: u64) -> std::result::Result<Transfer, Failure> {
    let path = path_of(url).map_err(Failure::Fatal)?;
    // The probe already signed in, so a refusal now means "too many connections".
    let mut control = Control::login(url).await.map_err(|err| Failure::Retry {
        err,
        reduce: true,
        retry_after: None,
    })?;
    let data = control.passive().await.map_err(retry)?;
    if start > 0 {
        let rest = control
            .command("REST", &start.to_string())
            .await
            .map_err(retry)?;
        if rest.code != 350 {
            return Err(Failure::Fatal(refused(&rest)));
        }
    }
    let begin = control.command("RETR", &path).await.map_err(retry)?;
    match begin.code {
        125 | 150 => Ok(Transfer {
            control,
            data,
            buffer: BytesMut::new(),
        }),
        421 | 425 | 426 | 450 => Err(Failure::Retry {
            err: refused(&begin),
            reduce: true,
            retry_after: None,
        }),
        _ => Err(Failure::Fatal(refused(&begin))),
    }
}

fn retry(err: Error) -> Failure {
    if err.retryable() {
        Failure::Retry {
            err,
            reduce: false,
            retry_after: None,
        }
    } else {
        Failure::Fatal(err)
    }
}

impl Transfer {
    pub(crate) async fn chunk(&mut self) -> std::result::Result<Option<Bytes>, Failure> {
        self.buffer.reserve(BUFFER);
        let read = limited(READ_TIMEOUT, self.data.read_buf(&mut self.buffer))
            .await
            .map_err(retry)?;
        if read > 0 {
            return Ok(Some(self.buffer.split().freeze()));
        }
        // A closed data connection alone does not say whether the file was complete.
        let end = self.control.reply().await.map_err(retry)?;
        if matches!(end.code, 226 | 250) {
            Ok(None)
        } else {
            Err(retry(network("无法下载：FTP 服务器中断了传输")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_passive_answers() {
        assert_eq!(
            extended_port("229 Entering Extended Passive Mode (|||6446|)"),
            Some(6446)
        );
        assert_eq!(
            passive_port("227 Entering Passive Mode (10,0,0,1,25,46)"),
            Some(6446)
        );
        assert_eq!(passive_port("227 =10,0,0,1,25,46"), Some(6446));
        assert_eq!(passive_port("227 nothing here"), None);
        assert_eq!(passive_port("227 (1,2,3,4,300,1)"), None);
        assert_eq!(extended_port("229 ok"), None);
    }

    #[test]
    fn paths_are_relative_and_decoded() {
        let path = |text: &str| path_of(&Url::parse(text).unwrap());
        assert_eq!(path("ftp://h/pub/a%20b.zip").unwrap(), "pub/a b.zip");
        assert_eq!(path("ftp://h/%2Fetc/x").unwrap(), "/etc/x");
        assert!(path("ftp://h/pub/").is_err());
        assert!(path("ftp://h").is_err());
    }
}
