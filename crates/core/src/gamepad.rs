//! Gamepad (joystick) state, Xbox 360 layout.
//!
//! Every physical pad is normalized on the client to the XInput model: 15
//! digital buttons (bit values = XInput `XINPUT_GAMEPAD_*`), two analog
//! triggers (0..=255) and two sticks (-32768..=32767, **Y positive = up**).
//! The host turns that into a virtual Xbox 360 controller, which is what
//! nearly every PC game understands.
//!
//! On the wire (see `docs/ARCHITECTURE.md` §4.2):
//! * the full [`PadState`] (buttons + axes) travels as "latest state" in every
//!   packet while a pad is active, like the absolute mouse position: a lost
//!   packet is repaired by the next one (or the heartbeat);
//! * button edges also travel on the reliable channel
//!   ([`crate::ReliableEvent::PadDown`]/`PadUp`), so a quick tap is never
//!   lost.

/// Max simultaneous pads (XInput has 4 slots).
pub const MAX_PADS: usize = 4;

/// Digital button. The value is the XInput bit (`XINPUT_GAMEPAD_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum PadButton {
    /// D-pad up.
    Up = 0x0001,
    /// D-pad down.
    Down = 0x0002,
    /// D-pad left.
    Left = 0x0004,
    /// D-pad right.
    Right = 0x0008,
    /// Start / Menu / Options.
    Start = 0x0010,
    /// Back / View / Share / Select.
    Back = 0x0020,
    /// Left stick click.
    LeftThumb = 0x0040,
    /// Right stick click.
    RightThumb = 0x0080,
    /// Left bumper (LB / L1).
    LeftShoulder = 0x0100,
    /// Right bumper (RB / R1).
    RightShoulder = 0x0200,
    /// Guide / Xbox / PS button.
    Guide = 0x0400,
    /// A / Cross (bottom).
    A = 0x1000,
    /// B / Circle (right).
    B = 0x2000,
    /// X / Square (left).
    X = 0x4000,
    /// Y / Triangle (top).
    Y = 0x8000,
}

impl PadButton {
    /// Every button, in bit order.
    pub const ALL: [PadButton; 15] = [
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
        Self::Start,
        Self::Back,
        Self::LeftThumb,
        Self::RightThumb,
        Self::LeftShoulder,
        Self::RightShoulder,
        Self::Guide,
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
    ];

    /// Mask of every valid bit (0x0800 is unused by XInput).
    pub const VALID_MASK: u16 = 0xF7FF;

    /// XInput bit.
    #[inline]
    pub const fn bit(self) -> u16 {
        self as u16
    }

    /// Decode a single XInput bit.
    #[inline]
    pub const fn from_bit(bit: u16) -> Option<Self> {
        Some(match bit {
            0x0001 => Self::Up,
            0x0002 => Self::Down,
            0x0004 => Self::Left,
            0x0008 => Self::Right,
            0x0010 => Self::Start,
            0x0020 => Self::Back,
            0x0040 => Self::LeftThumb,
            0x0080 => Self::RightThumb,
            0x0100 => Self::LeftShoulder,
            0x0200 => Self::RightShoulder,
            0x0400 => Self::Guide,
            0x1000 => Self::A,
            0x2000 => Self::B,
            0x4000 => Self::X,
            0x8000 => Self::Y,
            _ => return None,
        })
    }
}

/// Full state of one pad (XInput `XINPUT_GAMEPAD` layout and conventions).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PadState {
    /// Pressed buttons (OR of [`PadButton`] bits).
    pub buttons: u16,
    /// Left trigger, 0..=255.
    pub lt: u8,
    /// Right trigger, 0..=255.
    pub rt: u8,
    /// Left stick X, positive = right.
    pub lx: i16,
    /// Left stick Y, positive = **up**.
    pub ly: i16,
    /// Right stick X, positive = right.
    pub rx: i16,
    /// Right stick Y, positive = **up**.
    pub ry: i16,
}

impl PadState {
    /// Released, centred.
    pub const NEUTRAL: Self = Self {
        buttons: 0,
        lt: 0,
        rt: 0,
        lx: 0,
        ly: 0,
        rx: 0,
        ry: 0,
    };

    /// Encoded size on the wire.
    pub const WIRE_LEN: usize = 12;

    /// Is `b` pressed?
    #[inline]
    pub const fn is_down(&self, b: PadButton) -> bool {
        self.buttons & b.bit() != 0
    }

    /// Press or release `b`.
    #[inline]
    pub fn set(&mut self, b: PadButton, down: bool) {
        if down {
            self.buttons |= b.bit();
        } else {
            self.buttons &= !b.bit();
        }
    }

    /// Wire form: `buttons u16, lt u8, rt u8, lx, ly, rx, ry i16` (LE).
    #[inline]
    pub const fn to_wire(&self) -> [u8; Self::WIRE_LEN] {
        let b = self.buttons.to_le_bytes();
        let lx = self.lx.to_le_bytes();
        let ly = self.ly.to_le_bytes();
        let rx = self.rx.to_le_bytes();
        let ry = self.ry.to_le_bytes();
        [
            b[0], b[1], self.lt, self.rt, lx[0], lx[1], ly[0], ly[1], rx[0], rx[1], ry[0], ry[1],
        ]
    }

    /// Parse the wire form (unknown button bits are dropped).
    #[inline]
    pub const fn from_wire(w: [u8; Self::WIRE_LEN]) -> Self {
        Self {
            buttons: u16::from_le_bytes([w[0], w[1]]) & PadButton::VALID_MASK,
            lt: w[2],
            rt: w[3],
            lx: i16::from_le_bytes([w[4], w[5]]),
            ly: i16::from_le_bytes([w[6], w[7]]),
            rx: i16::from_le_bytes([w[8], w[9]]),
            ry: i16::from_le_bytes([w[10], w[11]]),
        }
    }
}

/// Scale a raw axis value in `[min, max]` to `-32768..=32767`.
#[inline]
pub fn scale_axis(v: i32, min: i32, max: i32) -> i16 {
    if max <= min {
        return 0;
    }
    let v = i64::from(v.clamp(min, max));
    let span = i64::from(max) - i64::from(min);
    let out = (v - i64::from(min)) * 65535 / span - 32768;
    out.clamp(-32768, 32767) as i16
}

/// Scale a raw trigger value in `[min, max]` to `0..=255`.
#[inline]
pub fn scale_trigger(v: i32, min: i32, max: i32) -> u8 {
    if max <= min {
        return 0;
    }
    let v = i64::from(v.clamp(min, max));
    let span = i64::from(max) - i64::from(min);
    ((v - i64::from(min)) * 255 / span).clamp(0, 255) as u8
}

/// Flip an axis direction without overflowing (`-32768` → `32767`).
#[inline]
pub const fn invert_axis(v: i16) -> i16 {
    -1 - v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_roundtrip() {
        let s = PadState {
            buttons: PadButton::A.bit() | PadButton::Up.bit() | PadButton::Y.bit(),
            lt: 7,
            rt: 255,
            lx: -32768,
            ly: 32767,
            rx: -1,
            ry: 1234,
        };
        assert_eq!(PadState::from_wire(s.to_wire()), s);
        let mut w = s.to_wire();
        w[1] |= 0x08; // unused bit 0x0800
        assert_eq!(PadState::from_wire(w), s);
    }

    #[test]
    fn buttons_are_xinput_bits() {
        let mut all = 0u16;
        for b in PadButton::ALL {
            assert_eq!(PadButton::from_bit(b.bit()), Some(b));
            assert_eq!(b.bit().count_ones(), 1);
            all |= b.bit();
        }
        assert_eq!(all, PadButton::VALID_MASK);
        assert_eq!(PadButton::from_bit(0x0800), None);
        assert_eq!(PadButton::from_bit(0x0003), None);
    }

    #[test]
    fn scaling() {
        assert_eq!(scale_axis(-32768, -32768, 32767), -32768);
        assert_eq!(scale_axis(32767, -32768, 32767), 32767);
        assert_eq!(scale_axis(0, 0, 255), -32768);
        assert_eq!(scale_axis(255, 0, 255), 32767);
        assert_eq!(scale_axis(128, 0, 255), 128);
        assert_eq!(scale_axis(999, 0, 255), 32767);
        assert_eq!(scale_axis(5, 3, 3), 0);
        assert_eq!(scale_trigger(0, 0, 1023), 0);
        assert_eq!(scale_trigger(1023, 0, 1023), 255);
        assert_eq!(scale_trigger(-5, 0, 255), 0);
        assert_eq!(invert_axis(-32768), 32767);
        assert_eq!(invert_axis(32767), -32768);
        assert_eq!(invert_axis(0), -1);
    }
}
