//! Gamepads on Linux.
//!
//! * [`EvdevPads`] reads physical pads from `/dev/input/event*` (the same
//!   permissions as the keyboard/mouse capture) and maps them with the
//!   kernel gamepad convention (`Documentation/input/gamepad.rst`), which
//!   `xpad`, `hid-playstation`, `hid-nintendo` and most drivers follow.
//! * [`UinputPads`] creates one virtual Xbox 360 controller per slot with
//!   uinput, with the same buttons/axes as the `xpad` driver, so SDL, Steam,
//!   Proton/Wine and native games see a regular Xbox pad.

use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use evdev::raw_stream::RawDevice;
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode as Abs, AttributeSet, BusType, EventType, InputId, KeyCode as EvKey,
    UinputAbsSetup,
};
use inputlink_core::gamepad::{invert_axis, scale_axis, scale_trigger};
use inputlink_core::{MAX_PADS, PadButton, PadState};
use tracing::{debug, info, warn};

use super::VIRTUAL_PREFIX;
use crate::gamepad::{PadEvent, PadInjector, PadSource, free_slot};
use crate::{ErrorKind, PlatformError, Result};

const RESCAN_EVERY: Duration = Duration::from_secs(2);
const VENDOR_SONY: u16 = 0x054C;
const VENDOR_NINTENDO: u16 = 0x057E;

/// Range of one absolute axis.
#[derive(Clone, Copy, Debug, Default)]
struct Range {
    min: i32,
    max: i32,
}

impl Range {
    fn of(info: &AbsInfo) -> Self {
        Self {
            min: info.minimum(),
            max: info.maximum(),
        }
    }
}

/// Axis ranges of one device (indexed by our own axis order).
#[derive(Clone, Copy, Debug, Default)]
struct Ranges {
    lx: Range,
    ly: Range,
    rx: Range,
    ry: Range,
    lt: Range,
    rt: Range,
    /// The triggers are analog axes (else `BTN_TL2/TR2` are used).
    analog_triggers: bool,
}

/// evdev → [`PadState`] translation for one device.
struct Mapper {
    ranges: Ranges,
    /// Sony/Nintendo drivers report face buttons by position (north = top);
    /// `xpad` reports Xbox labels (`BTN_X` = left button).
    positional: bool,
    state: PadState,
}

struct PadDev {
    dev: RawDevice,
    path: PathBuf,
    name: String,
    slot: u8,
    map: Mapper,
    sent: PadState,
    grabbed: bool,
    dead: bool,
}

/// Is this evdev node a gamepad (not one of our virtual devices)?
fn is_pad(d: &RawDevice) -> bool {
    if d.name().is_some_and(|n| n.starts_with(VIRTUAL_PREFIX)) {
        return false;
    }
    let keys = d.supported_keys();
    let abs = d.supported_absolute_axes();
    keys.is_some_and(|k| k.contains(EvKey::BTN_SOUTH))
        && abs.is_some_and(|a| a.contains(Abs::ABS_X) && a.contains(Abs::ABS_Y))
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

impl PadDev {
    fn open(path: PathBuf, dev: RawDevice, slot: u8) -> io::Result<Self> {
        set_nonblocking(dev.as_raw_fd())?;
        let mut ranges = Ranges::default();
        let id = dev.input_id();
        let positional = matches!(id.vendor(), VENDOR_SONY | VENDOR_NINTENDO);
        let name = dev.name().unwrap_or("joystick").to_owned();
        let mut values = Vec::new();
        for (axis, info) in dev.get_absinfo()? {
            let r = Range::of(&info);
            match axis {
                Abs::ABS_X => ranges.lx = r,
                Abs::ABS_Y => ranges.ly = r,
                Abs::ABS_RX => ranges.rx = r,
                Abs::ABS_RY => ranges.ry = r,
                Abs::ABS_Z | Abs::ABS_BRAKE => {
                    ranges.lt = r;
                    ranges.analog_triggers = true;
                }
                Abs::ABS_RZ | Abs::ABS_GAS => {
                    ranges.rt = r;
                    ranges.analog_triggers = true;
                }
                _ => {}
            }
            values.push((axis.0, info.value()));
        }
        let mut map = Mapper {
            ranges,
            positional,
            state: PadState::NEUTRAL,
        };
        for (axis, v) in values {
            map.on_abs(axis, v);
        }
        if let Ok(keys) = dev.get_key_state() {
            for k in keys.iter() {
                map.on_key(k.0, true);
            }
        }
        Ok(Self {
            dev,
            path,
            name,
            slot,
            map,
            sent: PadState::NEUTRAL,
            grabbed: false,
            dead: false,
        })
    }

    /// Read pending events. Returns `false` if the device is gone.
    fn pump(&mut self, out: &mut dyn FnMut(PadEvent)) -> bool {
        let Self {
            dev,
            name,
            slot,
            map,
            sent,
            ..
        } = self;
        loop {
            let events = match dev.fetch_events() {
                Ok(evs) => evs,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    warn!(device = %name, "joystick desconectado: {e}");
                    return false;
                }
            };
            for e in events {
                let (code, value) = (e.code(), e.value());
                match e.event_type() {
                    EventType::KEY if value != 2 => map.on_key(code, value != 0),
                    EventType::ABSOLUTE => map.on_abs(code, value),
                    EventType::SYNCHRONIZATION if code == 0 && map.state != *sent => {
                        *sent = map.state;
                        out(PadEvent::State(*slot, map.state));
                    }
                    _ => {}
                }
            }
        }
    }
}

impl Mapper {
    fn button(&self, code: u16) -> Option<PadButton> {
        Some(match EvKey(code) {
            EvKey::BTN_SOUTH => PadButton::A,
            EvKey::BTN_EAST => PadButton::B,
            // BTN_NORTH == BTN_X, BTN_WEST == BTN_Y (same codes).
            EvKey::BTN_NORTH if self.positional => PadButton::Y,
            EvKey::BTN_WEST if self.positional => PadButton::X,
            EvKey::BTN_NORTH => PadButton::X,
            EvKey::BTN_WEST => PadButton::Y,
            EvKey::BTN_TL => PadButton::LeftShoulder,
            EvKey::BTN_TR => PadButton::RightShoulder,
            EvKey::BTN_SELECT => PadButton::Back,
            EvKey::BTN_START => PadButton::Start,
            EvKey::BTN_MODE => PadButton::Guide,
            EvKey::BTN_THUMBL => PadButton::LeftThumb,
            EvKey::BTN_THUMBR => PadButton::RightThumb,
            EvKey::BTN_DPAD_UP => PadButton::Up,
            EvKey::BTN_DPAD_DOWN => PadButton::Down,
            EvKey::BTN_DPAD_LEFT => PadButton::Left,
            EvKey::BTN_DPAD_RIGHT => PadButton::Right,
            _ => return None,
        })
    }

    fn on_key(&mut self, code: u16, down: bool) {
        if let Some(b) = self.button(code) {
            self.state.set(b, down);
            return;
        }
        if self.ranges.analog_triggers {
            return;
        }
        let v = if down { 255 } else { 0 };
        match EvKey(code) {
            EvKey::BTN_TL2 => self.state.lt = v,
            EvKey::BTN_TR2 => self.state.rt = v,
            _ => {}
        }
    }

    fn on_abs(&mut self, code: u16, v: i32) {
        let r = &self.ranges;
        let s = &mut self.state;
        match Abs(code) {
            Abs::ABS_X => s.lx = scale_axis(v, r.lx.min, r.lx.max),
            Abs::ABS_Y => s.ly = invert_axis(scale_axis(v, r.ly.min, r.ly.max)),
            Abs::ABS_RX => s.rx = scale_axis(v, r.rx.min, r.rx.max),
            Abs::ABS_RY => s.ry = invert_axis(scale_axis(v, r.ry.min, r.ry.max)),
            Abs::ABS_Z | Abs::ABS_BRAKE => s.lt = scale_trigger(v, r.lt.min, r.lt.max),
            Abs::ABS_RZ | Abs::ABS_GAS => s.rt = scale_trigger(v, r.rt.min, r.rt.max),
            Abs::ABS_HAT0X => {
                s.set(PadButton::Left, v < 0);
                s.set(PadButton::Right, v > 0);
            }
            Abs::ABS_HAT0Y => {
                s.set(PadButton::Up, v < 0);
                s.set(PadButton::Down, v > 0);
            }
            _ => {}
        }
    }
}

/// Physical gamepads through evdev.
pub struct EvdevPads {
    devs: Vec<PadDev>,
    pollfds: Vec<libc::pollfd>,
    last_scan: Option<Instant>,
    exclusive: bool,
    /// Nodes that are not pads (or not readable): skip until they change.
    ignored: Vec<PathBuf>,
}

impl Default for EvdevPads {
    fn default() -> Self {
        Self::new()
    }
}

impl EvdevPads {
    /// Start empty; pads are found on the first `poll` and every 2 s.
    pub fn new() -> Self {
        Self {
            devs: Vec::new(),
            pollfds: Vec::new(),
            last_scan: None,
            exclusive: false,
            ignored: Vec::new(),
        }
    }

    fn scan(&mut self, out: &mut dyn FnMut(PadEvent)) {
        let Ok(rd) = std::fs::read_dir("/dev/input") else {
            return;
        };
        let mut seen = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            let is_event = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("event"));
            if !is_event {
                continue;
            }
            seen.push(p.clone());
            if self.devs.iter().any(|d| d.path == p) || self.ignored.contains(&p) {
                continue;
            }
            let dev = match RawDevice::open(&p) {
                Ok(d) if is_pad(&d) => d,
                Ok(_) => {
                    self.ignored.push(p);
                    continue;
                }
                Err(e) => {
                    debug!(path = %p.display(), "joystick: ignorado: {e}");
                    continue;
                }
            };
            let mut used = [false; MAX_PADS];
            for d in &self.devs {
                if let Some(u) = used.get_mut(usize::from(d.slot)) {
                    *u = true;
                }
            }
            let Some(slot) = free_slot(&used) else {
                warn!("más de {MAX_PADS} joysticks: se ignora {}", p.display());
                self.ignored.push(p);
                continue;
            };
            match PadDev::open(p, dev, slot) {
                Ok(mut d) => {
                    info!(device = %d.name, path = %d.path.display(), slot, "joystick detectado");
                    if self.exclusive {
                        d.grabbed = d.dev.grab().is_ok();
                    }
                    out(PadEvent::Connected(slot));
                    d.sent = d.map.state;
                    out(PadEvent::State(slot, d.map.state));
                    self.devs.push(d);
                }
                Err(e) => warn!("no se pudo abrir el joystick: {e}"),
            }
        }
        // Forget ignored nodes that disappeared (the number may be reused).
        self.ignored.retain(|p| seen.contains(p));
        self.rebuild_pollfds();
    }

    fn rebuild_pollfds(&mut self) {
        self.pollfds.clear();
        self.pollfds.extend(self.devs.iter().map(|d| libc::pollfd {
            fd: d.dev.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }));
    }
}

impl PadSource for EvdevPads {
    fn poll(&mut self, timeout: Duration, out: &mut dyn FnMut(PadEvent)) {
        if self.last_scan.is_none_or(|t| t.elapsed() >= RESCAN_EVERY) {
            self.last_scan = Some(Instant::now());
            self.scan(out);
        }
        if self.pollfds.is_empty() {
            std::thread::sleep(timeout);
            return;
        }
        let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        let nfds = self.pollfds.len() as libc::nfds_t;
        // SAFETY: `pollfds` is a live Vec of initialized pollfd structs and
        // `nfds` is its exact length; poll only writes `revents`.
        let rc = unsafe { libc::poll(self.pollfds.as_mut_ptr(), nfds, ms) };
        if rc <= 0 {
            return;
        }
        let mut dead = false;
        for (p, d) in self.pollfds.iter().zip(self.devs.iter_mut()) {
            if p.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) == 0 {
                continue;
            }
            if !d.pump(out) {
                d.dead = true;
                dead = true;
            }
        }
        if dead {
            for d in self.devs.iter().filter(|d| d.dead) {
                out(PadEvent::Disconnected(d.slot));
            }
            self.devs.retain(|d| !d.dead);
            self.rebuild_pollfds();
        }
    }

    fn names(&self) -> Vec<(u8, String)> {
        self.devs.iter().map(|d| (d.slot, d.name.clone())).collect()
    }

    fn set_exclusive(&mut self, on: bool) {
        self.exclusive = on;
        for d in &mut self.devs {
            if d.grabbed == on {
                continue;
            }
            let r = if on { d.dev.grab() } else { d.dev.ungrab() };
            match r {
                Ok(()) => d.grabbed = on,
                Err(e) => warn!(device = %d.name, "EVIOCGRAB({on}) del joystick falló: {e}"),
            }
        }
    }
}

impl Drop for EvdevPads {
    fn drop(&mut self) {
        self.set_exclusive(false);
    }
}

// ------------------------------------------------------------- injection ---

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
/// Microsoft Xbox 360 controller ids (what games look for).
const XBOX_VENDOR: u16 = 0x045E;
const XBOX_PRODUCT: u16 = 0x028E;

/// `(PadButton, evdev key)` as the `xpad` driver reports them. The D-pad
/// goes as `ABS_HAT0X/Y`, like `xpad` does for Xbox 360 pads.
const BUTTONS: [(PadButton, EvKey); 11] = [
    (PadButton::A, EvKey::BTN_SOUTH),
    (PadButton::B, EvKey::BTN_EAST),
    (PadButton::X, EvKey::BTN_NORTH), // = BTN_X
    (PadButton::Y, EvKey::BTN_WEST),  // = BTN_Y
    (PadButton::LeftShoulder, EvKey::BTN_TL),
    (PadButton::RightShoulder, EvKey::BTN_TR),
    (PadButton::Back, EvKey::BTN_SELECT),
    (PadButton::Start, EvKey::BTN_START),
    (PadButton::Guide, EvKey::BTN_MODE),
    (PadButton::LeftThumb, EvKey::BTN_THUMBL),
    (PadButton::RightThumb, EvKey::BTN_THUMBR),
];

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

fn build_pad(slot: u8) -> io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<EvKey>::new();
    for (_, k) in BUTTONS {
        keys.insert(k);
    }
    let stick = AbsInfo::new(0, -32768, 32767, 16, 128, 0);
    let trigger = AbsInfo::new(0, 0, 255, 0, 0, 0);
    let hat = AbsInfo::new(0, -1, 1, 0, 0, 0);
    let name = format!("{VIRTUAL_PREFIX} virtual gamepad {}", slot + 1);
    VirtualDevice::builder()?
        .name(&name)
        .input_id(InputId::new(
            BusType::BUS_USB,
            XBOX_VENDOR,
            XBOX_PRODUCT,
            0x0114,
        ))
        .with_keys(&keys)?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_X, stick))?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_Y, stick))?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_RX, stick))?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_RY, stick))?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_Z, trigger))?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_RZ, trigger))?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_HAT0X, hat))?
        .with_absolute_axis(&UinputAbsSetup::new(Abs::ABS_HAT0Y, hat))?
        .build()
}

/// Virtual Xbox 360 pads through uinput.
pub struct UinputPads {
    pads: [Option<VirtualDevice>; MAX_PADS],
    /// Slots whose creation failed (do not retry on every packet).
    failed: [bool; MAX_PADS],
    errors: u64,
}

impl UinputPads {
    /// Check that `/dev/uinput` can be opened; pads are created on first use.
    pub fn new() -> Result<Self> {
        std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| {
                PlatformError::new(
                    ErrorKind::Permission,
                    format!("no se pudo abrir /dev/uinput para el joystick virtual: {e}"),
                    super::PERM_HINT_UINPUT,
                )
            })?;
        Ok(Self {
            pads: [const { None }; MAX_PADS],
            failed: [false; MAX_PADS],
            errors: 0,
        })
    }
}

impl PadInjector for UinputPads {
    fn update(&mut self, slot: u8, s: &PadState) {
        let i = usize::from(slot);
        let (Some(pad), Some(failed)) = (self.pads.get_mut(i), self.failed.get_mut(i)) else {
            return;
        };
        if pad.is_none() && !*failed {
            match build_pad(slot) {
                Ok(d) => {
                    info!(slot, "joystick virtual creado (Xbox 360)");
                    *pad = Some(d);
                }
                Err(e) => {
                    warn!(slot, "no se pudo crear el joystick virtual: {e}");
                    *failed = true;
                }
            }
        }
        let Some(dev) = pad.as_ref() else {
            self.errors += 1;
            return;
        };
        let hat_x = i32::from(s.is_down(PadButton::Right)) - i32::from(s.is_down(PadButton::Left));
        let hat_y = i32::from(s.is_down(PadButton::Down)) - i32::from(s.is_down(PadButton::Up));
        // The kernel drops values that did not change, so the full state
        // costs nothing extra downstream.
        let mut events = [ev(EV_SYN, 0, 0); BUTTONS.len() + 8 + 1];
        for (slot, (b, k)) in events.iter_mut().zip(BUTTONS) {
            *slot = ev(EV_KEY, k.0, i32::from(s.is_down(b)));
        }
        let axes = [
            (Abs::ABS_X, i32::from(s.lx)),
            (Abs::ABS_Y, i32::from(invert_axis(s.ly))),
            (Abs::ABS_RX, i32::from(s.rx)),
            (Abs::ABS_RY, i32::from(invert_axis(s.ry))),
            (Abs::ABS_Z, i32::from(s.lt)),
            (Abs::ABS_RZ, i32::from(s.rt)),
            (Abs::ABS_HAT0X, hat_x),
            (Abs::ABS_HAT0Y, hat_y),
        ];
        for (slot, (a, v)) in events.iter_mut().skip(BUTTONS.len()).zip(axes) {
            *slot = ev(EV_ABS, a.0, v);
        }
        let bytes = core::mem::size_of_val(&events);
        // SAFETY: `events` is a fully initialized stack array of plain C
        // structs; we pass its exact byte length and the fd is owned by
        // `dev` (alive for the whole call).
        let n = unsafe { libc::write(dev.as_raw_fd(), events.as_ptr().cast(), bytes) };
        if n != bytes as isize {
            self.errors += 1;
        }
    }

    fn remove(&mut self, slot: u8) {
        if let Some(p) = self.pads.get_mut(usize::from(slot))
            && p.take().is_some()
        {
            info!(slot, "joystick virtual quitado");
        }
        if let Some(f) = self.failed.get_mut(usize::from(slot)) {
            *f = false;
        }
    }

    fn errors(&self) -> u64 {
        self.errors
    }
}
