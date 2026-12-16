//! evdev capture. One thread `poll(2)`s every keyboard/mouse fd; events are
//! translated to [`InputEvent`] and handed to the handler synchronously.
//!
//! * Relative motion is accumulated until `SYN_REPORT`, so one hardware report
//!   = one `MouseMove` (raw counts, no acceleration: evdev is pre-libinput).
//! * High-resolution wheel (`REL_*_HI_RES`, 1/120 notch) is preferred; legacy
//!   `REL_WHEEL` is used ×120 only on devices without hi-res support.
//! * Grab = `EVIOCGRAB` on every device: nothing reaches X11/Wayland. The
//!   kernel drops the grab automatically when the fd is closed (crash-safe).
//! * Keys reported down are tracked per device. If the kernel buffer overflows
//!   (`SYN_DROPPED`) the state is re-read from the device, and if a device
//!   disappears its held keys are released: a lost key-up must never leave a
//!   modifier "held" in the hotkey matcher (ctrl+alt stuck turns a plain
//!   space into the switch chord).

use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evdev::raw_stream::RawDevice;
use evdev::{EventType, KeyCode as EvKey, RelativeAxisCode as Rel};
use inputlink_core::{InputEvent, MouseButton, keymap};
use tracing::{debug, info, warn};

use super::{PERM_HINT_INPUT, VIRTUAL_PREFIX};
use crate::{CaptureControl, CaptureHandler, ErrorKind, InputCapture, PlatformError, Result};

const RESCAN_EVERY: Duration = Duration::from_secs(2);
const POLL_MS: i32 = 100;

/// Per-device accumulator (separate from the device so the event iterator
/// can borrow the device while we mutate this).
#[derive(Default)]
struct Acc {
    hires_v: bool,
    hires_h: bool,
    dx: i32,
    dy: i32,
    wv: i32,
    wh: i32,
    /// evdev key codes we reported as down (bit per code, up to `KEY_MAX`).
    down: KeyBits,
    /// Between `SYN_DROPPED` and the next `SYN_REPORT`: discard events.
    dropping: bool,
    /// Re-read the key state from the device once the iterator is done.
    resync: bool,
}

const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;

/// Bitset over evdev key codes (`KEY_MAX` = 0x2ff).
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct KeyBits([u64; 12]);

impl KeyBits {
    fn set(&mut self, code: u16, on: bool) {
        let i = usize::from(code);
        if let Some(w) = self.0.get_mut(i / 64) {
            if on {
                *w |= 1 << (i % 64);
            } else {
                *w &= !(1 << (i % 64));
            }
        }
    }

    fn iter(self) -> impl Iterator<Item = u16> {
        (0..self.0.len() * 64).filter_map(move |i| {
            let on = self.0.get(i / 64).is_some_and(|w| w & (1 << (i % 64)) != 0);
            if on { u16::try_from(i).ok() } else { None }
        })
    }
}

struct Dev {
    dev: RawDevice,
    path: PathBuf,
    name: String,
    grabbed: bool,
    dead: bool,
    acc: Acc,
}

/// Linux evdev capture backend.
pub struct EvdevCapture {
    ctl: Arc<CaptureControl>,
    devs: Vec<Dev>,
    explicit: Vec<PathBuf>,
    pollfds: Vec<libc::pollfd>,
    applied_gen: u32,
    last_scan: Instant,
}

fn is_relevant(d: &RawDevice) -> bool {
    if d.name().is_some_and(|n| n.starts_with(VIRTUAL_PREFIX)) {
        return false;
    }
    let keys = d.supported_keys();
    let keyboard = keys.is_some_and(|k| k.contains(EvKey::KEY_A) && k.contains(EvKey::KEY_SPACE));
    let mouse = d
        .supported_relative_axes()
        .is_some_and(|r| r.contains(Rel::REL_X) && r.contains(Rel::REL_Y))
        && keys.is_some_and(|k| k.contains(EvKey::BTN_LEFT));
    keyboard || mouse
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: fcntl on an fd we own (borrowed from a live RawDevice); F_GETFL
    // and F_SETFL only read/modify file status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: see above.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_dev(path: PathBuf, dev: RawDevice) -> io::Result<Dev> {
    set_nonblocking(dev.as_raw_fd())?;
    let rel = dev.supported_relative_axes();
    let hires_v = rel.is_some_and(|r| r.contains(Rel::REL_WHEEL_HI_RES));
    let hires_h = rel.is_some_and(|r| r.contains(Rel::REL_HWHEEL_HI_RES));
    let name = dev.name().unwrap_or("?").to_owned();
    Ok(Dev {
        dev,
        path,
        name,
        grabbed: false,
        dead: false,
        acc: Acc {
            hires_v,
            hires_h,
            ..Acc::default()
        },
    })
}

impl EvdevCapture {
    /// Open the given devices, or auto-detect keyboards and mice.
    pub fn open(ctl: Arc<CaptureControl>, explicit: &[String]) -> Result<Self> {
        let mut c = Self {
            ctl,
            devs: Vec::new(),
            explicit: explicit.iter().map(PathBuf::from).collect(),
            pollfds: Vec::new(),
            applied_gen: u32::MAX,
            last_scan: Instant::now(),
        };
        let denied = c.scan();
        if c.devs.is_empty() {
            return Err(if denied > 0 {
                PlatformError::new(
                    ErrorKind::Permission,
                    format!("sin permiso para leer {denied} dispositivo(s) en /dev/input"),
                    PERM_HINT_INPUT,
                )
            } else {
                PlatformError::new(
                    ErrorKind::NoDevice,
                    "no se encontró ningún teclado ni mouse en /dev/input",
                    PERM_HINT_INPUT,
                )
            });
        }
        Ok(c)
    }

    /// Names of the devices being captured.
    pub fn device_names(&self) -> Vec<String> {
        self.devs
            .iter()
            .map(|d| format!("{} ({})", d.name, d.path.display()))
            .collect()
    }

    /// (Re)scan for devices. Returns the number of permission-denied nodes.
    fn scan(&mut self) -> usize {
        let mut denied = 0;
        let candidates: Vec<(PathBuf, io::Result<RawDevice>)> = if self.explicit.is_empty() {
            let mut v = Vec::new();
            if let Ok(rd) = std::fs::read_dir("/dev/input") {
                for e in rd.flatten() {
                    let p = e.path();
                    let is_event = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("event"));
                    if is_event && !self.devs.iter().any(|d| d.path == p) {
                        let r = RawDevice::open(&p);
                        v.push((p, r));
                    }
                }
            }
            v
        } else {
            self.explicit
                .iter()
                .filter(|p| !self.devs.iter().any(|d| &d.path == *p))
                .map(|p| (p.clone(), RawDevice::open(p)))
                .collect()
        };
        for (path, r) in candidates {
            match r {
                Ok(dev) if self.explicit.is_empty() && !is_relevant(&dev) => {}
                Ok(dev) => match open_dev(path, dev) {
                    Ok(d) => {
                        info!(device = %d.name, path = %d.path.display(), "capturando");
                        self.devs.push(d);
                    }
                    Err(e) => warn!("no se pudo configurar el dispositivo: {e}"),
                },
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => denied += 1,
                Err(e) => debug!(path = %path.display(), "ignorado: {e}"),
            }
        }
        self.applied_gen = u32::MAX; // re-apply grab state to new devices
        self.rebuild_pollfds();
        denied
    }

    fn rebuild_pollfds(&mut self) {
        self.pollfds.clear();
        self.pollfds.extend(self.devs.iter().map(|d| libc::pollfd {
            fd: d.dev.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }));
    }

    fn apply_grab(&mut self) {
        let gen_now = self.ctl.generation();
        if gen_now == self.applied_gen {
            return;
        }
        self.applied_gen = gen_now;
        let want = self.ctl.grab();
        for d in &mut self.devs {
            if d.grabbed == want {
                continue;
            }
            let r = if want { d.dev.grab() } else { d.dev.ungrab() };
            match r {
                Ok(()) => d.grabbed = want,
                Err(e) => warn!(device = %d.name, "EVIOCGRAB({want}) falló: {e}"),
            }
            // Drop partial motion so it doesn't leak across the boundary.
            d.acc.dx = 0;
            d.acc.dy = 0;
            d.acc.wv = 0;
            d.acc.wh = 0;
        }
    }

    fn release(&mut self) {
        for d in &mut self.devs {
            if d.grabbed {
                let _ = d.dev.ungrab();
                d.grabbed = false;
            }
        }
    }
}

#[inline]
fn button_from_evdev(code: u16) -> Option<MouseButton> {
    Some(match EvKey(code) {
        EvKey::BTN_LEFT => MouseButton::Left,
        EvKey::BTN_RIGHT => MouseButton::Right,
        EvKey::BTN_MIDDLE => MouseButton::Middle,
        EvKey::BTN_SIDE | EvKey::BTN_BACK => MouseButton::Back,
        EvKey::BTN_EXTRA | EvKey::BTN_FORWARD => MouseButton::Forward,
        EvKey::BTN_TASK => MouseButton::Extra6,
        _ => return None,
    })
}

/// Translate one device's pending events. Returns `false` if the device died.
fn pump(d: &mut Dev, handler: &mut dyn CaptureHandler) -> bool {
    let Dev { dev, name, acc, .. } = d;
    let d = acc;
    loop {
        let events = match dev.fetch_events() {
            Ok(ev) => ev,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                warn!(device = %name, "dispositivo perdido: {e}");
                // Its key-ups will never come: release what it held.
                release_held(d, handler, |_| false);
                return false;
            }
        };
        for ev in events {
            let (ty, code, value) = (ev.event_type(), ev.code(), ev.value());
            if ty == EventType::SYNCHRONIZATION && code == SYN_DROPPED {
                warn!(device = %name, "eventos perdidos (SYN_DROPPED): resincronizando teclas");
                d.dropping = true;
                d.dx = 0;
                d.dy = 0;
                d.wv = 0;
                d.wh = 0;
                continue;
            }
            if d.dropping {
                // Kernel docs: drop everything up to and including the next
                // SYN_REPORT, then query the device state.
                if ty == EventType::SYNCHRONIZATION && code == SYN_REPORT {
                    d.dropping = false;
                    d.resync = true;
                }
                continue;
            }
            match ty {
                EventType::RELATIVE => match Rel(code) {
                    Rel::REL_X => d.dx = d.dx.wrapping_add(value),
                    Rel::REL_Y => d.dy = d.dy.wrapping_add(value),
                    Rel::REL_WHEEL_HI_RES => d.wv = d.wv.wrapping_add(value),
                    Rel::REL_HWHEEL_HI_RES => d.wh = d.wh.wrapping_add(value),
                    Rel::REL_WHEEL if !d.hires_v => d.wv = d.wv.wrapping_add(value * 120),
                    Rel::REL_HWHEEL if !d.hires_h => d.wh = d.wh.wrapping_add(value * 120),
                    _ => {}
                },
                EventType::KEY => {
                    // value: 0 up, 1 down, 2 autorepeat (host OS repeats itself).
                    if value == 2 {
                        continue;
                    }
                    flush_motion(d, handler);
                    let down = value != 0;
                    d.down.set(code, down);
                    emit_key(handler, code, down);
                }
                EventType::SYNCHRONIZATION if code == SYN_REPORT => flush_motion(d, handler),
                _ => {}
            }
        }
        if d.resync {
            d.resync = false;
            match dev.get_key_state() {
                Ok(now) => release_held(d, handler, |c| now.contains(EvKey(c))),
                Err(e) => {
                    warn!(device = %name, "no se pudo leer el estado de teclas: {e}");
                    release_held(d, handler, |_| false);
                }
            }
        }
    }
}

#[inline]
fn emit_key(handler: &mut dyn CaptureHandler, code: u16, down: bool) {
    if let Some(button) = button_from_evdev(code) {
        handler.on_event(InputEvent::Button { button, down });
    } else if let Some(code) = keymap::from_evdev(code) {
        handler.on_event(InputEvent::Key { code, down });
    }
}

/// Emit a key-up for every key we reported down that `still_down` denies.
fn release_held(d: &mut Acc, handler: &mut dyn CaptureHandler, still_down: impl Fn(u16) -> bool) {
    for code in d.down.iter() {
        if !still_down(code) {
            d.down.set(code, false);
            emit_key(handler, code, false);
        }
    }
}

#[inline]
fn flush_motion(d: &mut Acc, handler: &mut dyn CaptureHandler) {
    if d.dx != 0 || d.dy != 0 {
        handler.on_event(InputEvent::MouseMove { dx: d.dx, dy: d.dy });
        d.dx = 0;
        d.dy = 0;
    }
    if d.wv != 0 || d.wh != 0 {
        handler.on_event(InputEvent::Wheel { v: d.wv, h: d.wh });
        d.wv = 0;
        d.wh = 0;
    }
}

impl InputCapture for EvdevCapture {
    fn run(&mut self, handler: &mut dyn CaptureHandler) -> Result<()> {
        while !self.ctl.stopped() {
            self.apply_grab();
            let nfds = self.pollfds.len() as libc::nfds_t;
            // SAFETY: `pollfds` is a live Vec of initialized pollfd structs and
            // `nfds` is its exact length; poll only writes `revents`.
            let rc = unsafe { libc::poll(self.pollfds.as_mut_ptr(), nfds, POLL_MS) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                self.release();
                return Err(PlatformError::new(ErrorKind::Os, format!("poll: {e}"), ""));
            }
            if rc == 0 {
                handler.on_idle();
                if self.last_scan.elapsed() >= RESCAN_EVERY {
                    self.last_scan = Instant::now();
                    self.scan();
                }
                continue;
            }
            let mut dead = false;
            for i in 0..self.pollfds.len() {
                let ready = self.pollfds.get(i).is_some_and(|p| {
                    p.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0
                });
                if !ready {
                    continue;
                }
                let alive = match self.devs.get_mut(i) {
                    Some(d) => pump(d, handler),
                    None => true,
                };
                if !alive {
                    if let Some(d) = self.devs.get_mut(i) {
                        d.dead = true;
                    }
                    dead = true;
                }
                // Grab changes requested by the handler apply immediately.
                self.apply_grab();
            }
            if dead {
                self.devs.retain(|d| !d.dead);
                self.rebuild_pollfds();
            }
        }
        self.release();
        Ok(())
    }
}

impl Drop for EvdevCapture {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::Verdict;

    #[derive(Default)]
    struct Rec(Vec<InputEvent>);
    impl CaptureHandler for Rec {
        fn on_event(&mut self, ev: InputEvent) -> Verdict {
            self.0.push(ev);
            Verdict::Pass
        }
    }

    fn key(code: u16, down: bool) -> InputEvent {
        InputEvent::Key {
            code: keymap::from_evdev(code).unwrap(),
            down,
        }
    }

    #[test]
    fn keybits_set_iter() {
        let mut b = KeyBits::default();
        for c in [0, 29, 56, 0x110, 0x2ff] {
            b.set(c, true);
        }
        b.set(0, false);
        b.set(0x300, true); // past KEY_MAX: ignored
        assert_eq!(b.iter().collect::<Vec<_>>(), vec![29, 56, 0x110, 0x2ff]);
    }

    #[test]
    fn lost_key_ups_are_released() {
        // ctrl (29) + alt (56) + left button held; after a SYN_DROPPED the
        // device says only alt is still down.
        let mut acc = Acc::default();
        for c in [29, 56, EvKey::BTN_LEFT.code()] {
            acc.down.set(c, true);
        }
        let mut rec = Rec::default();
        release_held(&mut acc, &mut rec, |c| c == 56);
        assert_eq!(
            rec.0,
            vec![
                key(29, false),
                InputEvent::Button {
                    button: MouseButton::Left,
                    down: false
                },
            ]
        );
        // Device gone: release the rest.
        rec.0.clear();
        release_held(&mut acc, &mut rec, |_| false);
        assert_eq!(rec.0, vec![key(56, false)]);
        assert_eq!(acc.down, KeyBits::default());
    }
}
