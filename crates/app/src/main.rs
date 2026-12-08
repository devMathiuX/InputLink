//! `inputlink` binary.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use inputlink::config::{self, Config};
use inputlink::run::{self, AnyError, HostBackend};
use inputlink::trust;
use inputlink_core::codec::HostInfo;
use inputlink_net::bench::{E2eParams, E2eReport, run_e2e};
use inputlink_net::noise::{HostKey, connect_once, fingerprint};
use inputlink_net::{
    ClientOptions, Identity, NoiseAcceptor, NoiseConnector, NullAcceptor, NullConnector,
    PairingCode,
};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "inputlink",
    version,
    about = "Teclado y mouse remotos de baja latencia para gaming"
)]
struct Cli {
    /// Archivo de configuración.
    #[arg(long, short, global = true)]
    config: Option<PathBuf>,
    /// Nivel de log (pisa la config; RUST_LOG pisa ambos).
    #[arg(long, global = true)]
    log: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Controlar otra(s) máquina(s) con este teclado y mouse.
    Client {
        /// Host(s) `IP[:PUERTO]` o `mdns:NOMBRE` (pisa [[client.hosts]]).
        #[arg(long = "host", short = 'H')]
        hosts: Vec<String>,
        /// Sin cifrado ni autenticación (solo desarrollo, red de confianza).
        #[arg(long)]
        insecure: bool,
    },
    /// Dejarse controlar por un cliente emparejado.
    Host {
        /// Dirección de escucha (pisa host.listen).
        #[arg(long)]
        listen: Option<String>,
        /// No inyectar nada; solo loguear (probar sin permisos).
        #[arg(long)]
        dry_run: bool,
        /// Sin cifrado ni autenticación (solo desarrollo, red de confianza).
        #[arg(long)]
        insecure: bool,
        /// Abrir una ventana de emparejamiento: muestra el código y acepta
        /// clientes nuevos que lo conozcan durante `--pair-minutes`.
        #[arg(long)]
        pair: bool,
        /// Duración de la ventana de emparejamiento.
        #[arg(long, default_value_t = 5)]
        pair_minutes: u64,
        /// Generar un código nuevo (los clientes ya emparejados deben volver
        /// a emparejar).
        #[arg(long)]
        new_code: bool,
    },
    /// Emparejar este cliente con un host que está en `host --pair`.
    Pair {
        /// `IP[:PUERTO]` del host.
        host: String,
        /// Código que muestra el host (`XXXXX-XXXXX-XXXXX-XXXXX-XXXXXX`).
        code: String,
    },
    /// Mostrar la huella de este equipo y los pares conocidos.
    Trust,
    /// Buscar hosts InputLink en la red local (mDNS).
    Discover {
        /// Segundos de búsqueda.
        #[arg(long, default_value_t = 3)]
        secs: u64,
    },
    /// Medir latencia extremo a extremo en loopback (sin APIs de entrada).
    Bench {
        /// Eventos de movimiento.
        #[arg(long, default_value_t = 20_000)]
        events: usize,
        /// Frecuencia del mouse simulado (Hz).
        #[arg(long, default_value_t = 1000)]
        rate: u32,
        /// Coalescing (µs).
        #[arg(long, default_value_t = 0)]
        coalesce: u32,
        /// Busy-poll (modo ultra low latency).
        #[arg(long)]
        busy: bool,
    },
    /// Listar los nombres de teclas válidos para los atajos.
    Keys,
    /// Imprimir una configuración de ejemplo comentada.
    ExampleConfig,
}

fn init_logging(level: &str) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn main() {
    if let Err(e) = real_main() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<(), AnyError> {
    let cli = Cli::parse();
    let path = cli.config.clone().unwrap_or_else(config::default_path);
    let cfg = Config::load(&path)?;
    init_logging(cli.log.as_deref().unwrap_or(&cfg.general.log_level));
    run::install_panic_safety();

    match cli.cmd {
        Cmd::Client { hosts, insecure } => {
            let targets = run::client_targets(&cfg, &hosts)?;
            let addrs: Vec<_> = targets.iter().map(|t| t.addr).collect();
            if insecure {
                tracing::warn!("--insecure: tráfico SIN cifrar ni autenticar");
                return run::run_client(&cfg, addrs, NullConnector);
            }
            let dir = trust::state_dir(&cfg, &path);
            let id = trust::identity(&dir)?;
            let mut known = trust::known_hosts(&dir)?;
            for t in &targets {
                if known.contains_key(&t.addr) {
                    continue;
                }
                // Paired host that changed IP: recognised by its mDNS key
                // (the handshake still verifies it against the pin).
                let moved = t
                    .mdns_key
                    .and_then(|k| known.values().find(|h| h.pinned == Some(k)).cloned());
                match moved {
                    Some(h) => {
                        tracing::info!(addr = %t.addr, "host emparejado con IP nueva (mDNS)");
                        known.insert(t.addr, h);
                    }
                    None => tracing::warn!(
                        host = %t.addr,
                        "host no emparejado: `inputlink pair {} <CÓDIGO>`",
                        t.addr
                    ),
                }
            }
            let name = client_name();
            let conn = NoiseConnector::new(id, &name, known, None);
            run::run_client(&cfg, addrs, conn)
        }
        Cmd::Pair { host, code } => pair(&cfg, &path, &host, &code),
        Cmd::Trust => show_trust(&cfg, &path),
        Cmd::Discover { secs } => {
            let found = inputlink::mdns::browse(Duration::from_secs(secs), |_| false)?;
            if found.is_empty() {
                println!("no se encontraron hosts (¿mdns = true en el host? ¿UDP 5353 abierto?)");
            }
            for f in found {
                let fp = f.key.map_or_else(|| "-".into(), |k| fingerprint(&k));
                println!("{:<24} {:<22} huella {fp}", f.name, f.addr);
            }
            Ok(())
        }
        Cmd::Host {
            listen,
            dry_run,
            insecure,
            pair,
            pair_minutes,
            new_code,
        } => {
            let listen = listen.unwrap_or_else(|| cfg.host.listen.clone());
            let backend = if dry_run {
                HostBackend::DryRun
            } else {
                HostBackend::Native
            };
            if insecure {
                tracing::warn!("--insecure: cualquiera en la red puede inyectar entrada");
                return run::run_host(&cfg, &listen, |_| NullAcceptor, backend);
            }
            let dir = trust::state_dir(&cfg, &path);
            let id = trust::identity(&dir)?;
            let code = trust::pairing_code(&dir, pair, new_code)?;
            let authorized = trust::authorized_clients(&dir)?;
            tracing::info!(
                huella = %fingerprint(&id.public),
                clientes = authorized.len(),
                "Noise XXpsk0 activo"
            );
            if pair {
                println!();
                println!("  ┌──────────────────────────────────────────────────┐");
                println!("  │  Código de emparejamiento:                       │");
                println!("  │      {code}              │");
                println!("  │  Huella del host: {:<31}│", fingerprint(&id.public));
                println!("  │  Ventana abierta {pair_minutes:>3} min. En el cliente:         │");
                println!("  │    inputlink pair <IP de este equipo> <código>   │");
                println!("  └──────────────────────────────────────────────────┘");
                println!();
            } else if authorized.is_empty() {
                tracing::warn!("no hay clientes emparejados: ejecutá `inputlink host --pair`");
            }
            let host_name = cfg.host.name.clone();
            let _mdns = if cfg.host.mdns {
                let port = config::resolve(&listen)
                    .map(|a| a.port())
                    .unwrap_or(config::DEFAULT_PORT);
                match inputlink::mdns::announce(&host_name, port, &id.public) {
                    Ok(a) => {
                        tracing::info!(nombre = %host_name, "anunciado por mDNS");
                        Some(a)
                    }
                    Err(e) => {
                        tracing::warn!("mDNS no disponible: {e}");
                        None
                    }
                }
            } else {
                None
            };
            run::run_host(
                &cfg,
                &listen,
                move |(w, h)| {
                    let info = HostInfo::new(w, h, &host_name);
                    let mut acc = NoiseAcceptor::new(id, &code, info, authorized);
                    if pair {
                        acc.open_pairing(
                            Duration::from_secs(pair_minutes * 60),
                            Box::new(move |k, n| {
                                tracing::warn!(cliente = n, huella = %fingerprint(&k), "✔ cliente emparejado");
                                if let Err(e) = trust::add_authorized_client(&dir, &k, n) {
                                    tracing::error!("no se pudo guardar el cliente: {e}");
                                }
                            }),
                        );
                    }
                    acc
                },
                backend,
            )
        }
        Cmd::Bench {
            events,
            rate,
            coalesce,
            busy,
        } => {
            let mut client = ClientOptions {
                busy_poll: busy,
                ..ClientOptions::default()
            };
            client.timing.coalesce_us = u64::from(coalesce);
            let p = E2eParams {
                events,
                rate_hz: rate,
                key_every: 20,
                client,
                host_busy_poll: busy,
            };
            let init = Some(run::thread_init(cfg.general.realtime_priority));
            println!(
                "InputLink bench: {events} eventos a {rate} Hz, coalesce={coalesce}µs, busy={busy}"
            );
            let r = run_e2e(p, NullConnector, NullAcceptor, init.clone())?;
            print_report("sin cifrado", &r);
            let code = PairingCode::generate()?;
            let conn = NoiseConnector::any_host(Identity::generate()?, "bench", code.psk());
            let mut acc = NoiseAcceptor::new(
                Identity::generate()?,
                &code,
                HostInfo::new(1920, 1080, "bench"),
                Default::default(),
            );
            acc.open_pairing(Duration::from_secs(3600), Box::new(|_, _| {}));
            let rn = run_e2e(p, conn, acc, init)?;
            print_report("Noise", &rn);
            println!(
                "overhead del cifrado (p50): {:+.1} µs",
                (rn.motion.p50 as f64 - r.motion.p50 as f64) / 1000.0
            );
            Ok(())
        }
        Cmd::Keys => {
            for row in inputlink_core::keymap::KEYMAP {
                println!("{}", row.name);
            }
            println!("mouse1 mouse2 mouse3 mouse4 mouse5");
            println!("modificadores: ctrl shift alt meta (l*/r* para un lado; altgr = ralt)");
            Ok(())
        }
        Cmd::ExampleConfig => {
            print!("{}", config::EXAMPLE);
            Ok(())
        }
    }
}

fn print_report(label: &str, r: &E2eReport) {
    println!("[{label}] mouse : {}", r.motion);
    println!("[{label}] teclas: {}", r.keys);
    println!(
        "[{label}] paquetes={} fusionados={} srtt={}µs",
        r.packets, r.merged, r.srtt_us
    );
}

fn client_name() -> String {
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

fn pair(cfg: &Config, path: &Path, host: &str, code: &str) -> Result<(), AnyError> {
    let addr = config::resolve(host).map_err(|e| format!("{host}: {e}"))?;
    let code = PairingCode::parse(code)
        .ok_or("código inválido: son 26 caracteres A-Z/2-7 (los guiones son opcionales)")?;
    let dir = trust::state_dir(cfg, path);
    let id = trust::identity(&dir)?;
    let mut hosts = std::collections::HashMap::new();
    hosts.insert(
        addr,
        HostKey {
            psk: code.psk(),
            pinned: None,
        },
    );
    let pinned = Arc::new(std::sync::Mutex::new(None));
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
    let c = connect_once(&mut conn, addr, Duration::from_secs(5))?;
    let host_key = pinned
        .lock()
        .ok()
        .and_then(|g| *g)
        .ok_or("el host no presentó su clave")?;
    trust::save_known_host(
        &dir,
        addr,
        &HostKey {
            psk: code.psk(),
            pinned: Some(host_key),
        },
    )?;
    let name = c.host.map(|h| h.name().to_owned()).unwrap_or_default();
    println!("✔ emparejado con {name} ({addr})");
    println!(
        "  huella del host: {} (compará con la que muestra el host)",
        fingerprint(&host_key)
    );
    println!(
        "  Nota: si el host no tenía la ventana abierta (`host --pair`), te va a rechazar al conectar."
    );
    Ok(())
}

fn show_trust(cfg: &Config, path: &Path) -> Result<(), AnyError> {
    let dir = trust::state_dir(cfg, path);
    let id = trust::identity(&dir)?;
    println!("directorio: {}", dir.display());
    println!("huella de este equipo: {}", fingerprint(&id.public));
    let clients = trust::authorized_clients(&dir)?;
    if !clients.is_empty() {
        println!("clientes autorizados (host):");
        for (k, n) in clients {
            println!("  {}  {n}", fingerprint(&k));
        }
    }
    let hosts = trust::known_hosts(&dir)?;
    if !hosts.is_empty() {
        println!("hosts emparejados (cliente):");
        for (a, k) in hosts {
            let f = k
                .pinned
                .map_or_else(|| "(sin fijar)".into(), |p| fingerprint(&p));
            println!("  {a}  {f}");
        }
    }
    Ok(())
}

#[allow(dead_code)]
fn _assert_send() {
    fn is_send<T: Send>() {}
    is_send::<Arc<inputlink_net::LinkStatus>>();
}
