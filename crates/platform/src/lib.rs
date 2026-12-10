//! # inputlink-platform
//!
//! OS input backends behind two traits:
//!
//! * [`InputCapture`]: client side, reads physical keyboard/mouse (raw, no
//!   acceleration) and can grab them exclusively.
//! * [`InputInjector`]: host side, injects events as if they were local.
//!
//! | OS | Capture | Injection |
//! |---|---|---|
//! | Linux | evdev + `EVIOCGRAB` | uinput |
//! | Windows | Raw Input + `WH_*_LL` hooks | `SendInput` |
//! | macOS | `CGEventTap` (+ IOHID raw deltas) | `CGEventPost` |

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#![warn(missing_docs)]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use inputlink_core::{InputEvent, KeyCode, MouseButton};

pub mod emergency;
pub mod gamepad;
pub mod priority;
pub mod synthetic;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

/// Kind of platform failure, to print actionable help.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Missing OS permission (input group, Accessibility, admin…).
    Permission,
    /// No usable device found.
    NoDevice,
    /// Not supported on this OS/build.
    Unsupported,
    /// Other OS error.
    Os,
}

/// Platform error with a human-readable hint.
#[derive(Debug)]
pub struct PlatformError {
    /// Category.
    pub kind: ErrorKind,
    /// What failed.
    pub message: String,
    /// How to fix it (may be empty).
    pub hint: &'static str,
}

impl PlatformError {
    /// Build an error.
    pub fn new(kind: ErrorKind, message: impl Into<String>, hint: &'static str) -> Self {
        Self {
            kind,
            message: message.into(),
            hint,
        }
    }
}

impl core::fmt::Display for PlatformError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.message)?;
        if !self.hint.is_empty() {
            write!(f, "\n  ayuda: {}", self.hint)?;
        }
        Ok(())
    }
}

impl std::error::Error for PlatformError {}

/// Result alias.
pub type Result<T> = std::result::Result<T, PlatformError>;

/// What the capture backend should do with the event locally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Let the local OS see it.
    Pass,
    /// Swallow it (only honoured per-event on Windows/macOS; on Linux the
    /// exclusive grab is all-or-nothing).
    Block,
}

/// Receives captured events on the capture thread. Must not block.
pub trait CaptureHandler {
    /// One physical event.
    fn on_event(&mut self, ev: InputEvent) -> Verdict;
    /// Called when the backend is idle (~every 100 ms).
    fn on_idle(&mut self) {}
}

/// Cross-thread control of a capture backend (lock-free).
#[derive(Debug, Default)]
pub struct CaptureControl {
    grab: AtomicBool,
    lock_cursor: AtomicBool,
    stop: AtomicBool,
    generation: AtomicU32,
}

impl CaptureControl {
    /// Request exclusive grab (events stop reaching the local OS).
    pub fn set_grab(&self, on: bool) {
        self.grab.store(on, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
    /// Desired grab state.
    pub fn grab(&self) -> bool {
        self.grab.load(Ordering::Acquire)
    }
    /// Request cursor confinement + hiding.
    pub fn set_lock_cursor(&self, on: bool) {
        self.lock_cursor.store(on, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
    /// Desired cursor lock.
    pub fn lock_cursor(&self) -> bool {
        self.lock_cursor.load(Ordering::Acquire)
    }
    /// Ask the backend to return from `run`.
    pub fn stop(&self) {
        self.grab.store(false, Ordering::Release);
        self.lock_cursor.store(false, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
    /// Stop requested?
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    /// Bumped on every change: cheap "anything to apply?" check.
    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }
}

/// Client-side input source.
pub trait InputCapture {
    /// Run on the **current** thread until [`CaptureControl::stop`]. Releases
    /// grab and cursor lock before returning (and in `Drop`).
    fn run(&mut self, handler: &mut dyn CaptureHandler) -> Result<()>;
}

/// Host-side input sink. Methods never fail loudly: injection errors are
/// counted (see [`InputInjector::errors`]) so the hot path stays branch-light.
pub trait InputInjector {
    /// Relative motion.
    fn motion(&mut self, dx: i32, dy: i32);
    /// Absolute position, 0..=65535 on both axes of the primary screen.
    fn abs(&mut self, x: u16, y: u16);
    /// Wheel in 1/120 notch units.
    fn wheel(&mut self, v: i32, h: i32);
    /// Physical key.
    fn key(&mut self, code: KeyCode, down: bool);
    /// Mouse button.
    fn button(&mut self, b: MouseButton, down: bool);
    /// Primary screen size in pixels (best effort).
    fn screen_size(&self) -> (u16, u16);
    /// Failed injections so far.
    fn errors(&self) -> u64;
}

impl<T: InputInjector + ?Sized> InputInjector for Box<T> {
    fn motion(&mut self, dx: i32, dy: i32) {
        (**self).motion(dx, dy);
    }
    fn abs(&mut self, x: u16, y: u16) {
        (**self).abs(x, y);
    }
    fn wheel(&mut self, v: i32, h: i32) {
        (**self).wheel(v, h);
    }
    fn key(&mut self, code: KeyCode, down: bool) {
        (**self).key(code, down);
    }
    fn button(&mut self, b: MouseButton, down: bool) {
        (**self).button(b, down);
    }
    fn screen_size(&self) -> (u16, u16) {
        (**self).screen_size()
    }
    fn errors(&self) -> u64 {
        (**self).errors()
    }
}

/// Options for the native backends.
#[derive(Clone, Debug, Default)]
pub struct BackendOptions {
    /// Explicit device paths (Linux). Empty = auto-detect.
    pub devices: Vec<String>,
    /// Screen size override for absolute mode.
    pub screen: Option<(u16, u16)>,
}

/// Native capture for this OS.
pub fn native_capture(
    ctl: std::sync::Arc<CaptureControl>,
    opts: &BackendOptions,
) -> Result<Box<dyn InputCapture + Send>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::EvdevCapture::open(ctl, &opts.devices)?))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = opts;
        Ok(Box::new(windows::WinCapture::new(ctl)?))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = opts;
        Ok(Box::new(macos::MacCapture::new(ctl)?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = (ctl, opts);
        Err(PlatformError::new(
            ErrorKind::Unsupported,
            "OS no soportado",
            "",
        ))
    }
}

/// Native injector for this OS.
pub fn native_injector(opts: &BackendOptions) -> Result<Box<dyn InputInjector + Send>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::UinputInjector::new(opts.screen)?))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WinInjector::new(opts.screen)?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacInjector::new(opts.screen)?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = opts;
        Err(PlatformError::new(
            ErrorKind::Unsupported,
            "OS no soportado",
            "",
        ))
    }
}

/// Local pointer position and the bounds of the desktop that contains it,
/// in OS screen coordinates (used for outgoing edge switching).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerPos {
    /// Cursor X.
    pub x: f64,
    /// Cursor Y.
    pub y: f64,
    /// Desktop left bound (inclusive).
    pub left: f64,
    /// Desktop top bound (inclusive).
    pub top: f64,
    /// Desktop right bound (exclusive).
    pub right: f64,
    /// Desktop bottom bound (exclusive).
    pub bottom: f64,
}

/// Query the local cursor position.
///
/// * Windows: `GetCursorPos` + virtual-screen metrics.
/// * macOS: `CGEventGetLocation` + union of active display bounds.
/// * Linux: `None`. evdev sees devices, not the compositor's cursor, and
///   X11/Wayland queries would need extra crates (Wayland exposes no global
///   cursor position at all). The client falls back to dead reckoning
///   with `local_screen` (see docs).
pub fn pointer_position() -> Option<PointerPos> {
    #[cfg(target_os = "windows")]
    {
        windows::pointer_position()
    }
    #[cfg(target_os = "macos")]
    {
        macos::pointer_position()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}
