//! Real UDP on 127.0.0.1, with a lossy/reordering proxy in the middle.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use inputlink_core::{KeyCode, PadButton, PadState, ReliableEvent};
use inputlink_net::link::HostStatus;
use inputlink_net::{
    ClientLink, ClientOptions, EndReason, HostHandler, HostOptions, HostSink, NullAcceptor,
    NullCipher, NullConnector, TxCmd, run_host,
};

#[derive(Default)]
struct Log {
    motion: (i64, i64),
    wheel: i64,
    rel: Vec<ReliableEvent>,
    starts: u32,
    ends: Vec<EndReason>,
    last_pad: Option<(u8, PadState)>,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Log>>);

impl HostSink for Shared {
    fn motion(&mut self, dx: i32, dy: i32) {
        let mut l = self.0.lock().unwrap();
        l.motion.0 += i64::from(dx);
        l.motion.1 += i64::from(dy);
    }
    fn abs(&mut self, _x: u16, _y: u16) {}
    fn wheel(&mut self, v: i32, _h: i32) {
        self.0.lock().unwrap().wheel += i64::from(v);
    }
    fn reliable(&mut self, ev: ReliableEvent) {
        self.0.lock().unwrap().rel.push(ev);
    }
    fn pad(&mut self, slot: u8, state: PadState) {
        self.0.lock().unwrap().last_pad = Some((slot, state));
    }
}

impl HostHandler for Shared {
    fn on_session_start(&mut self, _p: SocketAddr, _s: u16, _c: &str) {
        let mut l = self.0.lock().unwrap();
        l.starts += 1;
    }
    fn on_session_end(&mut self, r: EndReason) {
        self.0.lock().unwrap().ends.push(r);
    }
}

fn spawn_host(log: Shared) -> (SocketAddr, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = Arc::clone(&stop);
    let h = std::thread::spawn(move || {
        let mut log = log;
        let st = HostStatus::default();
        run_host(
            &sock,
            &mut NullAcceptor,
            HostOptions::default(),
            &mut log,
            &s2,
            &st,
        )
        .unwrap();
    });
    (addr, stop, h)
}

/// UDP proxy dropping every `drop_every`-th packet in each direction and
/// swapping adjacent client→host packets every `swap_every`.
fn spawn_proxy(host: SocketAddr, drop_every: u64, swap_every: u64) -> SocketAddr {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(5)))
        .unwrap();
    std::thread::spawn(move || {
        let mut client: Option<SocketAddr> = None;
        let mut buf = [0u8; 2048];
        let mut n_up = 0u64;
        let mut n_down = 0u64;
        let mut held: Option<Vec<u8>> = None;
        loop {
            match sock.recv_from(&mut buf) {
                Ok((n, from)) => {
                    let pkt = buf[..n].to_vec();
                    if from == host {
                        n_down += 1;
                        if !n_down.is_multiple_of(drop_every)
                            && let Some(c) = client
                        {
                            let _ = sock.send_to(&pkt, c);
                        }
                    } else {
                        client = Some(from);
                        n_up += 1;
                        if n_up.is_multiple_of(drop_every) {
                            continue;
                        }
                        if n_up.is_multiple_of(swap_every) && held.is_none() {
                            held = Some(pkt);
                            continue;
                        }
                        let _ = sock.send_to(&pkt, host);
                        if let Some(h) = held.take() {
                            let _ = sock.send_to(&h, host);
                        }
                    }
                }
                Err(_) => {
                    if let Some(h) = held.take() {
                        let _ = sock.send_to(&h, host);
                    }
                }
            }
        }
    });
    addr
}

fn key(i: usize) -> KeyCode {
    KeyCode::keyboard(0x04 + (i % 26) as u8)
}

fn run_session(target: SocketAddr, log: &Shared) {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let link = ClientLink::start(
        sock,
        vec![target],
        NullConnector,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    let tx = link.sender();
    while !link.status().is_connected() {
        std::thread::sleep(Duration::from_millis(1));
    }
    for i in 0..2000 {
        tx.send(TxCmd::Motion(1, -1)).unwrap();
        if i % 10 == 0 {
            tx.send(TxCmd::Wheel(120, 0)).unwrap();
            tx.send(TxCmd::Reliable(ReliableEvent::KeyDown(key(i))))
                .unwrap();
            tx.send(TxCmd::Reliable(ReliableEvent::KeyUp(key(i))))
                .unwrap();
        }
        if i % 50 == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    // Wait until everything is ACKed (or give up).
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(10));
        if log.0.lock().unwrap().rel.len() >= 400 {
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(link.status().alive.load(Ordering::Acquire));
    assert_eq!(link.status().queue_overflow.load(Ordering::Relaxed), 0);
    link.shutdown();
    std::thread::sleep(Duration::from_millis(50));
}

fn check(log: &Shared) {
    let l = log.0.lock().unwrap();
    assert_eq!(
        (l.starts, &l.ends),
        (1, &vec![EndReason::Bye]),
        "motion={:?}",
        l.motion
    );
    assert_eq!(l.motion, (2000, -2000), "cumulative motion must be exact");
    assert_eq!(l.wheel, 200 * 120);
    let expected: Vec<ReliableEvent> = (0..2000)
        .step_by(10)
        .flat_map(|i| [ReliableEvent::KeyDown(key(i)), ReliableEvent::KeyUp(key(i))])
        .chain([ReliableEvent::Bye])
        .collect();
    assert_eq!(l.rel, expected, "reliable events: all, in order, once");
    assert_eq!(l.starts, 1);
    assert_eq!(l.ends, vec![EndReason::Bye]);
}

#[test]
fn clean_link_delivers_everything() {
    let log = Shared::default();
    let (addr, stop, h) = spawn_host(log.clone());
    run_session(addr, &log);
    check(&log);
    stop.store(true, Ordering::Release);
    h.join().unwrap();
}

#[test]
fn lossy_reordering_link_delivers_everything() {
    let log = Shared::default();
    let (addr, stop, h) = spawn_host(log.clone());
    let proxy = spawn_proxy(addr, 7, 5); // ~14% loss + reordering
    run_session(proxy, &log);
    check(&log);
    stop.store(true, Ordering::Release);
    h.join().unwrap();
}

#[test]
fn host_detects_silent_client_under_500ms() {
    use inputlink_core::clock::now_us;
    use inputlink_core::codec::{MAX_PACKET, MAX_PAYLOAD};
    use inputlink_net::link::seal_packet;
    use inputlink_net::session::{ClientSession, Timing};

    let log = Shared::default();
    let (addr, stop, h) = spawn_host(log.clone());
    // A "client" that sends one key down and then crashes (no BYE, no heartbeat).
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut s = ClientSession::new(9, Timing::default(), now_us());
    s.push_reliable(ReliableEvent::KeyDown(key(0))).unwrap();
    let (hd, p) = s.poll(now_us()).unwrap();
    let mut scratch = [0u8; MAX_PAYLOAD];
    let mut out = [0u8; MAX_PACKET];
    let n = seal_packet(&NullCipher, &hd, &p, &mut scratch, &mut out).unwrap();
    let t0 = std::time::Instant::now();
    sock.send_to(&out[..n], addr).unwrap();
    while log.0.lock().unwrap().ends.is_empty() {
        assert!(t0.elapsed() < Duration::from_millis(1000), "no timeout");
        std::thread::sleep(Duration::from_millis(5));
    }
    let detected = t0.elapsed();
    assert!(detected < Duration::from_millis(500), "took {detected:?}");
    stop.store(true, Ordering::Release);
    h.join().unwrap();
    let l = log.0.lock().unwrap();
    assert_eq!(l.rel, vec![ReliableEvent::KeyDown(key(0))]);
    assert_eq!(l.ends, vec![EndReason::Timeout]);
}

fn spawn_host_on(sock: UdpSocket, log: Shared) -> (Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = Arc::clone(&stop);
    let h = std::thread::spawn(move || {
        let mut log = log;
        let st = HostStatus::default();
        run_host(
            &sock,
            &mut NullAcceptor,
            HostOptions::default(),
            &mut log,
            &s2,
            &st,
        )
        .unwrap();
    });
    (stop, h)
}

fn wait_for(mut f: impl FnMut() -> bool, ms: u64) -> bool {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn client_reconnects_after_host_restart() {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    let log1 = Shared::default();
    let (stop1, h1) = spawn_host_on(sock, log1.clone());

    let link = ClientLink::start(
        UdpSocket::bind("127.0.0.1:0").unwrap(),
        vec![addr],
        NullConnector,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    let st = Arc::clone(link.status());
    assert!(wait_for(|| st.alive.load(Ordering::Acquire), 2000));
    let gen1 = st.generation.load(Ordering::Acquire);

    // Host dies.
    stop1.store(true, Ordering::Release);
    h1.join().unwrap();
    assert!(wait_for(|| !st.is_connected(), 2000), "client must notice");

    // Host comes back on the same port.
    let log2 = Shared::default();
    let (stop2, h2) = spawn_host_on(UdpSocket::bind(addr).unwrap(), log2.clone());
    assert!(wait_for(
        || st.generation.load(Ordering::Acquire) > gen1 && st.alive.load(Ordering::Acquire),
        5000
    ));
    link.sender().send(TxCmd::Motion(3, 4)).unwrap();
    assert!(wait_for(|| log2.0.lock().unwrap().motion == (3, 4), 2000));
    link.shutdown();
    stop2.store(true, Ordering::Release);
    h2.join().unwrap();
}

#[test]
fn switch_between_two_hosts() {
    let a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (aa, ba) = (a.local_addr().unwrap(), b.local_addr().unwrap());
    let (la, lb) = (Shared::default(), Shared::default());
    let (sa, ha) = spawn_host_on(a, la.clone());
    let (sb, hb) = spawn_host_on(b, lb.clone());
    let link = ClientLink::start(
        UdpSocket::bind("127.0.0.1:0").unwrap(),
        vec![aa, ba],
        NullConnector,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    let st = Arc::clone(link.status());
    let tx = link.sender();
    assert!(wait_for(|| st.is_connected(), 2000));
    tx.send(TxCmd::Reliable(ReliableEvent::KeyDown(key(0))))
        .unwrap();
    assert!(wait_for(|| la.0.lock().unwrap().rel.len() == 1, 2000));
    tx.send(TxCmd::SelectHost(1)).unwrap();
    assert!(wait_for(
        || st.host_index.load(Ordering::Acquire) == 1 && st.is_connected(),
        2000
    ));
    tx.send(TxCmd::Motion(1, 1)).unwrap();
    assert!(wait_for(|| lb.0.lock().unwrap().motion == (1, 1), 2000));
    // Host A got BYE and released.
    assert!(wait_for(
        || la.0.lock().unwrap().ends == vec![EndReason::Bye],
        2000
    ));
    link.shutdown();
    for (s, h) in [(sa, ha), (sb, hb)] {
        s.store(true, Ordering::Release);
        h.join().unwrap();
    }
}

#[test]
fn lossy_link_converges_pad_state_and_delivers_edges() {
    let log = Shared::default();
    let (addr, stop, h) = spawn_host(log.clone());
    let proxy = spawn_proxy(addr, 5, 3); // 20% loss + reordering
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let link = ClientLink::start(
        sock,
        vec![proxy],
        NullConnector,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    let tx = link.sender();
    while !link.status().is_connected() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut st = PadState::NEUTRAL;
    for i in 0..300i16 {
        st.lx = i * 100;
        st.lt = (i % 256) as u8;
        let down = i % 2 == 0;
        st.set(PadButton::A, down);
        tx.send(TxCmd::Pad(1, Some(st))).unwrap();
        let ev = if down {
            ReliableEvent::PadDown(1, PadButton::A)
        } else {
            ReliableEvent::PadUp(1, PadButton::A)
        };
        tx.send(TxCmd::Reliable(ev)).unwrap();
        if i % 20 == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    // Heartbeats/tail packets repair the last state even if it was lost.
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(10));
        let l = log.0.lock().unwrap();
        if l.rel.len() >= 300 && l.last_pad == Some((1, st)) {
            break;
        }
    }
    link.shutdown();
    std::thread::sleep(Duration::from_millis(50));
    stop.store(true, Ordering::Release);
    h.join().unwrap();
    let l = log.0.lock().unwrap();
    assert_eq!(l.last_pad, Some((1, st)), "latest pad state wins");
    let edges: Vec<_> = l
        .rel
        .iter()
        .filter(|e| matches!(e, ReliableEvent::PadDown(..) | ReliableEvent::PadUp(..)))
        .collect();
    assert_eq!(edges.len(), 300, "every edge, once, in order");
    assert!(matches!(edges[0], ReliableEvent::PadDown(1, PadButton::A)));
    assert!(matches!(edges[299], ReliableEvent::PadUp(1, PadButton::A)));
}
