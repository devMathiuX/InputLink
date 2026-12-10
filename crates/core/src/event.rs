//! Input event types shared by every crate.
//!
//! Everything here is `Copy`, fixed-size and allocation-free so it can travel
//! through the hot path (capture → channel → encoder) without touching the heap.

use core::fmt;

use crate::gamepad::PadButton;

/// Physical key identifier, layout independent.
///
/// * bit 15 = 0 → HID usage on the *Keyboard/Keypad* page (0x07), e.g. `0x04` = A.
/// * bit 15 = 1 → HID usage on the *Consumer* page (0x0C), e.g. `0x80CD` = Play/Pause.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(transparent)]
pub struct KeyCode(pub u16);

impl KeyCode {
    /// Marker bit for the HID Consumer page.
    pub const CONSUMER_BIT: u16 = 0x8000;

    /// Keyboard page usage.
    #[inline]
    pub const fn keyboard(usage: u8) -> Self {
        Self(usage as u16)
    }

    /// Consumer page usage (multimedia keys).
    #[inline]
    pub const fn consumer(usage: u16) -> Self {
        Self(Self::CONSUMER_BIT | (usage & 0x7FFF))
    }

    /// `true` for HID keyboard page usages.
    #[inline]
    pub const fn is_keyboard(self) -> bool {
        self.0 & Self::CONSUMER_BIT == 0
    }

    /// `true` for the 8 modifier keys (HID 0xE0..=0xE7).
    #[inline]
    pub const fn is_modifier(self) -> bool {
        self.0 >= 0xE0 && self.0 <= 0xE7
    }

    /// Human readable name from the keymap table (`"a"`, `"lctrl"`, `"f12"`…).
    pub fn name(self) -> Option<&'static str> {
        crate::keymap::lookup_hid(self).map(|row| row.name)
    }
}

impl fmt::Debug for KeyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "KeyCode({n})"),
            None => write!(f, "KeyCode(0x{:04X})", self.0),
        }
    }
}

/// Mouse button. Values are the on-wire `arg` byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MouseButton {
    /// Primary (left).
    Left = 1,
    /// Secondary (right).
    Right = 2,
    /// Wheel click.
    Middle = 3,
    /// Side button "back" (X1, evdev `BTN_SIDE`/`BTN_BACK`).
    Back = 4,
    /// Side button "forward" (X2, evdev `BTN_EXTRA`/`BTN_FORWARD`).
    Forward = 5,
    /// Extra button 6.
    Extra6 = 6,
    /// Extra button 7.
    Extra7 = 7,
    /// Extra button 8.
    Extra8 = 8,
}

impl MouseButton {
    /// All buttons, in wire order.
    pub const ALL: [MouseButton; 8] = [
        Self::Left,
        Self::Right,
        Self::Middle,
        Self::Back,
        Self::Forward,
        Self::Extra6,
        Self::Extra7,
        Self::Extra8,
    ];

    /// Decode from the wire byte.
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Middle,
            4 => Self::Back,
            5 => Self::Forward,
            6 => Self::Extra6,
            7 => Self::Extra7,
            8 => Self::Extra8,
            _ => return None,
        })
    }

    /// Zero-based index (for bitsets).
    #[inline]
    pub const fn index(self) -> usize {
        self as usize - 1
    }
}

/// Mouse mode requested by the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum MouseMode {
    /// Pure relative deltas, no absolute position (gaming default).
    #[default]
    Relative = 0,
    /// Absolute position on the host screen (desktop use, edge switching).
    Absolute = 1,
}

impl MouseMode {
    /// Decode from the wire byte.
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Relative),
            1 => Some(Self::Absolute),
            _ => None,
        }
    }
}

/// A raw event as produced by a capture backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// Relative motion in raw device counts (no OS acceleration).
    MouseMove {
        /// Horizontal counts, positive = right.
        dx: i32,
        /// Vertical counts, positive = down.
        dy: i32,
    },
    /// Wheel in 1/120 notch units (Windows `WHEEL_DELTA`, Linux `*_HI_RES`).
    Wheel {
        /// Vertical, positive = away from the user (scroll up).
        v: i32,
        /// Horizontal, positive = right.
        h: i32,
    },
    /// Mouse button transition.
    Button {
        /// Which button.
        button: MouseButton,
        /// `true` = pressed.
        down: bool,
    },
    /// Keyboard key transition (physical key).
    Key {
        /// Physical key.
        code: KeyCode,
        /// `true` = pressed.
        down: bool,
    },
}

/// Events that travel over the reliable, ordered channel (4 bytes on the wire).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReliableEvent {
    /// Key pressed.
    KeyDown(KeyCode),
    /// Key released.
    KeyUp(KeyCode),
    /// Mouse button pressed.
    ButtonDown(MouseButton),
    /// Mouse button released.
    ButtonUp(MouseButton),
    /// Host must release every pressed key/button.
    ReleaseAll,
    /// Client took control of this host, in the given mode.
    Enter(MouseMode),
    /// Control returned to the client (host releases everything).
    Leave,
    /// Switch mouse mode.
    SetMode(MouseMode),
    /// Graceful disconnect.
    Bye,
    /// Gamepad button pressed: `(pad slot 0..MAX_PADS, button)`.
    PadDown(u8, PadButton),
    /// Gamepad button released.
    PadUp(u8, PadButton),
    /// The client's pad in this slot was unplugged: the host removes its
    /// virtual controller.
    PadRemove(u8),
}

impl ReliableEvent {
    /// Map a key/button `InputEvent` to its reliable counterpart.
    #[inline]
    pub const fn from_input(ev: &InputEvent) -> Option<Self> {
        match *ev {
            InputEvent::Key { code, down: true } => Some(Self::KeyDown(code)),
            InputEvent::Key { code, down: false } => Some(Self::KeyUp(code)),
            InputEvent::Button { button, down: true } => Some(Self::ButtonDown(button)),
            InputEvent::Button {
                button,
                down: false,
            } => Some(Self::ButtonUp(button)),
            _ => None,
        }
    }
}
