//! Host and client as start/stop services, shared by the CLI and the GUI.
//!
//! The UI only reads atomics ([`HostStatus`], [`LinkStatus`], [`HostShared`],
//! [`ClientShared`]) and calls `start`/`stop`: it never sits on the input
//! path, so a slow frame cannot add latency.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use inputlink_core::codec::{HostInfo, caps};
use inputlink_net::link::HostStatus;
use inputlink_net::noise::{HostKey, PubKey, Reject, fingerprint};
use inputlink_net::{
    Acceptor, ClientLink, ClientOptions, Connector, HostOptions, LinkStatus, NoiseAcceptor,
    NoiseConnector, NullAcceptor, NullConnector, PairingCode, Timing,
};
use inputlink_platform::gamepad::PadInjector;
use inputlink_platform::synthetic::NullInjector;
use inputlink_platform::{BackendOptions, CaptureControl, InputInjector};
use tracing::{error, info, warn};

use crate::client::{ClientShared, Pipeline};
use crate::config::{self, Config};
use crate::firewall;
use crate::host::{HostShared, HostSide};
use crate::inject_worker::{InjectWorker, QueuedHost};
use crate::mdns::{self, Announcer};
use crate::netinfo::{self, LocalAddr};
use crate::run::{AnyError, HostBackend, Target, thread_init};
use crate::trust;

// ------------------------------------------------------------------ host ---

/// How the host authenticates clients.
#[derive(Clone, Debug)]
pub enum HostSecurity {
    /// No encryption (development only).
    Insecure,
    /// Noise with keys in `dir`.
    Noise {
        /// State directory.
        dir: PathBuf,
        /// Open a pairing window this long (`None` = closed).
        pair_for: Option<Duration>,
        /// Generate a new pairing code first.
        new_code: bool,
    },
}

/// Can this host create virtual joysticks?
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PadSupport {
    /// Yes (Xbox 360 pad).
    Ready,
    /// Turned off in the config (`host.gamepad = false`) or dry run.
    Off,
    /// Not possible here: what failed and how to fix it (may be empty).
    Missing(String, &'static str),
}

/// What the host should show to the user.
#[derive(Clone, Debug)]
pub struct HostView {
    /// Bound address.
    pub listen: SocketAddr,
    /// LAN addresses, best first.
    pub addrs: Vec<LocalAddr>,
    /// Pairing code (Noise).
    pub code: Option<PairingCode>,
    /// Host key fingerprint (Noise).
    pub fingerprint: Option<String>,
    /// Pairing window end.
    pub pairing_until: Option<Instant>,
    /// Paired clients (name, fingerprint).
    pub clients: Vec<(String, String)>,
    /// Firewall state on this OS.
    pub firewall: firewall::Status,
    /// Announced over mDNS.
    pub mdns: bool,
    /// Virtual joystick support.
    pub pads: PadSupport,
}

/// A running host.
pub struct HostService {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
    /// Network counters.
    pub status: Arc<HostStatus>,
    /// Session state for a UI.
    pub shared: Arc<HostShared>,
    /// Info to display.
    pub view: HostView,
    _mdns: Option<Announcer>,
}

/// Rate-limit repeated warnings (one per key per 10 s).
fn limited(seen: &Mutex<HashMap<(IpAddr, u8), Instant>>, ip: IpAddr, kind: u8) -> bool {
    let Ok(mut m) = seen.lock() else { return false };
    let now = Instant::now();
    match m.get(&(ip, kind)) {
        Some(t) if now - *t < Duration::from_secs(10) => true,
        _ => {
            m.insert((ip, kind), now);
            false
        }
    }
}

impl HostService {
    /// Bind, build the injector and start the host thread.
    pub fn start(
        cfg: &Config,
        listen: &str,
        backend: HostBackend,
        security: HostSecurity,
    ) -> Result<Self, AnyError> {
        let addr = config::resolve(listen).map_err(|e| format!("{listen}: {e}"))?;
        let sock = UdpSocket::bind(addr).map_err(|e| {
            format!(
                "no se pudo abrir el puerto UDP {} ({e}). ¿Ya hay otro InputLink abierto?",
                addr.port()
            )
        })?;
        let fw = firewall::ensure();
        match &fw {
            firewall::Status::Added => info!("firewall: regla «{}» agregada", firewall::RULE),
            firewall::Status::NeedsAdmin(cmd) => warn!(
                "firewall: los clientes pueden no llegar. Ejecutá una vez como administrador: {cmd}"
            ),
            _ => {}
        }
        inputlink_platform::set_compat_mouse(cfg.host.compat_mouse);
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
        let (w, h) = inj.screen_size();
        let (pads, pad_support): (Option<Box<dyn PadInjector + Send>>, PadSupport) = match backend {
            HostBackend::Native if cfg.host.gamepad => {
                match inputlink_platform::gamepad::native_pad_injector() {
                    Ok(p) => (Some(p), PadSupport::Ready),
                    Err(e) => {
                        warn!("joystick remoto no disponible: {e}");
                        (None, PadSupport::Missing(e.message, e.hint))
                    }
                }
            }
            _ => (None, PadSupport::Off),
        };
        let mut view = HostView {
            listen: addr,
            addrs: netinfo::host_addresses(addr),
            code: None,
            fingerprint: None,
            pairing_until: None,
            clients: Vec::new(),
            firewall: fw,
            mdns: false,
            pads: pad_support,
        };

        let mut mdns_handle = None;
        let acceptor: Box<dyn Acceptor> = match security {
            HostSecurity::Insecure => {
                warn!("--insecure: cualquiera en la red puede inyectar entrada");
                Box::new(NullAcceptor)
            }
            HostSecurity::Noise {
                dir,
                pair_for,
                new_code,
            } => {
                let id = trust::identity(&dir)?;
                let code = trust::pairing_code(&dir, true, new_code)?;
                let authorized = trust::authorized_clients(&dir)?;
                view.clients = authorized
                    .iter()
                    .map(|(k, n)| (n.clone(), fingerprint(k)))
                    .collect();
                view.code = Some(code);
                view.fingerprint = Some(fingerprint(&id.public));
                // Nobody paired yet: open the window anyway (first run).
                let pair_for = pair_for.or_else(|| {
                    authorized
                        .is_empty()
                        .then_some(Duration::from_secs(10 * 60))
                });
                if cfg.host.mdns {
                    match mdns::announce(&cfg.host.name, addr.port(), &id.public) {
                        Ok(a) => {
                            info!(nombre = %cfg.host.name, "anunciado por mDNS");
                            view.mdns = true;
                            mdns_handle = Some(a);
                        }
                        Err(e) => warn!("mDNS no disponible: {e}"),
                    }
                }
                let host_caps = if pads.is_some() { caps::GAMEPAD } else { 0 };
                let info_ = HostInfo::new(w, h, &cfg.host.name).with_caps(host_caps);
                let mut acc = NoiseAcceptor::new(id, &code, info_, authorized);
                if let Some(win) = pair_for {
                    view.pairing_until = Some(Instant::now() + win);
                    let d = dir.clone();
                    acc.open_pairing(
                        win,
                        Box::new(move |k: PubKey, n: &str| {
                            warn!(cliente = n, huella = %fingerprint(&k), "✔ cliente emparejado");
                            if let Err(e) = trust::add_authorized_client(&d, &k, n) {
                                error!("no se pudo guardar el cliente: {e}");
                            }
                        }),
                    );
                }
                let seen = Mutex::new(HashMap::new());
                acc.set_on_reject(Box::new(move |peer, why| match why {
                    Reject::WrongCode => {
                        if !limited(&seen, peer.ip(), 0) {
                            warn!(
                                "{} intentó conectarse con otro código de emparejamiento: \
                                 que vuelva a emparejar con el código de esta pantalla",
                                peer.ip()
                            );
                        }
                    }
                    Reject::NotAuthorized { name, .. } => {
                        if !limited(&seen, peer.ip(), 1) {
                            warn!(
                                "«{name}» ({}) quiere conectarse pero no está emparejado: \
                                 tocá «Emparejar otro equipo» (o `inputlink host --pair`)",
                                peer.ip()
                            );
                        }
                    }
                }));
                Box::new(acc)
            }
        };

        let opts = HostOptions {
            timeout_us: cfg.host.timeout_ms * 1000,
            busy_poll: cfg.general.ultra_low_latency,
            tick: Duration::from_millis(20),
        };
        let init = thread_init(cfg.general.realtime_priority);
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(HostStatus::default());
        let mut side = HostSide::new(inj);
        if let Some(p) = pads {
            side = side.with_pads(p);
        }
        let shared = side.shared();
        // Injection runs on its own thread: a game or anti-cheat that slows
        // SendInput down must not stop the host from answering the client.
        let (worker, queue) = {
            let init = Arc::clone(&init);
            InjectWorker::spawn(side, |h| h.injector().errors(), move || init("inyección"))?
        };
        let thread = {
            let (stop, st) = (Arc::clone(&stop), Arc::clone(&status));
            let mut acceptor = acceptor;
            let mut worker = worker;
            std::thread::Builder::new()
                .name("inputlink-host".into())
                .spawn(move || {
                    init("host");
                    let mut net = QueuedHost::new(queue);
                    let r = inputlink_net::run_host(
                        &sock,
                        &mut BoxedAcceptor(&mut *acceptor),
                        opts,
                        &mut net,
                        &stop,
                        &st,
                    );
                    // Injects what is left (including the session end, which
                    // releases every key) and drops the injector.
                    worker.stop();
                    r.map_err(|e| {
                        error!("error de red en el host: {e}");
                        e.to_string()
                    })
                })?
        };
        info!(%addr, name = %cfg.host.name, "host escuchando");
        Ok(Self {
            stop,
            thread: Some(thread),
            status,
            shared,
            view,
            _mdns: mdns_handle,
        })
    }

    /// Still running?
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Ask to stop (non-blocking).
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Stop handle for signal handlers.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Stop and wait for the host thread.
    pub fn stop(&mut self) -> Result<(), AnyError> {
        self.request_stop();
        match self.thread.take() {
            Some(t) => {
                let r = t
                    .join()
                    .map_err(|_| -> AnyError { "el hilo del host terminó con pánico".into() })?;
                info!(
                    paquetes = self.status.packets.load(Ordering::Relaxed),
                    rechazados = self.status.rejected.load(Ordering::Relaxed),
                    "host detenido"
                );
                r.map_err(Into::into)
            }
            None => Ok(()),
        }
    }

    /// Block until stopped from elsewhere (signal), then clean up.
    pub fn wait(mut self) -> Result<(), AnyError> {
        while self.is_running() {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.stop()
    }
}

impl Drop for HostService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

struct BoxedAcceptor<'a>(&'a mut dyn Acceptor);

impl Acceptor for BoxedAcceptor<'_> {
    fn on_handshake(
        &mut self,
        peer: SocketAddr,
        hdr: &inputlink_core::codec::Header,
        body: &[u8],
        out: &mut [u8],
    ) -> inputlink_net::handshake::HsOutcome {
        self.0.on_handshake(peer, hdr, body, out)
    }
    fn implicit_cipher(&self) -> Option<Arc<dyn inputlink_net::PacketCipher>> {
        self.0.implicit_cipher()
    }
}

// ---------------------------------------------------------------- client ---

/// Build the Noise connector from the trust store, mapping hosts whose IP
/// changed (recognised by their mDNS key).
pub fn noise_connector(
    dir: &std::path::Path,
    targets: &[Target],
) -> Result<NoiseConnector, AnyError> {
    let id = trust::identity(dir)?;
    let mut known = trust::known_hosts(dir)?;
    for t in targets {
        if known.contains_key(&t.addr) {
            continue;
        }
        let moved: Option<HostKey> = t
            .mdns_key
            .and_then(|k| known.values().find(|h| h.pinned == Some(k)).cloned());
        match moved {
            Some(h) => {
                info!(addr = %t.addr, "host emparejado con IP nueva (mDNS)");
                known.insert(t.addr, h);
            }
            None => {
                warn!(host = %t.addr, "host no emparejado: `inputlink pair {} <CÓDIGO>`", t.addr)
            }
        }
    }
    Ok(NoiseConnector::new(id, &client_name(), known, None))
}

/// This machine's name (sent to the host during the handshake).
pub fn client_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cliente".into())
}

/// A running client.
pub struct ClientService {
    ctl: Arc<CaptureControl>,
    link: Option<ClientLink>,
    capture: Option<JoinHandle<Result<(), String>>>,
    pads: Option<JoinHandle<()>>,
    /// Link status (for diagnosis).
    pub status: Arc<LinkStatus>,
    /// Pipeline state for a UI.
    pub shared: Arc<ClientShared>,
    /// Hosts, in hotkey order.
    pub targets: Vec<SocketAddr>,
}

impl ClientService {
    /// Open capture (fails fast on permissions), then the link, then run.
    pub fn start<C: Connector>(
        cfg: &Config,
        targets: Vec<SocketAddr>,
        connector: C,
    ) -> Result<Self, AnyError> {
        let init = thread_init(cfg.general.realtime_priority);
        let ctl = Arc::new(CaptureControl::default());
        let backend = BackendOptions {
            devices: cfg.client.devices.clone(),
            screen: None,
        };
        let mut capture = inputlink_platform::native_capture(Arc::clone(&ctl), &backend)?;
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
        let link = ClientLink::start(
            sock,
            targets.clone(),
            connector,
            opts,
            Some(Arc::clone(&init)),
        )?;
        let status = Arc::clone(link.status());
        let mut pipeline = Pipeline::new(
            &cfg.client,
            Arc::clone(&ctl),
            link.sender(),
            Arc::clone(&status),
        )?;
        let shared = pipeline.shared();
        shared
            .pads_enabled
            .store(cfg.client.gamepad, Ordering::Release);
        let pads = {
            let (tx, ctl, sh) = (link.sender(), Arc::clone(&ctl), Arc::clone(&shared));
            let init = Arc::clone(&init);
            std::thread::Builder::new()
                .name("inputlink-pads".into())
                .spawn(move || {
                    init("pads");
                    crate::pads::run(tx, ctl, sh);
                })?
        };
        let capture = std::thread::Builder::new()
            .name("inputlink-capture".into())
            .spawn(move || {
                init("capture");
                let r = capture.run(&mut pipeline);
                drop(pipeline);
                r.map_err(|e| e.to_string())
            })?;
        info!(
            toggle = %cfg.client.hotkeys.toggle,
            panic = %cfg.client.hotkeys.panic,
            "cliente listo"
        );
        Ok(Self {
            ctl,
            link: Some(link),
            capture: Some(capture),
            pads: Some(pads),
            status,
            shared,
            targets,
        })
    }

    /// Capture still running?
    pub fn is_running(&self) -> bool {
        self.capture.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Capture control (stop from a signal handler).
    pub fn control(&self) -> Arc<CaptureControl> {
        Arc::clone(&self.ctl)
    }

    /// Stop capture (releases grab/lock) and the link.
    pub fn stop(&mut self) -> Result<(), AnyError> {
        self.ctl.stop();
        let r = match self.capture.take() {
            Some(t) => t
                .join()
                .map_err(|_| -> AnyError { "el hilo de captura terminó con pánico".into() })?
                .map_err(Into::into),
            None => Ok(()),
        };
        self.join_pads();
        if let Some(l) = self.link.take() {
            l.shutdown();
        }
        r
    }

    fn join_pads(&mut self) {
        if let Some(t) = self.pads.take() {
            let _ = t.join();
        }
    }

    /// Block until capture ends (signal), then clean up.
    pub fn wait(mut self) -> Result<(), AnyError> {
        if let Some(t) = self.capture.take() {
            let r = t
                .join()
                .map_err(|_| -> AnyError { "el hilo de captura terminó con pánico".into() })?;
            self.ctl.stop();
            self.join_pads();
            if let Some(l) = self.link.take() {
                l.shutdown();
            }
            return r.map_err(Into::into);
        }
        self.stop()
    }
}

impl Drop for ClientService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Start a client with Noise (or insecure) for these targets.
pub fn start_client(
    cfg: &Config,
    dir: &std::path::Path,
    targets: &[Target],
    insecure: bool,
) -> Result<ClientService, AnyError> {
    let addrs: Vec<SocketAddr> = targets.iter().map(|t| t.addr).collect();
    if insecure {
        warn!("--insecure: tráfico SIN cifrar ni autenticar");
        return ClientService::start(cfg, addrs, NullConnector);
    }
    let conn = noise_connector(dir, targets)?;
    ClientService::start(cfg, addrs, conn)
}

// ------------------------------------------------------------------ pair ---

/// Result of a successful pairing.
#[derive(Clone, Debug)]
pub struct Paired {
    /// Host display name.
    pub host_name: String,
    /// Host key fingerprint.
    pub fingerprint: String,
}

/// Pair with the host at `addr` using the code it shows; stores the pin.
pub fn pair(dir: &std::path::Path, addr: SocketAddr, code: &str) -> Result<Paired, AnyError> {
    let code = PairingCode::parse(code).ok_or(
        "código inválido: son 26 caracteres (letras A-Z y números 2-7); los guiones son opcionales",
    )?;
    let id = trust::identity(dir)?;
    let mut hosts = HashMap::new();
    hosts.insert(
        addr,
        HostKey {
            psk: code.psk(),
            pinned: None,
        },
    );
    let pinned = Arc::new(Mutex::new(None));
    let p2 = Arc::clone(&pinned);
    let mut conn = NoiseConnector::new(
        id,
        &client_name(),
        hosts,
        Some(Box::new(move |_, k| {
            if let Ok(mut g) = p2.lock() {
                *g = Some(k);
            }
        })),
    );
    let c = inputlink_net::noise::connect_once(&mut conn, addr, Duration::from_secs(5)).map_err(
        |_| -> AnyError {
            format!(
                "No se pudo emparejar con {addr}. O el código no es el que muestra el host \
                 (revisalo letra por letra), o el host no responde:\n{}",
                crate::diag::no_answer(addr)
            )
            .into()
        },
    )?;
    let host_key = pinned
        .lock()
        .ok()
        .and_then(|g| *g)
        .ok_or("el host no presentó su clave")?;
    trust::save_known_host(
        dir,
        addr,
        &HostKey {
            psk: code.psk(),
            pinned: Some(host_key),
        },
    )?;
    Ok(Paired {
        host_name: c.host.map(|h| h.name().to_owned()).unwrap_or_default(),
        fingerprint: fingerprint(&host_key),
    })
}
