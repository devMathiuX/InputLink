//! Client pipeline: runs **inside the capture thread** (no extra hop).
//!
//! physical event → panic/hotkeys → (local: pass) | (remote: scale → channel)
//!
//! Safety rules implemented here:
//! * The panic chord is checked before anything else and always returns to
//!   local, ungrabbed, unlocked.
//! * Grabbing waits until every local key is released ("switch on release"),
//!   so the local OS never misses a key-up.
//! * If the link is down for more than [`OFFLINE_RELEASE`] while remote, input
//!   returns to local automatically (never leave the user without a keyboard).
//!   If the link comes back within [`RESUME_WINDOW`], control goes back to the
//!   host by itself, unless the user took over locally meanwhile.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, TrySendError};
use inputlink_core::{
    InputEvent, KeyCode, MouseButton, MouseMode, PressedState, ReliableEvent, SubpixelScaler,
};
use inputlink_hotkeys::{Hotkey, Match, Matcher};
use inputlink_net::LinkStatus;
use inputlink_net::TxCmd;
use inputlink_platform::{CaptureControl, CaptureHandler, PointerPos, Verdict};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use tracing::{info, warn};

use crate::config::{ClientCfg, Edge};

/// Auto-return to local after this long without a connection.
pub const OFFLINE_RELEASE: Duration = Duration::from_millis(1000);
/// After a link drop took control away, how long a reconnection still gives
/// it back to the host automatically.
pub const RESUME_WINDOW: Duration = Duration::from_secs(30);
/// Local key presses right after the drop don't cancel the return.
const RESUME_GRACE: Duration = Duration::from_secs(5);
/// Sensitivity range exposed to users (spec: 0.1–10).
pub const SENS_MIN: f64 = 0.1;
/// Upper sensitivity bound.
pub const SENS_MAX: f64 = 10.0;

/// Minimum interval between local cursor queries (edge switching).
const POINTER_POLL: Duration = Duration::from_millis(1);
/// Pixels the cursor must move away from the edge to re-arm it.
const EDGE_REARM_PX: f64 = 4.0;

/// State shared with a UI (atomics only; written on state changes, never per
/// motion event).
#[derive(Debug)]
pub struct ClientShared {
    /// Controlling the host.
    pub remote: AtomicBool,
    /// Paused.
    pub paused: AtomicBool,
    /// 0 = relative, 1 = absolute.
    pub mode: AtomicU8,
    /// Current sensitivity (`f64` bits).
    pub sensitivity: AtomicU64,
    /// Sensitivity requested by the UI (`f64` bits, NaN = none).
    pub sensitivity_request: AtomicU64,
    /// Forward local joysticks while controlling the host (UI switch).
    pub pads_enabled: AtomicBool,
    /// Names of the joysticks detected on this machine.
    pub pads: std::sync::Mutex<Vec<String>>,
    /// Why joysticks cannot be read here, if so.
    pub pad_error: std::sync::Mutex<Option<String>>,
}

impl Default for ClientShared {
    fn default() -> Self {
        Self {
            remote: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            mode: AtomicU8::new(0),
            sensitivity: AtomicU64::new(1f64.to_bits()),
            sensitivity_request: AtomicU64::new(f64::NAN.to_bits()),
            pads_enabled: AtomicBool::new(true),
            pads: std::sync::Mutex::new(Vec::new()),
            pad_error: std::sync::Mutex::new(None),
        }
    }
}

impl ClientShared {
    /// Ask the pipeline to change sensitivity (applied within ~50–100 ms).
    pub fn request_sensitivity(&self, s: f64) {
        self.sensitivity_request
            .store(s.clamp(SENS_MIN, SENS_MAX).to_bits(), Ordering::Release);
    }

    /// Current sensitivity.
    pub fn sensitivity(&self) -> f64 {
        f64::from_bits(self.sensitivity.load(Ordering::Acquire))
    }
}

/// Source of the local cursor position (injectable for tests).
pub type PointerSource = Box<dyn FnMut() -> Option<PointerPos> + Send>;

/// Force a pending switch if a key-up never arrives.
const PENDING_SWITCH_MAX: Duration = Duration::from_millis(1500);

/// Hotkey actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Release everything, go local.
    Panic,
    /// Local ↔ remote.
    Toggle,
    /// Relative ↔ absolute.
    ToggleMode,
    /// Cursor lock on/off.
    ToggleLock,
    /// Sensitivity up.
    SensUp,
    /// Sensitivity down.
    SensDown,
    /// Pause/resume.
    Pause,
    /// Select host N and take control.
    Host(u8),
}

/// Build the matcher from config (panic first: it wins ties).
pub fn build_matcher(cfg: &ClientCfg) -> Result<Matcher<Action>, String> {
    let h = &cfg.hotkeys;
    let mut v = Vec::new();
    let mut add = |s: &str, a: Action| -> Result<(), String> {
        if !s.is_empty() {
            v.push((Hotkey::parse(s).map_err(|e| format!("{s:?}: {e}"))?, a));
        }
        Ok(())
    };
    add(&h.panic, Action::Panic)?;
    add(&h.toggle, Action::Toggle)?;
    add(&h.toggle_mode, Action::ToggleMode)?;
    add(&h.toggle_lock, Action::ToggleLock)?;
    add(&h.sensitivity_up, Action::SensUp)?;
    add(&h.sensitivity_down, Action::SensDown)?;
    add(&h.pause, Action::Pause)?;
    for (i, s) in h.hosts.iter().enumerate() {
        add(
            s,
            Action::Host(u8::try_from(i).map_err(|_| "demasiados hosts")?),
        )?;
    }
    Ok(Matcher::new(v))
}

/// Observable pipeline state (for logs/tray/tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipelineState {
    /// Controlling a host.
    pub remote: bool,
    /// Waiting for local keys to be released before grabbing.
    pub pending_remote: bool,
    /// Paused.
    pub paused: bool,
    /// Current mouse mode.
    pub mode: MouseMode,
    /// Cursor lock enabled.
    pub lock: bool,
}

/// The client pipeline. Lives on the capture thread.
pub struct Pipeline {
    ctl: Arc<CaptureControl>,
    tx: Sender<TxCmd>,
    link: Arc<LinkStatus>,
    matcher: Matcher<Action>,
    scaler: SubpixelScaler,
    step: f64,
    mode: MouseMode,
    lock: bool,
    remote: bool,
    pending_remote: Option<Instant>,
    paused: bool,
    local_pressed: PressedState,
    seen_gen: u64,
    offline_since: Option<Instant>,
    /// Link state seen at the last housekeeping (to log transitions).
    was_up: bool,
    /// Control was lost to a link drop: take it back if the link returns
    /// before this instant (and the user did not take over locally).
    resume_until: Option<Instant>,
    hosts: usize,
    // Absolute mode: virtual cursor on the host screen.
    vpos: (f64, f64),
    edge_switch: bool,
    host_edge: Edge,
    edge_margin: f64,
    // Outgoing edge switching (local → host).
    pointer: PointerSource,
    last_poll: Option<Instant>,
    edge_armed: bool,
    entry: Option<(f64, f64)>,
    // Dead-reckoning cursor when the OS gives no position (Linux).
    dead_reckon: Option<(f64, f64, f64, f64)>,
    shared: Arc<ClientShared>,
    dropped: u64,
}

impl Pipeline {
    /// New pipeline in local mode.
    pub fn new(
        cfg: &ClientCfg,
        ctl: Arc<CaptureControl>,
        tx: Sender<TxCmd>,
        link: Arc<LinkStatus>,
    ) -> Result<Self, String> {
        Ok(Self {
            ctl,
            tx,
            link,
            matcher: build_matcher(cfg)?,
            scaler: SubpixelScaler::new(cfg.sensitivity),
            step: cfg.sensitivity_step,
            mode: cfg.default_mode.into(),
            lock: cfg.lock_cursor,
            remote: false,
            pending_remote: None,
            paused: false,
            local_pressed: PressedState::new(),
            seen_gen: 0,
            offline_since: None,
            was_up: false,
            resume_until: None,
            hosts: cfg.hosts.len(),
            vpos: (0.5, 0.5),
            edge_switch: cfg.screens.edge_switch,
            host_edge: cfg.screens.host_edge,
            edge_margin: f64::from(cfg.screens.edge_margin),
            pointer: Box::new(inputlink_platform::pointer_position),
            last_poll: None,
            edge_armed: false,
            entry: None,
            dead_reckon: cfg.screens.local_screen.map(|[w, h]| {
                let (w, h) = (f64::from(w), f64::from(h));
                (w / 2.0, h / 2.0, w, h)
            }),
            shared: Arc::new(ClientShared::default()),
            dropped: 0,
        }
        .published())
    }

    /// Shared state for a UI.
    pub fn shared(&self) -> Arc<ClientShared> {
        Arc::clone(&self.shared)
    }

    fn published(self) -> Self {
        self.publish();
        self
    }

    /// Mirror state into [`ClientShared`] (only on state changes).
    fn publish(&self) {
        let s = &self.shared;
        s.remote.store(self.remote, Ordering::Release);
        s.paused.store(self.paused, Ordering::Release);
        s.mode.store(
            u8::from(self.mode == MouseMode::Absolute),
            Ordering::Release,
        );
        s.sensitivity
            .store(self.scaler.sensitivity().to_bits(), Ordering::Release);
    }

    /// Replace the local cursor source (tests, or platforms with a better API).
    pub fn set_pointer_source(&mut self, src: PointerSource) {
        self.pointer = src;
    }

    /// Snapshot of the state.
    pub fn state(&self) -> PipelineState {
        PipelineState {
            remote: self.remote,
            pending_remote: self.pending_remote.is_some(),
            paused: self.paused,
            mode: self.mode,
            lock: self.lock,
        }
    }

    /// Current sensitivity.
    pub fn sensitivity(&self) -> f64 {
        self.scaler.sensitivity()
    }

    #[inline]
    fn send(&mut self, cmd: TxCmd) {
        match self.tx.try_send(cmd) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => self.dropped += 1,
        }
    }

    /// Request remote control (applied when all local keys are up).
    pub fn go_remote(&mut self) {
        if self.remote {
            return;
        }
        if !self.link.is_up() {
            warn!("no hay conexión con el host: sigo en local");
            return;
        }
        if self.local_pressed.is_empty() {
            self.enter();
        } else {
            self.pending_remote = Some(Instant::now());
        }
    }

    fn enter(&mut self) {
        self.pending_remote = None;
        self.remote = true;
        self.paused = false;
        self.scaler.reset();
        self.vpos = self.entry.take().unwrap_or((0.5, 0.5));
        self.seen_gen = self.link.generation.load(Ordering::Acquire);
        self.send(TxCmd::Reliable(ReliableEvent::Enter(self.mode)));
        self.ctl.set_grab(true);
        self.ctl.set_lock_cursor(self.lock);
        if self.mode == MouseMode::Absolute {
            // Place the host cursor where we crossed (or centred).
            let (nx, ny) = abs_coords(self.vpos);
            self.send(TxCmd::Abs(nx, ny));
        }
        self.publish();
        info!(mode = ?self.mode, sens = self.scaler.sensitivity(), "▶ control en el HOST");
    }

    /// Return control to the local machine (immediate).
    pub fn go_local(&mut self) {
        self.leave("pedido");
    }

    /// Return control to the local machine, logging why (so a "random"
    /// switch in the user's log can be traced to its cause).
    fn leave(&mut self, why: &str) {
        self.pending_remote = None;
        if self.remote {
            self.send(TxCmd::Reliable(ReliableEvent::ReleaseAll));
            self.send(TxCmd::Reliable(ReliableEvent::Leave));
            info!(motivo = why, "◀ control LOCAL");
        }
        self.remote = false;
        // Wherever the cursor is now, it must leave the edge before re-arming.
        self.edge_armed = false;
        self.entry = None;
        self.ctl.set_grab(false);
        self.publish();
        self.ctl.set_lock_cursor(false);
    }

    /// Panic: unconditional release.
    pub fn panic_release(&mut self) {
        self.paused = false;
        self.leave("tecla de pánico");
        self.ctl.set_grab(false);
        self.ctl.set_lock_cursor(false);
        warn!("tecla de PÁNICO: grab, lock y cursor liberados");
    }

    /// Names of the keys and buttons physically held right now (for logs).
    fn held_keys(&self) -> String {
        let mut v: Vec<String> = (0..=u8::MAX)
            .map(KeyCode::keyboard)
            .filter(|&c| self.local_pressed.is_key_down(c))
            .map(|c| {
                c.name()
                    .map_or_else(|| format!("{:#04x}", c.0), str::to_owned)
            })
            .collect();
        for b in MouseButton::ALL {
            if self.local_pressed.is_button_down(b) {
                v.push(format!("{b:?}"));
            }
        }
        v.join("+")
    }

    fn action(&mut self, a: Action) {
        self.action_inner(a);
        self.publish();
    }

    fn action_inner(&mut self, a: Action) {
        // Any explicit command overrides the automatic return to the host.
        if !matches!(
            a,
            Action::ToggleMode | Action::ToggleLock | Action::SensUp | Action::SensDown
        ) {
            self.resume_until = None;
        }
        match a {
            Action::Panic => self.panic_release(),
            Action::Toggle => {
                if self.remote || self.pending_remote.is_some() {
                    if self.remote {
                        // Which keys were down when the chord fired: tells a
                        // deliberate press from one that happened mid-game.
                        info!(teclas = %self.held_keys(), "atajo de cambio detectado");
                    }
                    self.leave("atajo de cambio");
                } else {
                    self.go_remote();
                }
            }
            Action::ToggleMode => {
                self.mode = match self.mode {
                    MouseMode::Relative => MouseMode::Absolute,
                    MouseMode::Absolute => MouseMode::Relative,
                };
                if self.remote {
                    self.send(TxCmd::Reliable(ReliableEvent::SetMode(self.mode)));
                }
                info!(mode = ?self.mode, "modo de mouse");
            }
            Action::ToggleLock => {
                self.lock = !self.lock;
                if self.remote {
                    self.ctl.set_lock_cursor(self.lock);
                }
                info!(lock = self.lock, "bloqueo de cursor");
            }
            Action::SensUp | Action::SensDown => {
                let d = if a == Action::SensUp {
                    self.step
                } else {
                    -self.step
                };
                let s = (((self.scaler.sensitivity() + d) * 1000.0).round() / 1000.0)
                    .clamp(SENS_MIN, SENS_MAX);
                self.scaler.set_sensitivity(s);
                info!(sensitivity = self.scaler.sensitivity(), "sensibilidad");
            }
            Action::Pause => {
                if self.paused {
                    self.paused = false;
                    info!("transmisión reanudada");
                    self.go_remote();
                } else if self.remote {
                    self.leave("pausa");
                    self.paused = true;
                    info!("transmisión en pausa");
                }
            }
            Action::Host(n) => {
                if usize::from(n) >= self.hosts {
                    warn!(host = n + 1, "no hay host configurado en esa posición");
                    return;
                }
                let current = self.link.host_index.load(Ordering::Acquire);
                if current != n {
                    // The TX thread ends the old session with BYE (old host
                    // releases everything) and connects to the new one.
                    self.send(TxCmd::SelectHost(n));
                    info!(host = n + 1, "cambiando de host");
                }
                if !self.remote {
                    self.pending_remote = Some(Instant::now());
                }
            }
        }
    }

    fn housekeeping(&mut self) {
        let connected = self.link.is_up();
        if connected != self.was_up {
            self.was_up = connected;
            if connected {
                info!("conectado al host");
            } else {
                let err = self
                    .link
                    .last_error
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .unwrap_or_default();
                warn!(error = %err, "se cortó la conexión con el host: reintentando");
            }
        }
        if let Some(until) = self.resume_until {
            if self.remote || self.pending_remote.is_some() {
                self.resume_until = None;
            } else if connected {
                self.resume_until = None;
                info!("conexión recuperada: el control vuelve al host");
                self.go_remote();
            } else if Instant::now() > until {
                self.resume_until = None;
                info!("la conexión no volvió a tiempo: el control queda en este equipo");
            }
        }
        // Pending switch: wait for key release and for the link.
        if let Some(since) = self.pending_remote {
            if connected && (self.local_pressed.is_empty() || since.elapsed() > PENDING_SWITCH_MAX)
            {
                self.enter();
            } else if since.elapsed() > PENDING_SWITCH_MAX * 3 {
                warn!("no se pudo tomar el control (sin conexión)");
                self.pending_remote = None;
            }
        }
        if self.remote {
            if connected {
                self.offline_since = None;
                // New session (reconnect / host switch): re-announce ENTER.
                let g = self.link.generation.load(Ordering::Acquire);
                if g != self.seen_gen {
                    self.seen_gen = g;
                    self.send(TxCmd::Reliable(ReliableEvent::Enter(self.mode)));
                }
            } else {
                let since = *self.offline_since.get_or_insert_with(Instant::now);
                if since.elapsed() > OFFLINE_RELEASE {
                    warn!("conexión perdida: devolviendo el control al equipo local");
                    self.offline_since = None;
                    self.leave("conexión perdida");
                    self.resume_until = Some(Instant::now() + RESUME_WINDOW);
                }
            }
        }
    }

    #[inline]
    fn forward(&mut self, ev: InputEvent) {
        match ev {
            InputEvent::MouseMove { dx, dy } => {
                let (sx, sy) = self.scaler.scale(dx, dy);
                if sx == 0 && sy == 0 {
                    return;
                }
                match self.mode {
                    MouseMode::Relative => self.send(TxCmd::Motion(sx, sy)),
                    MouseMode::Absolute => self.absolute(sx, sy),
                }
            }
            InputEvent::Wheel { v, h } => self.send(TxCmd::Wheel(v, h)),
            InputEvent::Key { .. } | InputEvent::Button { .. } => {
                if let Some(r) = ReliableEvent::from_input(&ev) {
                    self.send(TxCmd::Reliable(r));
                }
            }
        }
    }

    fn absolute(&mut self, dx: i32, dy: i32) {
        let packed = self.link.host_screen.load(Ordering::Relaxed);
        let (w, h) = match (packed >> 16, packed & 0xFFFF) {
            (0, _) | (_, 0) => (1920.0, 1080.0),
            (w, h) => (f64::from(w), f64::from(h)),
        };
        let x = self.vpos.0 + f64::from(dx) / w;
        let y = self.vpos.1 + f64::from(dy) / h;
        // Returning edge = opposite of where the host is.
        let back = match self.host_edge {
            Edge::Right => x < 0.0,
            Edge::Left => x > 1.0,
            Edge::Bottom => y < 0.0,
            Edge::Top => y > 1.0,
        };
        self.vpos = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        if back && self.edge_switch {
            self.leave("borde de pantalla");
            return;
        }
        let (nx, ny) = abs_coords(self.vpos);
        self.send(TxCmd::Abs(nx, ny));
    }

    /// Outgoing edge switching while local: when the local cursor reaches
    /// the configured edge, take control and enter the host at the
    /// matching position on its opposite edge.
    fn edge_out(&mut self, dx: i32, dy: i32) {
        let pos = match self.dead_reckon.as_mut() {
            None => {
                let now = Instant::now();
                if self.last_poll.is_some_and(|t| now - t < POINTER_POLL) {
                    return;
                }
                self.last_poll = Some(now);
                match (self.pointer)() {
                    Some(p) => p,
                    None => return,
                }
            }
            Some((x, y, w, h)) => {
                // Approximate: raw deltas without the OS acceleration curve;
                // saturating at the bounds re-syncs it against real edges.
                *x = (*x + f64::from(dx)).clamp(0.0, *w - 1.0);
                *y = (*y + f64::from(dy)).clamp(0.0, *h - 1.0);
                PointerPos {
                    x: *x,
                    y: *y,
                    left: 0.0,
                    top: 0.0,
                    right: *w,
                    bottom: *h,
                }
            }
        };
        if let Some(entry) = edge_hit(&pos, self.host_edge, self.edge_margin, &mut self.edge_armed)
        {
            self.entry = Some(entry);
            self.go_remote();
            if !self.remote && self.pending_remote.is_none() {
                self.entry = None;
            }
        }
    }
}

#[inline]
fn abs_coords(v: (f64, f64)) -> (u16, u16) {
    (
        (v.0.clamp(0.0, 1.0) * 65535.0).round() as u16,
        (v.1.clamp(0.0, 1.0) * 65535.0).round() as u16,
    )
}

/// Edge detection with hysteresis. Returns the normalised entry point on
/// the host when the cursor is within `margin` px of `edge` and armed.
/// Disarms on hit; re-arms after moving [`EDGE_REARM_PX`] beyond the margin.
pub fn edge_hit(p: &PointerPos, edge: Edge, margin: f64, armed: &mut bool) -> Option<(f64, f64)> {
    let w = (p.right - p.left).max(1.0);
    let h = (p.bottom - p.top).max(1.0);
    let fx = ((p.x - p.left) / w).clamp(0.0, 1.0);
    let fy = ((p.y - p.top) / h).clamp(0.0, 1.0);
    let dist = match edge {
        Edge::Right => p.right - 1.0 - p.x,
        Edge::Left => p.x - p.left,
        Edge::Bottom => p.bottom - 1.0 - p.y,
        Edge::Top => p.y - p.top,
    };
    if dist > margin + EDGE_REARM_PX {
        *armed = true;
        return None;
    }
    if dist > margin || !*armed {
        return None;
    }
    *armed = false;
    Some(match edge {
        Edge::Right => (0.0, fy),
        Edge::Left => (1.0, fy),
        Edge::Bottom => (fx, 0.0),
        Edge::Top => (fx, 1.0),
    })
}

impl CaptureHandler for Pipeline {
    #[inline]
    fn on_event(&mut self, ev: InputEvent) -> Verdict {
        // Track physical key state for switch-on-release.
        if let Some(r) = ReliableEvent::from_input(&ev) {
            self.local_pressed.apply(r);
        }
        if let Some(until) = self.resume_until
            && !self.remote
            && matches!(ev, InputEvent::Key { down: true, .. })
            && Instant::now() + RESUME_WINDOW > until + RESUME_GRACE
        {
            // The user is typing on this machine (past the first seconds,
            // when keys still come from the game): don't yank control away.
            self.resume_until = None;
            info!("usás el teclado local: no vuelvo al host automáticamente");
        }
        let verdict = match self.matcher.feed(&ev) {
            Match::Fired(a) => {
                self.action(a);
                Verdict::Block
            }
            Match::Swallow => Verdict::Block,
            Match::None => {
                if self.remote && !self.paused {
                    self.forward(ev);
                    Verdict::Block
                } else {
                    if let InputEvent::MouseMove { dx, dy } = ev
                        && !self.remote
                        && self.edge_switch
                        && self.mode == MouseMode::Absolute
                        && self.pending_remote.is_none()
                    {
                        self.edge_out(dx, dy);
                    }
                    Verdict::Pass
                }
            }
        };
        if self.pending_remote.is_some() || self.remote {
            self.housekeeping();
        }
        verdict
    }

    fn on_idle(&mut self) {
        let req = f64::from_bits(
            self.shared
                .sensitivity_request
                .swap(f64::NAN.to_bits(), Ordering::AcqRel),
        );
        if !req.is_nan() {
            self.scaler.set_sensitivity(req.clamp(SENS_MIN, SENS_MAX));
            self.publish();
            info!(sensitivity = self.scaler.sensitivity(), "sensibilidad");
        }
        self.housekeeping();
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.leave("cliente detenido");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64, y: f64) -> PointerPos {
        PointerPos {
            x,
            y,
            left: -1920.0,
            top: 0.0,
            right: 1920.0,
            bottom: 1080.0,
        }
    }

    #[test]
    fn edge_hysteresis_and_entry_points() {
        let mut armed = false;
        // Starts disarmed even at the edge.
        assert_eq!(
            edge_hit(&at(1919.0, 540.0), Edge::Right, 1.0, &mut armed),
            None
        );
        // Inside the re-arm band: still disarmed.
        assert_eq!(
            edge_hit(&at(1916.0, 540.0), Edge::Right, 1.0, &mut armed),
            None
        );
        assert!(!armed);
        assert_eq!(
            edge_hit(&at(1000.0, 540.0), Edge::Right, 1.0, &mut armed),
            None
        );
        assert!(armed);
        assert_eq!(
            edge_hit(&at(1918.0, 540.0), Edge::Right, 1.0, &mut armed),
            Some((0.0, 0.5))
        );
        assert!(!armed);
        // Left edge of a multi-monitor desktop starting at negative X.
        let mut armed = true;
        assert_eq!(
            edge_hit(&at(-1920.0, 0.0), Edge::Left, 1.0, &mut armed),
            Some((1.0, 0.0))
        );
        let mut armed = true;
        assert_eq!(
            edge_hit(&at(0.0, 1079.0), Edge::Bottom, 0.0, &mut armed),
            Some((0.5, 0.0))
        );
        let mut armed = true;
        assert_eq!(
            edge_hit(&at(0.0, 0.0), Edge::Top, 0.0, &mut armed),
            Some((0.5, 1.0))
        );
    }

    #[test]
    fn abs_coords_clamp() {
        assert_eq!(abs_coords((-1.0, 2.0)), (0, 65535));
        assert_eq!(abs_coords((0.5, 0.0)), (32768, 0));
    }
}
