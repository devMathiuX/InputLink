//! `SendInput` injection.

use inputlink_core::keymap::{self, F_WIN_USE_VK};
use inputlink_core::{KeyCode, MouseButton};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_MOVE_NOCOALESCE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

use crate::{InputInjector, Result};

const XBUTTON1: u32 = 1;
const XBUTTON2: u32 = 2;

/// Windows `SendInput` injector.
pub struct WinInjector {
    screen: (u16, u16),
    errors: u64,
}

impl WinInjector {
    /// Create.
    pub fn new(screen: Option<(u16, u16)>) -> Result<Self> {
        super::dpi_aware();
        let detected = {
            // SAFETY: pure queries.
            let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
            (
                u16::try_from(w).unwrap_or(1920),
                u16::try_from(h).unwrap_or(1080),
            )
        };
        Ok(Self {
            screen: screen.unwrap_or(detected),
            errors: 0,
        })
    }

    #[inline]
    fn send(&mut self, inputs: &[INPUT]) {
        // SAFETY: `inputs` is a valid slice of initialized INPUT structs and
        // cbsize is the size of one INPUT, as required.
        let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if n as usize != inputs.len() {
            // Blocked by UIPI (target is elevated) or by the secure desktop.
            self.errors += 1;
        }
    }

    #[inline]
    fn mouse(&mut self, dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) {
        let i = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        self.send(&[i]);
    }
}

/// Virtual keys for keys that scancode injection does not handle well.
fn vk_override(code: KeyCode) -> Option<u16> {
    Some(match code.0 {
        0x7F => 0xAD,   // VK_VOLUME_MUTE
        0x80 => 0xAF,   // VK_VOLUME_UP
        0x81 => 0xAE,   // VK_VOLUME_DOWN
        0x80CD => 0xB3, // VK_MEDIA_PLAY_PAUSE
        0x80B5 => 0xB0, // VK_MEDIA_NEXT_TRACK
        0x80B6 => 0xB1, // VK_MEDIA_PREV_TRACK
        0x80B7 => 0xB2, // VK_MEDIA_STOP
        _ => return None,
    })
}

impl InputInjector for WinInjector {
    #[inline]
    fn motion(&mut self, dx: i32, dy: i32) {
        if !crate::compat_mouse() {
            self.mouse(dx, dy, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE);
            return;
        }
        // Compatibility: plain moves, each no bigger than a real mouse
        // report, all in one SendInput call.
        let mut buf = [INPUT::default(); crate::MAX_STEPS];
        let mut n = 0;
        for (x, y) in crate::split_motion(dx, dy) {
            if let Some(slot) = buf.get_mut(n) {
                *slot = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: x,
                            dy: y,
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                n += 1;
            }
        }
        if let Some(inputs) = buf.get(..n) {
            self.send(inputs);
        }
    }

    fn abs(&mut self, x: u16, y: u16) {
        self.mouse(
            i32::from(x),
            i32::from(y),
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
        );
    }

    fn wheel(&mut self, v: i32, h: i32) {
        if v != 0 {
            self.mouse(0, 0, v as u32, MOUSEEVENTF_WHEEL);
        }
        if h != 0 {
            self.mouse(0, 0, h as u32, MOUSEEVENTF_HWHEEL);
        }
    }

    fn key(&mut self, code: KeyCode, down: bool) {
        let up = if down {
            KEYBD_EVENT_FLAGS(0)
        } else {
            KEYEVENTF_KEYUP
        };
        let row = keymap::lookup_hid(code);
        let vk = vk_override(code).or_else(|| {
            row.filter(|r| r.flags & F_WIN_USE_VK != 0)
                .map(|r| r.win_vk)
        });
        let ki = if let Some(vk) = vk {
            // SAFETY: pure lookup.
            let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
            let ext = if row.is_some_and(|r| r.win & 0xFF00 == 0xE000) {
                KEYEVENTF_EXTENDEDKEY
            } else {
                KEYBD_EVENT_FLAGS(0)
            };
            KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: up | ext,
                time: 0,
                dwExtraInfo: 0,
            }
        } else {
            let Some(sc) = keymap::to_win_scancode(code) else {
                self.errors += 1;
                return;
            };
            let ext = if sc & 0xFF00 == 0xE000 {
                KEYEVENTF_EXTENDEDKEY
            } else {
                KEYBD_EVENT_FLAGS(0)
            };
            KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: sc & 0xFF,
                dwFlags: KEYEVENTF_SCANCODE | ext | up,
                time: 0,
                dwExtraInfo: 0,
            }
        };
        let i = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        };
        self.send(&[i]);
    }

    fn button(&mut self, b: MouseButton, down: bool) {
        let (flags, data) = match (b, down) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
            (MouseButton::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
            (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
            (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
            // Windows has no buttons beyond X2.
            _ => return,
        };
        self.mouse(0, 0, data, flags);
    }

    fn screen_size(&self) -> (u16, u16) {
        self.screen
    }

    fn errors(&self) -> u64 {
        self.errors
    }
}
