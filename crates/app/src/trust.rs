//! Key material on disk (`security.state_dir`, by default next to the config):
//!
//! | file                 | side   | content                                   |
//! |----------------------|--------|-------------------------------------------|
//! | `identity`           | both   | `private_hex public_hex` (X25519)         |
//! | `pairing-code`       | host   | the 128-bit code, base32                  |
//! | `authorized_clients` | host   | `public_hex name` per line                |
//! | `known_hosts`        | client | `ip:port psk_hex host_public_hex` per line |
//!
//! Files are created `0600` on Unix. On Windows/macOS the directory lives in
//! the user's profile (`%APPDATA%`, `~/Library/Application Support`), which is
//! already private to the user.

use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use inputlink_net::noise::{HostKey, PubKey, from_hex, to_hex};
use inputlink_net::{Identity, PairingCode};

use crate::config::Config;

/// Error with a user-facing message.
pub type TrustError = Box<dyn std::error::Error + Send + Sync>;

/// Resolve the state directory.
pub fn state_dir(cfg: &Config, config_path: &Path) -> PathBuf {
    cfg.security.state_dir.clone().unwrap_or_else(|| {
        config_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(crate::config::default_dir)
    })
}

fn write_private(path: &Path, content: &str) -> Result<(), TrustError> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_opt(path: &Path) -> Result<Option<String>, TrustError> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

/// Load this machine's static key, creating it on first use.
pub fn identity(dir: &Path) -> Result<Identity, TrustError> {
    let p = dir.join("identity");
    if let Some(s) = read_opt(&p)? {
        return Identity::from_text(&s).ok_or_else(|| format!("{}: corrupto", p.display()).into());
    }
    let id = Identity::generate()?;
    write_private(&p, &id.to_text())?;
    Ok(id)
}

/// Host pairing code; `create` makes one if missing, `rotate` replaces it.
pub fn pairing_code(dir: &Path, create: bool, rotate: bool) -> Result<PairingCode, TrustError> {
    let p = dir.join("pairing-code");
    if !rotate && let Some(s) = read_opt(&p)? {
        return PairingCode::parse(&s).ok_or_else(|| format!("{}: corrupto", p.display()).into());
    }
    if !create && !rotate {
        return Err(
            "este host todavía no tiene código de emparejamiento: ejecutá `inputlink host --pair`"
                .into(),
        );
    }
    let c = PairingCode::generate()?;
    write_private(&p, &format!("{c}\n"))?;
    Ok(c)
}

/// Host: authorized client keys.
pub fn authorized_clients(dir: &Path) -> Result<HashMap<PubKey, String>, TrustError> {
    let mut out = HashMap::new();
    if let Some(s) = read_opt(&dir.join("authorized_clients"))? {
        for line in s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let (k, name) = line.split_once(' ').unwrap_or((line, ""));
            if let Some(k) = from_hex::<32>(k) {
                out.insert(k, name.trim().to_owned());
            }
        }
    }
    Ok(out)
}

/// Host: persist a newly paired client.
pub fn add_authorized_client(dir: &Path, key: &PubKey, name: &str) -> Result<(), TrustError> {
    let mut all = authorized_clients(dir)?;
    all.insert(*key, name.replace(['\n', '\r'], " "));
    let mut s = String::from("# clave_pública nombre — borrá una línea para revocar\n");
    let mut v: Vec<_> = all.into_iter().collect();
    v.sort_by(|a, b| a.1.cmp(&b.1));
    for (k, n) in v {
        s.push_str(&format!("{} {n}\n", to_hex(&k)));
    }
    write_private(&dir.join("authorized_clients"), &s)
}

/// Client: paired hosts.
pub fn known_hosts(dir: &Path) -> Result<HashMap<SocketAddr, HostKey>, TrustError> {
    let mut out = HashMap::new();
    if let Some(s) = read_opt(&dir.join("known_hosts"))? {
        for line in s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let mut it = line.split_whitespace();
            let (Some(a), Some(psk)) = (it.next(), it.next()) else {
                continue;
            };
            let (Ok(addr), Some(psk)) = (a.parse::<SocketAddr>(), from_hex::<32>(psk)) else {
                continue;
            };
            let pinned = it.next().and_then(from_hex::<32>);
            out.insert(addr, HostKey { psk, pinned });
        }
    }
    Ok(out)
}

/// Client: add or update a paired host.
pub fn save_known_host(dir: &Path, addr: SocketAddr, key: &HostKey) -> Result<(), TrustError> {
    let mut all = known_hosts(dir)?;
    all.insert(addr, key.clone());
    let mut v: Vec<_> = all.into_iter().collect();
    v.sort_by_key(|(a, _)| *a);
    let mut s =
        String::from("# ip:puerto psk clave_del_host — borrá una línea para olvidar el host\n");
    for (a, k) in v {
        let pin = k.pinned.map_or_else(|| "-".to_owned(), |p| to_hex(&p));
        s.push_str(&format!("{a} {} {pin}\n", to_hex(&k.psk)));
    }
    write_private(&dir.join("known_hosts"), &s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "inputlink-trust-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn identity_and_code_persist() {
        let d = tmp();
        let a = identity(&d).unwrap();
        assert_eq!(identity(&d).unwrap().public, a.public);
        assert!(pairing_code(&d, false, false).is_err());
        let c = pairing_code(&d, true, false).unwrap();
        assert_eq!(pairing_code(&d, false, false).unwrap(), c);
        assert_ne!(pairing_code(&d, false, true).unwrap(), c, "rotated");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(d.join("identity"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn clients_and_hosts_roundtrip() {
        let d = tmp();
        let k = [7u8; 32];
        add_authorized_client(&d, &k, "lap\ntop").unwrap();
        assert_eq!(authorized_clients(&d).unwrap().get(&k).unwrap(), "lap top");
        let addr: SocketAddr = "192.168.1.5:24850".parse().unwrap();
        let hk = HostKey {
            psk: [1; 32],
            pinned: None,
        };
        save_known_host(&d, addr, &hk).unwrap();
        let back = known_hosts(&d).unwrap();
        assert_eq!(back[&addr].psk, [1; 32]);
        assert_eq!(back[&addr].pinned, None);
        save_known_host(
            &d,
            addr,
            &HostKey {
                pinned: Some(k),
                ..hk
            },
        )
        .unwrap();
        assert_eq!(known_hosts(&d).unwrap()[&addr].pinned, Some(k));
        let _ = std::fs::remove_dir_all(&d);
    }
}
