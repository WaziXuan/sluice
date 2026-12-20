//! A proxy on this computer, such as Clash, may not be running. Then downloads go straight
//! out instead of failing, and back through the proxy once it is there again. The user can
//! turn that off; then nothing goes around the proxy.
//!
//! Only for proxies on this computer: skipping a remote one could show the user's address
//! to a site they meant to hide it from.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::Url;

/// A program on this computer answers in well under a millisecond. A closed port does not
/// refuse at once on Windows, so this is also how long finding that out takes.
const ANSWER_TIME: Duration = Duration::from_millis(150);
/// How long an answer holds.
const FRESH: Duration = Duration::from_secs(2);

/// A proxy on this computer and whether it is running.
pub struct LocalProxy {
    addrs: Vec<SocketAddr>,
    last: Mutex<Option<(Instant, bool)>>,
}

impl LocalProxy {
    /// `None` when the proxy is on another computer.
    pub fn new(url: &str) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        let port = url.port_or_known_default().or_else(|| {
            let socks = url.scheme().starts_with("socks");
            socks.then_some(1080)
        })?;
        let host = url.host_str()?.trim_matches(['[', ']']);
        let ips = if host.eq_ignore_ascii_case("localhost") {
            vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()]
        } else {
            vec![host.parse::<IpAddr>().ok().filter(IpAddr::is_loopback)?]
        };
        Some(LocalProxy {
            addrs: ips.into_iter().map(|ip| (ip, port).into()).collect(),
            last: Mutex::new(None),
        })
    }

    pub fn is_up(&self) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, up)) = *last {
            if at.elapsed() < FRESH {
                return up;
            }
            // One connection looks; the others go on with what was true before.
            *last = Some((Instant::now(), up));
            drop(last);
            let up = self.answers();
            last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            *last = Some((Instant::now(), up));
            return up;
        }
        let up = self.answers();
        *last = Some((Instant::now(), up));
        up
    }

    fn answers(&self) -> bool {
        self.addrs
            .iter()
            .any(|addr| TcpStream::connect_timeout(addr, ANSWER_TIME).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::client::build_client;
    use sluice_core::ProxySetting;

    /// Answers each request with `body` and keeps what was asked.
    fn answer(listener: TcpListener, body: &'static str) -> Arc<Mutex<Vec<String>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut head = [0; 4096];
                let n = stream.read(&mut head).unwrap_or(0);
                if n == 0 {
                    continue; // only looking whether anyone is here
                }
                let head = String::from_utf8_lossy(&head[..n]).into_owned();
                log.lock().unwrap().push(head);
                let len = body.len();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}"
                );
            }
        });
        seen
    }

    fn listen(port: u16) -> TcpListener {
        TcpListener::bind(("127.0.0.1", port)).unwrap()
    }

    #[test]
    fn only_proxies_on_this_computer_can_be_skipped() {
        let local = |s: &str| LocalProxy::new(s).map(|p| p.addrs);
        assert_eq!(
            local("http://127.0.0.1:2048"),
            Some(vec!["127.0.0.1:2048".parse().unwrap()])
        );
        assert_eq!(
            local("socks5://me:x@[::1]"),
            Some(vec!["[::1]:1080".parse().unwrap()])
        );
        assert_eq!(local("http://localhost:1").unwrap().len(), 2);
        assert_eq!(local("http://192.168.1.2:2048"), None);
        assert_eq!(local("http://proxy.test:2048"), None);
    }

    #[tokio::test]
    async fn goes_direct_without_the_proxy_and_back_through_it() {
        let site = listen(0);
        let url = format!("http://{}/file", site.local_addr().unwrap());
        let asked = answer(site, "direct");
        // A port nobody listens on.
        let port = listen(0).local_addr().unwrap().port();
        let proxy = ProxySetting::Manual {
            url: format!("http://me:secret@127.0.0.1:{port}"),
        };
        let client = build_client(&proxy, true).unwrap();
        let get = async || client.get(&url).send().await.unwrap().text().await.unwrap();

        assert_eq!(get().await, "direct");
        // Where that is not allowed it fails, and the site is not asked.
        let strict = build_client(&proxy, false).unwrap();
        assert!(strict.get(&url).send().await.is_err());
        assert_eq!(asked.lock().unwrap().len(), 1);
        let seen = answer(listen(port), "proxied");
        tokio::time::sleep(FRESH).await;
        assert_eq!(get().await, "proxied");
        // Asked like a proxy, with the sign-in from the address.
        let head = seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(head.starts_with(&format!("get {url} ")), "{head}");
        assert!(
            head.contains("proxy-authorization: basic bwu6c2vjcmv0"),
            "{head}"
        );
    }
}
