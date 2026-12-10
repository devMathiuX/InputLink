//! Gamepads (joysticks): client-side reading, host-side virtual controller.
//!
//! | OS | Read (client) | Virtual pad (host) |
//! |---|---|---|
//! | Linux | evdev (`EVIOCGRAB` while remote) | uinput, Xbox 360 ids |
//! | Windows | XInput (Xbox and compatible pads) | ViGEmBus driver, Xbox 360 |
//! | macOS | IOKit HID via `gilrs` | not supported |
//!
//! Everything is normalized to [`PadState`] (Xbox 360 / XInput layout).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use inputlink_core::{MAX_PADS, PadState};

use crate::Result;

/// Something happened to a pad slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadEvent {
    /// A pad appeared in this slot (its state follows as [`PadEvent::State`]).
    Connected(u8),
    /// New state (one per hardware report, so quick taps are not merged).
    State(u8, PadState),
    /// The pad in this slot was unplugged.
    Disconnected(u8),
}

/// Client side: physical gamepads.
pub trait PadSource {
    /// Wait up to `timeout` for input and report what changed.
    fn poll(&mut self, timeout: Duration, out: &mut dyn FnMut(PadEvent));
    /// `(slot, name)` of the pads connected now.
    fn names(&self) -> Vec<(u8, String)>;
    /// Hide the pads from local programs (Linux `EVIOCGRAB`; no-op elsewhere).
    fn set_exclusive(&mut self, on: bool) {
        let _ = on;
    }
}

/// Host side: virtual controllers, one per slot, created on first use.
pub trait PadInjector {
    /// Set the full state of the virtual pad in `slot` (plugs it in if needed).
    fn update(&mut self, slot: u8, state: &PadState);
    /// Unplug the virtual pad in `slot`, if any.
    fn remove(&mut self, slot: u8);
    /// Failed operations so far.
    fn errors(&self) -> u64;
}

/// Where to download the ViGEmBus driver (Windows hosts).
pub const VIGEM_URL: &str = "https://github.com/nefarius/ViGEmBus/releases/latest";

/// Native gamepad reader for this OS.
/// Build it on the thread that will poll it (some backends are not `Send`).
pub fn native_pad_source() -> Result<Box<dyn PadSource>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(crate::linux::EvdevPads::new()))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(crate::windows::XInputPads::new()))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(crate::macos::GilrsPads::new()?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Err(crate::PlatformError::new(
            crate::ErrorKind::Unsupported,
            "joystick no soportado en este sistema",
            "",
        ))
    }
}

/// Native virtual-pad backend for this OS.
pub fn native_pad_injector() -> Result<Box<dyn PadInjector + Send>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(crate::linux::UinputPads::new()?))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(crate::windows::VigemPads::new()?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(crate::PlatformError::new(
            crate::ErrorKind::Unsupported,
            "este equipo no puede crear un joystick virtual (en Mac no está disponible)",
            "",
        ))
    }
}

/// What a [`RecordingPads`] received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadCall {
    /// `update(slot, state)`.
    Update(u8, PadState),
    /// `remove(slot)`.
    Remove(u8),
}

/// Records every call (tests).
#[derive(Clone, Debug, Default)]
pub struct RecordingPads(pub Arc<Mutex<Vec<PadCall>>>);

impl RecordingPads {
    /// Take what was recorded so far.
    pub fn take(&self) -> Vec<PadCall> {
        self.0
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }
}

impl PadInjector for RecordingPads {
    fn update(&mut self, slot: u8, state: &PadState) {
        if let Ok(mut g) = self.0.lock() {
            g.push(PadCall::Update(slot, *state));
        }
    }
    fn remove(&mut self, slot: u8) {
        if let Ok(mut g) = self.0.lock() {
            g.push(PadCall::Remove(slot));
        }
    }
    fn errors(&self) -> u64 {
        0
    }
}

/// First free slot in `used`.
#[allow(dead_code)] // not every backend allocates slots itself
pub(crate) fn free_slot(used: &[bool; MAX_PADS]) -> Option<u8> {
    used.iter().position(|u| !u).map(|i| i as u8)
}
