//! macOS backends.
//!
//! * Capture: `CGEventTap` at the HID level (active filter: can drop events)
//!   for keys, buttons, wheel and for **suppressing** local input while
//!   grabbed, plus `IOHIDManager` for **raw, unaccelerated** mouse deltas
//!   (the tap's `kCGMouseEventDeltaX/Y` are post-acceleration).
//! * Injection: `CGEventPost(kCGHIDEventTap)` with `kCGMouseEventDeltaX/Y`
//!   set, so games reading deltas from CGEvents/NSEvents see them.
//! * Permissions: **Accessibility** (tap + post) and **Input Monitoring**
//!   (IOHID + listen). Detected at startup; the system prompt is requested.
//!
//! Not verifiable in the Linux CI container: checked with
//! `cargo check --target aarch64-apple-darwin` and must be run on a Mac.

mod capture;
mod ffi;
mod inject;
mod pads;

pub use capture::MacCapture;
pub use inject::MacInjector;
pub use pads::GilrsPads;

use crate::priority::Boost;

/// QoS USER_INTERACTIVE for the calling thread (macOS has no user-level RT
/// class that is safe to use here).
pub fn boost(_realtime: bool) -> Boost {
    // SAFETY: documented libpthread call for the current thread.
    let rc = unsafe { ffi::pthread_set_qos_class_self_np(ffi::QOS_CLASS_USER_INTERACTIVE, 0) };
    if rc == 0 {
        Boost::Elevated
    } else {
        Boost::Unchanged
    }
}

/// Permission status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    /// Accessibility (needed to filter and to post events).
    pub accessibility: bool,
    /// Input Monitoring (needed to listen / read HID).
    pub input_monitoring: bool,
}

/// Check (and optionally trigger the system prompts for) permissions.
pub fn check_permissions(prompt: bool) -> Permissions {
    // SAFETY: plain framework queries without arguments (or a CF dictionary
    // we build and keep alive for the call).
    unsafe {
        let accessibility = if prompt {
            ffi::ax_trusted_with_prompt()
        } else {
            ffi::AXIsProcessTrusted()
        };
        let mut input_monitoring = ffi::CGPreflightListenEventAccess();
        if !input_monitoring && prompt {
            input_monitoring = ffi::CGRequestListenEventAccess();
        }
        Permissions {
            accessibility,
            input_monitoring,
        }
    }
}

pub(crate) const PERM_HINT: &str = "Ajustes del Sistema → Privacidad y seguridad → Accesibilidad y Monitoreo de entrada: habilitá inputlink (o la Terminal que lo ejecuta) y reiniciá el programa";

/// Cursor position and the union of active display bounds.
pub fn pointer_position() -> Option<crate::PointerPos> {
    use core_graphics::display::CGDisplay;
    use core_graphics::event::CGEvent;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()?;
    let at = CGEvent::new(src).ok()?.location();
    let ids = CGDisplay::active_displays().ok()?;
    let mut b: Option<(f64, f64, f64, f64)> = None;
    for id in ids {
        let r = CGDisplay::new(id).bounds();
        let (l, t) = (r.origin.x, r.origin.y);
        let (rr, bb) = (l + r.size.width, t + r.size.height);
        b = Some(match b {
            None => (l, t, rr, bb),
            Some((a, c, d, e)) => (a.min(l), c.min(t), d.max(rr), e.max(bb)),
        });
    }
    let (left, top, right, bottom) = b?;
    Some(crate::PointerPos {
        x: at.x,
        y: at.y,
        left,
        top,
        right,
        bottom,
    })
}
