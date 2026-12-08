//! LAN discovery with mDNS/DNS-SD (`_inputlink._udp.local.`), via `mdns-sd`
//! (its own thread; never on the input hot path).
//!
//! The host announces its name, UDP port and its Noise public key (TXT `pk`).
//! The key is **not trusted** from mDNS: it only lets a client recognise a
//! host it already paired with after its IP changed (DHCP); the handshake
//! still proves the key.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use inputlink_net::noise::{PubKey, from_hex, to_hex};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

/// DNS-SD service type.
pub const SERVICE: &str = "_inputlink._udp.local.";

/// Error type.
pub type MdnsError = Box<dyn std::error::Error + Send + Sync>;

/// Active announcement; withdrawn on drop.
pub struct Announcer {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Drop for Announcer {
    fn drop(&mut self) {
        if let Ok(rx) = self.daemon.unregister(&self.fullname) {
            let _ = rx.recv_timeout(Duration::from_millis(500));
        }
        let _ = self.daemon.shutdown();
    }
}

fn host_label(name: &str) -> String {
    let l: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("{}.local.", l.trim_matches('-').to_ascii_lowercase())
}

/// Announce this host on the LAN.
pub fn announce(name: &str, port: u16, key: &PubKey) -> Result<Announcer, MdnsError> {
    let daemon = ServiceDaemon::new()?;
    let props = [("v", "1".to_owned()), ("pk", to_hex(key))];
    let info = ServiceInfo::new(SERVICE, name, &host_label(name), "", port, &props[..])?
        .enable_addr_auto();
    let fullname = info.get_fullname().to_owned();
    daemon.register(info)?;
    Ok(Announcer { daemon, fullname })
}

/// A discovered host.
#[derive(Clone, Debug)]
pub struct Found {
    /// Instance name.
    pub name: String,
    /// First IPv4 address + port.
    pub addr: SocketAddr,
    /// Announced public key (unverified).
    pub key: Option<PubKey>,
}

/// Browse for `timeout`, calling `stop_when` on each result (return true to stop).
pub fn browse(
    timeout: Duration,
    mut stop_when: impl FnMut(&Found) -> bool,
) -> Result<Vec<Found>, MdnsError> {
    let daemon = ServiceDaemon::new()?;
    let rx = daemon.browse(SERVICE)?;
    let deadline = Instant::now() + timeout;
    let mut out: Vec<Found> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(ev) = rx.recv_timeout(left) else { break };
        if let ServiceEvent::ServiceResolved(s) = ev {
            let Some(ip) = s.get_addresses_v4().into_iter().min() else {
                continue;
            };
            let f = Found {
                name: mdns_sd::instance_name_unescaped(&s.fullname)
                    .trim_end_matches(SERVICE)
                    .trim_end_matches('.')
                    .to_owned(),
                addr: SocketAddr::new(IpAddr::V4(ip), s.get_port()),
                key: s.get_property_val_str("pk").and_then(from_hex::<32>),
            };
            if out.iter().any(|o| o.name == f.name) {
                continue;
            }
            let stop = stop_when(&f);
            out.push(f);
            if stop {
                break;
            }
        }
    }
    let _ = daemon.stop_browse(SERVICE);
    let _ = daemon.shutdown();
    Ok(out)
}

/// Resolve `name` (case-insensitive) within `timeout`.
pub fn resolve(name: &str, timeout: Duration) -> Result<Found, MdnsError> {
    let found = browse(timeout, |f| f.name.eq_ignore_ascii_case(name))?;
    found
        .into_iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            format!(
                "mDNS: no encontré el host {name:?} en {} s (¿está con mdns = true? ¿firewall bloquea UDP 5353?)",
                timeout.as_secs()
            )
            .into()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_dns_safe() {
        assert_eq!(host_label("Gaming PC #2"), "gaming-pc--2.local.");
        assert_eq!(host_label("notebook"), "notebook.local.");
    }

    /// Real multicast on this machine; ignored where multicast is blocked.
    #[test]
    #[ignore = "necesita multicast en la interfaz local"]
    fn announce_and_resolve() {
        let key = [9u8; 32];
        let _a = announce("inputlink-test-host", 24850, &key).unwrap();
        let f = resolve("inputlink-test-host", Duration::from_secs(5)).unwrap();
        assert_eq!(f.addr.port(), 24850);
        assert_eq!(f.key, Some(key));
    }
}
