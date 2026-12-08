//! uinput injection: one virtual keyboard+mouse (relative) and, lazily, one
//! virtual absolute pointer (tablet-like) for desktop mode.
//!
//! Each injection is a single `write(2)` of the events plus `SYN_REPORT`.

use std::io;
use std::os::fd::AsRawFd;

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode as Abs, AttributeSet, BusType, InputId, KeyCode as EvKey,
    RelativeAxisCode as Rel, UinputAbsSetup,
};
use inputlink_core::{KeyCode, MouseButton, keymap};
use tracing::info;

use super::PERM_HINT_UINPUT;
use crate::{ErrorKind, InputInjector, PlatformError, Result};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
/// pid.codes test VID; product ids are ours.
const VENDOR: u16 = 0x1209;

/// Linux uinput injector.
pub struct UinputInjector {
    rel: VirtualDevice,
    abs: Option<VirtualDevice>,
    abs_failed: bool,
    screen: (u16, u16),
    wheel_res_v: i32,
    wheel_res_h: i32,
    errors: u64,
}

fn map_err(e: io::Error) -> PlatformError {
    if e.kind() == io::ErrorKind::PermissionDenied || e.kind() == io::ErrorKind::NotFound {
        PlatformError::new(
            ErrorKind::Permission,
            format!("no se pudo abrir /dev/uinput: {e}"),
            PERM_HINT_UINPUT,
        )
    } else {
        PlatformError::new(ErrorKind::Os, format!("uinput: {e}"), PERM_HINT_UINPUT)
    }
}

const fn button_code(b: MouseButton) -> u16 {
    match b {
        MouseButton::Left => EvKey::BTN_LEFT.0,
        MouseButton::Right => EvKey::BTN_RIGHT.0,
        MouseButton::Middle => EvKey::BTN_MIDDLE.0,
        MouseButton::Back => EvKey::BTN_SIDE.0,
        MouseButton::Forward => EvKey::BTN_EXTRA.0,
        MouseButton::Extra6 => EvKey::BTN_FORWARD.0,
        MouseButton::Extra7 => EvKey::BTN_BACK.0,
        MouseButton::Extra8 => EvKey::BTN_TASK.0,
    }
}

#[inline]
fn ev(type_: u16, code: u16, value: i32) -> libc::input_event {
    libc::input_event {
        time: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        type_,
        code,
        value,
    }
}

/// One `write(2)` with all events + SYN_REPORT.
#[inline]
fn write_batch<const N: usize>(dev: &VirtualDevice, events: [libc::input_event; N]) -> bool {
    let bytes = core::mem::size_of_val(&events);
    // SAFETY: `events` is a fully initialized stack array of plain C structs;
    // we pass its exact byte length and the fd is owned by `dev` (alive).
    let n = unsafe { libc::write(dev.as_raw_fd(), events.as_ptr().cast(), bytes) };
    n == bytes as isize
}

impl UinputInjector {
    /// Create the virtual devices. `screen` is used only for absolute mode.
    pub fn new(screen: Option<(u16, u16)>) -> Result<Self> {
        let mut keys = AttributeSet::<EvKey>::new();
        for row in keymap::KEYMAP {
            if row.evdev != 0 {
                keys.insert(EvKey(row.evdev));
            }
        }
        for b in MouseButton::ALL {
            keys.insert(EvKey(button_code(b)));
        }
        let mut rels = AttributeSet::<Rel>::new();
        for r in [
            Rel::REL_X,
            Rel::REL_Y,
            Rel::REL_WHEEL,
            Rel::REL_HWHEEL,
            Rel::REL_WHEEL_HI_RES,
            Rel::REL_HWHEEL_HI_RES,
        ] {
            rels.insert(r);
        }
        let rel = VirtualDevice::builder()
            .map_err(map_err)?
            .name("InputLink virtual keyboard+mouse")
            .input_id(InputId::new(BusType::BUS_USB, VENDOR, 0x0001, 1))
            .with_keys(&keys)
            .map_err(map_err)?
            .with_relative_axes(&rels)
            .map_err(map_err)?
            .build()
            .map_err(map_err)?;
        info!("dispositivo virtual uinput creado (relativo + teclado)");
        Ok(Self {
            rel,
            abs: None,
            abs_failed: false,
            screen: screen.unwrap_or((1920, 1080)),
            wheel_res_v: 0,
            wheel_res_h: 0,
            errors: 0,
        })
    }

    fn abs_device(&mut self) -> Option<&VirtualDevice> {
        if self.abs.is_none() && !self.abs_failed {
            let build = || -> io::Result<VirtualDevice> {
                let mut keys = AttributeSet::<EvKey>::new();
                keys.insert(EvKey::BTN_LEFT);
                keys.insert(EvKey::BTN_RIGHT);
                keys.insert(EvKey::BTN_MIDDLE);
                let info = AbsInfo::new(0, 0, 65535, 0, 0, 0);
                VirtualDevice::builder()?
                    .name("InputLink virtual absolute pointer")
                    .input_id(InputId::new(BusType::BUS_USB, VENDOR, 0x0002, 1))
                    .with_keys(&keys)?
                    .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_X, info))?
                    .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_Y, info))?
                    .build()
            };
            match build() {
                Ok(d) => self.abs = Some(d),
                Err(e) => {
                    tracing::warn!("no se pudo crear el puntero absoluto: {e}");
                    self.abs_failed = true;
                }
            }
        }
        self.abs.as_ref()
    }

    #[inline]
    fn check(&mut self, ok: bool) {
        if !ok {
            self.errors += 1;
        }
    }
}

impl InputInjector for UinputInjector {
    #[inline]
    fn motion(&mut self, dx: i32, dy: i32) {
        let ok = write_batch(
            &self.rel,
            [
                ev(EV_REL, Rel::REL_X.0, dx),
                ev(EV_REL, Rel::REL_Y.0, dy),
                ev(EV_SYN, 0, 0),
            ],
        );
        self.check(ok);
    }

    fn abs(&mut self, x: u16, y: u16) {
        let ok = match self.abs_device() {
            Some(d) => write_batch(
                d,
                [
                    ev(EV_ABS, Abs::ABS_X.0, i32::from(x)),
                    ev(EV_ABS, Abs::ABS_Y.0, i32::from(y)),
                    ev(EV_SYN, 0, 0),
                ],
            ),
            None => false,
        };
        self.check(ok);
    }

    fn wheel(&mut self, v: i32, h: i32) {
        // Hi-res for libinput + legacy notches for old clients.
        self.wheel_res_v += v;
        self.wheel_res_h += h;
        let notch_v = self.wheel_res_v / 120;
        let notch_h = self.wheel_res_h / 120;
        self.wheel_res_v -= notch_v * 120;
        self.wheel_res_h -= notch_h * 120;
        let ok = write_batch(
            &self.rel,
            [
                ev(EV_REL, Rel::REL_WHEEL_HI_RES.0, v),
                ev(EV_REL, Rel::REL_HWHEEL_HI_RES.0, h),
                ev(EV_REL, Rel::REL_WHEEL.0, notch_v),
                ev(EV_REL, Rel::REL_HWHEEL.0, notch_h),
                ev(EV_SYN, 0, 0),
            ],
        );
        self.check(ok);
    }

    #[inline]
    fn key(&mut self, code: KeyCode, down: bool) {
        let ok = match keymap::to_evdev(code) {
            Some(k) => write_batch(
                &self.rel,
                [ev(EV_KEY, k, i32::from(down)), ev(EV_SYN, 0, 0)],
            ),
            None => false,
        };
        self.check(ok);
    }

    #[inline]
    fn button(&mut self, b: MouseButton, down: bool) {
        let ok = write_batch(
            &self.rel,
            [
                ev(EV_KEY, button_code(b), i32::from(down)),
                ev(EV_SYN, 0, 0),
            ],
        );
        self.check(ok);
    }

    fn screen_size(&self) -> (u16, u16) {
        self.screen
    }

    fn errors(&self) -> u64 {
        self.errors
    }
}
