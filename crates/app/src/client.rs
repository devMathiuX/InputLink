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

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, TrySendError};
use inputlink_core::{InputEvent, MouseMode, PressedState, ReliableEvent, SubpixelScaler};
use inputlink_hotkeys::{Hotkey, Match, Matcher};
use inputlink_net::LinkStatus;
use inputlink_net::TxCmd;
use inputlink_platform::{CaptureControl, CaptureHandler, Verdict};
use std::sync::atomic::Ordering;
use tracing::{info, warn};

use crate::config::{ClientCfg, Edge};

/// Auto-return to local after this long without a connection.
pub const OFFLINE_RELEASE: Duration = Duration::from_millis(1000);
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
    hosts: usize,
    // Absolute mode: virtual cursor on the host screen.
    vpos: (f64, f64),
    edge_switch: bool,
    host_edge: Edge,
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
            hosts: cfg.hosts.len(),
            vpos: (0.5, 0.5),
            edge_switch: cfg.screens.edge_switch,
            host_edge: cfg.screens.host_edge,
            dropped: 0,
        })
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
        self.vpos = (0.5, 0.5);
        self.seen_gen = self.link.generation.load(Ordering::Acquire);
        self.send(TxCmd::Reliable(ReliableEvent::Enter(self.mode)));
        self.ctl.set_grab(true);
        self.ctl.set_lock_cursor(self.lock);
        info!(mode = ?self.mode, sens = self.scaler.sensitivity(), "▶ control en el HOST");
    }

    /// Return control to the local machine (immediate).
    pub fn go_local(&mut self) {
        self.pending_remote = None;
        if self.remote {
            self.send(TxCmd::Reliable(ReliableEvent::ReleaseAll));
            self.send(TxCmd::Reliable(ReliableEvent::Leave));
            info!("◀ control LOCAL");
        }
        self.remote = false;
        self.ctl.set_grab(false);
        self.ctl.set_lock_cursor(false);
    }

    /// Panic: unconditional release.
    pub fn panic_release(&mut self) {
        self.paused = false;
        self.go_local();
        self.ctl.set_grab(false);
        self.ctl.set_lock_cursor(false);
        warn!("tecla de PÁNICO: grab, lock y cursor liberados");
    }

    fn action(&mut self, a: Action) {
        match a {
            Action::Panic => self.panic_release(),
            Action::Toggle => {
                if self.remote || self.pending_remote.is_some() {
                    self.go_local();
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
                let s = ((self.scaler.sensitivity() + d) * 1000.0).round() / 1000.0;
                self.scaler.set_sensitivity(s);
                info!(sensitivity = self.scaler.sensitivity(), "sensibilidad");
            }
            Action::Pause => {
                if self.paused {
                    self.paused = false;
                    info!("transmisión reanudada");
                    self.go_remote();
                } else if self.remote {
                    self.go_local();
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
                    self.go_local();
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
            self.go_local();
            return;
        }
        let nx = (self.vpos.0 * 65535.0).round() as u16;
        let ny = (self.vpos.1 * 65535.0).round() as u16;
        self.send(TxCmd::Abs(nx, ny));
    }
}

impl CaptureHandler for Pipeline {
    #[inline]
    fn on_event(&mut self, ev: InputEvent) -> Verdict {
        // Track physical key state for switch-on-release.
        if let Some(r) = ReliableEvent::from_input(&ev) {
            self.local_pressed.apply(r);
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
        self.housekeeping();
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.go_local();
    }
}
