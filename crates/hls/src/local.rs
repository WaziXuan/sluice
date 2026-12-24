//! Keeps playlists from the internet away from this computer and the home network.

use std::net::{Ipv4Addr, Ipv6Addr};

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
        Some(Host::Ipv4(ip)) => is_local_v4(ip),
        Some(Host::Ipv6(ip)) => is_local_v6(ip),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    let [first, second, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || first == 0
        || ip.is_broadcast()
        // 100.64.0.0/10: carriers and Tailscale.
        || (first == 100 && second & 0xc0 == 64)
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        || ip.to_ipv4_mapped().is_some_and(is_local_v4)
}

/// Names that only exist at home, such as `nas` or `nas.lan`.
fn has_home_name(url: &Url) -> bool {
    let Some(Host::Domain(name)) = url.host() else {
        return false;
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    let endings = [".local", ".lan", ".internal", ".home.arpa"];
    !name.contains('.') || endings.iter().any(|end| name.ends_with(end))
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
