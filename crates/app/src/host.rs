//! Host side: protocol events → injector, with stuck-key protection.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use inputlink_core::{MAX_PADS, MouseMode, PadState, PressedState, ReliableEvent};
use inputlink_net::{EndReason, HostHandler, HostSink};
use inputlink_platform::InputInjector;
use inputlink_platform::gamepad::PadInjector;
use tracing::{info, warn};

/// State shared with a UI.
#[derive(Debug, Default)]
pub struct HostShared {
    /// A client has a session.
    pub connected: AtomicBool,
    /// The client is controlling this machine right now.
    pub controlled: AtomicBool,
    /// Name of the connected client.
    pub client: Mutex<String>,
    /// Virtual gamepads plugged in right now (bit per slot).
    pub pads: AtomicU8,
}

/// Wraps an injector and remembers every key/button it pressed, so it can
/// always release them (session end, LEAVE, BYE, timeout, drop).
pub struct HostSide<I: InputInjector> {
    inj: I,
    pressed: PressedState,
    mode: MouseMode,
    controlled: bool,
    shared: Arc<HostShared>,
    pads: Option<Box<dyn PadInjector + Send>>,
    /// What each virtual pad shows now.
    pad_state: [PadState; MAX_PADS],
    /// Slots with a virtual pad plugged in.
    pad_live: u8,
}

impl<I: InputInjector> HostSide<I> {
    /// Wrap an injector.
    pub fn new(inj: I) -> Self {
        Self {
            inj,
            pressed: PressedState::new(),
            mode: MouseMode::Relative,
            controlled: false,
            shared: Arc::default(),
            pads: None,
            pad_state: [PadState::NEUTRAL; MAX_PADS],
            pad_live: 0,
        }
    }

    /// Also drive virtual gamepads.
    pub fn with_pads(mut self, pads: Box<dyn PadInjector + Send>) -> Self {
        self.pads = Some(pads);
        self
    }

    /// Set the state of virtual pad `slot` (plugs it in on first use).
    fn set_pad(&mut self, slot: u8, st: PadState) {
        let Some(pads) = self.pads.as_mut() else {
            return;
        };
        let i = usize::from(slot);
        let Some(cur) = self.pad_state.get_mut(i) else {
            return;
        };
        let bit = 1u8 << i;
        if self.pad_live & bit != 0 && *cur == st {
            return;
        }
        *cur = st;
        pads.update(slot, &st);
        if self.pad_live & bit == 0 {
            self.pad_live |= bit;
            self.shared.pads.store(self.pad_live, Ordering::Release);
        }
    }

    fn pad_button(&mut self, slot: u8, b: inputlink_core::PadButton, down: bool) {
        if let Some(mut st) = self.pad_state.get(usize::from(slot)).copied() {
            st.set(b, down);
            self.set_pad(slot, st);
        }
    }

    /// Unplug virtual pad `slot`.
    fn remove_pad(&mut self, slot: u8) {
        if usize::from(slot) >= MAX_PADS {
            return;
        }
        let bit = 1u8 << slot;
        if self.pad_live & bit == 0 {
            return;
        }
        if let Some(p) = self.pads.as_mut() {
            p.remove(slot);
        }
        if let Some(st) = self.pad_state.get_mut(usize::from(slot)) {
            *st = PadState::NEUTRAL;
        }
        self.pad_live &= !bit;
        self.shared.pads.store(self.pad_live, Ordering::Release);
    }

    /// Unplug every virtual pad.
    pub fn remove_pads(&mut self) {
        for slot in 0..MAX_PADS as u8 {
            self.remove_pad(slot);
        }
    }

    /// Virtual pads plugged in (bit per slot).
    pub fn pads_live(&self) -> u8 {
        self.pad_live
    }

    /// Shared state for a UI.
    pub fn shared(&self) -> Arc<HostShared> {
        Arc::clone(&self.shared)
    }

    fn set_controlled(&mut self, c: bool) {
        self.controlled = c;
        self.shared.controlled.store(c, Ordering::Release);
    }

    /// Keys/buttons currently held by us.
    pub fn pressed(&self) -> &PressedState {
        &self.pressed
    }

    /// Being controlled right now?
    pub fn controlled(&self) -> bool {
        self.controlled
    }

    /// Access the injector.
    pub fn injector(&self) -> &I {
        &self.inj
    }

    /// Release every pressed key/button and centre every virtual pad.
    pub fn release_all(&mut self) {
        let inj = &mut self.inj;
        self.pressed.release_all(|ev| match ev {
            ReliableEvent::KeyUp(k) => inj.key(k, false),
            ReliableEvent::ButtonUp(b) => inj.button(b, false),
            _ => {}
        });
        for slot in 0..MAX_PADS as u8 {
            if self.pad_live & (1 << slot) != 0 {
                self.set_pad(slot, PadState::NEUTRAL);
            }
        }
    }
}

impl<I: InputInjector> HostSink for HostSide<I> {
    #[inline]
    fn motion(&mut self, dx: i32, dy: i32) {
        self.inj.motion(dx, dy);
    }

    #[inline]
    fn abs(&mut self, x: u16, y: u16) {
        self.inj.abs(x, y);
    }

    #[inline]
    fn wheel(&mut self, v: i32, h: i32) {
        self.inj.wheel(v, h);
    }

    #[inline]
    fn pad(&mut self, slot: u8, state: PadState) {
        self.set_pad(slot, state);
    }

    #[inline]
    fn reliable(&mut self, ev: ReliableEvent) {
        match ev {
            ReliableEvent::PadDown(slot, b) => self.pad_button(slot, b, true),
            ReliableEvent::PadUp(slot, b) => self.pad_button(slot, b, false),
            ReliableEvent::PadRemove(slot) => self.remove_pad(slot),
            ReliableEvent::KeyDown(k) | ReliableEvent::KeyUp(k) => {
                if self.pressed.apply(ev) {
                    self.inj.key(k, matches!(ev, ReliableEvent::KeyDown(_)));
                }
            }
            ReliableEvent::ButtonDown(b) | ReliableEvent::ButtonUp(b) => {
                if self.pressed.apply(ev) {
                    self.inj
                        .button(b, matches!(ev, ReliableEvent::ButtonDown(_)));
                }
            }
            ReliableEvent::ReleaseAll => self.release_all(),
            ReliableEvent::Enter(m) => {
                self.mode = m;
                self.set_controlled(true);
                warn!(mode = ?m, "⚠ ESTE EQUIPO ESTÁ SIENDO CONTROLADO REMOTAMENTE");
            }
            ReliableEvent::Leave => {
                self.release_all();
                self.set_controlled(false);
                info!("el cliente devolvió el control");
            }
            ReliableEvent::SetMode(m) => {
                self.mode = m;
                info!(mode = ?m, "modo de mouse");
            }
            ReliableEvent::Bye => self.release_all(),
        }
    }
}

impl<I: InputInjector> HostHandler for HostSide<I> {
    fn on_session_start(&mut self, peer: SocketAddr, session: u16, client: &str) {
        warn!(%peer, client, session, "⚠ cliente conectado: puede controlar este equipo");
        if let Ok(mut g) = self.shared.client.lock() {
            *g = client.to_owned();
        }
        self.shared.connected.store(true, Ordering::Release);
    }

    fn on_session_end(&mut self, reason: EndReason) {
        let n = self.pressed.count();
        self.release_all();
        // A clean goodbye unplugs the virtual pads; after a network hiccup
        // they stay (centred), so games do not drop the player on reconnect.
        if matches!(reason, EndReason::Bye | EndReason::Shutdown) {
            self.remove_pads();
        }
        self.set_controlled(false);
        self.shared.connected.store(false, Ordering::Release);
        info!(?reason, liberadas = n, "sesión terminada");
    }
}

impl<I: InputInjector> Drop for HostSide<I> {
    fn drop(&mut self) {
        self.release_all();
        self.remove_pads();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inputlink_core::{InputEvent, KeyCode, MouseButton};
    use inputlink_platform::synthetic::{Injected, RecordingInjector};

    #[test]
    fn releases_on_session_end_and_drop() {
        let rec = RecordingInjector::default();
        let mut h = HostSide::new(rec.clone());
        let a = KeyCode::keyboard(0x04);
        h.reliable(ReliableEvent::KeyDown(a));
        h.reliable(ReliableEvent::ButtonDown(MouseButton::Left));
        h.reliable(ReliableEvent::KeyUp(KeyCode::keyboard(0x05))); // orphan: filtered
        h.on_session_end(EndReason::Timeout);
        let got = rec.take();
        assert_eq!(
            got,
            vec![
                Injected::Event(InputEvent::Key {
                    code: a,
                    down: true
                }),
                Injected::Event(InputEvent::Button {
                    button: MouseButton::Left,
                    down: true
                }),
                Injected::Event(InputEvent::Button {
                    button: MouseButton::Left,
                    down: false
                }),
                Injected::Event(InputEvent::Key {
                    code: a,
                    down: false
                }),
            ]
        );
        h.reliable(ReliableEvent::KeyDown(a));
        drop(h);
        assert_eq!(
            rec.take().last(),
            Some(&Injected::Event(InputEvent::Key {
                code: a,
                down: false
            }))
        );
    }

    #[test]
    fn pads_follow_state_and_edges_and_release() {
        use inputlink_core::PadButton;
        use inputlink_platform::gamepad::{PadCall, RecordingPads};
        let rec = RecordingInjector::default();
        let pads = RecordingPads::default();
        let mut h = HostSide::new(rec).with_pads(Box::new(pads.clone()));
        let st = PadState {
            lx: 500,
            ..PadState::NEUTRAL
        };
        h.pad(1, st);
        h.pad(1, st); // same state from the next packet: nothing
        let mut a = st;
        a.set(PadButton::A, true);
        h.reliable(ReliableEvent::PadDown(1, PadButton::A));
        h.pad(1, a); // snapshot agrees: nothing
        assert_eq!(h.pads_live(), 0b10);
        h.reliable(ReliableEvent::Leave);
        assert_eq!(
            pads.take(),
            vec![
                PadCall::Update(1, st),
                PadCall::Update(1, a),
                PadCall::Update(1, PadState::NEUTRAL),
            ]
        );
        // Timeout keeps the pad (centred); BYE unplugs it.
        h.pad(1, a);
        h.on_session_end(EndReason::Timeout);
        assert_eq!(h.pads_live(), 0b10);
        h.on_session_end(EndReason::Bye);
        assert_eq!(h.pads_live(), 0);
        assert_eq!(
            pads.take(),
            vec![
                PadCall::Update(1, a),
                PadCall::Update(1, PadState::NEUTRAL),
                PadCall::Remove(1),
            ]
        );
        h.reliable(ReliableEvent::PadUp(7, PadButton::B)); // bad slot: ignored
        h.reliable(ReliableEvent::PadRemove(2)); // never plugged: nothing
        assert!(pads.take().is_empty());
    }

    #[test]
    fn leave_releases() {
        let rec = RecordingInjector::default();
        let mut h = HostSide::new(rec.clone());
        h.reliable(ReliableEvent::Enter(MouseMode::Relative));
        assert!(h.controlled());
        h.reliable(ReliableEvent::KeyDown(KeyCode::keyboard(0xE0)));
        h.reliable(ReliableEvent::Leave);
        assert!(!h.controlled());
        assert!(h.pressed().is_empty());
    }
}
