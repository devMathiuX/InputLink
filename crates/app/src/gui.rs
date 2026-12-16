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

use crate::gui_theme::{self as th, AMBER, GREEN, RED, Status, TEXT, TEXT_2, TEXT_3, icon};

use crate::client::{SENS_MAX, SENS_MIN};
use crate::config::{self, Config};
use crate::diag::{Diagnoser, Health, Sample};
use crate::firewall;
use crate::linux_perms;
use crate::logbuf::LogBuffer;
use crate::mdns::{self, Found};
use crate::netinfo;
use crate::run::{AnyError, HostBackend, Target};
use crate::service::{self, ClientService, HostSecurity, HostService, PadSupport};
use crate::trust;

const REFRESH: Duration = Duration::from_millis(250);

/// Launch the window (blocks until closed).
pub fn run(cfg: Config, cfg_path: PathBuf, logs: LogBuffer) -> Result<(), AnyError> {
    let dir = trust::state_dir(&cfg, &cfg_path);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("InputLink")
            .with_inner_size([640.0, 860.0])
            .with_min_inner_size([520.0, 560.0])
            .with_app_id("inputlink")
            .with_icon(app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "InputLink",
        options,
        Box::new(move |cc| {
            th::install(&cc.egui_ctx);
            #[allow(unused_mut)]
            let mut app = App::new(cfg, dir, logs);
            #[cfg(target_os = "windows")]
            {
                app.tray = crate::gui_tray::Tray::new(cc, &app_icon());
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| -> AnyError { format!("no se pudo abrir la ventana: {e}").into() })
}

/// Window/taskbar icon (the installers use the same artwork from
/// `packaging/icons/`).
fn app_icon() -> Arc<egui::IconData> {
    let png = include_bytes!("../assets/icon-256.png");
    Arc::new(eframe::icon_data::from_png_bytes(png).unwrap_or_default())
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
    #[cfg(feature = "updates")]
    update: crate::gui_update::UpdateUi,
    /// Windows: closing hides to the tray (`None` if the icon failed).
    #[cfg(target_os = "windows")]
    tray: Option<crate::gui_tray::Tray>,
}

/// Present in the state dir while "Mouse compatible" is on.
const MOUSE_COMPAT_FILE: &str = "mouse-compat";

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
            #[cfg(feature = "updates")]
            update: crate::gui_update::UpdateUi::start(cfg.general.check_updates),
            cfg,
            dir,
            logs,
            screen: Screen::Choose,
            #[cfg(target_os = "windows")]
            tray: None,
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
        #[cfg(target_os = "windows")]
        if let Some(t) = &mut self.tray {
            t.update(ui.ctx());
        }
        ui.ctx().request_repaint_after(REFRESH);
        let mut back = false;
        let mut choose = None;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(th::BG)
                    .inner_margin(egui::Margin::symmetric(24, 22)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 14.0;
                    match &mut self.screen {
                        Screen::Choose => choose = choose_ui(ui),
                        Screen::Host(h) => back = h.ui(ui, &self.cfg, &self.dir),
                        Screen::Client(c) => back = c.ui(ui, &self.cfg, &self.dir),
                    }
                    log_ui(ui, &self.logs);
                });
            });
        #[cfg(feature = "updates")]
        self.update.ui(ui.ctx());
        if let Some(r) = choose {
            self.open(r);
        }
        if back {
            save_role(&self.dir, None);
            self.screen = Screen::Choose; // drops (stops) the service
        }
    }
}

fn choose_ui(ui: &mut egui::Ui) -> Option<Role> {
    let lan = !netinfo::host_addresses(SocketAddr::from(([0, 0, 0, 0], 0))).is_empty();
    ui.horizontal(|ui| {
        ui.label(RichText::new(icon::LINK).size(34.0).color(th::CYAN));
        ui.label(RichText::new("InputLink").font(th::bold(34.0)).color(TEXT));
        ui.add_space(8.0);
        if lan {
            th::badge(ui, "Red local activa", GREEN, true);
        } else {
            th::badge(ui, "Sin red local", AMBER, true);
        }
    });
    ui.label(
        RichText::new("Usá el teclado y el mouse de una computadora en otra, por la red local.")
            .size(15.5)
            .color(TEXT_2),
    );
    ui.add_space(2.0);
    ui.separator();
    ui.add_space(4.0);
    ui.label(
        RichText::new("¿Qué es ESTA computadora?")
            .font(th::bold(21.0))
            .color(TEXT),
    );
    let mut r = None;
    if th::role_card(
        ui,
        icon::MONITOR,
        th::CYAN,
        "HOST",
        "Recibir control (esta PC)",
        "La que se va a controlar (por ejemplo, la PC donde corre el juego).",
    ) {
        r = Some(Role::Host);
    }
    if th::role_card(
        ui,
        icon::KEYBOARD,
        th::INDIGO,
        "CLIENTE",
        "Controlar otra PC (desde acá)",
        "La que tiene el teclado y el mouse que vas a usar.",
    ) {
        r = Some(Role::Client);
    }
    th::card(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.label(RichText::new(icon::LIGHTBULB).size(18.0).color(AMBER));
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Abrí InputLink en las dos computadoras: primero el host, después el cliente.",
                    )
                    .color(TEXT_2),
                )
                .wrap(),
            );
        });
    });
    r
}

fn log_ui(ui: &mut egui::Ui, logs: &LogBuffer) {
    th::accordion(
        ui,
        "log",
        "Registro (detalles técnicos)",
        icon::INFO,
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt("log-scroll")
                .max_height(180.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for l in logs.lines() {
                        let c = match l.level {
                            Level::ERROR => RED,
                            Level::WARN => AMBER,
                            _ => TEXT_2,
                        };
                        ui.label(RichText::new(l.text).font(th::mono(11.5)).color(c));
                    }
                });
        },
    );
}

fn note(ui: &mut egui::Ui, color: Color32, text: &str) {
    th::note(ui, color, text);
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
        } else if th::primary_button(
            ui,
            icon::SHIELD,
            "Arreglar permisos (pide tu contraseña)",
            true,
        )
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
        th::hint(
            ui,
            icon::INFO,
            &format!(
                "Sin la app: {}. Instala {} (acceso para el usuario frente a la máquina).",
                linux_perms::manual_command(),
                linux_perms::RULES_PATH
            ),
        );
        fixed
    }
}

/// Open `url` in the default browser. eframe's `open_url` goes through the
/// `webbrowser` crate, which on Windows rebuilds the browser's command line
/// from the registry and failed on real machines; the shell handlers below
/// are what Explorer, Finder and file managers use.
pub(crate) fn open_link(url: &str) {
    use std::process::Command;
    #[cfg(target_os = "windows")]
    let r = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
        .or_else(|_| Command::new("explorer").arg(url).spawn());
    #[cfg(target_os = "macos")]
    let r = Command::new("open").arg(url).spawn();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let r = Command::new("xdg-open").arg(url).spawn();
    match r {
        // Reap the launcher so it doesn't linger as a zombie.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => tracing::warn!("no se pudo abrir el navegador ({url}): {e}"),
    }
}

/// Big monospace value in its own card, with a "Copiar" button.
fn copy_card(ui: &mut egui::Ui, value: &str, size: f32) {
    th::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(value).font(th::mono(size)).color(TEXT));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if th::secondary_button(ui, icon::CLIPBOARD, "Copiar").clicked() {
                    ui.ctx().copy_text(value.to_owned());
                }
            });
        });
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
        let started = HostService::start(cfg, &cfg.host.listen, backend, sec);
        if dir.join(MOUSE_COMPAT_FILE).exists() {
            inputlink_platform::set_compat_mouse(true);
        }
        match started {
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
        let back = th::header(
            ui,
            "Host",
            |ui| th::badge(ui, "Modo servidor", th::CYAN, true),
            Some((icon::REFRESH, "Cambiar de modo")),
        );

        let dry = std::env::var_os("INPUTLINK_DRY_RUN").is_some();
        if !dry && self.perms.ui(ui, Need::Uinput) {
            let perms = std::mem::take(&mut self.perms);
            self.restart(cfg, dir, None, false);
            self.perms = perms;
            return back;
        }
        if let Some(e) = &self.error {
            th::status(ui, Status::Danger, "No se pudo iniciar el host", Some(e));
            if th::secondary_button(ui, icon::REFRESH, "Reintentar").clicked() {
                self.restart(cfg, dir, None, false);
            }
            return back;
        }
        let Some(svc) = &self.svc else { return back };
        if !svc.is_running() {
            th::status(
                ui,
                Status::Danger,
                "El host se detuvo por un error",
                Some("Mirá el registro abajo para ver el detalle."),
            );
            if th::secondary_button(ui, icon::REFRESH, "Reiniciar").clicked() {
                self.restart(cfg, dir, None, false);
            }
            return back;
        }

        // Status: being controlled must be impossible to miss.
        let sh = &svc.shared;
        let client = sh.client.lock().map(|c| c.clone()).unwrap_or_default();
        if sh.controlled.load(Ordering::Acquire) {
            th::status(
                ui,
                Status::Danger,
                "ESTE EQUIPO ESTÁ SIENDO CONTROLADO",
                Some(&format!(
                    "Desde «{client}». El cliente vuelve con su atajo."
                )),
            );
        } else if sh.connected.load(Ordering::Acquire) {
            th::status(
                ui,
                Status::Ok,
                &format!("«{client}» conectado"),
                Some("Todavía no tomó el control."),
            );
        } else {
            th::status(
                ui,
                Status::Waiting,
                "Esperando a que se conecte el cliente…",
                None,
            );
        }

        let v = &svc.view;
        let port = v.listen.port();
        match v.addrs.first() {
            Some(first) => {
                ui.label(
                    RichText::new("En el cliente, poné esta IP:")
                        .size(16.0)
                        .color(TEXT_2),
                );
                copy_card(ui, &netinfo::endpoint(first.ip, port), 36.0);
                if v.mdns {
                    th::hint(
                        ui,
                        icon::MONITOR,
                        &format!(
                            "El cliente también lo ve solo en la lista, como «{}».",
                            cfg.host.name
                        ),
                    );
                }
                if v.addrs.len() > 1 {
                    th::hint(
                        ui,
                        icon::NETWORK,
                        "Otras IP de este equipo (si la de arriba no anda):",
                    );
                    for a in &v.addrs[1..] {
                        ui.label(
                            RichText::new(format!(
                                "      {}   ({})",
                                netinfo::endpoint(a.ip, port),
                                a.iface
                            ))
                            .font(th::mono(13.5))
                            .color(TEXT_2),
                        );
                    }
                }
            }
            None => note(
                ui,
                AMBER,
                "No se detectó ninguna IP de red local. ¿Está conectado el cable o el Wi-Fi?",
            ),
        }

        // Pairing.
        let pairing_left = v
            .pairing_until
            .and_then(|t| t.checked_duration_since(Instant::now()));
        let mut pair_again = false;
        if let Some(code) = v.code {
            match pairing_left {
                Some(left) => {
                    ui.label(
                        RichText::new(format!(
                            "Código de emparejamiento (válido {} min más):",
                            left.as_secs().div_ceil(60)
                        ))
                        .size(16.0)
                        .color(TEXT_2),
                    );
                    copy_card(ui, &code.to_string(), 21.0);
                    th::hint(
                        ui,
                        icon::LOCK,
                        "En el cliente: elegí este host, escribí el código y tocá «Conectar». Se hace una sola vez.",
                    );
                }
                None => {
                    th::card(ui, |ui| {
                        ui.label(
                            RichText::new("Equipos emparejados")
                                .font(th::bold(17.0))
                                .color(TEXT),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::Vec2::new(10.0, 10.0);
                            if v.clients.is_empty() {
                                ui.label(RichText::new("Ninguno todavía.").color(TEXT_3));
                            }
                            for (n, _) in &v.clients {
                                th::chip(ui, icon::LAPTOP, n, true);
                            }
                            if th::secondary_button(ui, icon::PLUS, "Emparejar otro equipo")
                                .clicked()
                            {
                                pair_again = true;
                            }
                        });
                        if let Some(f) = &v.fingerprint {
                            ui.label(
                                RichText::new(format!("Huella de este host: {f}"))
                                    .font(th::mono(12.5))
                                    .color(TEXT_3),
                            );
                        }
                    });
                }
            }
        }
        if pair_again {
            self.restart(cfg, dir, Some(Duration::from_secs(10 * 60)), false);
            return back;
        }

        // Remote joystick.
        let mut retry = false;
        let live = sh.pads.load(Ordering::Acquire).count_ones();
        match &v.pads {
            PadSupport::Ready => {
                th::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icon::DEVICES).size(18.0).color(th::CYAN));
                        ui.label(RichText::new("Joystick").font(th::bold(16.0)).color(TEXT));
                    });
                    if live > 0 {
                        let what = if live == 1 {
                            "1 joystick del cliente conectado".to_owned()
                        } else {
                            format!("{live} joysticks del cliente conectados")
                        };
                        th::chip(ui, icon::DEVICES, &what, true);
                    } else {
                        ui.label(
                            RichText::new(
                                "Si el cliente tiene un joystick, este equipo lo ve como un mando de Xbox 360 mientras lo controla.",
                            )
                            .color(TEXT_2),
                        );
                    }
                });
            }
            PadSupport::Missing(msg, hint) => {
                note(
                    ui,
                    AMBER,
                    &format!("El joystick remoto no funciona en este equipo: {msg}."),
                );
                if hint.contains("ViGEmBus") {
                    th::hint(
                        ui,
                        icon::INFO,
                        "Es un driver gratuito que crea el mando virtual. Instalalo una vez y tocá «Reintentar».",
                    );
                    ui.horizontal(|ui| {
                        if th::primary_button(ui, icon::LINK, "Descargar ViGEmBus", true).clicked()
                        {
                            open_link(inputlink_platform::gamepad::VIGEM_URL);
                        }
                        if th::secondary_button(ui, icon::REFRESH, "Reintentar").clicked() {
                            retry = true;
                        }
                    });
                    // If no browser opens, the link can still be copied by hand.
                    ui.label(
                        RichText::new("¿No se abre el navegador? Copiá el link:").color(TEXT_2),
                    );
                    copy_card(ui, inputlink_platform::gamepad::VIGEM_URL, 13.0);
                } else if !hint.is_empty() {
                    th::hint(ui, icon::INFO, hint);
                }
            }
            PadSupport::Off => {}
        }
        if retry {
            self.restart(cfg, dir, None, false);
            return back;
        }

        // Experimental mouse injection for games that misbehave (Windows).
        if cfg!(windows) {
            th::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::INFO).size(18.0).color(th::CYAN));
                    ui.label(
                        RichText::new("Mouse en juegos (prueba)")
                            .font(th::bold(16.0))
                            .color(TEXT),
                    );
                });
                ui.label(
                    RichText::new(
                        "Si en algún juego la cámara gira sola o el cursor salta a una esquina, probá activar esto. Se aplica al instante.",
                    )
                    .color(TEXT_2),
                );
                let mut on = inputlink_platform::compat_mouse();
                if th::switch(ui, &mut on, "Mouse compatible").changed() {
                    inputlink_platform::set_compat_mouse(on);
                    let f = dir.join(MOUSE_COMPAT_FILE);
                    let _ = if on {
                        std::fs::write(&f, "1")
                    } else {
                        std::fs::remove_file(&f)
                    };
                    tracing::info!(on, "mouse compatible");
                }
            });
        }

        // Firewall.
        if let firewall::Status::NeedsAdmin(_) = &v.firewall {
            note(
                ui,
                AMBER,
                "El firewall de Windows puede estar bloqueando a InputLink: el cliente no te va a encontrar.",
            );
            if th::primary_button(
                ui,
                icon::SHIELD,
                "Permitir InputLink en el firewall (pide administrador)",
                true,
            )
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
            let c = if m.starts_with("Listo") { GREEN } else { AMBER };
            note(ui, c, m);
        }

        let mut new_code = false;
        th::accordion(ui, "host-adv", "Opciones avanzadas", icon::SETTINGS, |ui| {
            if self.confirm_new_code {
                ui.label(
                    RichText::new(
                        "Los equipos ya emparejados van a tener que volver a emparejar. ¿Seguro?",
                    )
                    .color(TEXT_2),
                );
                ui.horizontal(|ui| {
                    if th::primary_button(ui, icon::KEY, "Sí, generar código nuevo", true).clicked()
                    {
                        new_code = true;
                    }
                    if th::secondary_button(ui, icon::CIRCLE_X, "Cancelar").clicked() {
                        self.confirm_new_code = false;
                    }
                });
            } else if th::secondary_button(ui, icon::KEY, "Generar un código nuevo").clicked() {
                self.confirm_new_code = true;
            }
        });
        if new_code {
            self.restart(cfg, dir, Some(Duration::from_secs(10 * 60)), true);
        }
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
        let back = th::header(
            ui,
            "Cliente",
            |ui| th::badge_indigo(ui, "Modo cliente"),
            Some((icon::REFRESH, "Cambiar de modo")),
        );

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
            th::status(
                ui,
                Status::Waiting,
                "Emparejando…",
                Some("Verificando el código con el host."),
            );
            return back;
        }

        if let Some(e) = &self.error {
            note(ui, RED, e);
        }

        th::section(ui, icon::NETWORK, "Hosts encontrados en tu red:");
        let list = self.found.lock().map(|g| g.clone()).unwrap_or_default();
        let mut action: Option<(Target, bool)> = None;
        if list.is_empty() {
            th::status(
                ui,
                Status::Waiting,
                "Buscando… (abrí InputLink en modo Host en la otra computadora)",
                Some("Las dos PC tienen que estar en la misma red Wi-Fi/Ethernet."),
            );
        }
        for f in &list {
            let t = Target {
                addr: f.addr,
                mdns_key: f.key,
            };
            let paired = Self::is_paired(dir, &t);
            th::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::MONITOR).size(24.0).color(th::CYAN));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(RichText::new(&f.name).font(th::bold(17.0)).color(TEXT));
                        ui.label(
                            RichText::new(f.addr.to_string())
                                .font(th::mono(13.0))
                                .color(TEXT_3),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if paired {
                            "Conectar"
                        } else {
                            "Emparejar y conectar"
                        };
                        if th::primary_button(ui, icon::ARROW_RIGHT, label, true).clicked() {
                            action = Some((t, !paired));
                        }
                        if paired {
                            ui.label(RichText::new("emparejado").size(13.5).color(GREEN));
                            ui.label(RichText::new(icon::CIRCLE_CHECK).size(16.0).color(GREEN));
                        }
                    });
                });
            });
        }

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
                .size(16.0)
                .color(TEXT_2),
            );
            th::card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                th::hint(ui, icon::KEY, "Ingresar código");
                th::input(
                    ui,
                    icon::KEY,
                    egui::TextEdit::singleline(&mut self.code)
                        .hint_text("XXXXX-XXXXX-XXXXX-XXXXX-XXXXXX")
                        .font(th::mono(18.0)),
                );
                th::hint(
                    ui,
                    icon::LOCK,
                    "Se escribe una sola vez. Los guiones y las mayúsculas no importan.",
                );
            });
        }

        th::section(
            ui,
            icon::LINK,
            "¿No aparece? Escribí la IP que muestra el host:",
        );
        th::card(ui, |ui| {
            ui.horizontal(|ui| {
                let parsed = config::resolve(self.manual.trim());
                let ok = parsed.is_ok() && !self.manual.trim().is_empty();
                let btn_w = 150.0;
                let w = (ui.available_width() - btn_w - 12.0).max(120.0);
                ui.allocate_ui(egui::Vec2::new(w, 40.0), |ui| {
                    th::input(
                        ui,
                        icon::PLUG,
                        egui::TextEdit::singleline(&mut self.manual)
                            .hint_text("192.168.1.50")
                            .font(th::mono(16.0)),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if th::primary_button(ui, icon::ARROW_RIGHT, "Conectar", ok).clicked()
                        && let Ok(a) = parsed
                    {
                        let t = Target {
                            addr: a,
                            mdns_key: None,
                        };
                        action = Some((t, !Self::is_paired(dir, &t)));
                    }
                });
            });
        });

        if let Some((t, needs_pair)) = action {
            if needs_pair {
                if self.code.trim().is_empty() {
                    self.error = Some(
                        "Falta el código: escribilo en el recuadro «Ingresar código» (lo muestra el host en pantalla) y tocá de nuevo."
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
            th::status(
                ui,
                Status::Danger,
                "La captura se detuvo",
                Some("Mirá el registro abajo para ver el detalle."),
            );
            if th::secondary_button(ui, icon::REFRESH, "Volver").clicked() {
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
        let target = svc
            .targets
            .first()
            .map(|t| t.to_string())
            .unwrap_or_default();
        let h = &cfg.client.hotkeys;
        match &health {
            Health::Up if remote => th::status(
                ui,
                Status::Danger,
                "CONTROLANDO EL HOST",
                Some(&format!(
                    "Tu teclado y mouse van a {target}. {} vuelve a esta PC.",
                    h.toggle.to_uppercase()
                )),
            ),
            Health::Up => th::status(
                ui,
                Status::Ok,
                &format!("Conectado a {target}"),
                Some(&format!(
                    "Tocá {} para pasar el teclado y el mouse al host.",
                    h.toggle.to_uppercase()
                )),
            ),
            Health::Connecting => th::status(ui, Status::Waiting, "Conectando…", None),
            Health::Problem(m) => th::status(ui, Status::Warn, "Hay un problema", Some(m)),
        }

        th::card(ui, |ui| {
            ui.label(
                RichText::new("Cómo se usa")
                    .font(th::bold(17.0))
                    .color(TEXT),
            );
            egui::Grid::new("hotkeys")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    for (k, what) in [
                        (
                            h.toggle.as_str(),
                            "Pasar el teclado y mouse al host / volver",
                        ),
                        (
                            h.panic.as_str(),
                            "PÁNICO: soltar todo y volver a esta computadora",
                        ),
                        (
                            h.toggle_mode.as_str(),
                            "Modo juego (relativo) / escritorio (absoluto)",
                        ),
                        (h.pause.as_str(), "Pausa"),
                    ] {
                        th::keycap(ui, &k.to_uppercase());
                        ui.label(RichText::new(what).color(TEXT_2));
                        ui.end_row();
                    }
                });
        });

        let r = th::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon::GAUGE).size(18.0).color(th::CYAN));
                ui.label(
                    RichText::new("Sensibilidad del mouse")
                        .font(th::bold(16.0))
                        .color(TEXT),
                );
            });
            ui.add(egui::Slider::new(&mut self.sens, SENS_MIN..=SENS_MAX).logarithmic(true))
        });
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
        pads_card(ui, svc, matches!(health, Health::Up));
        if th::secondary_button(ui, icon::UNPLUG, "Desconectar").clicked() {
            self.disconnect();
        }
    }
}

/// Client: detected joysticks and the "send it to the host" switch.
fn pads_card(ui: &mut egui::Ui, svc: &ClientService, up: bool) {
    let sh = &svc.shared;
    let names = sh.pads.lock().map(|g| g.clone()).unwrap_or_default();
    let error = sh.pad_error.lock().ok().and_then(|g| g.clone());
    let host_ok =
        svc.status.host_caps.load(Ordering::Acquire) & inputlink_core::codec::caps::GAMEPAD != 0;
    th::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(icon::DEVICES).size(18.0).color(th::CYAN));
            ui.label(RichText::new("Joystick").font(th::bold(16.0)).color(TEXT));
        });
        if let Some(e) = &error {
            ui.label(
                RichText::new(format!("No se pueden leer joysticks en este equipo: {e}"))
                    .color(TEXT_3),
            );
            return;
        }
        if names.is_empty() {
            ui.label(
                RichText::new("No hay ningún joystick conectado. Enchufalo y aparece acá solo.")
                    .color(TEXT_3),
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::new(10.0, 10.0);
                for n in &names {
                    th::chip(ui, icon::DEVICES, n, true);
                }
            });
        }
        let mut on = sh.pads_enabled.load(Ordering::Acquire);
        if th::switch(ui, &mut on, "Mandarlo al host mientras lo controlás").changed() {
            sh.pads_enabled.store(on, Ordering::Release);
        }
        if up && on && !host_ok {
            note(
                ui,
                AMBER,
                "El host no puede recibir el joystick: actualizalo a esta misma versión de InputLink. Si es Windows, tiene que tener instalado ViGEmBus; en Mac no se puede.",
            );
        }
    });
}

fn r_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}
