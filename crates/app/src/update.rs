//! Updates from GitHub Releases.
//!
//! [`check`] asks the GitHub API for the latest release and, when it is newer
//! than this build, picks the installer that matches how InputLink was
//! installed here ([`Kind`]). [`download`] fetches it, verifies it against the
//! release's `SHA256SUMS.txt` and [`launch`] starts the installer. The GUI
//! shows this as a pop-up; `inputlink actualizar` does the same from a
//! terminal. Everything here blocks: call it off the UI thread.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// `owner/name` of the repository that publishes the releases.
pub const REPO: &str = "devMathiuX/InputLink";

/// Version of this build.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// Release page, for "see what's new" and manual downloads.
pub fn releases_page() -> String {
    format!("https://github.com/{REPO}/releases/latest")
}

/// Installer format that fits this installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Windows Installer package (`.msi`).
    Msi,
    /// macOS Installer package (`.pkg`).
    Pkg,
    /// Debian/Ubuntu package (`.deb`).
    Deb,
    /// Fedora/openSUSE package (`.rpm`).
    Rpm,
}

impl Kind {
    /// File name suffix of this kind's release asset.
    fn suffix(self) -> &'static str {
        match self {
            Kind::Msi => "-windows-x86_64.msi",
            Kind::Pkg => "-macos-universal.pkg",
            Kind::Deb => match std::env::consts::ARCH {
                "aarch64" => "_arm64.deb",
                _ => "_amd64.deb",
            },
            Kind::Rpm => match std::env::consts::ARCH {
                "aarch64" => ".aarch64.rpm",
                _ => ".x86_64.rpm",
            },
        }
    }
}

/// A downloadable file of a release.
#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    /// File name.
    pub name: String,
    /// Direct download URL.
    #[serde(rename = "browser_download_url")]
    pub url: String,
    /// Size in bytes.
    pub size: u64,
}

/// A release newer than this build.
#[derive(Clone, Debug)]
pub struct Update {
    /// Version without the leading `v` (`0.5.0`).
    pub version: String,
    /// Release page.
    pub page: String,
    /// Installer for this machine, with its kind. `None`: no installer fits
    /// (portable copy, unsupported distro): only the page can be offered.
    pub installer: Option<(Kind, Asset)>,
    /// `SHA256SUMS.txt` of the release.
    sums: Option<Asset>,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// Parse `v1.2.3` / `1.2.3` (anything after `-` or `+` is ignored).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('v');
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next().unwrap_or(Some(0))?);
    it.next().is_none().then_some(v)
}

/// Whether `latest` is a newer version than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// How InputLink was installed on this machine, if by one of our installers.
pub fn installed_kind() -> Option<Kind> {
    if cfg!(windows) {
        Some(Kind::Msi)
    } else if cfg!(target_os = "macos") {
        Some(Kind::Pkg)
    } else if cfg!(target_os = "linux") {
        linux_kind()
    } else {
        None
    }
}

/// Linux: only when this binary is the packaged one in `/usr/bin`.
fn linux_kind() -> Option<Kind> {
    let exe = std::env::current_exe().ok()?;
    if !exe.starts_with("/usr/bin") {
        return None;
    }
    let owns = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if owns("dpkg-query", &["-W", "inputlink"]) {
        Some(Kind::Deb)
    } else if owns("rpm", &["-q", "inputlink"]) {
        Some(Kind::Rpm)
    } else {
        None
    }
}

fn agent(global_timeout: Option<Duration>) -> ureq::Agent {
    // ring is deprecated in rustls only for lacking post-quantum key
    // exchange; classic TLS 1.3 is enough to fetch public release files,
    // whose integrity is checked against SHA256SUMS.txt anyway.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(Arc::new(provider))
        // The OS trust store, not a bundled list: antivirus HTTPS scanning
        // and corporate proxies add their own root there.
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .user_agent(format!("inputlink/{CURRENT}"))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .timeout_global(global_timeout)
        .build()
        .new_agent()
}

/// Ask GitHub for the latest release. `Ok(None)`: this build is up to date.
pub fn check() -> Result<Option<Update>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let rel: ApiRelease = agent(Some(Duration::from_secs(30)))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("no se pudo consultar GitHub: {e}"))?
        .body_mut()
        .read_json()
        .map_err(|e| format!("respuesta inesperada de GitHub: {e}"))?;
    Ok(select(rel, CURRENT, installed_kind()))
}

fn select(rel: ApiRelease, current: &str, kind: Option<Kind>) -> Option<Update> {
    if rel.draft || rel.prerelease || !is_newer(&rel.tag_name, current) {
        return None;
    }
    let installer = kind.and_then(|k| {
        rel.assets
            .iter()
            .find(|a| a.name.ends_with(k.suffix()))
            .map(|a| (k, a.clone()))
    });
    let sums = rel
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS.txt")
        .cloned();
    Some(Update {
        version: rel.tag_name.trim_start_matches('v').to_owned(),
        page: rel.html_url,
        installer,
        sums,
    })
}

/// Download the installer to a temporary folder and verify its SHA-256.
/// `done` counts the bytes received so far (for a progress bar).
pub fn download(update: &Update, done: &AtomicU64) -> Result<(Kind, PathBuf), String> {
    let Some((kind, asset)) = &update.installer else {
        return Err("no hay instalador para este sistema".into());
    };
    let sums = update
        .sums
        .as_ref()
        .ok_or("el release no tiene SHA256SUMS.txt")?;
    // No global timeout: a slow link may need minutes; stalls still trip
    // the per-read timeout.
    let agent = agent(None);
    let expected = expected_sum(&agent, &sums.url, &asset.name)?;

    let dir = std::env::temp_dir().join("inputlink-update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // `name` comes from the GitHub API: keep only the last component.
    let file_name = Path::new(&asset.name)
        .file_name()
        .ok_or("nombre de archivo inválido")?;
    let path = dir.join(file_name);

    let mut resp = agent
        .get(&asset.url)
        .call()
        .map_err(|e| format!("no se pudo descargar {}: {e}", asset.name))?;
    let mut body = resp.body_mut().with_config().limit(1 << 30).reader();
    let mut out = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    done.store(0, Ordering::Relaxed);
    loop {
        let n = body
            .read(&mut buf)
            .map_err(|e| format!("se cortó la descarga: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])
            .map_err(|e| format!("{}: {e}", path.display()))?;
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
    out.flush()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    drop(out);

    let got = hex(&hasher.finalize());
    if got != expected {
        let _ = std::fs::remove_file(&path);
        return Err(format!(
            "el archivo descargado no coincide con SHA256SUMS.txt ({got} ≠ {expected})"
        ));
    }
    Ok((*kind, path))
}

fn expected_sum(agent: &ureq::Agent, url: &str, name: &str) -> Result<String, String> {
    let text = agent
        .get(url)
        .call()
        .map_err(|e| format!("no se pudo descargar SHA256SUMS.txt: {e}"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("no se pudo leer SHA256SUMS.txt: {e}"))?;
    find_sum(&text, name).ok_or_else(|| format!("{name} no figura en SHA256SUMS.txt"))
}

/// Look up `name` in `sha256sum` output (`<hex>  <name>` or `<hex> *<name>`).
fn find_sum(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (sum, file) = l.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| sum.to_ascii_lowercase())
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Start the installer for a verified download.
///
/// - Windows: `msiexec /passive` (progress bar and one UAC prompt), then the
///   app is opened again. The caller must exit right after, so the old
///   executables are not in use.
/// - macOS: opens the package in Installer; the caller should exit.
/// - Linux: installs with `pkexec` (one password prompt) and waits; then the
///   caller can restart with [`restart_app`].
pub fn launch(kind: Kind, path: &Path) -> Result<(), String> {
    match kind {
        Kind::Msi => launch_msi(path),
        Kind::Pkg => std::process::Command::new("open")
            .arg(path)
            .status()
            .map_err(|e| format!("no se pudo abrir el instalador: {e}"))
            .and_then(|s| {
                s.success()
                    .then_some(())
                    .ok_or_else(|| format!("open terminó con error ({s})"))
            }),
        Kind::Deb | Kind::Rpm => install_linux(kind, path),
    }
}

#[cfg(windows)]
fn launch_msi(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let gui = std::env::current_exe()
        .map(|e| e.with_file_name("inputlink-gui.exe"))
        .map_err(|e| e.to_string())?;
    // cmd strips the outer quotes of `/C "..."`; the inner ones stay.
    let line = format!(
        "/C \"msiexec /i \"{}\" /passive /norestart && start \"\" \"{}\"\"",
        path.display(),
        gui.display()
    );
    std::process::Command::new("cmd")
        .raw_arg(line)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("no se pudo abrir el instalador: {e}"))
}

#[cfg(not(windows))]
fn launch_msi(_path: &Path) -> Result<(), String> {
    Err("los .msi solo se instalan en Windows".into())
}

fn install_linux(kind: Kind, path: &Path) -> Result<(), String> {
    let path = path.to_str().ok_or("ruta inválida")?;
    let (cmd, args): (&str, Vec<&str>) = match kind {
        Kind::Deb => ("apt-get", vec!["install", "-y", "--allow-downgrades", path]),
        _ => ("rpm", vec!["-U", "--replacepkgs", path]),
    };
    let root = crate::linux_perms::is_root();
    let mut c = if root {
        std::process::Command::new(cmd)
    } else {
        let mut c = std::process::Command::new("pkexec");
        c.arg(cmd);
        c
    };
    match c.args(&args).status() {
        Ok(s) if s.success() => Ok(()),
        // pkexec: 126 = dialog dismissed, 127 = not authorized.
        Ok(s) if matches!(s.code(), Some(126 | 127)) && !root => {
            Err("se canceló el pedido de contraseña".into())
        }
        Ok(s) => Err(format!("{cmd} terminó con error ({s})")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "no está pkexec (polkit); instalalo a mano: sudo {cmd} {}",
            args.join(" ")
        )),
        Err(e) => Err(e.to_string()),
    }
}

/// Linux, after [`launch`]: start the freshly installed app.
pub fn restart_app() {
    let _ = std::process::Command::new("/usr/bin/inputlink-gui").spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            url: format!("https://example.invalid/{name}"),
            size: 1,
        }
    }

    fn release(tag: &str) -> ApiRelease {
        ApiRelease {
            tag_name: tag.into(),
            html_url: "https://example.invalid/r".into(),
            draft: false,
            prerelease: false,
            assets: [
                "inputlink-v0.5.0-windows-x86_64.msi",
                "inputlink-v0.5.0-windows-x86_64.zip",
                "inputlink-v0.5.0-macos-universal.pkg",
                "inputlink_0.5.0-1_amd64.deb",
                "inputlink_0.5.0-1_arm64.deb",
                "inputlink-0.5.0-1.x86_64.rpm",
                "SHA256SUMS.txt",
            ]
            .into_iter()
            .map(asset)
            .collect(),
        }
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("v0.4.3"), Some((0, 4, 3)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("x"), None);
        assert!(is_newer("v0.5.0", "0.4.3"));
        assert!(is_newer("v0.4.10", "0.4.9"));
        assert!(!is_newer("v0.4.3", "0.4.3"));
        assert!(!is_newer("v0.4.2", "0.4.3"));
        assert!(!is_newer("garbage", "0.4.3"));
    }

    #[test]
    fn picks_installer() {
        let u = select(release("v0.5.0"), "0.4.3", Some(Kind::Msi)).unwrap();
        assert_eq!(u.version, "0.5.0");
        let (k, a) = u.installer.unwrap();
        assert_eq!(k, Kind::Msi);
        assert_eq!(a.name, "inputlink-v0.5.0-windows-x86_64.msi");
        assert!(u.sums.is_some());

        let u = select(release("v0.5.0"), "0.4.3", Some(Kind::Pkg)).unwrap();
        assert!(u.installer.unwrap().1.name.ends_with(".pkg"));

        let u = select(release("v0.5.0"), "0.4.3", None).unwrap();
        assert!(u.installer.is_none());
    }

    #[test]
    fn up_to_date_or_prerelease() {
        assert!(select(release("v0.4.3"), "0.4.3", Some(Kind::Msi)).is_none());
        let mut r = release("v0.5.0");
        r.prerelease = true;
        assert!(select(r, "0.4.3", Some(Kind::Msi)).is_none());
    }

    #[test]
    fn sums_file() {
        let text = "abc123  inputlink.msi\nDEF456 *other.deb\n";
        assert_eq!(find_sum(text, "inputlink.msi").as_deref(), Some("abc123"));
        assert_eq!(find_sum(text, "other.deb").as_deref(), Some("def456"));
        assert_eq!(find_sum(text, "missing"), None);
        assert_eq!(hex(&[0x0a, 0xff]), "0aff");
    }
}
