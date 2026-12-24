//! Name lookups for the pages plugins read. The address of a page is checked before it is
//! asked for, but a public name can still lead to this computer or the home network.
//!
//! With a proxy the proxy looks the names up, so this covers direct connections only.

use std::net::SocketAddr;
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use sluice_core::local::{is_local_ip, is_local_name};
use sluice_core::{BoxFuture, ProxySetting};

type Lookup =
    Arc<dyn Fn(String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> + Send + Sync>;

/// A public name led to this computer or the home network.
#[derive(Debug)]
struct LedHome;

impl std::fmt::Display for LedHome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the name leads to this computer or the home network")
    }
}

impl std::error::Error for LedHome {}

/// Whether a request was stopped because its public name led to a local address.
pub fn led_home(error: &reqwest::Error) -> bool {
    let mut next = std::error::Error::source(error);
    while let Some(cause) = next {
        if cause.is::<LedHome>() {
            return true;
        }
        next = cause.source();
    }
    false
}

pub(crate) struct PageResolver {
    /// Names that may lead to a local address: those the user approved one by one, and
    /// the proxy's own.
    may: Vec<String>,
    lookup: Lookup,
}

fn plain(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// The host of the proxy in use, if any. It is looked up like the host of a page.
fn proxy_host(proxy: &ProxySetting) -> Vec<String> {
    use hyper_util::client::proxy::matcher::Matcher;
    match proxy {
        ProxySetting::None => Vec::new(),
        ProxySetting::Manual { url } => reqwest::Url::parse(url)
            .ok()
            .and_then(|url| Some(plain(url.host_str()?)))
            .into_iter()
            .collect(),
        ProxySetting::System => {
            let system = Matcher::from_system();
            ["http://example.com/", "https://example.com/"]
                .iter()
                .filter_map(|page| system.intercept(&page.parse().ok()?))
                .filter_map(|found| Some(plain(found.uri().host()?)))
                .collect()
        }
    }
}

impl PageResolver {
    /// `sites` are the approved sites of the plugin; wildcards in it approve no name here.
    pub(crate) fn new(proxy: &ProxySetting, sites: &[String]) -> Self {
        let mut may = proxy_host(proxy);
        may.extend(sites.iter().map(|site| plain(site)));
        Self {
            may,
            lookup: Arc::new(|name| {
                Box::pin(async move { Ok(tokio::net::lookup_host((name, 0)).await?.collect()) })
            }),
        }
    }
}

impl Resolve for PageResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let name = name.as_str().to_string();
        // Local names were checked before the request, as they are written.
        let any = is_local_name(&name) || self.may.contains(&plain(&name));
        let found = (self.lookup)(name);
        Box::pin(async move {
            let mut addrs = found.await?;
            if !any {
                let before = addrs.len();
                addrs.retain(|addr| !is_local_ip(addr.ip()));
                if addrs.is_empty() && before > 0 {
                    return Err(LedHome.into());
                }
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::client::page_client;

    /// Asks a local server under `host`, with a table that leads every name to `leads_to`.
    async fn ask(host: &str, leads_to: &[&str], sites: &[&str]) -> Result<String, bool> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret",
                );
            }
        });
        let addrs: Vec<SocketAddr> = leads_to
            .iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 0))
            .collect();
        let sites: Vec<String> = sites.iter().map(|s| s.to_string()).collect();
        let resolver = PageResolver {
            lookup: Arc::new(move |_| {
                let addrs = addrs.clone();
                Box::pin(async move { Ok(addrs) })
            }),
            ..PageResolver::new(&ProxySetting::None, &sites)
        };
        let client = page_client(&ProxySetting::None, true, resolver).unwrap();
        match client.get(format!("http://{host}:{port}/")).send().await {
            Ok(answer) => Ok(answer.text().await.unwrap()),
            Err(error) => Err(led_home(&error)),
        }
    }

    #[tokio::test]
    async fn a_public_name_does_not_lead_home() {
        let name = "rebind.example.test";
        let everywhere = ["*", "*.example.test"];
        for ip in ["127.0.0.1", "::ffff:127.0.0.1"] {
            assert_eq!(ask(name, &[ip], &everywhere).await, Err(true), "{ip}");
        }
        assert_eq!(
            ask(name, &["127.0.0.1", "10.0.0.1"], &["*"]).await,
            Err(true)
        );
        // Approved by its exact name.
        for site in [name, "Rebind.Example.Test"] {
            assert_eq!(
                ask(name, &["127.0.0.1"], &[site]).await,
                Ok("secret".into())
            );
        }
    }

    #[tokio::test]
    async fn addresses_of_a_local_proxy_program_are_kept() {
        let resolver = |sites: &[String]| PageResolver {
            lookup: Arc::new(|_| {
                Box::pin(async {
                    Ok(vec![
                        "198.18.0.7:0".parse().unwrap(),
                        "192.168.1.1:0".parse().unwrap(),
                    ])
                })
            }),
            ..PageResolver::new(&ProxySetting::None, sites)
        };
        let found = resolver(&[]).resolve("example.com".parse().unwrap()).await;
        let found: Vec<_> = found.unwrap_or_else(|e| panic!("{e}")).collect();
        assert_eq!(found, ["198.18.0.7:0".parse().unwrap()]);
    }

    #[test]
    fn the_proxy_itself_may_be_local() {
        let manual = ProxySetting::Manual {
            url: "http://me:x@Proxy.Example.test:8080".into(),
        };
        assert_eq!(PageResolver::new(&manual, &[]).may, ["proxy.example.test"]);
    }
}
