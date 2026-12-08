//! "What IP do I type on the client?": the host's LAN addresses, ranked so
//! the one most likely to work comes first, and ready-to-copy commands.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use crate::config::DEFAULT_PORT;

/// One local address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalAddr {
    /// Address.
    pub ip: IpAddr,
    /// Interface name (`eth0`, `Wi-Fi`, `en0`...).
    pub iface: String,
}

/// IPv4 of the interface that carries the default route, without sending
/// anything: a UDP `connect` only selects the route.
pub fn primary_ipv4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    // TEST-NET-1 (RFC 5737): never routed on the Internet, nothing is sent.
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

fn is_private(ip: &Ipv4Addr) -> bool {
    ip.is_private() || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64) // CGNAT/Tailscale
}

/// Rank candidate addresses: drop loopback/link-local/IPv6, put the default
/// route first, then private LAN ranges, then the rest. Stable otherwise.
pub fn rank(mut all: Vec<LocalAddr>, primary: Option<Ipv4Addr>) -> Vec<LocalAddr> {
    all.retain(|a| match a.ip {
        IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified(),
        IpAddr::V6(_) => false,
    });
    let key = |a: &LocalAddr| match a.ip {
        IpAddr::V4(v4) if Some(v4) == primary => 0,
        IpAddr::V4(v4) if v4.octets()[0] == 192 && v4.octets()[1] == 168 => 1,
        IpAddr::V4(v4) if is_private(&v4) => 2,
        _ => 3,
    };
    all.sort_by_key(key);
    all.dedup_by(|a, b| a.ip == b.ip);
    all
}

/// Addresses a client can use to reach a host listening on `listen`.
pub fn host_addresses(listen: SocketAddr) -> Vec<LocalAddr> {
    if !listen.ip().is_unspecified() {
        return vec![LocalAddr {
            ip: listen.ip(),
            iface: String::new(),
        }];
    }
    let all = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback() && i.is_oper_up())
        .map(|i| LocalAddr {
            ip: i.ip(),
            iface: i.name,
        })
        .collect();
    rank(all, primary_ipv4())
}

/// `ip` or `ip:port` (port omitted when it is the default).
pub fn endpoint(ip: IpAddr, port: u16) -> String {
    match (ip, port) {
        (_, DEFAULT_PORT) => ip.to_string(),
        (IpAddr::V6(_), p) => format!("[{ip}]:{p}"),
        (_, p) => format!("{ip}:{p}"),
    }
}

/// Human block printed by the host at startup.
pub fn host_banner(
    name: &str,
    listen: SocketAddr,
    addrs: &[LocalAddr],
    mdns: bool,
    pair: Option<&str>,
) -> String {
    use std::fmt::Write;
    let port = listen.port();
    let mut s = String::new();
    let _ = writeln!(s);
    let _ = writeln!(s, "  ══ InputLink host \"{name}\" ══");
    match addrs.first() {
        None => {
            let _ = writeln!(
                s,
                "  IP de este equipo: no se detectó ninguna IPv4 de red local (¿cable/Wi-Fi conectado?)"
            );
        }
        Some(first) => {
            for (i, a) in addrs.iter().enumerate() {
                let label = if i == 0 {
                    "  IP de este equipo:"
                } else {
                    "                    "
                };
                let iface = if a.iface.is_empty() {
                    String::new()
                } else {
                    format!("  ({})", a.iface)
                };
                let star = if i == 0 && addrs.len() > 1 {
                    "  ← probá esta primero"
                } else {
                    ""
                };
                let _ = writeln!(s, "{label} {}{iface}{star}", a.ip);
            }
            let _ = writeln!(s, "  Puerto:            UDP {port}");
            let _ = writeln!(s);
            let ep = endpoint(first.ip, port);
            if let Some(code) = pair {
                let _ = writeln!(s, "  1) Emparejar, en el cliente (una sola vez):");
                let _ = writeln!(s, "       inputlink pair {ep} {code}");
                let _ = writeln!(s, "  2) Conectar:");
            } else {
                let _ = writeln!(s, "  En el cliente:");
            }
            let _ = writeln!(s, "       inputlink client -H {ep}");
            if mdns {
                let _ = writeln!(s, "       (o sin IP: inputlink client -H mdns:{name})");
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(ip: &str, iface: &str) -> LocalAddr {
        LocalAddr {
            ip: ip.parse().unwrap(),
            iface: iface.into(),
        }
    }

    #[test]
    fn ranking_prefers_default_route_then_lan() {
        let got = rank(
            vec![
                a("172.17.0.1", "docker0"),
                a("127.0.0.1", "lo"),
                a("169.254.3.4", "eth1"),
                a("fe80::1", "eth0"),
                a("10.8.0.3", "wg0"),
                a("192.168.1.50", "eth0"),
                a("192.168.1.50", "eth0"),
                a("100.101.1.2", "tailscale0"),
            ],
            Some("10.8.0.3".parse().unwrap()),
        );
        let ips: Vec<String> = got.iter().map(|x| x.ip.to_string()).collect();
        assert_eq!(
            ips,
            ["10.8.0.3", "192.168.1.50", "172.17.0.1", "100.101.1.2"]
        );
        let got = rank(vec![a("10.0.0.2", "x"), a("192.168.0.9", "y")], None);
        assert_eq!(got[0].ip.to_string(), "192.168.0.9");
    }

    #[test]
    fn endpoint_omits_default_port() {
        let ip: IpAddr = "192.168.1.50".parse().unwrap();
        assert_eq!(endpoint(ip, DEFAULT_PORT), "192.168.1.50");
        assert_eq!(endpoint(ip, 9000), "192.168.1.50:9000");
        assert_eq!(endpoint("::1".parse().unwrap(), 9000), "[::1]:9000");
    }

    #[test]
    fn banner_has_copyable_commands() {
        let listen: SocketAddr = "0.0.0.0:24850".parse().unwrap();
        let addrs = [a("192.168.1.50", "eth0"), a("10.8.0.3", "wg0")];
        let b = host_banner("pc", listen, &addrs, true, Some("AAAAA-BBBBB"));
        assert!(
            b.contains("IP de este equipo: 192.168.1.50  (eth0)  ← probá esta primero"),
            "{b}"
        );
        assert!(b.contains("inputlink pair 192.168.1.50 AAAAA-BBBBB"), "{b}");
        assert!(b.contains("inputlink client -H 192.168.1.50\n"), "{b}");
        assert!(b.contains("mdns:pc"), "{b}");
        let b = host_banner(
            "pc",
            "0.0.0.0:9000".parse().unwrap(),
            &addrs[..1],
            false,
            None,
        );
        assert!(b.contains("inputlink client -H 192.168.1.50:9000"), "{b}");
        assert!(!b.contains("pair"), "{b}");
        assert!(!b.contains("probá"), "{b}");
        let b = host_banner("pc", listen, &[], false, None);
        assert!(b.contains("no se detectó"), "{b}");
    }

    #[test]
    fn specific_listen_address_is_used_as_is() {
        let got = host_addresses("192.168.7.7:24850".parse().unwrap());
        assert_eq!(got, vec![a("192.168.7.7", "")]);
    }
}
