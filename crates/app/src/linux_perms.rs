//! Linux device permissions, made automatic.
//!
//! The client reads `/dev/input/event*` and the host writes `/dev/uinput`;
//! by default only root can. [`fix`] installs `70-inputlink.rules`, which
//! tags those devices `uaccess` so systemd-logind grants the user at the
//! local seat access immediately: no group change and no new login. It runs
//! as root through `pkexec` (one password prompt) or directly when already
//! root (`sudo inputlink permisos`). The `.deb` does the same in `postinst`.

/// The udev rule shipped in `packaging/linux/`.
pub const RULES: &str = include_str!("../../../packaging/linux/70-inputlink.rules");

/// Where [`fix`] installs the rule (the `.deb` uses `/lib/udev/rules.d`).
pub const RULES_PATH: &str = "/etc/udev/rules.d/70-inputlink.rules";

/// What this machine can do right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// Can read at least one `/dev/input/event*` (client).
    pub read_input: bool,
    /// Number of event devices that could not be opened.
    pub denied_input: usize,
    /// Can write `/dev/uinput` (host).
    pub write_uinput: bool,
}

impl Access {
    /// Client side ready: every device readable.
    pub fn client_ok(&self) -> bool {
        self.read_input && self.denied_input == 0
    }
}

/// Shell script (run as root) that installs the rule and applies it now.
pub fn script() -> String {
    format!(
        "set -e\n\
         mkdir -p /etc/udev/rules.d /etc/modules-load.d\n\
         cat > {RULES_PATH} <<'INPUTLINK_RULES'\n{RULES}INPUTLINK_RULES\n\
         echo uinput > /etc/modules-load.d/inputlink.conf\n\
         modprobe uinput 2>/dev/null || true\n\
         udevadm control --reload-rules 2>/dev/null || true\n\
         udevadm trigger --subsystem-match=input --subsystem-match=misc --action=change 2>/dev/null || true\n\
         udevadm settle --timeout=5 2>/dev/null || true\n"
    )
}

/// Command line equivalent, for messages.
pub fn manual_command() -> &'static str {
    "sudo inputlink permisos"
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{Access, script};
    use std::fs::OpenOptions;
    use std::process::Command;

    /// Check access by opening the devices (the only reliable test: ACLs,
    /// groups and modes all count).
    pub fn access() -> Access {
        let mut a = Access::default();
        if let Ok(dir) = std::fs::read_dir("/dev/input") {
            for e in dir.flatten() {
                let name = e.file_name();
                if !name.to_string_lossy().starts_with("event") {
                    continue;
                }
                match OpenOptions::new().read(true).open(e.path()) {
                    Ok(_) => a.read_input = true,
                    Err(_) => a.denied_input += 1,
                }
            }
        }
        a.write_uinput = OpenOptions::new().write(true).open("/dev/uinput").is_ok();
        a
    }

    /// Effective UID 0, read from `/proc` (no `unsafe`, no extra crate).
    pub fn is_root() -> bool {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("Uid:"))
                    .and_then(|ids| ids.split_whitespace().nth(1).map(|e| e == "0"))
            })
            .unwrap_or(false)
    }

    /// Install the rule: directly if root, else through `pkexec`.
    pub fn fix() -> Result<(), String> {
        let status = if is_root() {
            Command::new("/bin/sh").arg("-c").arg(script()).status()
        } else {
            Command::new("pkexec")
                .arg("/bin/sh")
                .arg("-c")
                .arg(script())
                .status()
        };
        match status {
            Ok(s) if s.success() => Ok(()),
            // pkexec: 126 = dialog dismissed, 127 = not authorized.
            Ok(s) if matches!(s.code(), Some(126 | 127)) && !is_root() => {
                Err("se canceló el pedido de contraseña".into())
            }
            Ok(s) => Err(format!("el instalador terminó con error ({s})")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
                "no está pkexec (polkit); corré en una terminal: {}",
                super::manual_command()
            )),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::Access;

    /// Not Linux: report everything as accessible.
    pub fn access() -> Access {
        Access {
            read_input: true,
            denied_input: 0,
            write_uinput: true,
        }
    }

    /// Not Linux: nothing to do.
    pub fn fix() -> Result<(), String> {
        Ok(())
    }

    /// Not Linux: not used.
    pub fn is_root() -> bool {
        false
    }
}

pub use imp::{access, fix, is_root};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_grants_seat_access() {
        assert!(RULES.contains(r#"KERNEL=="uinput""#));
        assert!(RULES.contains(r#"KERNEL=="event*""#));
        assert_eq!(RULES.matches(r#"TAG+="uaccess""#).count(), 2);
        assert!(RULES.ends_with('\n'), "heredoc needs a trailing newline");
    }

    #[test]
    fn script_is_valid_shell() {
        let s = script();
        assert!(s.contains(RULES_PATH));
        let st = std::process::Command::new("sh")
            .arg("-n")
            .arg("-c")
            .arg(&s)
            .status();
        if let Ok(st) = st {
            assert!(st.success());
        }
    }
}
