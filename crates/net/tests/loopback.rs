//! Real UDP on 127.0.0.1, with a lossy/reordering proxy in the middle.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use inputlink_core::{KeyCode, ReliableEvent};
use inputlink_net::link::HostStatus;
use inputlink_net::{
    ClientLink, ClientOptions, EndReason, HostHandler, HostOptions, HostSink, NullCipher, TxCmd,
    run_host,
};

#[derive(Default)]
struct Log {
    motion: (i64, i64),
    wheel: i64,
    rel: Vec<ReliableEvent>,
    starts: u32,
    ends: Vec<EndReason>,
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
}

impl HostHandler for Shared {
    fn on_session_start(&mut self, _p: SocketAddr, _s: u16) {
        self.0.lock().unwrap().starts += 1;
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
            &NullCipher,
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
                        if n_down % drop_every != 0 {
                            if let Some(c) = client {
                                let _ = sock.send_to(&pkt, c);
                            }
                        }
                    } else {
                        client = Some(from);
                        n_up += 1;
                        if n_up % drop_every == 0 {
                            continue;
                        }
                        if n_up % swap_every == 0 && held.is_none() {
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
    sock.connect(target).unwrap();
    let link = ClientLink::start(
        sock,
        Arc::new(NullCipher),
        7,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    let tx = link.sender();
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
    link.shutdown();
    std::thread::sleep(Duration::from_millis(50));
}

fn check(log: &Shared) {
    let l = log.0.lock().unwrap();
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
