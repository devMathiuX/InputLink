//! # inputlink-hotkeys
//!
//! Parse human-readable chords (`"ctrl+alt+space"`, `"ctrl+alt+shift+esc"`,
//! `"rctrl+mouse5"`) and match them against the live event stream.
//!
//! Matching rules:
//! * Fires on the **press** of the trigger (last token) when the held
//!   modifiers are **exactly** the chord's modifiers (so `ctrl+alt+esc` does
//!   not fire while shift is also held).
//! * Generic modifiers (`ctrl`) accept either side; sided ones (`lctrl`)
//!   require that side.
//! * The trigger's press and its matching release are swallowed: they never
//!   reach the host. Modifiers pass through (they were already sent before the
//!   chord was recognisable); callers release them on control switch.
//! * The matcher never allocates after construction.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#![warn(missing_docs)]

use core::fmt;

use inputlink_core::{InputEvent, KeyCode, MouseButton, keymap};

/// One logical modifier with side constraint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Any,
    Left,
    Right,
}

/// Modifier families, indexed 0..4: ctrl, shift, alt, meta.
const FAMILIES: [(&str, u8, u8); 4] = [
    ("ctrl", 0xE0, 0xE4),
    ("shift", 0xE1, 0xE5),
    ("alt", 0xE2, 0xE6),
    ("meta", 0xE3, 0xE7),
];

/// What fires the chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// A keyboard key.
    Key(KeyCode),
    /// A mouse button.
    Button(MouseButton),
}

/// A parsed chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    mods: [Option<Side>; 4],
    trigger: Trigger,
}

/// Parse failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Empty string or empty token.
    Empty,
    /// Unknown key name.
    UnknownKey(String),
    /// Same modifier twice, or a modifier used as trigger with others.
    Duplicate(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("atajo vacío"),
            Self::UnknownKey(k) => write!(f, "tecla desconocida: `{k}`"),
            Self::Duplicate(k) => write!(f, "modificador repetido: `{k}`"),
        }
    }
}

impl std::error::Error for ParseError {}

fn alias(tok: &str) -> &str {
    match tok {
        "esc" => "escape",
        "return" | "ret" => "enter",
        "del" => "delete",
        "ins" => "insert",
        "pgup" => "pageup",
        "pgdn" | "pgdown" => "pagedown",
        "bksp" => "backspace",
        "caps" => "capslock",
        "prtsc" | "print" | "sysrq" => "printscreen",
        "scroll" => "scrolllock",
        "break" => "pause",
        "`" | "~" => "grave",
        "-" => "minus",
        "=" => "equal",
        "[" => "leftbracket",
        "]" => "rightbracket",
        "\\" => "backslash",
        ";" => "semicolon",
        "'" => "apostrophe",
        "," => "comma",
        "." => "period",
        "/" => "slash",
        "plus" | "kp+" => "kp_plus",
        "kp-" => "kp_minus",
        other => other,
    }
}

fn parse_modifier(tok: &str) -> Option<(usize, Side)> {
    let (side, base) = match tok {
        "control" => (Side::Any, "ctrl"),
        "lcontrol" => (Side::Left, "ctrl"),
        "rcontrol" => (Side::Right, "ctrl"),
        "super" | "win" | "cmd" | "command" | "gui" => (Side::Any, "meta"),
        "lsuper" | "lwin" | "lcmd" => (Side::Left, "meta"),
        "rsuper" | "rwin" | "rcmd" => (Side::Right, "meta"),
        "option" | "opt" => (Side::Any, "alt"),
        "altgr" => (Side::Right, "alt"),
        t => {
            if let Some(b) = t
                .strip_prefix('l')
                .filter(|b| FAMILIES.iter().any(|f| f.0 == *b))
            {
                (Side::Left, b)
            } else if let Some(b) = t
                .strip_prefix('r')
                .filter(|b| FAMILIES.iter().any(|f| f.0 == *b))
            {
                (Side::Right, b)
            } else {
                (Side::Any, t)
            }
        }
    };
    FAMILIES.iter().position(|f| f.0 == base).map(|i| (i, side))
}

fn parse_trigger(tok: &str) -> Option<Trigger> {
    let button = match tok {
        "mouse1" | "lbutton" => Some(MouseButton::Left),
        "mouse2" | "rbutton" => Some(MouseButton::Right),
        "mouse3" | "mbutton" => Some(MouseButton::Middle),
        "mouse4" | "back" => Some(MouseButton::Back),
        "mouse5" | "forward" => Some(MouseButton::Forward),
        _ => None,
    };
    if let Some(b) = button {
        return Some(Trigger::Button(b));
    }
    keymap::from_name(alias(tok)).map(Trigger::Key)
}

impl Hotkey {
    /// Parse `"ctrl+alt+space"`. Case-insensitive, spaces ignored.
    pub fn parse(s: &str) -> Result<Self, ParseError> {
        let s = s.trim().to_ascii_lowercase().replace(' ', "");
        if s.is_empty() {
            return Err(ParseError::Empty);
        }
        // "ctrl++" means ctrl + '+'-ish; keep it simple: split on '+', and
        // treat a trailing empty token as the `kp_plus` key.
        let mut toks: Vec<&str> = s.split('+').collect();
        if s.ends_with("++") {
            toks.truncate(toks.len().saturating_sub(2));
            toks.push("plus");
        }
        let Some((last, mods_toks)) = toks.split_last() else {
            return Err(ParseError::Empty);
        };
        let mut mods = [None; 4];
        for t in mods_toks {
            if t.is_empty() {
                return Err(ParseError::Empty);
            }
            let (i, side) =
                parse_modifier(t).ok_or_else(|| ParseError::UnknownKey((*t).to_owned()))?;
            let slot = mods.get_mut(i).ok_or(ParseError::Empty)?;
            if slot.is_some() {
                return Err(ParseError::Duplicate((*t).to_owned()));
            }
            *slot = Some(side);
        }
        if last.is_empty() {
            return Err(ParseError::Empty);
        }
        let trigger = match parse_trigger(last) {
            Some(t) => t,
            None => {
                // A lone modifier as trigger, e.g. "rctrl" or "ctrl+rshift".
                let (i, side) = parse_modifier(last)
                    .ok_or_else(|| ParseError::UnknownKey((*last).to_owned()))?;
                let fam = FAMILIES.get(i).ok_or(ParseError::Empty)?;
                if mods.get(i).copied().flatten().is_some() {
                    return Err(ParseError::Duplicate((*last).to_owned()));
                }
                Trigger::Key(KeyCode::keyboard(if side == Side::Right {
                    fam.2
                } else {
                    fam.1
                }))
            }
        };
        Ok(Self { mods, trigger })
    }

    /// The trigger.
    pub fn trigger(&self) -> Trigger {
        self.trigger
    }

    /// Do the held modifiers (8-bit HID modifier mask, bit0 = lctrl) match?
    fn mods_match(&self, held: u8) -> bool {
        // The trigger itself may be a modifier: ignore its own bit.
        let trig_bit = match self.trigger {
            Trigger::Key(k) if k.is_modifier() => 1u8 << (k.0 - 0xE0),
            _ => 0,
        };
        let held = held & !trig_bit;
        for (i, want) in self.mods.iter().enumerate() {
            let l = (held >> i) & 1 != 0;
            let r = (held >> (i + 4)) & 1 != 0;
            let ok = match want {
                None => !l && !r,
                Some(Side::Any) => l || r,
                Some(Side::Left) => l && !r,
                Some(Side::Right) => r && !l,
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, m) in self.mods.iter().enumerate() {
            if let (Some(side), Some(fam)) = (m, FAMILIES.get(i)) {
                let p = match side {
                    Side::Any => "",
                    Side::Left => "l",
                    Side::Right => "r",
                };
                write!(f, "{p}{}+", fam.0)?;
            }
        }
        match self.trigger {
            Trigger::Key(k) => write!(f, "{}", k.name().unwrap_or("?")),
            Trigger::Button(b) => write!(f, "mouse{}", b as u8),
        }
    }
}

impl core::str::FromStr for Hotkey {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Result of feeding one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match<A> {
    /// Not a hotkey: forward normally.
    None,
    /// A chord fired: run the action, do not forward the event.
    Fired(A),
    /// Release of a trigger that fired: do not forward.
    Swallow,
}

/// Stateful matcher over a fixed set of bindings.
#[derive(Clone, Debug)]
pub struct Matcher<A: Copy> {
    bindings: Vec<(Hotkey, A)>,
    mods: u8,
    swallow_keys: [u64; 4],
    swallow_buttons: u16,
}

impl<A: Copy> Matcher<A> {
    /// Build from `(chord, action)` pairs. Earlier bindings win on ties.
    pub fn new(bindings: Vec<(Hotkey, A)>) -> Self {
        Self {
            bindings,
            mods: 0,
            swallow_keys: [0; 4],
            swallow_buttons: 0,
        }
    }

    /// Held modifiers (bit0 = lctrl … bit7 = rmeta).
    pub fn modifiers(&self) -> u8 {
        self.mods
    }

    /// Forget all state (e.g. after a grab change).
    pub fn reset(&mut self) {
        self.mods = 0;
        self.swallow_keys = [0; 4];
        self.swallow_buttons = 0;
    }

    /// Feed one event.
    #[inline]
    pub fn feed(&mut self, ev: &InputEvent) -> Match<A> {
        let (trigger, down) = match *ev {
            InputEvent::Key { code, down } => (Trigger::Key(code), down),
            InputEvent::Button { button, down } => (Trigger::Button(button), down),
            _ => return Match::None,
        };
        if !down {
            let swallowed = self.take_swallow(trigger);
            if let Trigger::Key(k) = trigger {
                if k.is_modifier() {
                    self.mods &= !(1 << (k.0 - 0xE0));
                }
            }
            return if swallowed {
                Match::Swallow
            } else {
                Match::None
            };
        }
        if let Trigger::Key(k) = trigger {
            if k.is_modifier() {
                self.mods |= 1 << (k.0 - 0xE0);
            }
        }
        let held = self.mods;
        let fired = self
            .bindings
            .iter()
            .find(|(hk, _)| hk.trigger == trigger && hk.mods_match(held))
            .map(|(_, a)| *a);
        match fired {
            Some(a) => {
                self.set_swallow(trigger);
                Match::Fired(a)
            }
            None => Match::None,
        }
    }

    fn set_swallow(&mut self, t: Trigger) {
        match t {
            Trigger::Key(k) if k.is_keyboard() => {
                let i = (k.0 & 0xFF) as usize;
                if let Some(w) = self.swallow_keys.get_mut(i / 64) {
                    *w |= 1 << (i % 64);
                }
            }
            Trigger::Button(b) => self.swallow_buttons |= 1 << b.index(),
            Trigger::Key(_) => {}
        }
    }

    fn take_swallow(&mut self, t: Trigger) -> bool {
        match t {
            Trigger::Key(k) if k.is_keyboard() => {
                let i = (k.0 & 0xFF) as usize;
                match self.swallow_keys.get_mut(i / 64) {
                    Some(w) => {
                        let bit = 1u64 << (i % 64);
                        let was = *w & bit != 0;
                        *w &= !bit;
                        was
                    }
                    None => false,
                }
            }
            Trigger::Button(b) => {
                let bit = 1u16 << b.index();
                let was = self.swallow_buttons & bit != 0;
                self.swallow_buttons &= !bit;
                was
            }
            Trigger::Key(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(name: &str) -> KeyCode {
        keymap::from_name(name).unwrap()
    }
    fn down(name: &str) -> InputEvent {
        InputEvent::Key {
            code: k(name),
            down: true,
        }
    }
    fn up(name: &str) -> InputEvent {
        InputEvent::Key {
            code: k(name),
            down: false,
        }
    }

    #[test]
    fn parse_roundtrip_display() {
        for (src, shown) in [
            ("ctrl+alt+space", "ctrl+alt+space"),
            ("Ctrl + Alt + Shift + Esc", "ctrl+shift+alt+escape"),
            ("lctrl+f12", "lctrl+f12"),
            ("altgr+p", "ralt+p"),
            ("cmd+opt+k", "alt+meta+k"),
            ("rctrl", "rctrl"),
            ("ctrl+mouse5", "ctrl+mouse5"),
            ("ctrl+alt+=", "ctrl+alt+equal"),
            ("ctrl+alt++", "ctrl+alt+kp_plus"),
            ("scrolllock", "scrolllock"),
        ] {
            let h = Hotkey::parse(src).unwrap();
            assert_eq!(h.to_string(), shown, "{src}");
            assert_eq!(Hotkey::parse(&h.to_string()).unwrap(), h);
        }
    }

    #[test]
    fn parse_errors() {
        assert_eq!(Hotkey::parse(""), Err(ParseError::Empty));
        assert_eq!(Hotkey::parse("ctrl+"), Err(ParseError::Empty));
        assert!(matches!(
            Hotkey::parse("ctrl+foo"),
            Err(ParseError::UnknownKey(_))
        ));
        assert!(matches!(
            Hotkey::parse("hyper+a"),
            Err(ParseError::UnknownKey(_))
        ));
        assert!(matches!(
            Hotkey::parse("ctrl+lctrl+a"),
            Err(ParseError::Duplicate(_))
        ));
        assert!(matches!(
            Hotkey::parse("ctrl+ctrl"),
            Err(ParseError::Duplicate(_))
        ));
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Act {
        Toggle,
        Panic,
        SensUp,
        Rc,
        Btn,
    }

    fn matcher() -> Matcher<Act> {
        Matcher::new(vec![
            (Hotkey::parse("ctrl+alt+shift+esc").unwrap(), Act::Panic),
            (Hotkey::parse("ctrl+alt+space").unwrap(), Act::Toggle),
            (Hotkey::parse("lctrl+alt+up").unwrap(), Act::SensUp),
            (Hotkey::parse("rctrl").unwrap(), Act::Rc),
            (Hotkey::parse("alt+mouse5").unwrap(), Act::Btn),
        ])
    }

    #[test]
    fn fires_and_swallows_trigger_only() {
        let mut m = matcher();
        assert_eq!(m.feed(&down("lctrl")), Match::None);
        assert_eq!(m.feed(&down("lalt")), Match::None);
        assert_eq!(m.feed(&down("space")), Match::Fired(Act::Toggle));
        assert_eq!(m.feed(&up("space")), Match::Swallow);
        assert_eq!(m.feed(&up("lalt")), Match::None);
        assert_eq!(m.feed(&up("lctrl")), Match::None);
        assert_eq!(m.modifiers(), 0);
        assert_eq!(m.feed(&down("space")), Match::None);
    }

    #[test]
    fn exact_modifier_match() {
        let mut m = matcher();
        m.feed(&down("rctrl"));
        m.feed(&down("ralt"));
        m.feed(&down("lshift"));
        // ctrl+alt+shift+space is not ctrl+alt+space.
        assert_eq!(m.feed(&down("space")), Match::None);
        assert_eq!(m.feed(&down("escape")), Match::Fired(Act::Panic));
    }

    #[test]
    fn sided_modifiers() {
        let mut m = matcher();
        m.feed(&down("rctrl"));
        m.feed(&down("lalt"));
        assert_eq!(m.feed(&down("up")), Match::None, "needs left ctrl");
        let mut m = matcher();
        m.feed(&down("lctrl"));
        m.feed(&down("lalt"));
        assert_eq!(m.feed(&down("up")), Match::Fired(Act::SensUp));
    }

    #[test]
    fn modifier_as_trigger() {
        let mut m = matcher();
        assert_eq!(m.feed(&down("rctrl")), Match::Fired(Act::Rc));
        assert_eq!(m.feed(&up("rctrl")), Match::Swallow);
        assert_eq!(m.modifiers(), 0);
        m.feed(&down("lctrl"));
        assert_eq!(m.feed(&down("rctrl")), Match::None, "lctrl held");
    }

    #[test]
    fn mouse_button_trigger() {
        let mut m = matcher();
        m.feed(&down("lalt"));
        let b = |down| InputEvent::Button {
            button: MouseButton::Forward,
            down,
        };
        assert_eq!(m.feed(&b(true)), Match::Fired(Act::Btn));
        assert_eq!(m.feed(&b(false)), Match::Swallow);
        assert_eq!(m.feed(&InputEvent::MouseMove { dx: 1, dy: 1 }), Match::None);
    }
}
