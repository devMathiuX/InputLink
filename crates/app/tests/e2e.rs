//! Full stack without OS input APIs: Pipeline (capture thread logic) →
//! ClientLink (UDP) → run_host → HostSide → RecordingInjector.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use inputlink::client::Pipeline;
use inputlink::config::{ClientCfg, Edge, ModeCfg};
use inputlink::host::HostSide;
use inputlink_core::{InputEvent, KeyCode, MouseButton, keymap};
use inputlink_net::link::HostStatus;
use inputlink_net::{
    ClientLink, ClientOptions, HostOptions, NullAcceptor, NullConnector, run_host,
};
use inputlink_platform::synthetic::{Injected, RecordingInjector};
use inputlink_platform::{CaptureControl, CaptureHandler, PointerPos, Verdict};
use std::sync::Mutex;

fn k(n: &str) -> KeyCode {
    keymap::from_name(n).unwrap()
}
fn key(n: &str, down: bool) -> InputEvent {
    InputEvent::Key { code: k(n), down }
}
fn chord(p: &mut Pipeline, keys: &[&str]) {
    for n in keys {
        p.on_event(key(n, true));
    }
    for n in keys.iter().rev() {
        p.on_event(key(n, false));
    }
}

fn wait_for(mut f: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

struct Rig {
    rec: RecordingInjector,
    addr: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    host: Option<std::thread::JoinHandle<()>>,
    link: Option<ClientLink>,
    ctl: Arc<CaptureControl>,
    pipe: Pipeline,
}

fn spawn_host(
    sock: UdpSocket,
    stop: &Arc<AtomicBool>,
    rec: &RecordingInjector,
) -> std::thread::JoinHandle<()> {
    let stop = Arc::clone(stop);
    let rec = rec.clone();
    std::thread::spawn(move || {
        let mut side = HostSide::new(rec);
        let st = HostStatus::default();
        run_host(
            &sock,
            &mut NullAcceptor,
            HostOptions::default(),
            &mut side,
            &stop,
            &st,
        )
        .unwrap();
    })
}

fn rig(cfg: ClientCfg) -> Rig {
    let rec = RecordingInjector::default();
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let host = spawn_host(sock, &stop, &rec);
    let link = ClientLink::start(
        UdpSocket::bind("127.0.0.1:0").unwrap(),
        vec![addr],
        NullConnector,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    let st = Arc::clone(link.status());
    assert!(wait_for(|| st.is_up()));
    let ctl = Arc::new(CaptureControl::default());
    let pipe = Pipeline::new(&cfg, Arc::clone(&ctl), link.sender(), st).unwrap();
    Rig {
        rec,
        addr,
        stop,
        host: Some(host),
        link: Some(link),
        ctl,
        pipe,
    }
}

impl Rig {
    fn stop_host(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.host.take() {
            h.join().unwrap();
        }
    }

    /// Bring the host back on the same address (e.g. after a network drop).
    fn restart_host(&mut self) {
        self.stop_host();
        self.stop = Arc::new(AtomicBool::new(false));
        let sock = UdpSocket::bind(self.addr).unwrap();
        self.host = Some(spawn_host(sock, &self.stop, &self.rec));
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop_host();
        if let Some(l) = self.link.take() {
            l.shutdown();
        }
    }
}

fn events(rec: &RecordingInjector) -> Vec<InputEvent> {
    rec.take()
        .into_iter()
        .filter_map(|i| match i {
            Injected::Event(e) => Some(e),
            Injected::Abs(..) => None,
        })
        .collect()
}

#[test]
fn toggle_type_move_and_return() {
    let mut r = rig(ClientCfg::default());
    let p = &mut r.pipe;
    // Local: nothing is forwarded, events pass.
    assert_eq!(p.on_event(key("a", true)), Verdict::Pass);
    assert_eq!(p.on_event(key("a", false)), Verdict::Pass);

    // ctrl+alt+space → remote once all keys are released.
    p.on_event(key("lctrl", true));
    p.on_event(key("lalt", true));
    assert_eq!(p.on_event(key("space", true)), Verdict::Block);
    assert!(p.state().pending_remote, "waits for release");
    assert!(!r.ctl.grab());
    p.on_event(key("space", false));
    p.on_event(key("lalt", false));
    p.on_event(key("lctrl", false));
    assert!(p.state().remote);
    assert!(r.ctl.grab(), "grab after release");

    assert_eq!(p.on_event(key("w", true)), Verdict::Block);
    p.on_event(InputEvent::MouseMove { dx: 10, dy: -3 });
    p.on_event(InputEvent::Button {
        button: MouseButton::Back,
        down: true,
    });
    p.on_event(InputEvent::Wheel { v: 120, h: 0 });

    let want = vec![
        InputEvent::Key {
            code: k("w"),
            down: true,
        },
        InputEvent::MouseMove { dx: 10, dy: -3 },
        InputEvent::Button {
            button: MouseButton::Back,
            down: true,
        },
        InputEvent::Wheel { v: 120, h: 0 },
    ];
    let rec = r.rec.clone();
    let mut got = Vec::new();
    assert!(wait_for(|| {
        got.extend(events(&rec));
        got.len() >= want.len()
    }));
    assert_eq!(got, want);

    // Toggle back while W and Back are held: host must release them.
    let p = &mut r.pipe;
    chord(p, &["lctrl", "lalt", "space"]);
    assert!(!p.state().remote);
    assert!(!r.ctl.grab());
    let mut got = Vec::new();
    assert!(wait_for(|| {
        got.extend(events(&rec));
        got.contains(&InputEvent::Key {
            code: k("w"),
            down: false,
        }) && got.contains(&InputEvent::Button {
            button: MouseButton::Back,
            down: false,
        })
    }));
    // The chord's modifiers went to the host while remote; they are released
    // too; the trigger (space) never reached it.
    assert!(
        !got.iter()
            .any(|e| matches!(e, InputEvent::Key { code, .. } if *code == k("space")))
    );
}

#[test]
fn sensitivity_scales_with_subpixel_carry() {
    let cfg = ClientCfg {
        sensitivity: 0.5,
        ..ClientCfg::default()
    };
    let mut r = rig(cfg);
    let p = &mut r.pipe;
    chord(p, &["lctrl", "lalt", "space"]);
    assert!(p.state().remote);
    for _ in 0..11 {
        p.on_event(InputEvent::MouseMove { dx: 1, dy: 0 });
    }
    chord(p, &["lctrl", "lalt", "equal"]); // 0.6
    assert!((p.sensitivity() - 0.6).abs() < 1e-9);
    let rec = r.rec.clone();
    let mut total = 0;
    assert!(wait_for(|| {
        for e in events(&rec) {
            if let InputEvent::MouseMove { dx, .. } = e {
                total += dx;
            }
        }
        total == 5
    }));
}

#[test]
fn panic_always_releases() {
    let mut r = rig(ClientCfg::default());
    let p = &mut r.pipe;
    chord(p, &["lctrl", "lalt", "space"]);
    assert!(r.ctl.grab());
    p.on_event(key("a", true));
    p.on_event(key("lctrl", true));
    p.on_event(key("lalt", true));
    p.on_event(key("lshift", true));
    assert_eq!(p.on_event(key("escape", true)), Verdict::Block);
    assert!(!p.state().remote);
    assert!(!r.ctl.grab());
    assert!(!r.ctl.lock_cursor());
    let rec = r.rec.clone();
    let mut got = Vec::new();
    assert!(wait_for(|| {
        got.extend(events(&rec));
        got.contains(&InputEvent::Key {
            code: k("a"),
            down: false,
        })
    }));
}

#[test]
fn link_loss_returns_control_locally() {
    let mut r = rig(ClientCfg::default());
    chord(&mut r.pipe, &["lctrl", "lalt", "space"]);
    assert!(r.pipe.state().remote);
    r.stop_host();
    let t0 = Instant::now();
    while r.pipe.state().remote && t0.elapsed() < Duration::from_secs(5) {
        r.pipe.on_idle();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!r.pipe.state().remote, "must go local after link loss");
    assert!(!r.ctl.grab());
    assert!(t0.elapsed() < Duration::from_secs(3));
}

#[test]
fn control_returns_to_host_after_reconnect() {
    let mut r = rig(ClientCfg::default());
    chord(&mut r.pipe, &["lctrl", "lalt", "space"]);
    assert!(r.pipe.state().remote);
    r.stop_host();
    let t0 = Instant::now();
    while r.pipe.state().remote && t0.elapsed() < Duration::from_secs(5) {
        r.pipe.on_idle();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!r.pipe.state().remote, "must go local after link loss");
    // Keys still coming from the game right after the drop don't cancel it.
    r.pipe.on_event(key("w", true));
    r.pipe.on_event(key("w", false));
    r.restart_host();
    let t0 = Instant::now();
    while !r.pipe.state().remote && t0.elapsed() < Duration::from_secs(6) {
        r.pipe.on_idle();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(r.pipe.state().remote, "control must go back to the host");
    assert!(r.ctl.grab());
}

#[test]
fn toggle_while_offline_cancels_auto_return() {
    let mut r = rig(ClientCfg::default());
    chord(&mut r.pipe, &["lctrl", "lalt", "space"]);
    r.stop_host();
    let t0 = Instant::now();
    while r.pipe.state().remote && t0.elapsed() < Duration::from_secs(5) {
        r.pipe.on_idle();
        std::thread::sleep(Duration::from_millis(20));
    }
    // Hotkey while offline: stays local (no link) and drops the auto-return.
    chord(&mut r.pipe, &["lctrl", "lalt", "space"]);
    chord(&mut r.pipe, &["lctrl", "lalt", "space"]);
    r.restart_host();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        r.pipe.on_idle();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!r.pipe.state().remote);
}

/// Absolute mode: pushing the local cursor into the right edge enters the
/// host on its left edge at the same height; leaving through the host's
/// left edge returns; the edge must be left before it fires again.
#[test]
fn edge_switch_round_trip() {
    let mut cfg = ClientCfg {
        default_mode: ModeCfg::Absolute,
        ..ClientCfg::default()
    };
    cfg.screens.host_edge = Edge::Right;
    let mut r = rig(cfg);
    let cursor = Arc::new(Mutex::new((500.0f64, 270.0f64)));
    {
        let c = Arc::clone(&cursor);
        r.pipe.set_pointer_source(Box::new(move || {
            let (x, y) = *c.lock().unwrap();
            Some(PointerPos {
                x,
                y,
                left: 0.0,
                top: 0.0,
                right: 1920.0,
                bottom: 1080.0,
            })
        }));
    }
    let mv = |p: &mut Pipeline, dx| {
        std::thread::sleep(Duration::from_millis(2)); // pointer poll throttle
        p.on_event(InputEvent::MouseMove { dx, dy: 0 })
    };
    // Arm (far from the edge), then hit it.
    assert_eq!(mv(&mut r.pipe, 5), Verdict::Pass);
    *cursor.lock().unwrap() = (1919.0, 270.0);
    mv(&mut r.pipe, 5);
    assert!(r.pipe.state().remote, "edge entered host");
    assert!(r.ctl.grab());

    // Host cursor placed at x=0, y=25 %.
    let rec = r.rec.clone();
    let mut abs = Vec::new();
    assert!(wait_for(|| {
        abs.extend(rec.take().into_iter().filter_map(|i| match i {
            Injected::Abs(x, y) => Some((x, y)),
            Injected::Event(_) => None,
        }));
        !abs.is_empty()
    }));
    assert_eq!(abs[0], (0, (0.25f64 * 65535.0).round() as u16));

    // Moving left past the host's left edge returns to local.
    assert_eq!(mv(&mut r.pipe, -50), Verdict::Block);
    assert!(!r.pipe.state().remote, "returned through the opposite edge");

    // Cursor still at the edge: must NOT bounce back until it leaves.
    mv(&mut r.pipe, 5);
    assert!(!r.pipe.state().remote, "no bounce");
    *cursor.lock().unwrap() = (1800.0, 270.0);
    mv(&mut r.pipe, -5);
    *cursor.lock().unwrap() = (1919.0, 540.0);
    mv(&mut r.pipe, 5);
    assert!(r.pipe.state().remote, "re-armed after leaving the edge");
}

/// Relative mode never edge-switches.
#[test]
fn relative_mode_ignores_edges() {
    let mut r = rig(ClientCfg::default());
    r.pipe.set_pointer_source(Box::new(|| {
        Some(PointerPos {
            x: 1919.0,
            y: 10.0,
            left: 0.0,
            top: 0.0,
            right: 1920.0,
            bottom: 1080.0,
        })
    }));
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(2));
        r.pipe.on_event(InputEvent::MouseMove { dx: 10, dy: 0 });
    }
    assert!(!r.pipe.state().remote);
}

/// Injector whose motion blocks like `SendInput` behind a slow low-level
/// hook (a game or anti-cheat): the session must survive it.
struct SlowInjector(RecordingInjector);

impl inputlink_platform::InputInjector for SlowInjector {
    fn motion(&mut self, dx: i32, dy: i32) {
        std::thread::sleep(Duration::from_millis(600));
        self.0.motion(dx, dy);
    }
    fn abs(&mut self, x: u16, y: u16) {
        self.0.abs(x, y);
    }
    fn wheel(&mut self, v: i32, h: i32) {
        self.0.wheel(v, h);
    }
    fn key(&mut self, code: KeyCode, down: bool) {
        self.0.key(code, down);
    }
    fn button(&mut self, b: MouseButton, down: bool) {
        self.0.button(b, down);
    }
    fn screen_size(&self) -> (u16, u16) {
        self.0.screen_size()
    }
    fn errors(&self) -> u64 {
        0
    }
}

#[test]
fn slow_injection_does_not_drop_the_session() {
    use inputlink::inject_worker::{InjectWorker, QueuedHost};
    use inputlink_net::TxCmd;
    use inputlink_platform::InputInjector;

    let rec = RecordingInjector::default();
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (mut worker, q) = InjectWorker::spawn(
        HostSide::new(SlowInjector(rec.clone())),
        |h| h.injector().errors(),
        || {},
    )
    .unwrap();
    let host = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let st = HostStatus::default();
            run_host(
                &sock,
                &mut NullAcceptor,
                HostOptions::default(),
                &mut QueuedHost::new(q),
                &stop,
                &st,
            )
            .unwrap();
        })
    };
    let link = ClientLink::start(
        UdpSocket::bind("127.0.0.1:0").unwrap(),
        vec![addr],
        NullConnector,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    let st = Arc::clone(link.status());
    assert!(wait_for(|| st.is_up()));
    let generation = st.generation.load(Ordering::Acquire);
    let tx = link.sender();
    // ~1.5 s of mouse movement while every injection takes 600 ms
    // (the default timeout is 350 ms).
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(1500) {
        tx.send(TxCmd::Motion(1, 0)).unwrap();
        std::thread::sleep(Duration::from_millis(2));
        assert!(st.is_up(), "connection dropped while injection was slow");
    }
    assert_eq!(st.generation.load(Ordering::Acquire), generation);
    stop.store(true, Ordering::Release);
    host.join().unwrap();
    worker.stop();
    link.shutdown();
    // Motion piled up during each stall was merged, not replayed one by one,
    // and nothing was lost.
    let moves: Vec<i32> = events(&rec)
        .into_iter()
        .filter_map(|e| match e {
            InputEvent::MouseMove { dx, .. } => Some(dx),
            _ => None,
        })
        .collect();
    assert!(moves.len() <= 6, "{} separate moves", moves.len());
    assert!(moves.iter().sum::<i32>() > 100);
}
