//! Graphical app (egui). Everything heavy runs in [`crate::service`]; this
//! module only starts/stops services and reads their atomics, 4 times per
//! second at most.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use tracing::Level;

use crate::client::{SENS_MAX, SENS_MIN};
use crate::config::{self, Config};
use crate::diag::{Diagnoser, Health, Sample};
use crate::firewall;
use crate::linux_perms;
use crate::logbuf::LogBuffer;
use crate::mdns::{self, Found};
use crate::netinfo;
use crate::run::{AnyError, HostBackend, Target};
use crate::service::{self, ClientService, HostSecurity, HostService};
use crate::trust;

const GREEN: Color32 = Color32::from_rgb(0x2e, 0x9e, 0x4f);
const RED: Color32 = Color32::from_rgb(0xd0, 0x3b, 0x3b);
const AMBER: Color32 = Color32::from_rgb(0xc8, 0x8a, 0x10);
const REFRESH: Duration = Duration::from_millis(250);

/// Launch the window (blocks until closed).
pub fn run(cfg: Config, cfg_path: PathBuf, logs: LogBuffer) -> Result<(), AnyError> {
    let dir = trust::state_dir(&cfg, &cfg_path);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("InputLink")
            .with_inner_size([620.0, 720.0])
            .with_min_inner_size([480.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "InputLink",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_zoom_factor(1.15);
            Ok(Box::new(App::new(cfg, dir, logs)))
        }),
    )
    .map_err(|e| -> AnyError { format!("no se pudo abrir la ventana: {e}").into() })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Host,
    Client,
}

enum Screen {
    Choose,
    Host(HostUi),
    Client(ClientUi),
}

struct App {
    cfg: Config,
    dir: PathBuf,
    logs: LogBuffer,
    screen: Screen,
}

fn load_role(dir: &std::path::Path) -> Option<Role> {
    match std::fs::read_to_string(dir.join("gui-role")).ok()?.trim() {
        "host" => Some(Role::Host),
        "client" => Some(Role::Client),
        _ => None,
    }
}

fn save_role(dir: &std::path::Path, r: Option<Role>) {
    let p = dir.join("gui-role");
    match r {
        Some(r) => {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(p, if r == Role::Host { "host" } else { "client" });
        }
        None => {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl App {
    fn new(cfg: Config, dir: PathBuf, logs: LogBuffer) -> Self {
        let mut app = Self {
            cfg,
            dir,
            logs,
            screen: Screen::Choose,
        };
        if let Some(r) = load_role(&app.dir) {
            app.open(r);
        }
        app
    }

    fn open(&mut self, r: Role) {
        save_role(&self.dir, Some(r));
        self.screen = match r {
            Role::Host => Screen::Host(HostUi::start(&self.cfg, &self.dir, None, false)),
            Role::Client => Screen::Client(ClientUi::new(&self.dir)),
        };
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.ctx().request_repaint_after(REFRESH);
        let mut back = false;
        let mut choose = None;
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match &mut self.screen {
                Screen::Choose => choose = choose_ui(ui),
                Screen::Host(h) => back = h.ui(ui, &self.cfg, &self.dir),
                Screen::Client(c) => back = c.ui(ui, &self.cfg, &self.dir),
            });
            ui.add_space(8.0);
            log_ui(ui, &self.logs);
        });
        if let Some(r) = choose {
            self.open(r);
        }
        if back {
            save_role(&self.dir, None);
            self.screen = Screen::Choose; // drops (stops) the service
        }
    }
}

fn big_button(ui: &mut egui::Ui, title: &str, sub: &str) -> bool {
    let text = format!("{title}\n{sub}");
    ui.add_sized(
        [ui.available_width(), 84.0],
        egui::Button::new(RichText::new(text).size(17.0)),
    )
    .clicked()
}

fn choose_ui(ui: &mut egui::Ui) -> Option<Role> {
    ui.add_space(12.0);
    ui.heading(RichText::new("InputLink").size(30.0).strong());
    ui.label("Usá el teclado y el mouse de una computadora en otra, por la red local.");
    ui.add_space(20.0);
    ui.label(
        RichText::new("¿Qué es ESTA computadora?")
            .size(18.0)
            .strong(),
    );
    ui.add_space(8.0);
    let mut r = None;
    if big_button(
        ui,
        "HOST",
        "La que se va a controlar (por ejemplo, la PC donde corre el juego)",
    ) {
        r = Some(Role::Host);
    }
    ui.add_space(10.0);
    if big_button(
        ui,
        "CLIENTE",
        "La que tiene el teclado y el mouse que vas a usar",
    ) {
        r = Some(Role::Client);
    }
    ui.add_space(16.0);
    ui.label(
        RichText::new(
            "Abrí InputLink en las dos computadoras: primero el host, después el cliente.",
        )
        .weak(),
    );
    r
}

fn log_ui(ui: &mut egui::Ui, logs: &LogBuffer) {
    egui::CollapsingHeader::new("Registro (detalles técnicos)")
        .default_open(false)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(160.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for l in logs.lines() {
                        let c = match l.level {
                            Level::ERROR => RED,
                            Level::WARN => AMBER,
                            _ => ui.visuals().text_color(),
                        };
                        ui.label(RichText::new(l.text).monospace().size(11.0).color(c));
                    }
                });
        });
}

fn banner(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .fill(color)
        .inner_margin(12.0)
        .corner_radius(6.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(text)
                    .size(18.0)
                    .strong()
                    .color(Color32::WHITE),
            );
        });
}

fn note(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.5, color))
        .inner_margin(10.0)
        .corner_radius(6.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(color));
        });
}

// ----------------------------------------------------- linux permissions ---

/// Which device the current screen needs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    /// Read /dev/input/event* (client).
    Input,
    /// Write /dev/uinput (host).
    Uinput,
}

/// Result slot filled by the installer thread.
type FixSlot = Arc<Mutex<Option<Result<(), String>>>>;

/// "Arreglar permisos" panel (Linux). Checks access every 2 s (opening the
/// device files is cheap) and runs the pkexec installer off the UI thread.
#[derive(Default)]
struct PermUi {
    access: Option<(Instant, linux_perms::Access)>,
    running: Option<FixSlot>,
    msg: Option<(Color32, String)>,
}

impl PermUi {
    fn ok(&mut self, need: Need) -> bool {
        if !cfg!(target_os = "linux") {
            return true;
        }
        let stale = self
            .access
            .is_none_or(|(t, _)| t.elapsed() > Duration::from_secs(2));
        if stale {
            self.access = Some((Instant::now(), linux_perms::access()));
        }
        let a = self.access.map(|(_, a)| a).unwrap_or_default();
        match need {
            Need::Input => a.client_ok(),
            Need::Uinput => a.write_uinput,
        }
    }

    /// Draws the panel when access is missing. Returns true right after a
    /// successful fix (the caller retries what failed).
    fn ui(&mut self, ui: &mut egui::Ui, need: Need) -> bool {
        let mut fixed = false;
        let done = self
            .running
            .as_ref()
            .and_then(|r| r.lock().ok().and_then(|mut g| g.take()));
        if let Some(r) = done {
            self.running = None;
            self.access = None;
            let ok = self.ok(need);
            self.msg = Some(match r {
                Ok(()) if ok => {
                    fixed = true;
                    (GREEN, "Listo: permisos arreglados.".into())
                }
                Ok(()) => (
                    AMBER,
                    "La regla quedó instalada, pero este usuario todavía no tiene acceso. \
                     Cerrá sesión y volvé a entrar (o reiniciá) y abrí InputLink de nuevo."
                        .into(),
                ),
                Err(e) => (RED, format!("No se pudo: {e}.")),
            });
        }
        if self.running.is_none() && self.ok(need) {
            if let Some((c, m)) = &self.msg
                && *c == GREEN
            {
                note(ui, *c, m);
                ui.add_space(8.0);
            }
            return fixed;
        }

        let what = match need {
            Need::Input => "leer el teclado y el mouse de esta máquina (/dev/input)",
            Need::Uinput => "mover el mouse y escribir en esta máquina (/dev/uinput)",
        };
        note(
            ui,
            AMBER,
            &format!(
                "Linux no deja a InputLink {what}. Se arregla una sola vez: \
                 tocá el botón y poné tu contraseña."
            ),
        );
        ui.add_space(6.0);
        if self.running.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Esperando la contraseña…");
            });
        } else if ui
            .button(RichText::new("Arreglar permisos (pide tu contraseña)").size(16.0))
            .clicked()
        {
            let slot = Arc::new(Mutex::new(None));
            let s2 = Arc::clone(&slot);
            std::thread::spawn(move || {
                let r = linux_perms::fix();
                if let Ok(mut g) = s2.lock() {
                    *g = Some(r);
                }
            });
            self.running = Some(slot);
            self.msg = None;
        }
        if let Some((c, m)) = &self.msg {
            ui.add_space(6.0);
            note(ui, *c, m);
        }
        ui.small(format!(
            "Sin la app: {}. Instala {} (acceso para el usuario frente a la máquina).",
            linux_perms::manual_command(),
            linux_perms::RULES_PATH
        ));
        ui.add_space(8.0);
        fixed
    }
}

fn copy_row(ui: &mut egui::Ui, label: &str, value: &str, size: f32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(14.0));
        ui.label(RichText::new(value).size(size).monospace().strong());
        if ui.button("Copiar").clicked() {
            ui.ctx().copy_text(value.to_owned());
        }
    });
}

// ------------------------------------------------------------------ host ---

struct HostUi {
    svc: Option<HostService>,
    error: Option<String>,
    firewall_msg: Option<String>,
    confirm_new_code: bool,
    perms: PermUi,
}

impl HostUi {
    fn start(
        cfg: &Config,
        dir: &std::path::Path,
        pair_for: Option<Duration>,
        new_code: bool,
    ) -> Self {
        let sec = HostSecurity::Noise {
            dir: dir.to_path_buf(),
            pair_for,
            new_code,
        };
        // INPUTLINK_DRY_RUN=1: show the host screen without injecting
        // (testing without uinput/Accessibility permissions).
        let backend = if std::env::var_os("INPUTLINK_DRY_RUN").is_some() {
            HostBackend::DryRun
        } else {
            HostBackend::Native
        };
        match HostService::start(cfg, &cfg.host.listen, backend, sec) {
            Ok(svc) => Self {
                svc: Some(svc),
                error: None,
                firewall_msg: None,
                confirm_new_code: false,
                perms: PermUi::default(),
            },
            Err(e) => Self {
                svc: None,
                error: Some(e.to_string()),
                firewall_msg: None,
                confirm_new_code: false,
                perms: PermUi::default(),
            },
        }
    }

    fn restart(
        &mut self,
        cfg: &Config,
        dir: &std::path::Path,
        pair_for: Option<Duration>,
        new_code: bool,
    ) {
        if let Some(mut s) = self.svc.take() {
            let _ = s.stop();
        }
        *self = Self::start(cfg, dir, pair_for, new_code);
    }

    /// Returns true to go back to the role chooser.
    fn ui(&mut self, ui: &mut egui::Ui, cfg: &Config, dir: &std::path::Path) -> bool {
        let mut back = false;
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Host").size(24.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cambiar de modo").clicked() {
                    back = true;
                }
            });
        });
        ui.separator();

        let dry = std::env::var_os("INPUTLINK_DRY_RUN").is_some();
        if !dry && self.perms.ui(ui, Need::Uinput) {
            let perms = std::mem::take(&mut self.perms);
            self.restart(cfg, dir, None, false);
            self.perms = perms;
            return back;
        }
        if let Some(e) = &self.error {
            note(ui, RED, &format!("No se pudo iniciar el host:\n\n{e}"));
            ui.add_space(8.0);
            if ui.button("Reintentar").clicked() {
                self.restart(cfg, dir, None, false);
            }
            return back;
        }
        let Some(svc) = &self.svc else { return back };
        if !svc.is_running() {
            note(ui, RED, "El host se detuvo por un error (ver registro).");
            if ui.button("Reiniciar").clicked() {
                self.restart(cfg, dir, None, false);
            }
            return back;
        }

        // Status: being controlled must be impossible to miss.
        let sh = &svc.shared;
        let client = sh.client.lock().map(|c| c.clone()).unwrap_or_default();
        if sh.controlled.load(Ordering::Acquire) {
            banner(
                ui,
                RED,
                &format!("ESTE EQUIPO ESTÁ SIENDO CONTROLADO por «{client}»"),
            );
        } else if sh.connected.load(Ordering::Acquire) {
            banner(
                ui,
                GREEN,
                &format!("«{client}» conectado (todavía no tomó el control)"),
            );
        } else {
            banner(
                ui,
                Color32::from_rgb(0x3a, 0x5f, 0x9e),
                "Esperando a que se conecte el cliente…",
            );
        }
        ui.add_space(12.0);

        let v = &svc.view;
        let port = v.listen.port();
        ui.label(RichText::new("En el cliente, poné esta IP:").size(15.0));
        match v.addrs.first() {
            Some(first) => {
                let ep = netinfo::endpoint(first.ip, port);
                copy_row(ui, "", &ep, 34.0);
                if v.addrs.len() > 1 {
                    ui.label(
                        RichText::new("Otras IP de este equipo (si la de arriba no anda):").weak(),
                    );
                    for a in &v.addrs[1..] {
                        ui.label(
                            RichText::new(format!(
                                "   {}   ({})",
                                netinfo::endpoint(a.ip, port),
                                a.iface
                            ))
                            .monospace(),
                        );
                    }
                }
                if v.mdns {
                    ui.label(
                        RichText::new(format!(
                            "El cliente también lo ve solo en la lista, como «{}».",
                            cfg.host.name
                        ))
                        .weak(),
                    );
                }
            }
            None => note(
                ui,
                AMBER,
                "No se detectó ninguna IP de red local. ¿Está conectado el cable o el Wi-Fi?",
            ),
        }
        ui.add_space(14.0);

        // Pairing.
        let pairing_left = v
            .pairing_until
            .and_then(|t| t.checked_duration_since(Instant::now()));
        if let Some(code) = v.code {
            match pairing_left {
                Some(left) => {
                    ui.label(
                        RichText::new(format!(
                            "Código de emparejamiento (válido {} min más):",
                            left.as_secs().div_ceil(60)
                        ))
                        .size(15.0),
                    );
                    copy_row(ui, "", &code.to_string(), 22.0);
                    ui.label(
                        RichText::new(
                            "En el cliente: elegí este host, escribí el código y tocá «Emparejar». Se hace una sola vez.",
                        )
                        .weak(),
                    );
                }
                None => {
                    ui.label(format!(
                        "Equipos emparejados: {}",
                        if v.clients.is_empty() {
                            "ninguno".to_owned()
                        } else {
                            v.clients
                                .iter()
                                .map(|(n, _)| n.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        }
                    ));
                    if ui
                        .add(egui::Button::new(
                            RichText::new("Emparejar otro equipo").size(16.0),
                        ))
                        .clicked()
                    {
                        self.restart(cfg, dir, Some(Duration::from_secs(10 * 60)), false);
                        return back;
                    }
                }
            }
            if let Some(f) = &v.fingerprint {
                ui.label(
                    RichText::new(format!("Huella de este host: {f}"))
                        .weak()
                        .small(),
                );
            }
        }

        // Firewall.
        if let firewall::Status::NeedsAdmin(_) = &v.firewall {
            ui.add_space(10.0);
            note(
                ui,
                AMBER,
                "El firewall de Windows puede estar bloqueando a InputLink: el cliente no te va a encontrar.",
            );
            if ui
                .add(egui::Button::new(
                    RichText::new("Permitir InputLink en el firewall (pide administrador)")
                        .size(15.0),
                ))
                .clicked()
            {
                self.firewall_msg = Some(match firewall::elevate() {
                    Ok(()) => match firewall::ensure() {
                        firewall::Status::AlreadyAllowed | firewall::Status::Added => {
                            "Listo: el firewall ya deja pasar a InputLink.".into()
                        }
                        _ => "No se pudo verificar la regla. Probá de nuevo.".into(),
                    },
                    Err(e) => format!("No se agregó la regla: {e}"),
                });
            }
        }
        if let Some(m) = &self.firewall_msg {
            ui.label(m);
        }

        ui.add_space(14.0);
        ui.collapsing("Opciones avanzadas", |ui| {
            if self.confirm_new_code {
                ui.label("Los equipos ya emparejados van a tener que volver a emparejar. ¿Seguro?");
                ui.horizontal(|ui| {
                    if ui.button("Sí, generar código nuevo").clicked() {
                        self.restart(cfg, dir, Some(Duration::from_secs(10 * 60)), true);
                    }
                    if ui.button("Cancelar").clicked() {
                        self.confirm_new_code = false;
                    }
                });
            } else if ui.button("Generar un código nuevo").clicked() {
                self.confirm_new_code = true;
            }
        });
        back
    }
}

// ---------------------------------------------------------------- client ---

type PairResult = Arc<Mutex<Option<Result<(SocketAddr, String), String>>>>;

struct ClientUi {
    found: Arc<Mutex<Vec<Found>>>,
    browsing: Arc<AtomicBool>,
    manual: String,
    code: String,
    selected: Option<Target>,
    pairing: Option<PairResult>,
    svc: Option<ClientService>,
    diag: Option<Diagnoser>,
    error: Option<String>,
    sens: f64,
    sens_sent: Option<Instant>,
    perms: PermUi,
}

impl Drop for ClientUi {
    fn drop(&mut self) {
        self.browsing.store(false, Ordering::Release);
    }
}

fn spawn_discovery(found: Arc<Mutex<Vec<Found>>>, run: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while run.load(Ordering::Acquire) {
            if let Ok(list) = mdns::browse(Duration::from_secs(3), |_| false) {
                if let Ok(mut g) = found.lock() {
                    for f in list {
                        match g.iter_mut().find(|x| x.name == f.name) {
                            // Keep the LAN address over loopback/Docker ones.
                            Some(x) if x.addr.ip().is_loopback() || !f.addr.ip().is_loopback() => {
                                *x = f
                            }
                            Some(_) => {}
                            None => g.push(f),
                        }
                    }
                }
            } else {
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    });
}

impl ClientUi {
    fn new(dir: &std::path::Path) -> Self {
        let found = Arc::new(Mutex::new(Vec::new()));
        let browsing = Arc::new(AtomicBool::new(true));
        spawn_discovery(Arc::clone(&found), Arc::clone(&browsing));
        let manual = std::fs::read_to_string(dir.join("gui-last-host"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        Self {
            found,
            browsing,
            manual,
            code: String::new(),
            selected: None,
            pairing: None,
            svc: None,
            diag: None,
            error: None,
            sens: 1.0,
            sens_sent: None,
            perms: PermUi::default(),
        }
    }

    fn is_paired(dir: &std::path::Path, t: &Target) -> bool {
        trust::known_hosts(dir).is_ok_and(|k| {
            k.contains_key(&t.addr)
                || t.mdns_key
                    .is_some_and(|key| k.values().any(|h| h.pinned == Some(key)))
        })
    }

    fn connect(&mut self, cfg: &Config, dir: &std::path::Path, t: Target) {
        let _ = std::fs::write(dir.join("gui-last-host"), t.addr.to_string());
        self.error = None;
        match service::start_client(cfg, dir, &[t], false) {
            Ok(s) => {
                self.sens = s.shared.sensitivity();
                self.svc = Some(s);
                self.diag = Some(Diagnoser::new(t.addr, Instant::now()));
                self.browsing.store(false, Ordering::Release);
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn disconnect(&mut self) {
        if let Some(mut s) = self.svc.take() {
            let _ = s.stop();
        }
        self.diag = None;
        if !self.browsing.swap(true, Ordering::AcqRel) {
            spawn_discovery(Arc::clone(&self.found), Arc::clone(&self.browsing));
        }
    }

    fn start_pair(&mut self, dir: &std::path::Path, t: Target) {
        let res: PairResult = Arc::new(Mutex::new(None));
        let (r2, d, code) = (Arc::clone(&res), dir.to_path_buf(), self.code.clone());
        std::thread::spawn(move || {
            let out = service::pair(&d, t.addr, &code)
                .map(|p| (t.addr, p.host_name))
                .map_err(|e| e.to_string());
            if let Ok(mut g) = r2.lock() {
                *g = Some(out);
            }
        });
        self.selected = Some(t);
        self.pairing = Some(res);
        self.error = None;
    }

    fn ui(&mut self, ui: &mut egui::Ui, cfg: &Config, dir: &std::path::Path) -> bool {
        let mut back = false;
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Cliente").size(24.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cambiar de modo").clicked() {
                    back = true;
                }
            });
        });
        ui.separator();

        if self.svc.is_some() {
            self.connected_ui(ui, cfg);
            return back;
        }
        if self.perms.ui(ui, Need::Input) {
            self.error = None;
        }

        // Pairing in progress / finished.
        let done = self
            .pairing
            .as_ref()
            .and_then(|p| p.lock().ok().and_then(|mut g| g.take()));
        if let Some(r) = done {
            self.pairing = None;
            match r {
                Ok((_, name)) => {
                    tracing::info!("emparejado con «{name}»");
                    if let Some(t) = self.selected {
                        self.code.clear();
                        self.connect(cfg, dir, t);
                        return back;
                    }
                }
                Err(e) => self.error = Some(e),
            }
        }
        if self.pairing.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Emparejando…");
            });
            return back;
        }

        if let Some(e) = &self.error {
            note(ui, RED, e);
            ui.add_space(8.0);
        }

        ui.label(
            RichText::new("Hosts encontrados en tu red:")
                .size(16.0)
                .strong(),
        );
        let list = self.found.lock().map(|g| g.clone()).unwrap_or_default();
        if list.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Buscando… (abrí InputLink en modo Host en la otra computadora)");
            });
        }
        let mut action: Option<(Target, bool)> = None;
        let any_unpaired = list.iter().any(|f| {
            !Self::is_paired(
                dir,
                &Target {
                    addr: f.addr,
                    mdns_key: f.key,
                },
            )
        });
        let manual_unpaired = config::resolve(self.manual.trim()).is_ok_and(|a| {
            !Self::is_paired(
                dir,
                &Target {
                    addr: a,
                    mdns_key: None,
                },
            )
        });
        if any_unpaired || manual_unpaired || list.is_empty() {
            ui.label(
                RichText::new(
                    "Primera vez con ese host: escribí el código que muestra en pantalla",
                )
                .size(15.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.code)
                    .hint_text("XXXXX-XXXXX-XXXXX-XXXXX-XXXXXX")
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace),
            );
            ui.label(
                RichText::new("Se escribe una sola vez. Los guiones y las mayúsculas no importan.")
                    .weak(),
            );
        }

        ui.add_space(8.0);
        for f in &list {
            let t = Target {
                addr: f.addr,
                mdns_key: f.key,
            };
            let paired = Self::is_paired(dir, &t);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&f.name).size(17.0).strong());
                    ui.label(RichText::new(f.addr.to_string()).monospace().weak());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if paired {
                            "Conectar"
                        } else {
                            "Emparejar y conectar"
                        };
                        if ui.button(RichText::new(label).size(16.0)).clicked() {
                            action = Some((t, !paired));
                        }
                        if paired {
                            ui.label(RichText::new("emparejado").color(GREEN));
                        }
                    });
                });
            });
        }

        ui.add_space(12.0);
        ui.label(RichText::new("¿No aparece? Escribí la IP que muestra el host:").size(15.0));
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.manual)
                    .hint_text("192.168.1.50")
                    .desired_width(220.0)
                    .font(egui::TextStyle::Monospace),
            );
            let parsed = config::resolve(self.manual.trim());
            let ok = parsed.is_ok() && !self.manual.trim().is_empty();
            if ui.add_enabled(ok, egui::Button::new("Conectar")).clicked()
                && let Ok(a) = parsed
            {
                let t = Target {
                    addr: a,
                    mdns_key: None,
                };
                action = Some((t, !Self::is_paired(dir, &t)));
            }
        });

        if let Some((t, needs_pair)) = action {
            if needs_pair {
                if self.code.trim().is_empty() {
                    self.error = Some(
                        "Falta el código: escribilo en el recuadro «código» (lo muestra el host en pantalla) y tocá de nuevo."
                            .into(),
                    );
                } else {
                    self.start_pair(dir, t);
                }
            } else {
                self.connect(cfg, dir, t);
            }
        }
        back
    }

    fn connected_ui(&mut self, ui: &mut egui::Ui, cfg: &Config) {
        let Some(svc) = &self.svc else { return };
        if !svc.is_running() {
            note(ui, RED, "La captura se detuvo (ver registro).");
            if ui.button("Volver").clicked() {
                self.disconnect();
            }
            return;
        }
        let health = self
            .diag
            .as_mut()
            .map(|d| d.update(&Sample::of(&svc.status), Instant::now()))
            .unwrap_or(Health::Connecting);
        let remote = svc.shared.remote.load(Ordering::Acquire);
        let target = svc.targets.first().copied();
        let toggle = &cfg.client.hotkeys.toggle;
        match &health {
            Health::Up if remote => banner(ui, RED, "CONTROLANDO EL HOST"),
            Health::Up => banner(
                ui,
                GREEN,
                &format!(
                    "Conectado a {}",
                    target.map(|t| t.to_string()).unwrap_or_default()
                ),
            ),
            Health::Connecting => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Conectando…").size(18.0));
                });
            }
            Health::Problem(m) => note(ui, AMBER, m),
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Cómo se usa").size(16.0).strong());
        let h = &cfg.client.hotkeys;
        egui::Grid::new("hotkeys")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                for (k, what) in [
                    (toggle.as_str(), "Pasar el teclado y mouse al host / volver"),
                    (
                        h.panic.as_str(),
                        "PÁNICO: soltar todo y volver a esta computadora",
                    ),
                    (
                        h.toggle_mode.as_str(),
                        "Modo juego (relativo) ↔ escritorio (absoluto)",
                    ),
                    (h.pause.as_str(), "Pausa"),
                ] {
                    ui.label(RichText::new(k.to_uppercase()).monospace().strong());
                    ui.label(what);
                    ui.end_row();
                }
            });
        ui.add_space(12.0);
        let r = ui
            .horizontal(|ui| {
                ui.label("Sensibilidad del mouse:");
                ui.add(egui::Slider::new(&mut self.sens, SENS_MIN..=SENS_MAX).logarithmic(true))
            })
            .inner;
        if r.changed() {
            svc.shared.request_sensitivity(self.sens);
            self.sens_sent = Some(Instant::now());
        }
        let settled = self
            .sens_sent
            .is_none_or(|t| t.elapsed() > Duration::from_millis(500));
        if settled && !r.dragged() && !r_eq(self.sens, svc.shared.sensitivity()) {
            // Changed with the hotkeys: follow it.
            self.sens = svc.shared.sensitivity();
        }
        ui.add_space(12.0);
        if ui.button(RichText::new("Desconectar").size(16.0)).clicked() {
            self.disconnect();
        }
    }
}

fn r_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}
