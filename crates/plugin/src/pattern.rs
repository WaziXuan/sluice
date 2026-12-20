//! Address patterns of plugin manifests (`*://*.example.org/files/*`) and the rule
//! for which sites a plugin may reach.

use std::net::{Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

/// `*` stands for any run of characters.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if pattern.get(p) == Some(&b'*') {
            star = Some((p, t));
            p += 1;
        } else if pattern.get(p) == Some(&text[t]) {
            p += 1;
            t += 1;
        } else if let Some((at, from)) = star {
            star = Some((at, from + 1));
            p = at + 1;
            t = from + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|b| *b == b'*')
}

/// Scheme, host, port and path of a pattern.
fn split(pattern: &str) -> Option<(&str, &str, Option<&str>, &str)> {
    let (scheme, rest) = pattern.split_once("://")?;
    let at = rest.find('/').unwrap_or(rest.len());
    let (place, path) = rest.split_at(at);
    let (host, port) = match place.rsplit_once(':') {
        // The colons of an IPv6 address are inside brackets.
        Some((host, port)) if !port.contains(']') => (host, Some(port)),
        _ => (place, None),
    };
    (!scheme.is_empty() && !host.is_empty()).then_some((scheme, host, port, path))
}

fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if let Some(parent) = pattern.strip_prefix("*.") {
        return host == parent
            || host
                .strip_suffix(parent)
                .is_some_and(|sub| sub.ends_with('.') && sub.len() > 1);
    }
    glob(pattern.as_bytes(), host.as_bytes())
}

fn path_matches(pattern: &str, path: &str) -> bool {
    let pattern = if pattern.is_empty() { "/" } else { pattern };
    glob(pattern.as_bytes(), path.as_bytes())
        // `/watch/*` also means `/watch` itself.
        || pattern
            .strip_suffix("/*")
            .is_some_and(|start| glob(start.as_bytes(), path.as_bytes()))
}

/// Whether a manifest pattern covers this address.
pub fn matches(pattern: &str, address: &str) -> bool {
    let (Some((scheme, host, port, path)), Ok(url)) = (split(pattern), Url::parse(address)) else {
        return false;
    };
    let Some(url_host) = url.host_str() else {
        return false;
    };
    let port_fits = match port {
        None | Some("*") => true,
        Some(port) => port.parse().ok() == url.port_or_known_default(),
    };
    let whole = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    };
    (scheme == "*" || scheme.eq_ignore_ascii_case(url.scheme()))
        && port_fits
        && host_matches(host, url_host)
        && (path_matches(path, &whole) || path_matches(path, url.path()))
}

/// The site part of a pattern, as it is shown to the user and approved.
pub fn site(pattern: &str) -> Option<String> {
    let (_, host, _, _) = split(pattern)?;
    valid_site(host).then(|| host.to_ascii_lowercase())
}

/// `*`, `*.example.org`, `example.org` or an address literal.
pub fn valid_site(site: &str) -> bool {
    let rest = site.strip_prefix("*.").unwrap_or(site);
    site == "*"
        || (!rest.is_empty()
            && rest.len() <= 253
            && !rest.contains('*')
            && Url::parse(&format!("http://{rest}/"))
                .is_ok_and(|u| u.host_str() == Some(rest.to_ascii_lowercase().as_str())))
}

/// This computer or the home network, as far as the address itself tells.
fn is_local(host: &Host<&str>) -> bool {
    let v4 = |ip: &Ipv4Addr| {
        ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_broadcast()
            // 100.64.0.0/10: carriers and Tailscale.
            || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
    };
    let v6 = |ip: &Ipv6Addr| {
        ip.is_loopback()
            || ip.is_unspecified()
            || ip.is_unique_local()
            || ip.is_unicast_link_local()
            || ip.to_ipv4().is_some_and(|ip| v4(&ip))
    };
    match host {
        Host::Ipv4(ip) => v4(ip),
        Host::Ipv6(ip) => v6(ip),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            !name.contains('.')
                || [".localhost", ".local", ".lan", ".internal", ".home.arpa"]
                    .iter()
                    .any(|end| name.ends_with(end))
        }
    }
}

/// Whether a plugin with these approved sites may send a request to `url`.
/// Wildcards never open this computer or the home network: those need their exact name.
pub fn allowed(sites: &[String], url: &Url) -> bool {
    let (Some(host), Some(name)) = (url.host(), url.host_str()) else {
        return false;
    };
    let local = is_local(&host);
    matches!(url.scheme(), "http" | "https")
        && sites.iter().any(|site| {
            if local {
                site.eq_ignore_ascii_case(name)
            } else {
                host_matches(site, name)
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_cover_what_gopeed_plugins_expect() {
        for (pattern, address) in [
            ("*://*/*", "https://www.example.com/"),
            ("https://*/*", "https://www.example.com"),
            ("*://www.example.com", "https://www.example.com/"),
            ("https://*.example.com/*", "https://example.com/a"),
            ("https://*.example.com/*", "https://a.b.example.com/a"),
            (
                "https://www.example.com/*/b/*",
                "https://www.example.com/a/b",
            ),
            (
                "https://www.example.com/*/b/*",
                "https://www.example.com/a/b/c",
            ),
            (
                "https://*.example.com/foo*bar",
                "https://x.example.com/foo/1/bar",
            ),
            ("*://Example.org/*", "https://EXAMPLE.org/f"),
            ("*://example.org/*", "https://example.org:8443/f"),
            ("http://localhost:*/*", "http://localhost:81/f"),
            ("https://example.org:443/*", "https://example.org/f"),
            ("http://[::1]/*", "http://[::1]:8080/f"),
            ("http://[::1]:8080/*", "http://[::1]:8080/f"),
            // Written like this by plugins whose links carry everything in the query.
            (
                "*://www.youtube.com/watch/*",
                "https://www.youtube.com/watch?v=x",
            ),
            (
                "*://www.youtube.com/playlist*",
                "https://www.youtube.com/playlist?list=x",
            ),
        ] {
            assert!(matches(pattern, address), "{pattern} {address}");
        }
        for (pattern, address) in [
            ("https://*.example.com/*", "https://notexample.com/"),
            ("https://*.example.com/*", "https://example.com.evil.org/"),
            ("https://example.org/*.zip", "https://example.org/aXzip"),
            ("https://example.org/", "http://example.org/"),
            ("example.org/*", "https://example.org/a"),
            ("http://localhost:8080/*", "http://localhost/f"),
            ("http://[::1]:8080/*", "http://[::2]:8080/f"),
            ("*://*/*", "not a link"),
            ("", "https://example.org/"),
        ] {
            assert!(!matches(pattern, address), "{pattern} {address}");
        }
    }

    #[test]
    fn a_plugin_reaches_only_approved_sites() {
        let sites = ["*.example.com".to_string(), "api.example.org".into()];
        let ok = |sites: &[String], url: &str| allowed(sites, &Url::parse(url).unwrap());
        assert!(ok(&sites, "https://example.com/x"));
        assert!(ok(&sites, "https://a.example.com/x"));
        assert!(ok(&sites, "http://api.example.org:81/x"));
        for url in [
            "https://example.org/",
            "https://x.api.example.org/",
            "https://example.com.evil.net/",
            "https://user@evil.net/example.com",
            "ftp://example.com/",
            "file:///C:/x",
        ] {
            assert!(!ok(&sites, url), "{url}");
        }
    }

    #[test]
    fn a_wildcard_does_not_open_the_home_network() {
        let all = ["*".to_string()];
        let ok = |sites: &[String], url: &str| allowed(sites, &Url::parse(url).unwrap());
        assert!(ok(&all, "https://example.com/"));
        for url in [
            "http://127.0.0.1:10007/",
            // Other spellings of 127.0.0.1.
            "http://2130706433/",
            "http://0x7f.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://192.168.1.1/",
            "http://100.85.36.5/",
            "http://169.254.169.254/",
            "http://localhost/",
            "http://localhost./",
            "http://router/",
            "http://nas.local/",
        ] {
            assert!(!ok(&all, url), "{url}");
        }
        assert!(ok(&["127.0.0.1".into()], "http://127.0.0.1:81/"));
    }

    #[test]
    fn sites_come_from_patterns() {
        assert_eq!(
            site("*://*.Example.com/a/*").as_deref(),
            Some("*.example.com")
        );
        assert_eq!(site("*://*/*").as_deref(), Some("*"));
        assert_eq!(site("http://[::1]:80/").as_deref(), Some("[::1]"));
        for bad in ["model:x", "*://a.*.com/*", "*://a b/*", "://x/"] {
            assert_eq!(site(bad), None, "{bad}");
        }
    }
}
