//! Gamepads on Windows.
//!
//! * [`XInputPads`] polls `XInputGetState` (xinput1_4.dll, Windows 8+) every
//!   millisecond for connected slots. XInput is already the Xbox 360 layout,
//!   so nothing is remapped. Empty slots are probed only every 2 s, because
//!   `XInputGetState` on a disconnected slot is slow. PlayStation/Switch pads
//!   need Steam Input or DS4Windows to appear as XInput. The Guide button is
//!   not reported by the public XInput API.
//! * [`VigemPads`] creates virtual Xbox 360 controllers through the
//!   **ViGEmBus** driver (the same one DS4Windows, Steam streaming tools and
//!   Parsec use), via the pure-Rust `vigem-client` crate. Windows has no
//!   built-in way to create an XInput device, so the driver must be installed
//!   once; without it the host keeps working for keyboard and mouse.

use std::time::{Duration, Instant};

use inputlink_core::{MAX_PADS, PadButton, PadState};
use tracing::{info, warn};
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};
use windows::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};

use crate::gamepad::{PadEvent, PadInjector, PadSource};
use crate::{ErrorKind, PlatformError, Result};

const PROBE_EVERY: Duration = Duration::from_secs(2);
const POLL_EVERY: Duration = Duration::from_millis(1);
const ERROR_SUCCESS: u32 = 0;

/// Help text shown when ViGEmBus is missing.
pub const VIGEM_HINT: &str = "instalá el driver ViGEmBus (gratis): https://github.com/nefarius/ViGEmBus/releases/latest y volvé a abrir InputLink";

/// Physical pads through XInput.
pub struct XInputPads {
    connected: [bool; MAX_PADS],
    last: [PadState; MAX_PADS],
    packet: [u32; MAX_PADS],
    last_probe: Option<Instant>,
}

impl Default for XInputPads {
    fn default() -> Self {
        Self::new()
    }
}

fn read(slot: u8) -> Option<XINPUT_STATE> {
    let mut st = XINPUT_STATE::default();
    // SAFETY: `st` is a valid, writable XINPUT_STATE; the index is < 4.
    let rc = unsafe { XInputGetState(u32::from(slot), &mut st) };
    (rc == ERROR_SUCCESS).then_some(st)
}

fn to_state(st: &XINPUT_STATE) -> PadState {
    let g = &st.Gamepad;
    PadState {
        buttons: g.wButtons.0 & PadButton::VALID_MASK,
        lt: g.bLeftTrigger,
        rt: g.bRightTrigger,
        lx: g.sThumbLX,
        ly: g.sThumbLY,
        rx: g.sThumbRX,
        ry: g.sThumbRY,
    }
}

impl XInputPads {
    /// Start; pads are found on the first `poll`.
    pub fn new() -> Self {
        Self {
            connected: [false; MAX_PADS],
            last: [PadState::NEUTRAL; MAX_PADS],
            packet: [0; MAX_PADS],
            last_probe: None,
        }
    }
}

impl PadSource for XInputPads {
    fn poll(&mut self, timeout: Duration, out: &mut dyn FnMut(PadEvent)) {
        let probe = self.last_probe.is_none_or(|t| t.elapsed() >= PROBE_EVERY);
        if probe {
            self.last_probe = Some(Instant::now());
        }
        for slot in 0..MAX_PADS as u8 {
            let i = usize::from(slot);
            let (Some(conn), Some(last), Some(pkt)) = (
                self.connected.get_mut(i),
                self.last.get_mut(i),
                self.packet.get_mut(i),
            ) else {
                continue;
            };
            if !*conn && !probe {
                continue;
            }
            match read(slot) {
                Some(st) => {
                    if !*conn {
                        *conn = true;
                        info!(slot, "joystick XInput detectado");
                        out(PadEvent::Connected(slot));
                        *pkt = st.dwPacketNumber.wrapping_sub(1);
                    }
                    if st.dwPacketNumber != *pkt {
                        *pkt = st.dwPacketNumber;
                        let s = to_state(&st);
                        if s != *last {
                            *last = s;
                            out(PadEvent::State(slot, s));
                        }
                    }
                }
                None if *conn => {
                    *conn = false;
                    *last = PadState::NEUTRAL;
                    info!(slot, "joystick XInput desconectado");
                    out(PadEvent::Disconnected(slot));
                }
                None => {}
            }
        }
        std::thread::sleep(if self.connected.contains(&true) {
            POLL_EVERY.min(timeout)
        } else {
            timeout
        });
    }

    fn names(&self) -> Vec<(u8, String)> {
        self.connected
            .iter()
            .enumerate()
            .filter(|(_, c)| **c)
            .map(|(i, _)| (i as u8, format!("Mando XInput {}", i + 1)))
            .collect()
    }
}

/// Virtual Xbox 360 pads through ViGEmBus.
pub struct VigemPads {
    client: Client,
    pads: [Option<Xbox360Wired<Client>>; MAX_PADS],
    failed: [bool; MAX_PADS],
    errors: u64,
}

fn vigem_err(e: vigem_client::Error) -> PlatformError {
    match e {
        vigem_client::Error::BusNotFound => PlatformError::new(
            ErrorKind::NoDevice,
            "falta el driver ViGEmBus para crear el joystick virtual",
            VIGEM_HINT,
        ),
        other => PlatformError::new(ErrorKind::Os, format!("ViGEmBus: {other}"), VIGEM_HINT),
    }
}

impl VigemPads {
    /// Connect to the ViGEmBus driver (fails fast if it is not installed).
    pub fn new() -> Result<Self> {
        let client = Client::connect().map_err(vigem_err)?;
        Ok(Self {
            client,
            pads: [const { None }; MAX_PADS],
            failed: [false; MAX_PADS],
            errors: 0,
        })
    }

    fn plug(&self, slot: u8) -> Result<Xbox360Wired<Client>> {
        let client = self.client.try_clone().map_err(vigem_err)?;
        let mut t = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
        t.plugin().map_err(vigem_err)?;
        t.wait_ready().map_err(vigem_err)?;
        info!(slot, "joystick virtual creado (Xbox 360, ViGEmBus)");
        Ok(t)
    }
}

impl PadInjector for VigemPads {
    fn update(&mut self, slot: u8, s: &PadState) {
        let i = usize::from(slot);
        let needs = matches!(
            (self.pads.get(i), self.failed.get(i)),
            (Some(None), Some(false))
        );
        if needs {
            match self.plug(slot) {
                Ok(t) => {
                    if let Some(p) = self.pads.get_mut(i) {
                        *p = Some(t);
                    }
                }
                Err(e) => {
                    warn!(slot, "no se pudo crear el joystick virtual: {e}");
                    if let Some(f) = self.failed.get_mut(i) {
                        *f = true;
                    }
                }
            }
        }
        let Some(Some(t)) = self.pads.get_mut(i) else {
            self.errors += 1;
            return;
        };
        let report = XGamepad {
            buttons: XButtons { raw: s.buttons },
            left_trigger: s.lt,
            right_trigger: s.rt,
            thumb_lx: s.lx,
            thumb_ly: s.ly,
            thumb_rx: s.rx,
            thumb_ry: s.ry,
        };
        if t.update(&report).is_err() {
            self.errors += 1;
        }
    }

    fn remove(&mut self, slot: u8) {
        let i = usize::from(slot);
        if let Some(p) = self.pads.get_mut(i)
            && let Some(mut t) = p.take()
        {
            let _ = t.unplug();
            info!(slot, "joystick virtual quitado");
        }
        if let Some(f) = self.failed.get_mut(i) {
            *f = false;
        }
    }

    fn errors(&self) -> u64 {
        self.errors
    }
}

impl Drop for VigemPads {
    fn drop(&mut self) {
        for slot in 0..MAX_PADS as u8 {
            self.remove(slot);
        }
    }
}
