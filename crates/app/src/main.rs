//! `inputlink` binary.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use inputlink::config::{self, Config};
use inputlink::run::{self, AnyError, HostBackend};
use inputlink_net::bench::{E2eParams, run_e2e};
use inputlink_net::{ClientOptions, NullAcceptor, NullConnector};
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
            if !insecure {
                return Err("el cifrado Noise llega en la Fase 7: por ahora usá --insecure".into());
            }
            tracing::warn!("--insecure: tráfico SIN cifrar ni autenticar");
            run::run_client(&cfg, targets, NullConnector)
        }
        Cmd::Host {
            listen,
            dry_run,
            insecure,
        } => {
            let listen = listen.unwrap_or_else(|| cfg.host.listen.clone());
            let backend = if dry_run {
                HostBackend::DryRun
            } else {
                HostBackend::Native
            };
            if !insecure {
                return Err("el cifrado Noise llega en la Fase 7: por ahora usá --insecure".into());
            }
            tracing::warn!("--insecure: cualquiera en la red puede inyectar entrada");
            run::run_host(&cfg, &listen, NullAcceptor, backend)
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
            let r = run_e2e(p, NullConnector, NullAcceptor, init)?;
            println!("[sin cifrado] mouse : {}", r.motion);
            println!("[sin cifrado] teclas: {}", r.keys);
            println!(
                "paquetes={} fusionados={} srtt={}µs",
                r.packets, r.merged, r.srtt_us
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

#[allow(dead_code)]
fn _assert_send() {
    fn is_send<T: Send>() {}
    is_send::<Arc<inputlink_net::LinkStatus>>();
}
