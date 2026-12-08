//! Firewall: the most common reason a client "doesn't find" the host.
//!
//! * **Windows:** Defender Firewall blocks inbound UDP for unknown programs.
//!   Worse, if the user dismissed the first "allow access" dialog, Windows
//!   creates a *block* rule for the executable that wins over any allow rule.
//!   [`ensure`] adds a program rule limited to the local subnet (`InputLink`)
//!   when running as administrator, removes the auto-created block rules, and
//!   otherwise returns the exact command to run.
//! * **macOS:** the application firewall asks on first use ("allow incoming
//!   connections"); nothing to automate without root.
//! * **Linux:** most desktops have no firewall enabled; with `ufw`/`firewalld`
//!   the user opens the ports (see [`hint`]).

/// Result of [`ensure`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Not applicable on this OS / nothing to do.
    NotApplicable,
    /// Rule already present for this executable.
    AlreadyAllowed,
    /// Rule added now (running as administrator).
    Added,
    /// Needs elevation: run this command once as administrator.
    NeedsAdmin(String),
}

/// Rule name prefix used on Windows (one rule per executable, so the GUI
/// and the CLI do not replace each other's rule).
pub const RULE: &str = "InputLink";

fn rule_name() -> String {
    let stem = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "inputlink".into());
    format!("{RULE} ({stem})")
}

/// Human hint for opening the firewall on this OS (port = host port).
pub fn hint(port: u16) -> String {
    if cfg!(target_os = "windows") {
        format!(
            "en el HOST, en una consola de administrador: {}\n      (o Seguridad de Windows → Firewall → Permitir una aplicación → inputlink)",
            windows_command(&exe_path())
        )
    } else if cfg!(target_os = "macos") {
        "en el HOST: Ajustes del Sistema → Red → Firewall → Opciones → permitir conexiones entrantes a inputlink".into()
    } else {
        format!(
            "en el HOST, si usás ufw: sudo ufw allow {port}/udp && sudo ufw allow 5353/udp\n      (firewalld: sudo firewall-cmd --add-port={port}/udp --add-service=mdns --permanent && sudo firewall-cmd --reload)"
        )
    }
}

fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "inputlink.exe".into())
}

/// The netsh command that adds the rule (one line, ready to paste).
pub fn windows_command(exe: &str) -> String {
    let rule = rule_name();
    format!(
        "netsh advfirewall firewall add rule name=\"{rule}\" dir=in action=allow program=\"{exe}\" enable=yes profile=any remoteip=localsubnet"
    )
}

/// Windows: ask for administrator rights (UAC prompt) and add the rule.
/// Returns when the prompt was shown; call [`ensure`] again to verify.
pub fn elevate() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let exe = exe_path().replace('\'', "''");
        let rule = rule_name();
        let args = format!(
            "advfirewall firewall add rule name=\"{rule}\" dir=in action=allow program=\"{exe}\" enable=yes profile=any remoteip=localsubnet"
        );
        let ps = format!(
            "Start-Process -FilePath netsh -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList '{args}'"
        );
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .status()
            .map_err(|e| e.to_string())
            .and_then(|s| {
                if s.success() {
                    Ok(())
                } else {
                    Err("se canceló el permiso de administrador".into())
                }
            })
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err("solo hace falta en Windows".into())
    }
}

/// Make sure inbound UDP from the LAN reaches this executable.
pub fn ensure() -> Status {
    #[cfg(target_os = "windows")]
    {
        windows::ensure()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Status::NotApplicable
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    use super::{Status, exe_path, rule_name, windows_command};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn netsh(raw: &str) -> Option<(bool, String)> {
        let out = Command::new("netsh")
            .raw_arg(raw)
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Some((out.status.success(), text))
    }

    /// Blocks created by Windows when the first dialog was dismissed are
    /// named after the file (`inputlink.exe`) or its description.
    fn has_block_rule() -> bool {
        ["inputlink.exe", "inputlink", "InputLink.exe"]
            .iter()
            .any(|n| {
                netsh(&format!(
                    "advfirewall firewall show rule name=\"{n}\" dir=in"
                ))
                .is_some_and(|(ok, t)| ok && t.to_ascii_lowercase().contains("block"))
            })
    }

    pub fn ensure() -> Status {
        let exe = exe_path();
        let rule = rule_name();
        let present = netsh(&format!(
            "advfirewall firewall show rule name=\"{rule}\" dir=in verbose"
        ))
        .is_some_and(|(ok, t)| ok && t.to_lowercase().contains(&exe.to_lowercase()));
        let blocked = has_block_rule();
        if present && !blocked {
            return Status::AlreadyAllowed;
        }
        // Try as-is: succeeds only when elevated.
        let _ = netsh(&format!("advfirewall firewall delete rule name=\"{rule}\""));
        let added = netsh(&format!(
            "advfirewall firewall add rule name=\"{rule}\" dir=in action=allow program=\"{exe}\" enable=yes profile=any remoteip=localsubnet"
        ))
        .is_some_and(|(ok, _)| ok);
        if added {
            if blocked {
                for n in ["inputlink.exe", "inputlink", "InputLink.exe"] {
                    let _ = netsh(&format!(
                        "advfirewall firewall delete rule name=\"{n}\" dir=in action=block"
                    ));
                }
            }
            return Status::Added;
        }
        let mut cmd = windows_command(&exe);
        if blocked {
            cmd.push_str(
                " && netsh advfirewall firewall delete rule name=\"inputlink.exe\" dir=in action=block",
            );
        }
        Status::NeedsAdmin(cmd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_scoped_to_program_and_lan() {
        let c = windows_command(r"C:\Program Files\InputLink\inputlink.exe");
        assert!(
            c.contains(r#"program="C:\Program Files\InputLink\inputlink.exe""#),
            "{c}"
        );
        assert!(c.contains("remoteip=localsubnet"));
        assert!(c.contains("dir=in action=allow"));
    }

    #[test]
    fn hint_mentions_port_on_unix() {
        if cfg!(target_os = "linux") {
            assert!(hint(24850).contains("24850/udp"));
        }
    }
}
