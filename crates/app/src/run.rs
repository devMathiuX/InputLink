//! Role orchestration: threads, signals, panic safety.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use inputlink_net::link::{HostStatus, ThreadInit};
use inputlink_net::{Acceptor, ClientLink, ClientOptions, Connector, HostOptions, Timing};
use inputlink_platform::priority::{Boost, boost_current_thread};
use inputlink_platform::synthetic::NullInjector;
use inputlink_platform::{BackendOptions, CaptureControl, InputInjector, emergency};
use tracing::{error, info, warn};

use crate::client::Pipeline;
use crate::config::{Config, resolve};
use crate::host::HostSide;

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

fn set_ctrlc(f: impl Fn() + Send + 'static) {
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

/// Run the client until Ctrl+C or a fatal capture error.
pub fn run_client<C: Connector>(
    cfg: &Config,
    targets: Vec<SocketAddr>,
    connector: C,
) -> Result<(), AnyError> {
    let init = thread_init(cfg.general.realtime_priority);
    let opts = ClientOptions {
        timing: Timing {
            coalesce_us: u64::from(cfg.client.coalesce_us),
            ..Timing::default()
        },
        busy_poll: cfg.general.ultra_low_latency,
        ..ClientOptions::default()
    };
    let sock = UdpSocket::bind(("0.0.0.0", 0))?;
    for (i, t) in targets.iter().enumerate() {
        info!(host = i + 1, addr = %t, "host conocido");
    }
    let link = ClientLink::start(sock, targets, connector, opts, Some(Arc::clone(&init)))?;

    let ctl = Arc::new(CaptureControl::default());
    let backend = BackendOptions {
        devices: cfg.client.devices.clone(),
        screen: None,
    };
    let mut capture = inputlink_platform::native_capture(Arc::clone(&ctl), &backend)?;
    let mut pipeline = Pipeline::new(
        &cfg.client,
        Arc::clone(&ctl),
        link.sender(),
        Arc::clone(link.status()),
    )?;
    {
        let ctl = Arc::clone(&ctl);
        set_ctrlc(move || {
            ctl.stop();
        });
    }
    info!(
        toggle = %cfg.client.hotkeys.toggle,
        panic = %cfg.client.hotkeys.panic,
        "cliente listo"
    );
    let cap_thread = std::thread::Builder::new()
        .name("inputlink-capture".into())
        .spawn(move || {
            init("capture");
            let r = capture.run(&mut pipeline);
            drop(pipeline);
            r
        })?;
    let result = cap_thread
        .join()
        .map_err(|_| -> AnyError { "el hilo de captura terminó con pánico".into() })?;
    ctl.stop();
    link.shutdown();
    result.map_err(|e| -> AnyError { Box::new(e) })
}

/// Host injector choice.
pub enum HostBackend {
    /// Real OS injection.
    Native,
    /// Log-only, nothing injected (testing without permissions).
    DryRun,
}

/// Run the host until Ctrl+C.
/// `make_acceptor` receives the injector's screen size (for `HostInfo`).
pub fn run_host<A: Acceptor + 'static>(
    cfg: &Config,
    listen: &str,
    make_acceptor: impl FnOnce((u16, u16)) -> A,
    backend: HostBackend,
) -> Result<(), AnyError> {
    let addr = resolve(listen).map_err(|e| format!("{listen}: {e}"))?;
    let sock = UdpSocket::bind(addr)?;
    info!(%addr, name = %cfg.host.name, "host escuchando");
    let screen = cfg.host.screen.map(|[w, h]| (w, h));
    let inj: Box<dyn InputInjector + Send> = match backend {
        HostBackend::Native => inputlink_platform::native_injector(&BackendOptions {
            devices: Vec::new(),
            screen,
        })?,
        HostBackend::DryRun => {
            warn!("--dry-run: no se inyecta nada");
            Box::new(NullInjector::default())
        }
    };
    let mut acceptor = make_acceptor(inj.screen_size());
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        set_ctrlc(move || stop.store(true, Ordering::Release));
    }
    let opts = HostOptions {
        timeout_us: cfg.host.timeout_ms * 1000,
        busy_poll: cfg.general.ultra_low_latency,
        tick: Duration::from_millis(20),
    };
    let init = thread_init(cfg.general.realtime_priority);
    let status = Arc::new(HostStatus::default());
    let st = Arc::clone(&status);
    let t = std::thread::Builder::new()
        .name("inputlink-host".into())
        .spawn(move || {
            init("host");
            let mut side = HostSide::new(inj);
            run_host_loop(&sock, &mut acceptor, opts, &mut side, &stop, &st)
        })?;
    let r = t
        .join()
        .map_err(|_| -> AnyError { "el hilo del host terminó con pánico".into() })?;
    info!(
        paquetes = status.packets.load(Ordering::Relaxed),
        rechazados = status.rejected.load(Ordering::Relaxed),
        "host detenido"
    );
    r.map_err(|e| -> AnyError { Box::new(e) })
}

fn run_host_loop<A: Acceptor, I: InputInjector>(
    sock: &UdpSocket,
    acceptor: &mut A,
    opts: HostOptions,
    side: &mut HostSide<I>,
    stop: &AtomicBool,
    status: &HostStatus,
) -> std::io::Result<()> {
    let r = inputlink_net::run_host(sock, acceptor, opts, side, stop, status);
    if let Err(e) = &r {
        error!("error de red en el host: {e}");
    }
    side.release_all();
    r
}
