//! Role orchestration: threads, signals, panic safety.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use inputlink_net::link::ThreadInit;
use inputlink_platform::emergency;
use inputlink_platform::priority::{Boost, boost_current_thread};
use tracing::{info, warn};

use crate::config::{Config, resolve};

/// Fatal error for `main`.
pub type AnyError = Box<dyn std::error::Error + Send + Sync>;

/// Install a panic hook that releases grab/lock/cursor and aborts, so the OS
/// reclaims every device (EVIOCGRAB, hooks, uinput) even on a bug.
pub fn install_panic_safety() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        emergency::release_all();
        prev(info);
        eprintln!("inputlink: pánico interno; entrada liberada, abortando");
        std::process::abort();
    }));
}

/// Logging to stderr (+ an in-memory copy for the GUI). `RUST_LOG` wins.
pub fn init_logging(level: &str, gui: Option<crate::logbuf::LogBuffer>) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level));
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .with(gui)
        .try_init();
}

/// Hot-thread init: priority boost, logged once per thread.
pub fn thread_init(realtime: bool) -> ThreadInit {
    Arc::new(move |name| {
        let b = boost_current_thread(realtime);
        match b {
            Boost::Realtime => info!(thread = name, "prioridad tiempo real"),
            Boost::Elevated => info!(thread = name, "prioridad elevada (sin tiempo real)"),
            Boost::Unchanged => warn!(
                thread = name,
                "no se pudo subir la prioridad (ver README: permisos de prioridad)"
            ),
        }
    })
}

/// Install the Ctrl+C / SIGTERM / console-close handler (once per process).
pub fn set_ctrlc(f: impl Fn() + Send + 'static) {
    if let Err(e) = ctrlc::set_handler(f) {
        warn!("no se pudo instalar el manejador de señales: {e}");
    }
}

/// A host to connect to.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    /// Resolved address.
    pub addr: SocketAddr,
    /// Public key announced over mDNS (unverified; used only to find the
    /// pairing of a host whose IP changed).
    pub mdns_key: Option<inputlink_net::noise::PubKey>,
}

/// Resolve `[[client.hosts]]` (+ CLI overrides) to socket addresses.
pub fn client_targets(cfg: &Config, cli_hosts: &[String]) -> Result<Vec<Target>, AnyError> {
    let mut out = Vec::new();
    let list: Vec<&str> = if cli_hosts.is_empty() {
        cfg.client
            .hosts
            .iter()
            .map(|h| h.address.as_str())
            .collect()
    } else {
        cli_hosts.iter().map(String::as_str).collect()
    };
    for a in list {
        if let Some(name) = a.strip_prefix("mdns:") {
            let f = crate::mdns::resolve(name, Duration::from_secs(3))?;
            info!(host = name, addr = %f.addr, "resuelto por mDNS");
            out.push(Target {
                addr: f.addr,
                mdns_key: f.key,
            });
        } else {
            out.push(Target {
                addr: resolve(a).map_err(|e| format!("{a}: {e}"))?,
                mdns_key: None,
            });
        }
    }
    if out.is_empty() {
        return Err("no hay hosts: usá --host IP:PUERTO o [[client.hosts]] en la config".into());
    }
    Ok(out)
}

/// Host injection backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostBackend {
    /// OS injection (uinput / SendInput / CGEventPost).
    Native,
    /// Log only, inject nothing.
    DryRun,
}
