//! Physical key translation table: USB HID usage ↔ Linux evdev ↔ Windows
//! scancode (set 1) ↔ macOS virtual keycode.
//!
//! The wire carries [`KeyCode`] (HID usage). Each platform translates to its
//! native code at the edge. All lookups are O(1) array indexing on tables built
//! at compile time — no heap, no hashing.
//!
//! Windows scancodes use `0xE0xx` for extended keys (`LLKHF_EXTENDED` /
//! `KEYEVENTF_EXTENDEDKEY`). `0` means "no mapping". macOS uses [`MAC_NONE`]
//! because keycode 0 is a valid key (`kVK_ANSI_A`).

use crate::event::KeyCode;

/// "No macOS keycode" marker.
pub const MAC_NONE: u16 = 0xFFFF;

/// Row is a lossy alias on macOS (forward only; reverse lookup skips it).
pub const F_MAC_ALIAS: u8 = 0b0000_0001;
/// Row is a lossy alias on evdev (forward only).
pub const F_EVDEV_ALIAS: u8 = 0b0000_0010;
/// Row is a lossy alias on Windows (forward only).
pub const F_WIN_ALIAS: u8 = 0b0000_0100;
/// Windows: inject by virtual key instead of scancode (Pause/NumLock clash).
pub const F_WIN_USE_VK: u8 = 0b0000_1000;

/// One physical key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRow {
    /// Wire code (HID usage, see [`KeyCode`]).
    pub hid: KeyCode,
    /// Linux `KEY_*` code (0 = none).
    pub evdev: u16,
    /// Windows set-1 scancode, `0xE0xx` = extended (0 = none).
    pub win: u16,
    /// Windows virtual key, used only with [`F_WIN_USE_VK`] (0 = none).
    pub win_vk: u16,
    /// macOS `kVK_*` (or [`MAC_NONE`]).
    pub mac: u16,
    /// Canonical lowercase name, used by the hotkey parser and logs.
    pub name: &'static str,
    /// `F_*` flags.
    pub flags: u8,
}

const fn kb(hid: u8, evdev: u16, win: u16, mac: u16, name: &'static str, flags: u8) -> KeyRow {
    KeyRow {
        hid: KeyCode::keyboard(hid),
        evdev,
        win,
        win_vk: 0,
        mac,
        name,
        flags,
    }
}

const fn cons(usage: u16, evdev: u16, win: u16, name: &'static str) -> KeyRow {
    KeyRow {
        hid: KeyCode::consumer(usage),
        evdev,
        win,
        win_vk: 0,
        mac: MAC_NONE,
        name,
        flags: 0,
    }
}

const fn vk(mut row: KeyRow, win_vk: u16) -> KeyRow {
    row.win_vk = win_vk;
    row.flags |= F_WIN_USE_VK;
    row
}

const N: u16 = MAC_NONE;

/// The complete table. Order matters only for documentation.
pub static KEYMAP: &[KeyRow] = ROWS;

const ROWS: &[KeyRow] = &[
    //  HID    evdev  win     mac   name
    kb(0x04, 30, 0x1E, 0x00, "a", 0),
    kb(0x05, 48, 0x30, 0x0B, "b", 0),
    kb(0x06, 46, 0x2E, 0x08, "c", 0),
    kb(0x07, 32, 0x20, 0x02, "d", 0),
    kb(0x08, 18, 0x12, 0x0E, "e", 0),
    kb(0x09, 33, 0x21, 0x03, "f", 0),
    kb(0x0A, 34, 0x22, 0x05, "g", 0),
    kb(0x0B, 35, 0x23, 0x04, "h", 0),
    kb(0x0C, 23, 0x17, 0x22, "i", 0),
    kb(0x0D, 36, 0x24, 0x26, "j", 0),
    kb(0x0E, 37, 0x25, 0x28, "k", 0),
    kb(0x0F, 38, 0x26, 0x25, "l", 0),
    kb(0x10, 50, 0x32, 0x2E, "m", 0),
    kb(0x11, 49, 0x31, 0x2D, "n", 0),
    kb(0x12, 24, 0x18, 0x1F, "o", 0),
    kb(0x13, 25, 0x19, 0x23, "p", 0),
    kb(0x14, 16, 0x10, 0x0C, "q", 0),
    kb(0x15, 19, 0x13, 0x0F, "r", 0),
    kb(0x16, 31, 0x1F, 0x01, "s", 0),
    kb(0x17, 20, 0x14, 0x11, "t", 0),
    kb(0x18, 22, 0x16, 0x20, "u", 0),
    kb(0x19, 47, 0x2F, 0x09, "v", 0),
    kb(0x1A, 17, 0x11, 0x0D, "w", 0),
    kb(0x1B, 45, 0x2D, 0x07, "x", 0),
    kb(0x1C, 21, 0x15, 0x10, "y", 0),
    kb(0x1D, 44, 0x2C, 0x06, "z", 0),
    kb(0x1E, 2, 0x02, 0x12, "1", 0),
    kb(0x1F, 3, 0x03, 0x13, "2", 0),
    kb(0x20, 4, 0x04, 0x14, "3", 0),
    kb(0x21, 5, 0x05, 0x15, "4", 0),
    kb(0x22, 6, 0x06, 0x17, "5", 0),
    kb(0x23, 7, 0x07, 0x16, "6", 0),
    kb(0x24, 8, 0x08, 0x1A, "7", 0),
    kb(0x25, 9, 0x09, 0x1C, "8", 0),
    kb(0x26, 10, 0x0A, 0x19, "9", 0),
    kb(0x27, 11, 0x0B, 0x1D, "0", 0),
    kb(0x28, 28, 0x1C, 0x24, "enter", 0),
    kb(0x29, 1, 0x01, 0x35, "escape", 0),
    kb(0x2A, 14, 0x0E, 0x33, "backspace", 0),
    kb(0x2B, 15, 0x0F, 0x30, "tab", 0),
    kb(0x2C, 57, 0x39, 0x31, "space", 0),
    kb(0x2D, 12, 0x0C, 0x1B, "minus", 0),
    kb(0x2E, 13, 0x0D, 0x18, "equal", 0),
    kb(0x2F, 26, 0x1A, 0x21, "leftbracket", 0),
    kb(0x30, 27, 0x1B, 0x1E, "rightbracket", 0),
    kb(0x31, 43, 0x2B, 0x2A, "backslash", 0),
    // ISO "#~" key: same evdev/Windows/mac code as backslash on every OS.
    kb(
        0x32,
        43,
        0x2B,
        0x2A,
        "nonushash",
        F_EVDEV_ALIAS | F_WIN_ALIAS | F_MAC_ALIAS,
    ),
    kb(0x33, 39, 0x27, 0x29, "semicolon", 0),
    kb(0x34, 40, 0x28, 0x27, "apostrophe", 0),
    kb(0x35, 41, 0x29, 0x32, "grave", 0),
    kb(0x36, 51, 0x33, 0x2B, "comma", 0),
    kb(0x37, 52, 0x34, 0x2F, "period", 0),
    kb(0x38, 53, 0x35, 0x2C, "slash", 0),
    kb(0x39, 58, 0x3A, 0x39, "capslock", 0),
    kb(0x3A, 59, 0x3B, 0x7A, "f1", 0),
    kb(0x3B, 60, 0x3C, 0x78, "f2", 0),
    kb(0x3C, 61, 0x3D, 0x63, "f3", 0),
    kb(0x3D, 62, 0x3E, 0x76, "f4", 0),
    kb(0x3E, 63, 0x3F, 0x60, "f5", 0),
    kb(0x3F, 64, 0x40, 0x61, "f6", 0),
    kb(0x40, 65, 0x41, 0x62, "f7", 0),
    kb(0x41, 66, 0x42, 0x64, "f8", 0),
    kb(0x42, 67, 0x43, 0x65, "f9", 0),
    kb(0x43, 68, 0x44, 0x6D, "f10", 0),
    kb(0x44, 87, 0x57, 0x67, "f11", 0),
    kb(0x45, 88, 0x58, 0x6F, "f12", 0),
    // macOS has no PrintScreen/ScrollLock/Pause: injected as F13/F14/F15.
    kb(0x46, 99, 0xE037, 0x69, "printscreen", F_MAC_ALIAS),
    kb(0x47, 70, 0x46, 0x6B, "scrolllock", F_MAC_ALIAS),
    // Windows LL hooks report Pause as 0x45 and NumLock as 0x45|extended.
    vk(
        kb(0x48, 119, 0x0045, 0x71, "pause", F_MAC_ALIAS),
        0x13, /* VK_PAUSE */
    ),
    kb(0x49, 110, 0xE052, 0x72, "insert", 0),
    kb(0x4A, 102, 0xE047, 0x73, "home", 0),
    kb(0x4B, 104, 0xE049, 0x74, "pageup", 0),
    kb(0x4C, 111, 0xE053, 0x75, "delete", 0),
    kb(0x4D, 107, 0xE04F, 0x77, "end", 0),
    kb(0x4E, 109, 0xE051, 0x79, "pagedown", 0),
    kb(0x4F, 106, 0xE04D, 0x7C, "right", 0),
    kb(0x50, 105, 0xE04B, 0x7B, "left", 0),
    kb(0x51, 108, 0xE050, 0x7D, "down", 0),
    kb(0x52, 103, 0xE048, 0x7E, "up", 0),
    vk(
        kb(0x53, 69, 0xE045, 0x47, "numlock", 0),
        0x90, /* VK_NUMLOCK */
    ),
    kb(0x54, 98, 0xE035, 0x4B, "kp_divide", 0),
    kb(0x55, 55, 0x37, 0x43, "kp_multiply", 0),
    kb(0x56, 74, 0x4A, 0x4E, "kp_minus", 0),
    kb(0x57, 78, 0x4E, 0x45, "kp_plus", 0),
    kb(0x58, 96, 0xE01C, 0x4C, "kp_enter", 0),
    kb(0x59, 79, 0x4F, 0x53, "kp1", 0),
    kb(0x5A, 80, 0x50, 0x54, "kp2", 0),
    kb(0x5B, 81, 0x51, 0x55, "kp3", 0),
    kb(0x5C, 75, 0x4B, 0x56, "kp4", 0),
    kb(0x5D, 76, 0x4C, 0x57, "kp5", 0),
    kb(0x5E, 77, 0x4D, 0x58, "kp6", 0),
    kb(0x5F, 71, 0x47, 0x59, "kp7", 0),
    kb(0x60, 72, 0x48, 0x5B, "kp8", 0),
    kb(0x61, 73, 0x49, 0x5C, "kp9", 0),
    kb(0x62, 82, 0x52, 0x52, "kp0", 0),
    kb(0x63, 83, 0x53, 0x41, "kp_decimal", 0),
    kb(0x64, 86, 0x56, 0x0A, "iso_backslash", 0),
    kb(0x65, 127, 0xE05D, 0x6E, "menu", 0),
    kb(0x66, 116, 0xE05E, N, "power", 0),
    kb(0x67, 117, 0x59, 0x51, "kp_equal", 0),
    kb(0x68, 183, 0x64, 0x69, "f13", 0),
    kb(0x69, 184, 0x65, 0x6B, "f14", 0),
    kb(0x6A, 185, 0x66, 0x71, "f15", 0),
    kb(0x6B, 186, 0x67, 0x6A, "f16", 0),
    kb(0x6C, 187, 0x68, 0x40, "f17", 0),
    kb(0x6D, 188, 0x69, 0x4F, "f18", 0),
    kb(0x6E, 189, 0x6A, 0x50, "f19", 0),
    kb(0x6F, 190, 0x6B, 0x5A, "f20", 0),
    kb(0x70, 191, 0x6C, N, "f21", 0),
    kb(0x71, 192, 0x6D, N, "f22", 0),
    kb(0x72, 193, 0x6E, N, "f23", 0),
    kb(0x73, 194, 0x76, N, "f24", 0),
    kb(0x7F, 113, 0xE020, 0x4A, "mute", 0),
    kb(0x80, 115, 0xE030, 0x48, "volumeup", 0),
    kb(0x81, 114, 0xE02E, 0x49, "volumedown", 0),
    kb(0x85, 121, 0x7E, 0x5F, "kp_comma", 0),
    kb(0x87, 89, 0x73, 0x5E, "ro", 0),
    kb(0x88, 93, 0x70, N, "katakanahiragana", 0),
    kb(0x89, 124, 0x7D, 0x5D, "yen", 0),
    kb(0x8A, 92, 0x79, N, "henkan", 0),
    kb(0x8B, 94, 0x7B, N, "muhenkan", 0),
    kb(0xE0, 29, 0x1D, 0x3B, "lctrl", 0),
    kb(0xE1, 42, 0x2A, 0x38, "lshift", 0),
    kb(0xE2, 56, 0x38, 0x3A, "lalt", 0),
    kb(0xE3, 125, 0xE05B, 0x37, "lmeta", 0),
    kb(0xE4, 97, 0xE01D, 0x3E, "rctrl", 0),
    kb(0xE5, 54, 0x36, 0x3C, "rshift", 0),
    kb(0xE6, 100, 0xE038, 0x3D, "ralt", 0),
    kb(0xE7, 126, 0xE05C, 0x36, "rmeta", 0),
    // Consumer page (multimedia). macOS: NX system-defined events, no keycode.
    cons(0xCD, 164, 0xE022, "playpause"),
    cons(0xB5, 163, 0xE019, "nexttrack"),
    cons(0xB6, 165, 0xE010, "prevtrack"),
    cons(0xB7, 166, 0xE024, "stop"),
];

const NONE_IDX: u8 = 0xFF;
const EVDEV_LEN: usize = 0x300; // KEY_MAX + 1
const WIN_LEN: usize = 256; // (sc & 0x7F) | (extended << 7)
const MAC_LEN: usize = 128;

// Compile-time guard: indices into KEYMAP must fit in u8 (NONE_IDX excluded).
const _: () = assert!(ROWS.len() < NONE_IDX as usize);

#[inline]
const fn win_index(sc: u16) -> Option<usize> {
    let ext = (sc & 0xFF00) == 0xE000;
    if (sc & 0xFF00) != 0 && !ext {
        return None;
    }
    let low = (sc & 0xFF) as usize;
    if low >= 0x80 {
        return None;
    }
    Some(low | if ext { 0x80 } else { 0 })
}

struct Tables {
    hid: [u8; 256],
    evdev: [u8; EVDEV_LEN],
    win: [u8; WIN_LEN],
    mac: [u8; MAC_LEN],
}

const fn build(rows: &[KeyRow]) -> Tables {
    let mut t = Tables {
        hid: [NONE_IDX; 256],
        evdev: [NONE_IDX; EVDEV_LEN],
        win: [NONE_IDX; WIN_LEN],
        mac: [NONE_IDX; MAC_LEN],
    };
    let mut i = 0;
    while i < rows.len() {
        let r = &rows[i];
        let idx = i as u8;
        if r.hid.is_keyboard() && (r.hid.0 as usize) < 256 {
            t.hid[r.hid.0 as usize] = idx;
        }
        if r.flags & F_EVDEV_ALIAS == 0
            && r.evdev != 0
            && (r.evdev as usize) < EVDEV_LEN
            && t.evdev[r.evdev as usize] == NONE_IDX
        {
            t.evdev[r.evdev as usize] = idx;
        }
        if r.flags & F_WIN_ALIAS == 0 && r.win != 0 {
            if let Some(w) = win_index(r.win) {
                if t.win[w] == NONE_IDX {
                    t.win[w] = idx;
                }
            }
        }
        if r.flags & F_MAC_ALIAS == 0
            && r.mac != MAC_NONE
            && (r.mac as usize) < MAC_LEN
            && t.mac[r.mac as usize] == NONE_IDX
        {
            t.mac[r.mac as usize] = idx;
        }
        i += 1;
    }
    t
}

static TABLES: Tables = build(ROWS);

#[inline]
fn row(idx: u8) -> Option<&'static KeyRow> {
    if idx == NONE_IDX {
        None
    } else {
        KEYMAP.get(idx as usize)
    }
}

/// Row for a wire [`KeyCode`].
#[inline]
pub fn lookup_hid(code: KeyCode) -> Option<&'static KeyRow> {
    if code.is_keyboard() {
        TABLES.hid.get(code.0 as usize).and_then(|&i| row(i))
    } else {
        KEYMAP.iter().find(|r| r.hid == code)
    }
}

/// Linux evdev `KEY_*` → HID.
#[inline]
pub fn from_evdev(code: u16) -> Option<KeyCode> {
    TABLES
        .evdev
        .get(code as usize)
        .and_then(|&i| row(i))
        .map(|r| r.hid)
}

/// HID → Linux evdev `KEY_*`.
#[inline]
pub fn to_evdev(code: KeyCode) -> Option<u16> {
    lookup_hid(code).map(|r| r.evdev).filter(|&c| c != 0)
}

/// Windows scancode (`scan | 0xE000` if extended) → HID.
#[inline]
pub fn from_win_scancode(scancode: u16, extended: bool) -> Option<KeyCode> {
    let sc = (scancode & 0xFF) | if extended { 0xE000 } else { 0 };
    win_index(sc)
        .and_then(|w| TABLES.win.get(w))
        .and_then(|&i| row(i))
        .map(|r| r.hid)
}

/// HID → Windows scancode (`0xE0xx` = extended).
#[inline]
pub fn to_win_scancode(code: KeyCode) -> Option<u16> {
    lookup_hid(code).map(|r| r.win).filter(|&c| c != 0)
}

/// macOS `kVK_*` → HID.
#[inline]
pub fn from_mac(keycode: u16) -> Option<KeyCode> {
    TABLES
        .mac
        .get(keycode as usize)
        .and_then(|&i| row(i))
        .map(|r| r.hid)
}

/// HID → macOS `kVK_*`.
#[inline]
pub fn to_mac(code: KeyCode) -> Option<u16> {
    lookup_hid(code).map(|r| r.mac).filter(|&c| c != MAC_NONE)
}

/// Canonical name → HID (exact, lowercase).
pub fn from_name(name: &str) -> Option<KeyCode> {
    KEYMAP.iter().find(|r| r.name == name).map(|r| r.hid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hid_codes_unique() {
        for (i, a) in KEYMAP.iter().enumerate() {
            for b in &KEYMAP[i + 1..] {
                assert_ne!(a.hid, b.hid, "duplicate HID {:?}", a.hid);
            }
        }
    }

    #[test]
    fn names_unique_and_lowercase() {
        for (i, a) in KEYMAP.iter().enumerate() {
            assert_eq!(a.name, a.name.to_lowercase());
            for b in &KEYMAP[i + 1..] {
                assert_ne!(a.name, b.name);
            }
        }
    }

    #[test]
    fn evdev_roundtrip_for_non_aliases() {
        for r in KEYMAP.iter().filter(|r| r.flags & F_EVDEV_ALIAS == 0) {
            let ev = to_evdev(r.hid).unwrap_or_else(|| panic!("{} has no evdev", r.name));
            assert_eq!(from_evdev(ev), Some(r.hid), "{}", r.name);
        }
    }

    #[test]
    fn win_roundtrip_for_non_aliases() {
        for r in KEYMAP.iter().filter(|r| r.flags & F_WIN_ALIAS == 0) {
            let sc = to_win_scancode(r.hid).unwrap_or_else(|| panic!("{} has no win", r.name));
            let ext = sc & 0xFF00 == 0xE000;
            assert_eq!(from_win_scancode(sc & 0xFF, ext), Some(r.hid), "{}", r.name);
        }
    }

    #[test]
    fn mac_roundtrip_for_non_aliases() {
        for r in KEYMAP
            .iter()
            .filter(|r| r.flags & F_MAC_ALIAS == 0 && r.mac != MAC_NONE)
        {
            let k = to_mac(r.hid).unwrap_or_else(|| panic!("{}", r.name));
            assert_eq!(from_mac(k), Some(r.hid), "{}", r.name);
        }
    }

    #[test]
    fn well_known_values() {
        let a = KeyCode::keyboard(0x04);
        assert_eq!(to_evdev(a), Some(30));
        assert_eq!(to_win_scancode(a), Some(0x1E));
        assert_eq!(to_mac(a), Some(0x00));
        // Pause vs NumLock share 0x45 on Windows, disambiguated by extended flag.
        assert_eq!(from_win_scancode(0x45, false), from_name("pause"));
        assert_eq!(from_win_scancode(0x45, true), from_name("numlock"));
        // Right ctrl is extended.
        assert_eq!(from_win_scancode(0x1D, true), from_name("rctrl"));
        assert_eq!(from_win_scancode(0x1D, false), from_name("lctrl"));
        // macOS aliases resolve to the real F-keys in reverse.
        assert_eq!(from_mac(0x69), from_name("f13"));
        // Backslash wins over the ISO alias on reverse lookups.
        assert_eq!(from_evdev(43), from_name("backslash"));
        assert_eq!(from_evdev(0xFFFF), None);
        assert_eq!(from_win_scancode(0xFF, true), None);
    }

    #[test]
    fn consumer_keys() {
        let pp = from_name("playpause").unwrap_or_default();
        assert!(!pp.is_keyboard());
        assert_eq!(to_evdev(pp), Some(164));
        assert_eq!(from_evdev(164), Some(pp));
        assert_eq!(to_mac(pp), None);
    }

    #[test]
    fn modifiers() {
        for n in [
            "lctrl", "lshift", "lalt", "lmeta", "rctrl", "rshift", "ralt", "rmeta",
        ] {
            assert!(from_name(n).is_some_and(KeyCode::is_modifier), "{n}");
        }
        assert!(!from_name("a").is_some_and(KeyCode::is_modifier));
    }
}
