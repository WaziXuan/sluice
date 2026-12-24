//! The proxy set in Windows (or in the environment), as it is now: turning it on or off
//! counts for the next connection, without a restart.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use reqwest::Url;

use crate::client::names_by_proxy;
use crate::local_proxy::LocalProxy;

/// How long the setting holds before it is read again.
const FRESH: Duration = Duration::from_secs(2);

pub(crate) struct SystemProxy {
    read: Box<dyn Fn() -> Matcher + Send + Sync>,
    /// Go direct while a proxy on this computer is not running.
    fallback: bool,
    rules: Mutex<Option<(Instant, Arc<Matcher>)>>,
    /// The proxies on this computer seen so far.
    local: Mutex<Vec<(Url, Arc<LocalProxy>)>>,
}

impl SystemProxy {
    pub(crate) fn new(fallback: bool) -> Self {
        Self::reading(Matcher::from_system, fallback)
    }

    fn reading(read: impl Fn() -> Matcher + Send + Sync + 'static, fallback: bool) -> Self {
        Self {
            read: Box::new(read),
            fallback,
            rules: Mutex::default(),
            local: Mutex::default(),
        }
    }

    /// The proxy for a connection to `url`; `None` = direct.
    pub(crate) fn proxy_for(&self, url: &Url) -> Option<Url> {
        let proxy = address(&self.rules().intercept(&url.as_str().parse().ok()?)?)?;
        if self.fallback && self.local(&proxy).is_some_and(|local| !local.is_up()) {
            return None;
        }
        Some(proxy)
    }

    fn rules(&self) -> Arc<Matcher> {
        let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        match &*rules {
            Some((at, known)) if at.elapsed() < FRESH => Arc::clone(known),
            _ => {
                let now = Arc::new((self.read)());
                *rules = Some((Instant::now(), Arc::clone(&now)));
                now
            }
        }
    }

    fn local(&self, proxy: &Url) -> Option<Arc<LocalProxy>> {
        let mut local = self.local.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, known)) = local.iter().find(|(url, _)| url == proxy) {
            return Some(Arc::clone(known));
        }
        let new = Arc::new(LocalProxy::new(proxy.as_str())?);
        local.push((proxy.clone(), Arc::clone(&new)));
        Some(new)
    }
}

/// The address with its sign-in, which the matcher keeps apart.
fn address(found: &Intercept) -> Option<Url> {
    let mut url = Url::parse(&found.uri().to_string()).ok()?;
    let basic = found.basic_auth().and_then(|value| {
        let text = STANDARD.decode(value.to_str().ok()?.strip_prefix("Basic ")?);
        let text = String::from_utf8(text.ok()?).ok()?;
        let (user, password) = text.split_once(':')?;
        Some((user.to_string(), password.to_string()))
    });
    let raw = found
        .raw_auth()
        .map(|(u, p)| (u.to_string(), p.to_string()));
    if let Some((user, password)) = basic.or(raw) {
        url.set_username(&user).ok()?;
        url.set_password(Some(&password)).ok()?;
    }
    Some(names_by_proxy(url))
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    fn all(proxy: &str) -> Matcher {
        Matcher::builder()
            .all(proxy.to_string())
            .no("near.test")
            .build()
    }

    #[test]
    fn a_later_change_counts() {
        let setting = Arc::new(Mutex::new(String::new()));
        let source = Arc::clone(&setting);
        let system = SystemProxy::reading(move || all(&source.lock().unwrap()), true);
        let site = Url::parse("https://far.test/f?x=1").unwrap();
        assert_eq!(system.proxy_for(&site), None);

        *setting.lock().unwrap() = "http://10.0.0.1:8080".into();
        // Not read again for every connection.
        assert_eq!(system.proxy_for(&site), None);
        std::thread::sleep(FRESH);
        let proxy = system.proxy_for(&site).expect("on");
        assert_eq!(proxy.as_str(), "http://10.0.0.1:8080/");
        let near = Url::parse("http://near.test/f").unwrap();
        assert_eq!(system.proxy_for(&near), None);

        setting.lock().unwrap().clear();
        std::thread::sleep(FRESH);
        assert_eq!(system.proxy_for(&site), None);
    }

    #[test]
    fn a_local_proxy_that_is_not_running_is_skipped_only_if_allowed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let site = Url::parse("http://far.test/f").unwrap();
        for (running, fallback, used) in [
            (true, true, true),
            (false, false, true),
            (false, true, false),
        ] {
            let mut address = proxy.clone();
            if !running {
                // A port nobody listens on.
                let gone = TcpListener::bind("127.0.0.1:0").unwrap();
                address = format!("http://{}", gone.local_addr().unwrap());
            }
            let system = SystemProxy::reading(move || all(&address), fallback);
            assert_eq!(
                system.proxy_for(&site).is_some(),
                used,
                "{running} {fallback}"
            );
        }
    }

    #[test]
    fn the_sign_in_and_the_kind_of_proxy_are_kept() {
        let site = Url::parse("http://far.test/f").unwrap();
        for (proxy, want) in [
            (
                "http://me:p%40ss@10.0.0.1:1",
                "http://me:p%40ss@10.0.0.1:1/",
            ),
            ("socks5://me:x@10.0.0.1:1", "socks5h://me:x@10.0.0.1:1/"),
            ("10.0.0.1:8080", "http://10.0.0.1:8080/"),
        ] {
            let system = SystemProxy::reading(move || all(proxy), true);
            assert_eq!(system.proxy_for(&site).unwrap().as_str(), want);
        }
    }
}
