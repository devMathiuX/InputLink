//! `CGEventPost` injection with delta fields set.

use core_graphics::display::CGDisplay;
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
    ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use inputlink_core::{KeyCode, MouseButton, keymap};

use super::{PERM_HINT, check_permissions};
use crate::{ErrorKind, InputInjector, PlatformError, Result};

/// macOS `CGEventPost` injector.
pub struct MacInjector {
    screen: (u16, u16),
    bounds: (f64, f64, f64, f64),
    pos: CGPoint,
    buttons: u8,
    flags: CGEventFlags,
    wheel_v: i32,
    wheel_h: i32,
    errors: u64,
}

fn source() -> Option<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()
}

fn modifier_flag(code: KeyCode) -> CGEventFlags {
    match code.0 {
        0xE0 | 0xE4 => CGEventFlags::CGEventFlagControl,
        0xE1 | 0xE5 => CGEventFlags::CGEventFlagShift,
        0xE2 | 0xE6 => CGEventFlags::CGEventFlagAlternate,
        0xE3 | 0xE7 => CGEventFlags::CGEventFlagCommand,
        _ => CGEventFlags::CGEventFlagNull,
    }
}

impl MacInjector {
    /// Check Accessibility and create.
    pub fn new(screen: Option<(u16, u16)>) -> Result<Self> {
        if !check_permissions(true).accessibility {
            return Err(PlatformError::new(
                ErrorKind::Permission,
                "falta el permiso de Accesibilidad (necesario para inyectar eventos)",
                PERM_HINT,
            ));
        }
        let d = CGDisplay::main();
        let b = d.bounds();
        let detected = (
            u16::try_from(d.pixels_wide()).unwrap_or(1920),
            u16::try_from(d.pixels_high()).unwrap_or(1080),
        );
        let pos = source()
            .and_then(|s| CGEvent::new(s).ok())
            .map(|e| e.location())
            .unwrap_or(CGPoint::new(b.origin.x, b.origin.y));
        Ok(Self {
            screen: screen.unwrap_or(detected),
            bounds: (b.origin.x, b.origin.y, b.size.width, b.size.height),
            pos,
            buttons: 0,
            flags: CGEventFlags::CGEventFlagNull,
            wheel_v: 0,
            wheel_h: 0,
            errors: 0,
        })
    }

    fn move_type(&self) -> (CGEventType, CGMouseButton) {
        if self.buttons & 1 != 0 {
            (CGEventType::LeftMouseDragged, CGMouseButton::Left)
        } else if self.buttons & 2 != 0 {
            (CGEventType::RightMouseDragged, CGMouseButton::Right)
        } else if self.buttons != 0 {
            (CGEventType::OtherMouseDragged, CGMouseButton::Center)
        } else {
            (CGEventType::MouseMoved, CGMouseButton::Left)
        }
    }

    fn post_move(&mut self, dx: i32, dy: i32) {
        let (ty, btn) = self.move_type();
        let ok = source()
            .and_then(|s| CGEvent::new_mouse_event(s, ty, self.pos, btn).ok())
            .map(|e| {
                e.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, i64::from(dx));
                e.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, i64::from(dy));
                e.set_flags(self.flags);
                e.post(CGEventTapLocation::HID);
            })
            .is_some();
        if !ok {
            self.errors += 1;
        }
    }
}

impl InputInjector for MacInjector {
    fn motion(&mut self, dx: i32, dy: i32) {
        let (x0, y0, w, h) = self.bounds;
        self.pos.x = (self.pos.x + f64::from(dx)).clamp(x0, x0 + w - 1.0);
        self.pos.y = (self.pos.y + f64::from(dy)).clamp(y0, y0 + h - 1.0);
        self.post_move(dx, dy);
    }

    fn abs(&mut self, x: u16, y: u16) {
        let (x0, y0, w, h) = self.bounds;
        let nx = x0 + f64::from(x) / 65535.0 * (w - 1.0);
        let ny = y0 + f64::from(y) / 65535.0 * (h - 1.0);
        let (dx, dy) = ((nx - self.pos.x) as i32, (ny - self.pos.y) as i32);
        self.pos = CGPoint::new(nx, ny);
        self.post_move(dx, dy);
    }

    fn wheel(&mut self, v: i32, h: i32) {
        self.wheel_v += v;
        self.wheel_h += h;
        let lines_v = self.wheel_v / 120;
        let lines_h = self.wheel_h / 120;
        if lines_v == 0 && lines_h == 0 {
            return;
        }
        self.wheel_v -= lines_v * 120;
        self.wheel_h -= lines_h * 120;
        let ok = source()
            .and_then(|s| {
                CGEvent::new_scroll_event(s, ScrollEventUnit::LINE, 2, lines_v, -lines_h, 0).ok()
            })
            .map(|e| e.post(CGEventTapLocation::HID))
            .is_some();
        if !ok {
            self.errors += 1;
        }
    }

    fn key(&mut self, code: KeyCode, down: bool) {
        let Some(kc) = keymap::to_mac(code) else {
            // Consumer keys need NSSystemDefined events (not supported).
            self.errors += 1;
            return;
        };
        let f = modifier_flag(code);
        if down {
            self.flags |= f;
        } else {
            self.flags &= !f;
        }
        let flags = self.flags;
        let ok = source()
            .and_then(|s| CGEvent::new_keyboard_event(s, kc, down).ok())
            .map(|e| {
                e.set_flags(flags);
                e.post(CGEventTapLocation::HID);
            })
            .is_some();
        if !ok {
            self.errors += 1;
        }
    }

    fn button(&mut self, b: MouseButton, down: bool) {
        let bit = 1u8 << b.index();
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        let (ty, btn, number) = match (b, down) {
            (MouseButton::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left, 0),
            (MouseButton::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left, 0),
            (MouseButton::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right, 1),
            (MouseButton::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right, 1),
            (other, d) => (
                if d {
                    CGEventType::OtherMouseDown
                } else {
                    CGEventType::OtherMouseUp
                },
                CGMouseButton::Center,
                // Middle=2, Back=3, Forward=4, extras follow.
                i64::from(other as u8) - 1,
            ),
        };
        let pos = self.pos;
        let flags = self.flags;
        let ok = source()
            .and_then(|s| CGEvent::new_mouse_event(s, ty, pos, btn).ok())
            .map(|e| {
                e.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, number);
                e.set_flags(flags);
                e.post(CGEventTapLocation::HID);
            })
            .is_some();
        if !ok {
            self.errors += 1;
        }
    }

    fn screen_size(&self) -> (u16, u16) {
        self.screen
    }

    fn errors(&self) -> u64 {
        self.errors
    }
}
