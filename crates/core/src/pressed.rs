//! Pressed-key state machine. The host keeps one so it can always release
//! everything it injected (disconnect, LEAVE, timeout, shutdown): no stuck keys.

use crate::event::{KeyCode, MouseButton, ReliableEvent};

const CONSUMER_SLOTS: usize = 8;

/// Bitset of pressed keyboard keys (HID page 0x07), consumer keys and buttons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PressedState {
    keys: [u64; 4],
    consumer: [u16; CONSUMER_SLOTS],
    buttons: u16,
}

impl PressedState {
    /// Empty state.
    pub const fn new() -> Self {
        Self {
            keys: [0; 4],
            consumer: [0; CONSUMER_SLOTS],
            buttons: 0,
        }
    }

    /// `true` if nothing is pressed.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.keys == [0; 4] && self.buttons == 0 && self.consumer == [0; CONSUMER_SLOTS]
    }

    /// Number of pressed keys + buttons.
    pub fn count(&self) -> usize {
        self.keys
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum::<usize>()
            + self.buttons.count_ones() as usize
            + self.consumer.iter().filter(|&&c| c != 0).count()
    }

    /// Is `code` currently pressed?
    #[inline]
    pub fn is_key_down(&self, code: KeyCode) -> bool {
        if code.is_keyboard() {
            let i = (code.0 & 0xFF) as usize;
            self.keys
                .get(i / 64)
                .is_some_and(|w| w & (1u64 << (i % 64)) != 0)
        } else {
            self.consumer.contains(&code.0)
        }
    }

    /// Is `b` currently pressed?
    #[inline]
    pub fn is_button_down(&self, b: MouseButton) -> bool {
        self.buttons & (1 << b.index()) != 0
    }

    fn set_key(&mut self, code: KeyCode, down: bool) -> bool {
        if code.is_keyboard() {
            let i = (code.0 & 0xFF) as usize;
            let bit = 1u64 << (i % 64);
            let Some(w) = self.keys.get_mut(i / 64) else {
                return false;
            };
            let was = *w & bit != 0;
            if down {
                *w |= bit;
            } else {
                *w &= !bit;
            }
            was != down
        } else if down {
            if self.consumer.contains(&code.0) {
                return false;
            }
            match self.consumer.iter_mut().find(|c| **c == 0) {
                Some(slot) => {
                    *slot = code.0;
                    true
                }
                // All slots busy: still inject, just untracked.
                None => true,
            }
        } else {
            match self.consumer.iter_mut().find(|c| **c == code.0) {
                Some(slot) => {
                    *slot = 0;
                    true
                }
                None => false,
            }
        }
    }

    fn set_button(&mut self, b: MouseButton, down: bool) -> bool {
        let bit = 1u16 << b.index();
        let was = self.buttons & bit != 0;
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        was != down
    }

    /// Update the state with a key/button event.
    ///
    /// Returns `true` if the event should be injected: downs always are (the
    /// OS ignores duplicate downs and games may want them), ups only if the
    /// key was down (never inject an orphan release).
    #[inline]
    pub fn apply(&mut self, ev: ReliableEvent) -> bool {
        match ev {
            ReliableEvent::KeyDown(c) => {
                self.set_key(c, true);
                true
            }
            ReliableEvent::KeyUp(c) => self.set_key(c, false),
            ReliableEvent::ButtonDown(b) => {
                self.set_button(b, true);
                true
            }
            ReliableEvent::ButtonUp(b) => self.set_button(b, false),
            _ => false,
        }
    }

    /// Emit a release for every pressed key/button and clear the state.
    /// Modifiers are released last so that e.g. `ctrl+c` never becomes `c`.
    pub fn release_all(&mut self, mut emit: impl FnMut(ReliableEvent)) {
        for b in MouseButton::ALL {
            if self.is_button_down(b) {
                emit(ReliableEvent::ButtonUp(b));
            }
        }
        for c in self.consumer.iter_mut().filter(|c| **c != 0) {
            emit(ReliableEvent::KeyUp(KeyCode(*c)));
            *c = 0;
        }
        for pass_modifiers in [false, true] {
            for (wi, w) in self.keys.iter().enumerate() {
                let mut bits = *w;
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let code = KeyCode((wi * 64 + b) as u16);
                    if code.is_modifier() == pass_modifiers {
                        emit(ReliableEvent::KeyUp(code));
                    }
                }
            }
        }
        *self = Self::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: KeyCode = KeyCode::keyboard(0x04);
    const LCTRL: KeyCode = KeyCode::keyboard(0xE0);
    const PLAY: KeyCode = KeyCode::consumer(0xCD);

    #[test]
    fn press_release_tracking() {
        let mut s = PressedState::new();
        assert!(s.is_empty());
        assert!(s.apply(ReliableEvent::KeyDown(A)));
        assert!(s.is_key_down(A));
        assert!(s.apply(ReliableEvent::KeyDown(A)), "duplicate downs pass");
        assert_eq!(s.count(), 1);
        assert!(s.apply(ReliableEvent::KeyUp(A)));
        assert!(!s.apply(ReliableEvent::KeyUp(A)), "orphan up is filtered");
        assert!(s.is_empty());
    }

    #[test]
    fn buttons_and_consumer() {
        let mut s = PressedState::new();
        assert!(s.apply(ReliableEvent::ButtonDown(MouseButton::Forward)));
        assert!(s.is_button_down(MouseButton::Forward));
        assert!(s.apply(ReliableEvent::KeyDown(PLAY)));
        assert!(s.is_key_down(PLAY));
        assert_eq!(s.count(), 2);
        assert!(s.apply(ReliableEvent::KeyUp(PLAY)));
        assert!(!s.apply(ReliableEvent::ButtonUp(MouseButton::Left)));
    }

    #[test]
    fn release_all_order_and_clear() {
        let mut s = PressedState::new();
        for e in [
            ReliableEvent::KeyDown(LCTRL),
            ReliableEvent::KeyDown(A),
            ReliableEvent::KeyDown(KeyCode::keyboard(0xFF)),
            ReliableEvent::ButtonDown(MouseButton::Left),
            ReliableEvent::KeyDown(PLAY),
        ] {
            s.apply(e);
        }
        let mut out = Vec::new();
        s.release_all(|e| out.push(e));
        assert!(s.is_empty());
        assert_eq!(
            out,
            vec![
                ReliableEvent::ButtonUp(MouseButton::Left),
                ReliableEvent::KeyUp(PLAY),
                ReliableEvent::KeyUp(A),
                ReliableEvent::KeyUp(KeyCode::keyboard(0xFF)),
                ReliableEvent::KeyUp(LCTRL),
            ]
        );
        let mut again = 0;
        s.release_all(|_| again += 1);
        assert_eq!(again, 0);
    }

    #[test]
    fn control_events_do_not_inject() {
        let mut s = PressedState::new();
        assert!(!s.apply(ReliableEvent::ReleaseAll));
        assert!(!s.apply(ReliableEvent::Leave));
    }
}
