//! Windows backends.
//!
//! * Capture: one thread with a message loop that owns
//!   - a message-only window receiving **Raw Input** (`WM_INPUT`,
//!     `RIDEV_INPUTSINK`) for raw, unaccelerated mouse deltas;
//!   - `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hooks for keys, buttons and wheel,
//!     which also **block** them locally while grabbed.
//!
//!   Mouse *motion* is never blocked in the hook (whether a blocked LL event
//!   still produces `WM_INPUT` is not documented); instead the cursor is
//!   confined with `ClipCursor` to a 1×1 rectangle while grabbed, so local
//!   motion has no effect and raw deltas keep flowing.
//! * Injection: `SendInput` with scancodes (`KEYEVENTF_SCANCODE`) and pure
//!   relative motion (`MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE`).
//!
//! Not verifiable in the Linux CI container: this module is checked with
//! `cargo check --target x86_64-pc-windows-msvc` and must be run on Windows.

mod capture;
mod inject;
mod pads;

pub use capture::WinCapture;
pub use inject::WinInjector;
pub use pads::{VIGEM_HINT, VigemPads, XInputPads};

use crate::priority::Boost;
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::core::w;

/// Priority boost for the calling thread.
pub fn boost(realtime: bool) -> Boost {
    // 1 ms timer resolution so recv_timeout/coalescing deadlines are precise
    // (default is 15.6 ms). Process-wide, reverted by the OS at exit.
    // SAFETY: plain Win32 call with a constant argument.
    unsafe {
        timeBeginPeriod(1);
    }
    let prio = if realtime {
        THREAD_PRIORITY_TIME_CRITICAL
    } else {
        THREAD_PRIORITY_HIGHEST
    };
    // SAFETY: GetCurrentThread returns a pseudo-handle valid in this thread.
    let ok = unsafe { SetThreadPriority(GetCurrentThread(), prio) }.is_ok();
    if realtime {
        let mut idx = 0u32;
        // SAFETY: valid static wide string and out-pointer to a local. The
        // MMCSS handle is intentionally kept for the thread's lifetime.
        let _ = unsafe { AvSetMmThreadCharacteristicsW(w!("Games"), &mut idx) };
    }
    match (ok, realtime) {
        (true, true) => Boost::Realtime,
        (true, false) => Boost::Elevated,
        _ => Boost::Unchanged,
    }
}

/// Physical pixels everywhere (cursor clip, screen size, absolute mode).
pub(crate) fn dpi_aware() {
    // SAFETY: process-wide setting; failure (already set) is harmless.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Cursor position within the virtual desktop.
pub fn pointer_position() -> Option<crate::PointerPos> {
    use ::windows::Win32::Foundation::POINT;
    use ::windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    let mut p = POINT::default();
    // SAFETY: plain Win32 queries writing into a local POINT.
    unsafe {
        GetCursorPos(&mut p).ok()?;
        let l = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let t = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 {
            return None;
        }
        Some(crate::PointerPos {
            x: f64::from(p.x),
            y: f64::from(p.y),
            left: f64::from(l),
            top: f64::from(t),
            right: f64::from(l + w),
            bottom: f64::from(t + h),
        })
    }
}
