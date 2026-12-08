//! Noise XXpsk0 over real UDP on 127.0.0.1: pairing, pinning, rejection.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use inputlink_core::codec::HostInfo;
use inputlink_core::{KeyCode, ReliableEvent};
use inputlink_net::link::HostStatus;
use inputlink_net::noise::{HostKey, PubKey, connect_once};
use inputlink_net::{
    ClientLink, ClientOptions, EndReason, HostHandler, HostOptions, HostSink, Identity,
    NoiseAcceptor, NoiseConnector, PairingCode, TxCmd, run_host,
};

#[derive(Default)]
struct Log {
    keys: Vec<ReliableEvent>,
    motion: i64,
    clients: Vec<String>,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Log>>);

impl HostSink for Shared {
    fn motion(&mut self, dx: i32, _dy: i32) {
        self.0.lock().unwrap().motion += i64::from(dx);
    }
    fn abs(&mut self, _: u16, _: u16) {}
    fn wheel(&mut self, _: i32, _: i32) {}
    fn reliable(&mut self, ev: ReliableEvent) {
        self.0.lock().unwrap().keys.push(ev);
    }
}

impl HostHandler for Shared {
    fn on_session_start(&mut self, _: SocketAddr, _: u16, client: &str) {
        self.0.lock().unwrap().clients.push(client.to_owned());
    }
    fn on_session_end(&mut self, _: EndReason) {}
}

struct Host {
    addr: SocketAddr,
    log: Shared,
    status: Arc<HostStatus>,
    paired: Arc<Mutex<Vec<(PubKey, String)>>>,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
    public: PubKey,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            j.join().unwrap();
        }
    }
}

fn host(code: PairingCode, authorized: HashMap<PubKey, String>, pairing: bool) -> Host {
    let id = Identity::generate().unwrap();
    let public = id.public;
    let mut acc = NoiseAcceptor::new(id, &code, HostInfo::new(2560, 1440, "pc"), authorized);
    let paired = Arc::new(Mutex::new(Vec::new()));
    if pairing {
        let p = Arc::clone(&paired);
        acc.open_pairing(
            Duration::from_secs(30),
            Box::new(move |k, n| p.lock().unwrap().push((k, n.to_owned()))),
        );
    }
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(HostStatus::default());
    let log = Shared::default();
    let join = {
        let (stop, status, mut log) = (Arc::clone(&stop), Arc::clone(&status), log.clone());
        std::thread::spawn(move || {
            run_host(
                &sock,
                &mut acc,
                HostOptions::default(),
                &mut log,
                &stop,
                &status,
            )
            .unwrap();
        })
    };
    Host {
        addr,
        log,
        status,
        paired,
        stop,
        join: Some(join),
        public,
    }
}

fn client(
    h: &Host,
    id: Identity,
    code: PairingCode,
    pinned: Option<PubKey>,
) -> (ClientLink, Arc<Mutex<Vec<PubKey>>>) {
    let pins = Arc::new(Mutex::new(Vec::new()));
    let p2 = Arc::clone(&pins);
    let mut hosts = HashMap::new();
    hosts.insert(
        h.addr,
        HostKey {
            psk: code.psk(),
            pinned,
        },
    );
    let conn = NoiseConnector::new(
        id,
        "laptop",
        hosts,
        Some(Box::new(move |_, k| p2.lock().unwrap().push(k))),
    );
    let link = ClientLink::start(
        UdpSocket::bind("127.0.0.1:0").unwrap(),
        vec![h.addr],
        conn,
        ClientOptions::default(),
        None,
    )
    .unwrap();
    (link, pins)
}

fn wait(mut f: impl FnMut() -> bool, secs: u64) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn pairing_window_pins_both_sides_and_carries_data() {
    let code = PairingCode::generate().unwrap();
    let h = host(code, HashMap::new(), true);
    let id = Identity::generate().unwrap();
    let client_pub = id.public;
    let (link, pins) = client(&h, id, code, None);
    let st = Arc::clone(link.status());
    assert!(wait(|| st.is_up(), 3), "handshake completes");
    assert_eq!(st.host_screen.load(Ordering::Relaxed), (2560 << 16) | 1440);
    assert_eq!(*pins.lock().unwrap(), vec![h.public], "client pinned host");
    assert_eq!(
        *h.paired.lock().unwrap(),
        vec![(client_pub, "laptop".to_owned())],
        "host pinned client"
    );

    let tx = link.sender();
    let a = KeyCode::keyboard(0x04);
    tx.send(TxCmd::Reliable(ReliableEvent::KeyDown(a))).unwrap();
    tx.send(TxCmd::Motion(7, 0)).unwrap();
    tx.send(TxCmd::Reliable(ReliableEvent::KeyUp(a))).unwrap();
    assert!(wait(
        || {
            let l = h.log.0.lock().unwrap();
            l.keys.len() >= 2 && l.motion == 7
        },
        3
    ));
    assert_eq!(h.log.0.lock().unwrap().clients, vec!["laptop".to_owned()]);
    link.shutdown();
}

#[test]
fn wrong_code_is_rejected() {
    let h = host(PairingCode::generate().unwrap(), HashMap::new(), true);
    let (link, _) = client(
        &h,
        Identity::generate().unwrap(),
        PairingCode::generate().unwrap(),
        None,
    );
    let st = Arc::clone(link.status());
    assert!(!wait(|| st.is_connected(), 2), "never connects");
    let err = st.last_error.lock().unwrap().clone().unwrap_or_default();
    assert!(err.contains("sin respuesta"), "{err}");
    assert!(h.status.rejected.load(Ordering::Relaxed) > 0, "HS1 dropped");
    assert!(h.log.0.lock().unwrap().clients.is_empty());
    assert!(h.paired.lock().unwrap().is_empty());
    link.shutdown();
}

#[test]
fn unpaired_client_rejected_without_window() {
    let code = PairingCode::generate().unwrap();
    let h = host(code, HashMap::new(), false);
    // Correct code, but its key is not authorized and pairing is closed.
    let (link, _) = client(&h, Identity::generate().unwrap(), code, None);
    let st = Arc::clone(link.status());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(h.log.0.lock().unwrap().clients.is_empty(), "no session");
    assert!(h.status.rejected.load(Ordering::Relaxed) > 0);
    assert!(!st.is_up(), "no ACKs without a host session");
    link.shutdown();
}

#[test]
fn authorized_client_connects_without_window() {
    let code = PairingCode::generate().unwrap();
    let id = Identity::generate().unwrap();
    let mut auth = HashMap::new();
    auth.insert(id.public, "laptop".to_owned());
    let h = host(code, auth, false);
    let hp = h.public;
    let (link, pins) = client(&h, id, code, Some(hp));
    let st = Arc::clone(link.status());
    assert!(wait(|| st.is_up(), 3));
    assert!(pins.lock().unwrap().is_empty(), "already pinned");
    link.shutdown();
}

#[test]
fn host_key_change_is_detected() {
    let code = PairingCode::generate().unwrap();
    let h = host(code, HashMap::new(), true);
    let other = Identity::generate().unwrap().public;
    let (link, _) = client(&h, Identity::generate().unwrap(), code, Some(other));
    let st = Arc::clone(link.status());
    assert!(!wait(|| st.is_connected(), 2));
    let err = st.last_error.lock().unwrap().clone().unwrap_or_default();
    assert!(err.contains("cambió"), "{err}");
    link.shutdown();
}

#[test]
fn connect_once_pairs() {
    let code = PairingCode::generate().unwrap();
    let h = host(code, HashMap::new(), true);
    let mut hosts = HashMap::new();
    hosts.insert(
        h.addr,
        HostKey {
            psk: code.psk(),
            pinned: None,
        },
    );
    let pinned = Arc::new(Mutex::new(None));
    let p2 = Arc::clone(&pinned);
    let mut conn = NoiseConnector::new(
        Identity::generate().unwrap(),
        "laptop",
        hosts,
        Some(Box::new(move |_, k| *p2.lock().unwrap() = Some(k))),
    );
    let c = connect_once(&mut conn, h.addr, Duration::from_secs(2)).unwrap();
    assert_eq!(c.host.unwrap().name(), "pc");
    assert_eq!(*pinned.lock().unwrap(), Some(h.public));
    assert!(wait(|| h.paired.lock().unwrap().len() == 1, 2));
}
