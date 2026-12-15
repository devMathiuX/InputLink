//! `inputlink` binary.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use inputlink::config::{self, Config};
use inputlink::run::{self, AnyError, HostBackend};
use inputlink::{service, trust};
use inputlink_core::codec::HostInfo;
use inputlink_net::bench::{E2eParams, E2eReport, run_e2e};
use inputlink_net::noise::fingerprint;
use inputlink_net::{
    ClientOptions, Identity, NoiseAcceptor, NoiseConnector, NullAcceptor, NullConnector,
    PairingCode,
};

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
    /// Sin subcomando abre la aplicación gráfica.
    #[command(subcommand)]
    cmd: Option<Cmd>,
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
    /// Abrir la aplicación gráfica.
    #[cfg(feature = "gui")]
    Gui,
    /// Buscar una versión nueva en GitHub e instalarla.
    #[cfg(feature = "updates")]
    Actualizar {
        /// Solo avisar si hay una versión nueva; no descargar nada.
        #[arg(long)]
        solo_ver: bool,
    },
    /// Mostrar las IP de este equipo (lo que hay que poner en el cliente).
    Ip,
    /// Linux: dar acceso al teclado/mouse (/dev/input) y a /dev/uinput.
    /// Instala la regla udev; pide la contraseña una vez.
    Permisos,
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

fn main() {
    if let Err(e) = real_main() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// `inputlink` with no subcommand: start the graphical app.
///
/// Where the installed app is a separate executable it is launched detached,
/// so the terminal comes back at once and the OS sees the real app (Windows:
/// no console window; macOS: the `.app` bundle, which owns the Accessibility
/// and Input Monitoring permissions). Otherwise the window runs in-process.
#[cfg(feature = "gui")]
fn open_app() -> Result<(), AnyError> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(launched) = launch_installed_app(&exe)
    {
        return launched;
    }
    inputlink::gui_main()
}

#[cfg(not(feature = "gui"))]
fn open_app() -> Result<(), AnyError> {
    use clap::CommandFactory;
    Cli::command().print_help()?;
    Ok(())
}

/// Windows: `inputlink-gui.exe` next to this binary.
#[cfg(all(feature = "gui", windows))]
fn launch_installed_app(exe: &Path) -> Option<Result<(), AnyError>> {
    use std::process::{Command, Stdio};
    let gui = exe.with_file_name("inputlink-gui.exe");
    if !gui.is_file() {
        return None;
    }
    let spawned = Command::new(&gui)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    Some(
        spawned
            .map(|_| ())
            .map_err(|e| format!("no se pudo abrir {}: {e}", gui.display()).into()),
    )
}

/// macOS: the `.app` bundle this binary lives in (also through the
/// `/usr/local/bin/inputlink` symlink the installer creates).
#[cfg(all(feature = "gui", target_os = "macos"))]
fn launch_installed_app(exe: &Path) -> Option<Result<(), AnyError>> {
    let exe = exe.canonicalize().ok()?;
    let bundle = exe.ancestors().find(|p| {
        p.extension().is_some_and(|e| e == "app") && p.join("Contents/Info.plist").is_file()
    })?;
    let status = std::process::Command::new("open").arg(bundle).status();
    Some(match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("open {} terminó con error ({s})", bundle.display()).into()),
        Err(e) => Err(format!("no se pudo abrir {}: {e}", bundle.display()).into()),
    })
}

/// Linux and others: the window runs in this process.
#[cfg(all(feature = "gui", not(any(windows, target_os = "macos"))))]
fn launch_installed_app(_exe: &Path) -> Option<Result<(), AnyError>> {
    None
}

/// `inputlink actualizar`.
#[cfg(feature = "updates")]
fn self_update(check_only: bool) -> Result<(), AnyError> {
    use inputlink::update;
    use std::sync::atomic::AtomicU64;
    println!("versión instalada: {}", update::CURRENT);
    let Some(u) = update::check()? else {
        println!("ya tenés la última versión");
        return Ok(());
    };
    println!("hay una versión nueva: {} ({})", u.version, u.page);
    if check_only {
        return Ok(());
    }
    let Some((_, asset)) = &u.installer else {
        println!(
            "no hay instalador automático para esta instalación: bajala de {}",
            u.page
        );
        return Ok(());
    };
    println!(
        "descargando {} ({:.1} MB)...",
        asset.name,
        asset.size as f64 / 1e6
    );
    let (kind, path) = update::download(&u, &AtomicU64::new(0))?;
    println!("verificado (SHA-256). Abriendo el instalador...");
    update::launch(kind, &path)?;
    Ok(())
}

fn real_main() -> Result<(), AnyError> {
    let cli = Cli::parse();
    // Plain `inputlink` (what the installers put on the PATH) opens the app.
    let Some(cmd) = cli.cmd else {
        return open_app();
    };
    let path = cli.config.clone().unwrap_or_else(config::default_path);
    let cfg = Config::load(&path)?;
    run::init_logging(cli.log.as_deref().unwrap_or(&cfg.general.log_level), None);
    run::install_panic_safety();

    match cmd {
        Cmd::Client { hosts, insecure } => {
            let targets = run::client_targets(&cfg, &hosts)?;
            let dir = trust::state_dir(&cfg, &path);
            let svc = service::start_client(&cfg, &dir, &targets, insecure)?;
            let ctl = svc.control();
            run::set_ctrlc(move || ctl.stop());
            watch_client(&svc, targets[0].addr);
            svc.wait()
        }
        Cmd::Pair { host, code } => pair(&cfg, &path, &host, &code),
        Cmd::Trust => show_trust(&cfg, &path),
        #[cfg(feature = "gui")]
        Cmd::Gui => inputlink::gui_main(),
        #[cfg(feature = "updates")]
        Cmd::Actualizar { solo_ver } => self_update(solo_ver),
        Cmd::Ip => {
            let listen_addr = config::resolve(&cfg.host.listen)
                .map_err(|e| format!("{}: {e}", cfg.host.listen))?;
            let addrs = inputlink::netinfo::host_addresses(listen_addr);
            print!(
                "{}",
                inputlink::netinfo::host_banner(
                    &cfg.host.name,
                    listen_addr,
                    &addrs,
                    cfg.host.mdns,
                    None
                )
            );
            Ok(())
        }
        Cmd::Permisos => {
            use inputlink::linux_perms as lp;
            if !cfg!(target_os = "linux") {
                println!("solo hace falta en Linux: en este sistema no hay nada que hacer");
                return Ok(());
            }
            println!(
                "instalando {} (te va a pedir la contraseña)...",
                lp::RULES_PATH
            );
            lp::fix()?;
            let a = lp::access();
            println!(
                "teclado/mouse (cliente): {}\n/dev/uinput (host): {}",
                if a.client_ok() { "OK" } else { "sin acceso" },
                if a.write_uinput { "OK" } else { "sin acceso" },
            );
            if !(a.client_ok() && a.write_uinput) {
                println!(
                    "si sigue sin acceso: cerrá sesión y volvé a entrar (o reiniciá). \
                     Por SSH, agregá tu usuario al grupo input: sudo usermod -aG input $USER"
                );
            }
            Ok(())
        }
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
            let security = if insecure {
                service::HostSecurity::Insecure
            } else {
                service::HostSecurity::Noise {
                    dir: trust::state_dir(&cfg, &path),
                    pair_for: pair.then(|| Duration::from_secs(pair_minutes * 60)),
                    new_code,
                }
            };
            let svc = service::HostService::start(&cfg, &listen, backend, security)?;
            print_host_view(&cfg, &svc.view);
            let stop = svc.stop_flag();
            run::set_ctrlc(move || stop.store(true, std::sync::atomic::Ordering::Release));
            svc.wait()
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

fn print_host_view(cfg: &Config, v: &service::HostView) {
    let code = v.code.map(|c| c.to_string());
    let pairing = v.pairing_until.is_some();
    print!(
        "{}",
        inputlink::netinfo::host_banner(
            &cfg.host.name,
            v.listen,
            &v.addrs,
            v.mdns,
            if pairing { code.as_deref() } else { None },
        )
    );
    if let Some(c) = &code {
        println!("  Código de emparejamiento: {c}");
    }
    if let Some(f) = &v.fingerprint {
        println!("  Huella del host:          {f}");
    }
    match v.pairing_until {
        Some(t) => println!(
            "  Ventana de emparejamiento abierta {} min.",
            (t - std::time::Instant::now()).as_secs().div_ceil(60)
        ),
        None if v.code.is_some() => {
            println!("  Clientes emparejados: {}", v.clients.len());
            println!("  (para sumar otro: inputlink host --pair)");
        }
        None => println!("  ⚠ modo --insecure: agregá --insecure también en el cliente"),
    }
    if let inputlink::firewall::Status::NeedsAdmin(cmd) = &v.firewall {
        println!();
        println!(
            "  ⚠ Firewall: para que los clientes lleguen, ejecutá UNA vez como administrador:"
        );
        println!("    {cmd}");
    }
    println!();
}

/// Log plain-language connection changes until the capture stops.
fn watch_client(svc: &service::ClientService, target: std::net::SocketAddr) {
    use inputlink::diag::{Diagnoser, Health, Sample};
    let status = Arc::clone(&svc.status);
    let ctl = svc.control();
    let hotkey = "Ctrl+Alt+Espacio";
    std::thread::spawn(move || {
        let mut d = Diagnoser::new(target, std::time::Instant::now());
        let mut last = Health::Connecting;
        let mut last_print = std::time::Instant::now();
        while !ctl.stopped() {
            let h = d.update(&Sample::of(&status), std::time::Instant::now());
            let repeat =
                matches!(h, Health::Problem(_)) && last_print.elapsed() > Duration::from_secs(30);
            if h != last || repeat {
                match &h {
                    Health::Up => {
                        tracing::info!("✔ conectado al host. Usá {hotkey} para controlarlo")
                    }
                    Health::Problem(m) => tracing::warn!("{m}"),
                    Health::Connecting => {}
                }
                last = h;
                last_print = std::time::Instant::now();
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}

fn print_report(label: &str, r: &E2eReport) {
    println!("[{label}] mouse : {}", r.motion);
    println!("[{label}] teclas: {}", r.keys);
    println!(
        "[{label}] paquetes={} fusionados={} srtt={}µs",
        r.packets, r.merged, r.srtt_us
    );
}

fn pair(cfg: &Config, path: &Path, host: &str, code: &str) -> Result<(), AnyError> {
    let addr = config::resolve(host).map_err(|e| format!("{host}: {e}"))?;
    let dir = trust::state_dir(cfg, path);
    let p = service::pair(&dir, addr, code)?;
    println!("✔ emparejado con {} ({addr})", p.host_name);
    println!(
        "  huella del host: {} (compará con la que muestra el host)",
        p.fingerprint
    );
    println!("  Ahora: inputlink client -H {host}");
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
