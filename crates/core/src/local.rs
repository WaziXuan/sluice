//! Which addresses belong to this computer or to the home network.

use std::net::{IpAddr, Ipv4Addr};

fn is_local_v4(ip: Ipv4Addr) -> bool {
    // 198.18.0.0/15 is left out on purpose: proxies such as Clash answer every name
    // with an address from there.
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        // 100.64.0.0/10: carriers and Tailscale.
        || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
}

pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_local_v4(ip),
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.to_ipv4().is_some_and(is_local_v4)
        }
    }
}

/// Names that only mean something on this computer or in the home network.
pub fn is_local_name(name: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    !name.contains('.')
        || [".localhost", ".local", ".lan", ".internal", ".home.arpa"]
            .iter()
            .any(|end| name.ends_with(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_of_a_local_proxy_program_are_not_local() {
        for ip in ["198.18.0.1", "198.19.255.254", "93.184.216.34", "2606::1"] {
            assert!(!is_local_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "::1",
            "::ffff:192.168.1.1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(is_local_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
