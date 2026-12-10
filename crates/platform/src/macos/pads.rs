//! Gamepads on macOS: reading only, through `gilrs` (IOKit HID + the SDL
//! mapping database, so Xbox, PlayStation and Switch pads come out in the
//! same layout). macOS has no public way to create a virtual game
//! controller, so a Mac can send its pad but not receive one.

use std::time::{Duration, Instant};

use gilrs::{Axis, Button, EventType, GamepadId, Gilrs};
use inputlink_core::{MAX_PADS, PadButton, PadState};
use tracing::{info, warn};

use crate::gamepad::{PadEvent, PadSource, free_slot};
use crate::{ErrorKind, PlatformError, Result};

/// Physical pads through gilrs.
pub struct GilrsPads {
    gilrs: Gilrs,
    slots: [Option<GamepadId>; MAX_PADS],
    last: [PadState; MAX_PADS],
    /// Pads present at startup, announced on the first `poll`.
    initial: Vec<GamepadId>,
}

fn axis(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0) as i16
}

fn trigger(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0) as u8
}

const BUTTONS: [(Button, PadButton); 15] = [
    (Button::South, PadButton::A),
    (Button::East, PadButton::B),
    (Button::West, PadButton::X),
    (Button::North, PadButton::Y),
    (Button::LeftTrigger, PadButton::LeftShoulder),
    (Button::RightTrigger, PadButton::RightShoulder),
    (Button::Select, PadButton::Back),
    (Button::Start, PadButton::Start),
    (Button::Mode, PadButton::Guide),
    (Button::LeftThumb, PadButton::LeftThumb),
    (Button::RightThumb, PadButton::RightThumb),
    (Button::DPadUp, PadButton::Up),
    (Button::DPadDown, PadButton::Down),
    (Button::DPadLeft, PadButton::Left),
    (Button::DPadRight, PadButton::Right),
];

impl GilrsPads {
    /// Open the HID manager.
    pub fn new() -> Result<Self> {
        let gilrs = Gilrs::new().map_err(|e| {
            PlatformError::new(ErrorKind::Os, format!("no se pudo leer joysticks: {e}"), "")
        })?;
        let initial = gilrs.gamepads().map(|(id, _)| id).collect();
        Ok(Self {
            gilrs,
            slots: [None; MAX_PADS],
            last: [PadState::NEUTRAL; MAX_PADS],
            initial,
        })
    }

    fn slot_of(&self, id: GamepadId) -> Option<u8> {
        self.slots
            .iter()
            .position(|s| *s == Some(id))
            .map(|i| i as u8)
    }

    fn connect(&mut self, id: GamepadId, out: &mut dyn FnMut(PadEvent)) {
        if self.slot_of(id).is_some() {
            return;
        }
        let used = self.slots.map(|s| s.is_some());
        let Some(slot) = free_slot(&used) else {
            warn!("más de {MAX_PADS} joysticks: se ignora uno");
            return;
        };
        if let Some(s) = self.slots.get_mut(usize::from(slot)) {
            *s = Some(id);
        }
        info!(
            slot,
            name = self.gilrs.gamepad(id).name(),
            "joystick detectado"
        );
        out(PadEvent::Connected(slot));
        self.refresh(id, slot, out);
    }

    fn refresh(&mut self, id: GamepadId, slot: u8, out: &mut dyn FnMut(PadEvent)) {
        let g = self.gilrs.gamepad(id);
        let mut s = PadState::NEUTRAL;
        for (b, pb) in BUTTONS {
            s.set(pb, g.is_pressed(b));
        }
        let tv = |b| g.button_data(b).map_or(0.0, |d| d.value());
        s.lt = trigger(tv(Button::LeftTrigger2));
        s.rt = trigger(tv(Button::RightTrigger2));
        // gilrs already reports Y axes with up = positive, like XInput.
        s.lx = axis(g.value(Axis::LeftStickX));
        s.ly = axis(g.value(Axis::LeftStickY));
        s.rx = axis(g.value(Axis::RightStickX));
        s.ry = axis(g.value(Axis::RightStickY));
        if let Some(last) = self.last.get_mut(usize::from(slot))
            && *last != s
        {
            *last = s;
            out(PadEvent::State(slot, s));
        }
    }
}

impl PadSource for GilrsPads {
    fn poll(&mut self, timeout: Duration, out: &mut dyn FnMut(PadEvent)) {
        for id in std::mem::take(&mut self.initial) {
            self.connect(id, out);
        }
        let deadline = Instant::now() + timeout;
        let mut wait = Some(timeout);
        while let Some(ev) = self.gilrs.next_event_blocking(wait) {
            // After the first event, drain without blocking.
            wait = Some(Duration::ZERO);
            match ev.event {
                EventType::Connected => self.connect(ev.id, out),
                EventType::Disconnected => {
                    if let Some(slot) = self.slot_of(ev.id) {
                        if let Some(s) = self.slots.get_mut(usize::from(slot)) {
                            *s = None;
                        }
                        if let Some(l) = self.last.get_mut(usize::from(slot)) {
                            *l = PadState::NEUTRAL;
                        }
                        info!(slot, "joystick desconectado");
                        out(PadEvent::Disconnected(slot));
                    }
                }
                EventType::Dropped | EventType::ForceFeedbackEffectCompleted => {}
                _ => {
                    if let Some(slot) = self.slot_of(ev.id) {
                        self.refresh(ev.id, slot, out);
                    }
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
    }

    fn names(&self) -> Vec<(u8, String)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.map(|id| (i as u8, self.gilrs.gamepad(id).name().to_owned())))
            .collect()
    }
}
