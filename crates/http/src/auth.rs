//! Basic and Digest sign-in (RFC 7617, RFC 7616) for links such as
//! `https://name:password@host/file`. The password is only sent after the server
//! asked for it, and only to that server.

use std::fmt::Write as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use md5::{Digest as _, Md5};
use reqwest::header::{HeaderMap, HeaderValue, WWW_AUTHENTICATE};
use sha2::Sha256;
use url::Url;

#[derive(Clone)]
pub(crate) struct Login {
    pub(crate) user: String,
    pub(crate) password: String,
}

impl Login {
    /// Splits the sign-in off a link.
    pub(crate) fn take_from(mut url: Url) -> (Url, Option<Self>) {
        if url.username().is_empty() && url.password().is_none() {
            return (url, None);
        }
        let login = Self::of(&url);
        let _ = url.set_username("");
        let _ = url.set_password(None);
        (url, Some(login))
    }

    pub(crate) fn of(url: &Url) -> Self {
        let decode = |text: &str| {
            percent_encoding::percent_decode_str(text)
                .decode_utf8_lossy()
                .into_owned()
        };
        Self {
            user: decode(url.username()),
            password: decode(url.password().unwrap_or("")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hash {
    Md5,
    Sha256,
}

impl Hash {
    fn hex(self, text: &str) -> String {
        let mut out = String::new();
        let bytes: Vec<u8> = match self {
            Self::Md5 => Md5::digest(text.as_bytes()).to_vec(),
            Self::Sha256 => Sha256::digest(text.as_bytes()).to_vec(),
        };
        for byte in bytes {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }
}

/// What the server asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Challenge {
    Basic,
    Digest(Box<Digest>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Digest {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    hash: Hash,
    session: bool,
    qop_auth: bool,
    used: u32,
}

impl Challenge {
    /// The strongest supported scheme among all `WWW-Authenticate` headers.
    pub(crate) fn best(headers: &HeaderMap) -> Option<Self> {
        headers
            .get_all(WWW_AUTHENTICATE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(split_challenges)
            .filter_map(Self::parse)
            .max_by_key(|challenge| match challenge {
                Self::Basic => 0,
                Self::Digest(d) if d.hash == Hash::Md5 => 1,
                Self::Digest(_) => 2,
            })
    }

    fn parse(text: &str) -> Option<Self> {
        let (scheme, rest) = text.split_once(' ').unwrap_or((text, ""));
        if scheme.eq_ignore_ascii_case("basic") {
            return Some(Self::Basic);
        }
        if !scheme.eq_ignore_ascii_case("digest") {
            return None;
        }
        let params = parameters(rest);
        let get = |name: &str| {
            params
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
        };
        let algorithm = get("algorithm").unwrap_or_else(|| "MD5".into());
        let (hash, session) = match algorithm.to_ascii_uppercase().as_str() {
            "MD5" => (Hash::Md5, false),
            "MD5-SESS" => (Hash::Md5, true),
            "SHA-256" => (Hash::Sha256, false),
            "SHA-256-SESS" => (Hash::Sha256, true),
            _ => return None,
        };
        let qop = get("qop");
        let qop_auth = qop.as_deref().is_some_and(|qop| {
            qop.split(',')
                .any(|one| one.trim().eq_ignore_ascii_case("auth"))
        });
        // `auth-int` alone would need a hash of the body.
        if qop.is_some() && !qop_auth {
            return None;
        }
        Some(Self::Digest(Box::new(Digest {
            realm: get("realm")?,
            nonce: get("nonce")?,
            opaque: get("opaque"),
            hash,
            session,
            qop_auth,
            used: 0,
        })))
    }

    /// The `Authorization` value for one request.
    pub(crate) fn answer(&mut self, login: &Login, method: &str, url: &Url) -> Option<HeaderValue> {
        let text = match self {
            Self::Basic => format!(
                "Basic {}",
                STANDARD.encode(format!("{}:{}", login.user, login.password))
            ),
            Self::Digest(digest) => {
                digest.used += 1;
                let client_nonce = client_nonce();
                digest.header(login, method, &request_target(url), &client_nonce)
            }
        };
        let mut value = HeaderValue::from_bytes(text.as_bytes()).ok()?;
        value.set_sensitive(true);
        Some(value)
    }
}

impl Digest {
    fn header(&self, login: &Login, method: &str, uri: &str, client_nonce: &str) -> String {
        let hash = self.hash;
        let mut secret = hash.hex(&format!("{}:{}:{}", login.user, self.realm, login.password));
        if self.session {
            secret = hash.hex(&format!("{secret}:{}:{client_nonce}", self.nonce));
        }
        let request = hash.hex(&format!("{method}:{uri}"));
        let count = format!("{:08x}", self.used);
        let response = if self.qop_auth {
            hash.hex(&format!(
                "{secret}:{}:{count}:{client_nonce}:auth:{request}",
                self.nonce
            ))
        } else {
            hash.hex(&format!("{secret}:{}:{request}", self.nonce))
        };
        let algorithm = match (hash, self.session) {
            (Hash::Md5, false) => "MD5",
            (Hash::Md5, true) => "MD5-sess",
            (Hash::Sha256, false) => "SHA-256",
            (Hash::Sha256, true) => "SHA-256-sess",
        };
        let mut out = format!(
            "Digest username={}, realm={}, nonce={}, uri={}, algorithm={algorithm}, response=\"{response}\"",
            quoted(&login.user),
            quoted(&self.realm),
            quoted(&self.nonce),
            quoted(uri),
        );
        if self.qop_auth {
            let _ = write!(out, ", qop=auth, nc={count}, cnonce=\"{client_nonce}\"");
        } else if self.session {
            let _ = write!(out, ", cnonce=\"{client_nonce}\"");
        }
        if let Some(opaque) = &self.opaque {
            let _ = write!(out, ", opaque={}", quoted(opaque));
        }
        out
    }
}

fn request_target(url: &Url) -> String {
    match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    }
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Only has to differ between requests, not to be secret.
fn client_nonce() -> String {
    use std::hash::{BuildHasher, Hasher};
    let random = || {
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    format!("{:016x}", random())
}

/// Splits one header into its challenges: `Basic realm="a", Digest realm="b", nonce="c"`.
/// A new challenge starts at a `word word=` outside quotes.
fn split_challenges(text: &str) -> Vec<&str> {
    let mut starts = vec![0];
    for (at, _) in comma_positions(text) {
        let rest = &text[at + 1..];
        let item = rest.trim_start();
        let word = item.split([' ', '=', ',']).next().unwrap_or("");
        let after = &item[word.len()..];
        if !word.is_empty() && (after.starts_with(' ') && !after.trim_start().starts_with('=')) {
            starts.push(at + 1);
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts.get(i + 1).map_or(text.len(), |next| next - 1);
            text[start..end].trim()
        })
        .filter(|part| !part.is_empty())
        .collect()
}

fn comma_positions(text: &str) -> Vec<(usize, char)> {
    let mut quoted = false;
    let mut escaped = false;
    text.char_indices()
        .filter(|&(_, c)| {
            if escaped {
                escaped = false;
                return false;
            }
            match c {
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                ',' if !quoted => return true,
                _ => {}
            }
            false
        })
        .collect()
}

fn parameters(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut ends: Vec<usize> = comma_positions(text).iter().map(|(at, _)| *at).collect();
    ends.push(text.len());
    for end in ends {
        let item = &text[start..end];
        start = (end + 1).min(text.len());
        let Some((key, value)) = item.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            Some(inner) => unescape(inner),
            None => value.to_string(),
        };
        out.push((key.trim().to_string(), value));
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&str]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for value in values {
            map.append(WWW_AUTHENTICATE, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    /// The worked example of RFC 7616, section 3.9.1.
    #[test]
    fn digest_matches_the_rfc_example() {
        let login = Login {
            user: "Mufasa".into(),
            password: "Circle of Life".into(),
        };
        for (algorithm, want) in [
            ("MD5", "8ca523f5e9506fed4657c9700eebdbec"),
            (
                "SHA-256",
                "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1",
            ),
        ] {
            let text = format!(
                "Digest realm=\"http-auth@example.org\", qop=\"auth, auth-int\", algorithm={algorithm}, \
                 nonce=\"7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v\", \
                 opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\""
            );
            let Some(Challenge::Digest(mut digest)) = Challenge::best(&headers(&[&text])) else {
                panic!("not parsed: {text}");
            };
            digest.used = 1;
            let header = digest.header(
                &login,
                "GET",
                "/dir/index.html",
                "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
            );
            assert!(header.contains(want), "{header}");
            assert!(header.contains("nc=00000001"), "{header}");
        }
    }

    #[test]
    fn picks_the_strongest_scheme() {
        let one = headers(&["Basic realm=\"a, b\", Digest realm=\"c\", nonce=\"n\", qop=\"auth\""]);
        assert!(matches!(Challenge::best(&one), Some(Challenge::Digest(_))));
        let two = headers(&["NTLM", "Basic realm=\"x\""]);
        assert_eq!(Challenge::best(&two), Some(Challenge::Basic));
        assert_eq!(Challenge::best(&headers(&["NTLM", "Negotiate"])), None);
        assert_eq!(
            Challenge::best(&headers(&[
                "Digest realm=\"c\", nonce=\"n\", qop=\"auth-int\""
            ])),
            None
        );
    }

    #[test]
    fn the_sign_in_leaves_the_link() {
        let url = Url::parse("https://me%40x:p%3Aw@a.test/f?q=1").unwrap();
        let (url, login) = Login::take_from(url);
        let login = login.unwrap();
        assert_eq!(url.as_str(), "https://a.test/f?q=1");
        assert_eq!(
            (login.user.as_str(), login.password.as_str()),
            ("me@x", "p:w")
        );
    }
}
