//! CGEventTap + IOHIDManager capture. See module docs.

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use core_foundation::base::TCFType;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode};
use core_foundation::string::CFString;
use core_graphics::display::CGDisplay;
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType, CallbackResult, EventField,
};
use inputlink_core::{InputEvent, KeyCode, MouseButton, PressedState, ReliableEvent, keymap};
use tracing::{info, warn};

use super::{PERM_HINT, check_permissions, ffi};
use crate::{
    CaptureControl, CaptureHandler, ErrorKind, InputCapture, PlatformError, Result, Verdict,
};

struct State {
    handler: *mut (dyn CaptureHandler + 'static),
    ctl: Arc<CaptureControl>,
    keys: PressedState,
    applied_gen: u32,
    detached: bool,
    hidden: bool,
    raw_ok: bool,
    tap_disabled: bool,
    caps_down: bool,
}

impl State {
    fn emit(&mut self, ev: InputEvent) -> Verdict {
        // SAFETY: `handler` is borrowed for the whole `run` call, and State
        // is dropped (with the tap and HID manager) before `run` returns.
        let v = unsafe { (*self.handler).on_event(ev) };
        self.apply();
        v
    }

    fn apply(&mut self) {
        let g = self.ctl.generation();
        if g == self.applied_gen {
            return;
        }
        self.applied_gen = g;
        let grab = self.ctl.grab();
        // Freeze the local cursor while grabbed: deltas still flow.
        if grab != self.detached {
            let _ = CGDisplay::associate_mouse_and_mouse_cursor_position(!grab);
            self.detached = grab;
        }
        let hide = grab && self.ctl.lock_cursor();
        if hide != self.hidden {
            let d = CGDisplay::main();
            let _ = if hide {
                d.hide_cursor()
            } else {
                d.show_cursor()
            };
            self.hidden = hide;
        }
    }

    fn release(&mut self) {
        if self.detached {
            let _ = CGDisplay::associate_mouse_and_mouse_cursor_position(true);
            self.detached = false;
        }
        if self.hidden {
            let _ = CGDisplay::main().show_cursor();
            self.hidden = false;
        }
    }
}

fn emergency() {
    let _ = CGDisplay::associate_mouse_and_mouse_cursor_position(true);
    let _ = CGDisplay::main().show_cursor();
}

fn tap_callback(st: &RefCell<State>, ty: CGEventType, ev: &CGEvent) -> CallbackResult {
    let Ok(mut s) = st.try_borrow_mut() else {
        return CallbackResult::Keep;
    };
    let grab = s.ctl.grab();
    let keep_or_drop = |v: Verdict, grab: bool| {
        if v == Verdict::Block || grab {
            CallbackResult::Drop
        } else {
            CallbackResult::Keep
        }
    };
    match ty {
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            s.tap_disabled = true;
            CallbackResult::Keep
        }
        CGEventType::KeyDown | CGEventType::KeyUp => {
            if ev.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0 {
                return if grab {
                    CallbackResult::Drop
                } else {
                    CallbackResult::Keep
                };
            }
            let kc = ev.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
            match keymap::from_mac(kc) {
                Some(code) => {
                    let down = matches!(ty, CGEventType::KeyDown);
                    let r = if down {
                        ReliableEvent::KeyDown(code)
                    } else {
                        ReliableEvent::KeyUp(code)
                    };
                    s.keys.apply(r);
                    let v = s.emit(InputEvent::Key { code, down });
                    keep_or_drop(v, grab)
                }
                None => keep_or_drop(Verdict::Pass, grab),
            }
        }
        CGEventType::FlagsChanged => {
            // Modifiers: no down/up, toggle our own state per keycode.
            let kc = ev.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;
            let Some(code) = keymap::from_mac(kc) else {
                return keep_or_drop(Verdict::Pass, grab);
            };
            if code == KeyCode::keyboard(0x39) {
                // Caps Lock reports one FlagsChanged per toggle: emit a tap.
                s.caps_down = !s.caps_down;
                let v1 = s.emit(InputEvent::Key { code, down: true });
                let _ = s.emit(InputEvent::Key { code, down: false });
                return keep_or_drop(v1, grab);
            }
            let down = !s.keys.is_key_down(code);
            let r = if down {
                ReliableEvent::KeyDown(code)
            } else {
                ReliableEvent::KeyUp(code)
            };
            s.keys.apply(r);
            let v = s.emit(InputEvent::Key { code, down });
            keep_or_drop(v, grab)
        }
        CGEventType::LeftMouseDown
        | CGEventType::LeftMouseUp
        | CGEventType::RightMouseDown
        | CGEventType::RightMouseUp
        | CGEventType::OtherMouseDown
        | CGEventType::OtherMouseUp => {
            let (button, down) = match ty {
                CGEventType::LeftMouseDown => (Some(MouseButton::Left), true),
                CGEventType::LeftMouseUp => (Some(MouseButton::Left), false),
                CGEventType::RightMouseDown => (Some(MouseButton::Right), true),
                CGEventType::RightMouseUp => (Some(MouseButton::Right), false),
                _ => {
                    let n = ev.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
                    let b = match n {
                        2 => Some(MouseButton::Middle),
                        3 => Some(MouseButton::Back),
                        4 => Some(MouseButton::Forward),
                        5 => Some(MouseButton::Extra6),
                        6 => Some(MouseButton::Extra7),
                        7 => Some(MouseButton::Extra8),
                        _ => None,
                    };
                    (b, matches!(ty, CGEventType::OtherMouseDown))
                }
            };
            match button {
                Some(button) => {
                    let v = s.emit(InputEvent::Button { button, down });
                    keep_or_drop(v, grab)
                }
                None => keep_or_drop(Verdict::Pass, grab),
            }
        }
        CGEventType::ScrollWheel => {
            // Fixed-point 16.16 lines → 1/120 notch.
            let fv =
                ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1);
            let fh =
                ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2);
            let v = ((fv * 120) >> 16) as i32;
            let h = ((fh * 120) >> 16) as i32;
            if v != 0 || h != 0 {
                let r = s.emit(InputEvent::Wheel { v, h: -h });
                keep_or_drop(r, grab)
            } else {
                keep_or_drop(Verdict::Pass, grab)
            }
        }
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => {
            if !s.raw_ok {
                // Fallback (no Input Monitoring for IOHID): accelerated deltas.
                let dx = ev.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X) as i32;
                let dy = ev.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y) as i32;
                if dx != 0 || dy != 0 {
                    s.emit(InputEvent::MouseMove { dx, dy });
                }
            }
            if grab {
                CallbackResult::Drop
            } else {
                CallbackResult::Keep
            }
        }
        _ => CallbackResult::Keep,
    }
}

/// IOHID value callback: raw X/Y deltas (Generic Desktop page, usages 0x30/0x31).
unsafe extern "C" fn hid_callback(
    ctx: *mut c_void,
    _result: ffi::IOReturn,
    _sender: *mut c_void,
    value: ffi::IOHIDValueRef,
) {
    if ctx.is_null() || value.is_null() {
        return;
    }
    // SAFETY: ctx is the `RefCell<State>` registered in `run`, alive until
    // the manager is unscheduled and closed (before `run` returns); callbacks
    // run on the same run loop thread.
    let st = unsafe { &*(ctx as *const RefCell<State>) };
    // SAFETY: `value` is a valid IOHIDValueRef for the callback's duration.
    let (page, usage, v) = unsafe {
        let el = ffi::IOHIDValueGetElement(value);
        if el.is_null() {
            return;
        }
        (
            ffi::IOHIDElementGetUsagePage(el),
            ffi::IOHIDElementGetUsage(el),
            ffi::IOHIDValueGetIntegerValue(value) as i32,
        )
    };
    if page != 0x01 || v == 0 {
        return;
    }
    let ev = match usage {
        0x30 => InputEvent::MouseMove { dx: v, dy: 0 },
        0x31 => InputEvent::MouseMove { dx: 0, dy: v },
        _ => return,
    };
    if let Ok(mut s) = st.try_borrow_mut() {
        s.emit(ev);
    }
}

/// macOS capture backend.
pub struct MacCapture {
    ctl: Arc<CaptureControl>,
}

impl MacCapture {
    /// Check permissions (prompting the user if missing) and create.
    pub fn new(ctl: Arc<CaptureControl>) -> Result<Self> {
        let p = check_permissions(true);
        if !p.accessibility {
            return Err(PlatformError::new(
                ErrorKind::Permission,
                "falta el permiso de Accesibilidad (necesario para capturar y bloquear la entrada)",
                PERM_HINT,
            ));
        }
        if !p.input_monitoring {
            warn!(
                "falta Monitoreo de entrada: sin deltas crudos (se usan los acelerados del sistema)"
            );
        }
        crate::emergency::register(emergency);
        Ok(Self { ctl })
    }
}

struct Hid(ffi::IOHIDManagerRef);

impl Hid {
    /// Open an IOHIDManager for mice, scheduled on the current run loop.
    fn open(ctx: *mut c_void) -> Option<Self> {
        let page = CFString::from_static_string("DeviceUsagePage");
        let usage = CFString::from_static_string("DeviceUsage");
        let dict = CFDictionary::from_CFType_pairs(&[
            (page, CFNumber::from(1i32)),
            (usage, CFNumber::from(2i32)),
        ]);
        // SAFETY: standard IOHIDManager setup; `dict` outlives the call (the
        // manager retains it); `ctx` stays valid while scheduled (see Drop).
        unsafe {
            let m = ffi::IOHIDManagerCreate(std::ptr::null(), ffi::kIOHIDOptionsTypeNone);
            if m.is_null() {
                return None;
            }
            ffi::IOHIDManagerSetDeviceMatching(m, dict.as_concrete_TypeRef().cast());
            ffi::IOHIDManagerRegisterInputValueCallback(m, hid_callback, ctx);
            ffi::IOHIDManagerScheduleWithRunLoop(
                m,
                CFRunLoop::get_current().as_concrete_TypeRef().cast(),
                kCFRunLoopDefaultMode,
            );
            if ffi::IOHIDManagerOpen(m, ffi::kIOHIDOptionsTypeNone) != ffi::kIOReturnSuccess {
                ffi::IOHIDManagerUnscheduleFromRunLoop(
                    m,
                    CFRunLoop::get_current().as_concrete_TypeRef().cast(),
                    kCFRunLoopDefaultMode,
                );
                ffi::CFRelease(m.cast());
                return None;
            }
            Some(Self(m))
        }
    }
}

impl Drop for Hid {
    fn drop(&mut self) {
        // SAFETY: manager created in `open` on this thread's run loop.
        unsafe {
            ffi::IOHIDManagerUnscheduleFromRunLoop(
                self.0,
                CFRunLoop::get_current().as_concrete_TypeRef().cast(),
                kCFRunLoopDefaultMode,
            );
            ffi::IOHIDManagerClose(self.0, ffi::kIOHIDOptionsTypeNone);
            ffi::CFRelease(self.0.cast());
        }
    }
}

impl InputCapture for MacCapture {
    fn run(&mut self, handler: &mut dyn CaptureHandler) -> Result<()> {
        // SAFETY: lifetime erased only for storage; State (and everything
        // that can call into it: tap, HID manager) is dropped before return.
        let handler: *mut (dyn CaptureHandler + 'static) =
            unsafe { std::mem::transmute(handler as *mut dyn CaptureHandler) };
        let st = Rc::new(RefCell::new(State {
            handler,
            ctl: Arc::clone(&self.ctl),
            keys: PressedState::new(),
            applied_gen: u32::MAX,
            detached: false,
            hidden: false,
            raw_ok: false,
            tap_disabled: false,
            caps_down: false,
        }));

        let hid = Hid::open(Rc::as_ptr(&st) as *mut c_void);
        if let Ok(mut s) = st.try_borrow_mut() {
            s.raw_ok = hid.is_some();
        }
        if hid.is_some() {
            info!("deltas crudos vía IOHIDManager");
        }

        let st_cb = Rc::clone(&st);
        let events = vec![
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::MouseMoved,
            CGEventType::LeftMouseDragged,
            CGEventType::RightMouseDragged,
            CGEventType::OtherMouseDragged,
            CGEventType::ScrollWheel,
        ];
        // SAFETY: the tap is dropped at the end of this function, before
        // `st_cb` and the handler borrow end; it is only added to this
        // thread's run loop, so the non-Send callback is never sent.
        let tap = unsafe {
            CGEventTap::new_unchecked(
                CGEventTapLocation::HID,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                events,
                move |_p: CGEventTapProxy, ty, ev: &CGEvent| tap_callback(&st_cb, ty, ev),
            )
        }
        .map_err(|()| {
            PlatformError::new(
                ErrorKind::Permission,
                "CGEventTapCreate falló (permiso de Accesibilidad)",
                PERM_HINT,
            )
        })?;
        let source = tap.mach_port().create_runloop_source(0).map_err(|()| {
            PlatformError::new(ErrorKind::Os, "no se pudo crear la fuente del run loop", "")
        })?;
        let rl = CFRunLoop::get_current();
        // SAFETY: kCFRunLoopCommonModes is a framework-provided constant.
        rl.add_source(&source, unsafe { kCFRunLoopCommonModes });
        tap.enable();
        info!("captura macOS activa (CGEventTap HID)");

        while !self.ctl.stopped() {
            // SAFETY: framework-provided constant mode.
            let _ = CFRunLoop::run_in_mode(
                unsafe { kCFRunLoopDefaultMode },
                Duration::from_millis(100),
                false,
            );
            if let Ok(mut s) = st.try_borrow_mut() {
                if s.tap_disabled {
                    // The system disables slow taps; turn it back on.
                    // SAFETY: valid mach port of a live tap.
                    unsafe {
                        ffi::CGEventTapEnable(tap.mach_port().as_concrete_TypeRef().cast(), true);
                    }
                    s.tap_disabled = false;
                }
                // SAFETY: handler valid during run.
                unsafe { (*s.handler).on_idle() };
                s.apply();
            }
        }
        drop(tap);
        drop(hid);
        if let Ok(mut s) = st.try_borrow_mut() {
            s.release();
        }
        Ok(())
    }
}

impl Drop for MacCapture {
    fn drop(&mut self) {
        emergency();
    }
}
