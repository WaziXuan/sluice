//! Which request headers may follow a download to another host.

/// Headers that say nothing about who is asking.
const HARMLESS: [&str; 22] = [
    "accept",
    "accept-charset",
    "accept-encoding",
    "accept-language",
    "cache-control",
    "content-type",
    "dnt",
    "origin",
    "pragma",
    "priority",
    "range",
    "referer",
    "sec-ch-ua",
    "sec-ch-ua-mobile",
    "sec-ch-ua-platform",
    "sec-fetch-dest",
    "sec-fetch-mode",
    "sec-fetch-site",
    "sec-fetch-user",
    "upgrade-insecure-requests",
    "user-agent",
    "x-requested-with",
];

/// Whether a request header may also go to another host than the one it was made for,
/// after a redirect or for a part of a playlist. Everything unknown stays at home: a
/// site can put its sign-in into any `X-...` header.
pub fn travels(name: &str) -> bool {
    let name = name.trim();
    HARMLESS.iter().any(|one| one.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_harmless_headers_travel() {
        for name in [
            "User-Agent",
            "referer",
            "Accept",
            "ACCEPT-LANGUAGE",
            "Origin",
            "X-Requested-With",
            "Content-Type",
            " Range ",
        ] {
            assert!(travels(name), "{name}");
        }
        for name in [
            "Cookie",
            "cookie2",
            "Authorization",
            "Proxy-Authorization",
            "X-Token",
            "X-Requested-With-Token",
            "Accept-Token",
            "Api-Key",
            "",
        ] {
            assert!(!travels(name), "{name}");
        }
    }
}
