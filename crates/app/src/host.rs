//! Host side: protocol events → injector, with stuck-key protection.

use std::net::SocketAddr;

use inputlink_core::{MouseMode, PressedState, ReliableEvent};
use inputlink_net::{EndReason, HostHandler, HostSink};
use inputlink_platform::InputInjector;
use tracing::{info, warn};

/// Wraps an injector and remembers every key/button it pressed, so it can
/// always release them (session end, LEAVE, BYE, timeout, drop).
pub struct HostSide<I: InputInjector> {
    inj: I,
    pressed: PressedState,
    mode: MouseMode,
    controlled: bool,
}

impl<I: InputInjector> HostSide<I> {
    /// Wrap an injector.
    pub fn new(inj: I) -> Self {
        Self {
            inj,
            pressed: PressedState::new(),
            mode: MouseMode::Relative,
            controlled: false,
        }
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

    /// Release every pressed key/button.
    pub fn release_all(&mut self) {
        let inj = &mut self.inj;
        self.pressed.release_all(|ev| match ev {
            ReliableEvent::KeyUp(k) => inj.key(k, false),
            ReliableEvent::ButtonUp(b) => inj.button(b, false),
            _ => {}
        });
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
    fn reliable(&mut self, ev: ReliableEvent) {
        match ev {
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
                self.controlled = true;
                warn!(mode = ?m, "⚠ ESTE EQUIPO ESTÁ SIENDO CONTROLADO REMOTAMENTE");
            }
            ReliableEvent::Leave => {
                self.release_all();
                self.controlled = false;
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
    }

    fn on_session_end(&mut self, reason: EndReason) {
        let n = self.pressed.count();
        self.release_all();
        self.controlled = false;
        info!(?reason, liberadas = n, "sesión terminada");
    }
}

impl<I: InputInjector> Drop for HostSide<I> {
    fn drop(&mut self) {
        self.release_all();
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
