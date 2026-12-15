//! "New version" pop-up: checks GitHub once when the app opens and, if the
//! user agrees, downloads, verifies and runs the installer (see
//! [`crate::update`]). All network work runs on its own thread.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};

use crate::gui::open_link;
use crate::gui_theme::{self as th, RED, TEXT, TEXT_2, TEXT_3, icon};
use crate::update::{self, Kind, Update};

type Slot<T> = Arc<Mutex<Option<T>>>;

fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Slot<T> {
    let slot: Slot<T> = Arc::new(Mutex::new(None));
    let out = slot.clone();
    let _ = std::thread::Builder::new()
        .name("update".into())
        .spawn(move || {
            let r = f();
            if let Ok(mut g) = out.lock() {
                *g = Some(r);
            }
        });
    slot
}

fn take<T>(slot: &Slot<T>) -> Option<T> {
    slot.lock().ok().and_then(|mut g| g.take())
}

enum State {
    /// Nothing to show (disabled, up to date, check failed, "later").
    Hidden,
    Checking(Slot<Result<Option<Update>, String>>),
    Offer(Update),
    /// Download + verify + start the installer.
    Working {
        update: Update,
        done: Arc<AtomicU64>,
        slot: Slot<Result<Kind, String>>,
    },
    Failed {
        update: Update,
        err: String,
    },
}

/// Update pop-up state.
pub(crate) struct UpdateUi {
    state: State,
}

impl UpdateUi {
    /// Start the background check (when `enabled`).
    pub(crate) fn start(enabled: bool) -> Self {
        let state = if enabled && std::env::var_os("INPUTLINK_NO_UPDATE_CHECK").is_none() {
            State::Checking(spawn(update::check))
        } else {
            State::Hidden
        };
        Self { state }
    }

    /// Draw the pop-up when there is something to show.
    pub(crate) fn ui(&mut self, ctx: &egui::Context) {
        self.poll(ctx);
        let mut next = None;
        match &self.state {
            State::Hidden | State::Checking(_) => return,
            State::Offer(u) => {
                modal(ctx, |ui| next = offer_ui(ui, u));
            }
            State::Working { update, done, .. } => {
                modal(ctx, |ui| working_ui(ui, update, done));
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            State::Failed { update, err } => {
                modal(ctx, |ui| next = failed_ui(ui, update, err));
            }
        }
        if let Some(n) = next {
            self.state = n;
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        match &self.state {
            State::Checking(slot) => match take(slot) {
                Some(Ok(Some(u))) => {
                    tracing::info!("versión nueva disponible: {}", u.version);
                    self.state = State::Offer(u);
                }
                Some(Ok(None)) => {
                    tracing::debug!("InputLink {} está actualizado", update::CURRENT);
                    self.state = State::Hidden;
                }
                Some(Err(e)) => {
                    tracing::debug!("no se pudo buscar actualizaciones: {e}");
                    self.state = State::Hidden;
                }
                None => {}
            },
            State::Working { update, slot, .. } => match take(slot) {
                Some(Ok(kind)) => {
                    tracing::info!("instalador de {} iniciado; cerrando", update.version);
                    if matches!(kind, Kind::Deb | Kind::Rpm) {
                        update::restart_app();
                    }
                    // Close normally (services drop and release everything)
                    // so the installer can replace the files.
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    self.state = State::Hidden;
                }
                Some(Err(err)) => {
                    tracing::warn!("actualización fallida: {err}");
                    self.state = State::Failed {
                        update: update.clone(),
                        err,
                    };
                }
                None => {}
            },
            _ => {}
        }
    }
}

fn start_work(u: &Update) -> State {
    let done = Arc::new(AtomicU64::new(0));
    let (u2, d2) = (u.clone(), done.clone());
    let slot = spawn(move || {
        let (kind, path) = update::download(&u2, &d2)?;
        update::launch(kind, &path)?;
        Ok(kind)
    });
    State::Working {
        update: u.clone(),
        done,
        slot,
    }
}

fn modal(ctx: &egui::Context, add: impl FnOnce(&mut egui::Ui)) {
    let frame = egui::Frame::new()
        .fill(th::CARD)
        .stroke(Stroke::new(1.0, th::CARD_BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(22));
    egui::Modal::new(egui::Id::unique("inputlink-update"))
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_width(420.0);
            ui.spacing_mut().item_spacing.y = 12.0;
            add(ui);
        });
}

fn title(ui: &mut egui::Ui, u: &Update) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(icon::REFRESH).size(22.0).color(th::CYAN));
        ui.label(
            RichText::new("Hay una versión nueva")
                .font(th::bold(20.0))
                .color(TEXT),
        );
        th::badge(ui, &format!("v{}", u.version), th::GREEN, false);
    });
}

fn what_happens(kind: Kind) -> &'static str {
    match kind {
        Kind::Msi => {
            "InputLink se cierra, Windows instala la versión nueva (te va a pedir \
             permiso una vez) y la app se vuelve a abrir sola."
        }
        Kind::Pkg => {
            "Se descarga el instalador y se abre. Seguí sus pasos; al terminar, \
             abrí InputLink de nuevo."
        }
        Kind::Deb | Kind::Rpm => {
            "Te va a pedir la contraseña una vez para instalarla; después InputLink \
             se reinicia solo."
        }
    }
}

fn offer_ui(ui: &mut egui::Ui, u: &Update) -> Option<State> {
    title(ui, u);
    ui.label(
        RichText::new(format!("Tenés la {}.", update::CURRENT))
            .size(14.5)
            .color(TEXT_2),
    );
    match &u.installer {
        Some((kind, _)) => {
            ui.add(egui::Label::new(RichText::new(what_happens(*kind)).color(TEXT_2)).wrap());
        }
        None => {
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Esta copia no se instaló con el instalador, así que no se puede \
                         actualizar sola. Bajá la versión nueva desde la página.",
                    )
                    .color(TEXT_2),
                )
                .wrap(),
            );
        }
    }
    let mut next = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if u.installer.is_some() {
            if th::primary_button(ui, icon::REFRESH, "Actualizar ahora", true).clicked() {
                next = Some(start_work(u));
            }
        } else if th::primary_button(ui, icon::ARROW_RIGHT, "Ir a la descarga", true).clicked() {
            open_link(&u.page);
            next = Some(State::Hidden);
        }
        if th::secondary_button(ui, icon::PAUSE, "Más tarde").clicked() {
            next = Some(State::Hidden);
        }
    });
    if ui
        .link(RichText::new("Ver qué hay de nuevo").size(13.5))
        .clicked()
    {
        open_link(&u.page);
    }
    next
}

fn working_ui(ui: &mut egui::Ui, u: &Update, done: &AtomicU64) {
    title(ui, u);
    let total = u.installer.as_ref().map_or(0, |(_, a)| a.size);
    let got = done.load(Ordering::Relaxed);
    let (text, frac) = if total > 0 && got >= total {
        ("Instalando…".to_owned(), 1.0)
    } else {
        let frac = if total > 0 {
            got as f32 / total as f32
        } else {
            0.0
        };
        (
            format!(
                "Descargando… {:.1} de {:.1} MB",
                got as f64 / 1e6,
                total as f64 / 1e6
            ),
            frac,
        )
    };
    ui.add(
        egui::ProgressBar::new(frac)
            .fill(th::BLUE)
            .corner_radius(CornerRadius::same(6)),
    );
    ui.label(RichText::new(text).size(14.0).color(TEXT_2));
    ui.label(
        RichText::new("Se verifica con SHA-256 antes de instalar.")
            .size(12.5)
            .color(TEXT_3),
    );
}

fn failed_ui(ui: &mut egui::Ui, u: &Update, err: &str) -> Option<State> {
    title(ui, u);
    th::note(ui, RED, &format!("No se pudo actualizar: {err}"));
    let mut next = None;
    ui.horizontal(|ui| {
        if th::primary_button(ui, icon::REFRESH, "Reintentar", true).clicked() {
            next = Some(start_work(u));
        }
        if th::secondary_button(ui, icon::ARROW_RIGHT, "Bajar a mano").clicked() {
            open_link(&u.page);
        }
        if th::secondary_button(ui, icon::CIRCLE_X, "Cerrar").clicked() {
            next = Some(State::Hidden);
        }
    });
    next
}
