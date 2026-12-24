//! Keeps playlists from the internet away from this computer and the home network.

use sluice_core::local::{is_local_ip, is_local_name};
use sluice_core::{Error, ErrorKind, Result};
use url::{Host, Url};

/// An error when `to`, which something at `from` names, is an address of this computer or
/// the home network and `from` is not. A server there could take the request for a command.
pub(crate) fn check(from: &Url, to: &Url) -> Result<()> {
    if is_local_address(to) && !is_local_address(from) && !has_home_name(from) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法下载：网上的播放列表指向了本机或局域网里的地址",
        ));
    }
    Ok(())
}

/// Only addresses written out: names are not looked up, and with some proxies every name
/// leads to a private address.
fn is_local_address(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => is_local_ip(ip.into()),
        Some(Host::Ipv6(ip)) => is_local_ip(ip.into()),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}

/// Names that only exist at home, such as `nas` or `nas.lan`.
fn has_home_name(url: &Url) -> bool {
    matches!(url.host(), Some(Host::Domain(name)) if is_local_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_home_leads_home() {
        let allowed = |from: &str, to: &str| {
            let url = |host: &str| Url::parse(&format!("http://{host}/x")).expect("url");
            check(&url(from), &url(to)).is_ok()
        };
        let home = [
            "127.0.0.1",
            "2130706433",
            "0x7f.1",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.83.1.1",
            "localhost",
            "a.localhost.",
            "[::1]",
            "[fe80::1]",
            "[fd00::1]",
            "[::ffff:192.168.1.1]",
        ];
        for to in home {
            assert!(!allowed("video.example.com", to), "{to}");
            assert!(!allowed("93.184.216.34", to), "{to}");
            for from in ["127.0.0.1:81", "192.168.1.9", "nas", "nas.lan", "localhost"] {
                assert!(allowed(from, to), "{from} {to}");
            }
        }
        for to in [
            "cdn.example.com",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "198.18.0.7",
            "[2606::1]",
        ] {
            assert!(allowed("video.example.com", to), "{to}");
            assert!(allowed("127.0.0.1", to), "{to}");
        }
    }
}
