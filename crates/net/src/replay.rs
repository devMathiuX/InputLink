//! Sliding-window anti-replay filter over 64-bit packet numbers (RFC 6479 style,
//! 128-packet window). `check` before decrypting (cheap reject), `commit` only
//! after the AEAD tag verified, so forged packets cannot move the window.

/// Window size in packets.
pub const WINDOW: u64 = 128;

/// Anti-replay state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayWindow {
    highest: u64,
    /// bit `i` set ⇔ packet `highest - i` was seen.
    bits: u128,
}

impl ReplayWindow {
    /// Fresh window (nothing seen; packet 0 is never valid).
    pub const fn new() -> Self {
        Self {
            highest: 0,
            bits: 1,
        }
    }

    /// Highest packet number accepted so far.
    #[inline]
    pub fn highest(&self) -> u64 {
        self.highest
    }

    /// `true` if `n` is new and inside the window.
    #[inline]
    pub fn check(&self, n: u64) -> bool {
        if n > self.highest {
            return true;
        }
        let age = self.highest - n;
        age < WINDOW && self.bits & (1u128 << age) == 0
    }

    /// Mark `n` as seen. Returns `true` if `n` is the new highest.
    #[inline]
    pub fn commit(&mut self, n: u64) -> bool {
        if n > self.highest {
            let shift = n - self.highest;
            self.bits = if shift >= WINDOW {
                0
            } else {
                self.bits << shift
            };
            self.bits |= 1;
            self.highest = n;
            true
        } else {
            let age = self.highest - n;
            if age < WINDOW {
                self.bits |= 1u128 << age;
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_and_duplicates() {
        let mut w = ReplayWindow::new();
        assert!(!w.check(0));
        assert!(w.check(1));
        assert!(w.commit(1));
        assert!(!w.check(1));
    }

    #[test]
    fn accepts_reordered_within_window() {
        let mut w = ReplayWindow::new();
        w.commit(10);
        assert!(w.check(5));
        assert!(!w.commit(5));
        assert!(!w.check(5));
        assert!(w.check(9));
    }

    #[test]
    fn rejects_too_old() {
        let mut w = ReplayWindow::new();
        w.commit(1000);
        assert!(!w.check(1000 - WINDOW));
        assert!(w.check(1000 - WINDOW + 1));
    }

    #[test]
    fn big_jump_clears_window() {
        let mut w = ReplayWindow::new();
        w.commit(1);
        w.commit(1 + 10 * WINDOW);
        assert!(!w.check(1 + 10 * WINDOW));
        assert!(w.check(10 * WINDOW));
    }
}
