//! TOML configuration (serde is fine here: loaded once, off the hot path).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use inputlink_core::MouseMode;
use inputlink_hotkeys::Hotkey;
use serde::{Deserialize, Serialize};

/// Default UDP port.
pub const DEFAULT_PORT: u16 = 24850;

/// Whole file.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Shared options.
    pub general: General,
    /// Host role.
    pub host: HostCfg,
    /// Client role.
    pub client: ClientCfg,
    /// Pairing / encryption.
    pub security: Security,
}

/// Shared options.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    /// `error|warn|info|debug|trace` (overridden by `RUST_LOG`).
    pub log_level: String,
    /// Try `SCHED_FIFO` / `TIME_CRITICAL` for hot threads.
    pub realtime_priority: bool,
    /// Busy-poll hot threads (lowest latency, one core at 100 %).
    pub ultra_low_latency: bool,
    /// The app looks for a newer release on GitHub when it opens.
    pub check_updates: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            log_level: "info".into(),
            realtime_priority: true,
            ultra_low_latency: false,
            check_updates: true,
        }
    }
}

/// Host role.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostCfg {
    /// Bind address.
    pub listen: String,
    /// Name shown to clients.
    pub name: String,
    /// Primary screen size for absolute mode (auto-detected where possible).
    pub screen: Option<[u16; 2]>,
    /// Silence before releasing everything (ms).
    pub timeout_ms: u64,
    /// Announce via mDNS.
    pub mdns: bool,
    /// Create virtual gamepads for the client's joysticks (Windows needs
    /// the ViGEmBus driver; not available on macOS).
    pub gamepad: bool,
    /// Compatibility mouse injection (Windows, experimental): for games
    /// that misbehave with the default (FiveM).
    pub compat_mouse: bool,
}

impl Default for HostCfg {
    fn default() -> Self {
        Self {
            listen: format!("0.0.0.0:{DEFAULT_PORT}"),
            name: hostname(),
            screen: None,
            timeout_ms: 350,
            mdns: true,
            gamepad: true,
            compat_mouse: false,
        }
    }
}

/// A host the client knows.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct KnownHost {
    /// Display name.
    pub name: String,
    /// `ip:port` (or `mdns:<name>` to resolve on the LAN).
    pub address: String,
}

/// Mouse mode in config.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModeCfg {
    /// Relative deltas (gaming).
    #[default]
    Relative,
    /// Absolute position (desktop).
    Absolute,
}

impl From<ModeCfg> for MouseMode {
    fn from(m: ModeCfg) -> Self {
        match m {
            ModeCfg::Relative => MouseMode::Relative,
            ModeCfg::Absolute => MouseMode::Absolute,
        }
    }
}

/// Side of the client screen where the host "lives" (edge switching).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    /// Host is to the left.
    Left,
    /// Host is to the right.
    #[default]
    Right,
    /// Host is above.
    Top,
    /// Host is below.
    Bottom,
}

/// Client role.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientCfg {
    /// Known hosts; hotkeys `host` select them by index.
    pub hosts: Vec<KnownHost>,
    /// Mode when taking control.
    pub default_mode: ModeCfg,
    /// Sensitivity multiplier (0.01–100).
    pub sensitivity: f64,
    /// Step for the sensitivity hotkeys.
    pub sensitivity_step: f64,
    /// Motion coalescing interval (µs). 0 = every event.
    pub coalesce_us: u32,
    /// Confine + hide the local cursor while controlling a host.
    pub lock_cursor: bool,
    /// Linux: explicit `/dev/input/...` paths. Empty = auto.
    pub devices: Vec<String>,
    /// Send this machine's joysticks to the host while controlling it.
    pub gamepad: bool,
    /// Hotkeys.
    pub hotkeys: Hotkeys,
    /// Edge switching (absolute mode).
    pub screens: Screens,
}

impl Default for ClientCfg {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            default_mode: ModeCfg::Relative,
            sensitivity: 1.0,
            sensitivity_step: 0.1,
            coalesce_us: 0,
            lock_cursor: true,
            devices: Vec::new(),
            gamepad: true,
            hotkeys: Hotkeys::default(),
            screens: Screens::default(),
        }
    }
}

/// Edge switching layout.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Screens {
    /// Enable edge switching in absolute mode.
    pub edge_switch: bool,
    /// Where the host is relative to this screen.
    pub host_edge: Edge,
    /// Pixels from the edge that count as "touching it".
    pub edge_margin: u16,
    /// Local screen size override (Linux/Wayland).
    pub local_screen: Option<[u16; 2]>,
}

impl Default for Screens {
    fn default() -> Self {
        Self {
            edge_switch: true,
            host_edge: Edge::Right,
            edge_margin: 1,
            local_screen: None,
        }
    }
}

/// Hotkey strings, parsed by [`Hotkey::parse`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    /// Local ↔ host.
    pub toggle: String,
    /// Always release everything.
    pub panic: String,
    /// Relative ↔ absolute.
    pub toggle_mode: String,
    /// Cursor lock on/off.
    pub toggle_lock: String,
    /// Sensitivity +step.
    pub sensitivity_up: String,
    /// Sensitivity −step.
    pub sensitivity_down: String,
    /// Pause/resume.
    pub pause: String,
    /// Select host N (index = position).
    pub hosts: Vec<String>,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            toggle: "ctrl+alt+space".into(),
            panic: "ctrl+alt+shift+escape".into(),
            toggle_mode: "ctrl+alt+m".into(),
            toggle_lock: "ctrl+alt+l".into(),
            sensitivity_up: "ctrl+alt+equal".into(),
            sensitivity_down: "ctrl+alt+minus".into(),
            pause: "ctrl+alt+p".into(),
            hosts: vec![
                "ctrl+alt+1".into(),
                "ctrl+alt+2".into(),
                "ctrl+alt+3".into(),
            ],
        }
    }
}

/// Pairing and encryption.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Security {
    /// Directory for keys and pins (default: next to the config file).
    pub state_dir: Option<PathBuf>,
}

/// Config error.
#[derive(Debug)]
pub struct ConfigError(pub String);

impl core::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

fn hostname() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "inputlink-host".into())
}

/// Per-OS default config directory.
pub fn default_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "windows") {
        if let Some(a) = std::env::var_os("APPDATA") {
            return PathBuf::from(a).join("inputlink");
        }
    } else if cfg!(target_os = "macos") {
        if let Some(h) = &home {
            return h.join("Library/Application Support/inputlink");
        }
    } else if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(x).join("inputlink");
    } else if let Some(h) = &home {
        return h.join(".config/inputlink");
    }
    PathBuf::from(".")
}

/// Default config file path.
pub fn default_path() -> PathBuf {
    default_dir().join("config.toml")
}

impl Config {
    /// Load from `path`; a missing file yields defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::parse(&s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError(format!("{}: {e}", path.display()))),
        }
    }

    /// Parse and validate.
    pub fn parse(s: &str) -> Result<Self, ConfigError> {
        let c: Self = toml::from_str(s).map_err(|e| ConfigError(e.to_string()))?;
        c.validate()?;
        Ok(c)
    }

    /// Check values and hotkey syntax.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let c = &self.client;
        if !(crate::client::SENS_MIN..=crate::client::SENS_MAX).contains(&c.sensitivity) {
            return Err(ConfigError(
                "client.sensitivity debe estar entre 0.1 y 10".into(),
            ));
        }
        if !(0.001..=10.0).contains(&c.sensitivity_step) {
            return Err(ConfigError("client.sensitivity_step fuera de rango".into()));
        }
        if c.coalesce_us > 100_000 {
            return Err(ConfigError("client.coalesce_us máximo 100000".into()));
        }
        if !(100..=10_000).contains(&self.host.timeout_ms) {
            return Err(ConfigError("host.timeout_ms entre 100 y 10000".into()));
        }
        let h = &c.hotkeys;
        for (name, v) in [
            ("toggle", &h.toggle),
            ("panic", &h.panic),
            ("toggle_mode", &h.toggle_mode),
            ("toggle_lock", &h.toggle_lock),
            ("sensitivity_up", &h.sensitivity_up),
            ("sensitivity_down", &h.sensitivity_down),
            ("pause", &h.pause),
        ] {
            if name == "panic" || !v.is_empty() {
                Hotkey::parse(v)
                    .map_err(|e| ConfigError(format!("client.hotkeys.{name} = {v:?}: {e}")))?;
            }
        }
        for (i, v) in h.hosts.iter().enumerate() {
            Hotkey::parse(v)
                .map_err(|e| ConfigError(format!("client.hotkeys.hosts[{i}] = {v:?}: {e}")))?;
        }
        for kh in &c.hosts {
            if !kh.address.starts_with("mdns:") {
                resolve(&kh.address)
                    .map_err(|e| ConfigError(format!("client.hosts {:?}: {e}", kh.address)))?;
            }
        }
        Ok(())
    }
}

/// Resolve `host:port` (port optional → default).
pub fn resolve(addr: &str) -> Result<SocketAddr, String> {
    use std::net::ToSocketAddrs;
    let with_port = if addr.parse::<SocketAddr>().is_ok()
        || addr
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        addr.to_owned()
    } else {
        format!("{addr}:{DEFAULT_PORT}")
    };
    with_port
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or_else(|| "sin direcciones".to_owned())
}

/// Annotated example config.
pub const EXAMPLE: &str = include_str!("../../../config.example.toml");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_parses_and_validates() {
        let c = Config::parse(EXAMPLE).unwrap();
        assert_eq!(c.client.hosts.len(), 2);
        assert_eq!(c.client.hotkeys.toggle, "ctrl+alt+space");
    }

    #[test]
    fn empty_is_default() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.client.sensitivity, 1.0);
        assert_eq!(c.host.timeout_ms, 350);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::parse("[client]\nsensitivity = 0.0").is_err());
        assert!(Config::parse("[client.hotkeys]\ntoggle = \"ctrl+nope\"").is_err());
        assert!(Config::parse("[client]\nunknown = 1").is_err());
        assert!(Config::parse("[client.hotkeys]\npanic = \"\"").is_err());
    }

    #[test]
    fn resolve_adds_default_port() {
        assert_eq!(resolve("127.0.0.1").unwrap().port(), DEFAULT_PORT);
        assert_eq!(resolve("127.0.0.1:9").unwrap().port(), 9);
        assert_eq!(resolve("[::1]:9").unwrap().port(), 9);
    }
}
