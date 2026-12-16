//! Blocking UDP transport threads (no async runtime).
//!
//! * Client: **TX thread** owns [`ClientSession`]; the capture thread and the
//!   **RX thread** feed it through one bounded `crossbeam` channel (array
//!   buffer, no heap per message).
//! * Host: one thread does recv → open → decode → inject → ACK.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use inputlink_core::clock::{now_ns, now_us};
use inputlink_core::codec::caps;
use inputlink_core::codec::{
    CodecError, Header, MAX_PACKET, MAX_PAYLOAD, PayloadIn, PayloadOut, RECV_BUF, kind,
};
use inputlink_core::{MAX_PADS, PadState, ReliableEvent};

use crate::crypto::{CryptoError, PacketCipher};
use crate::handshake::{Acceptor, Connector, HandshakeIo, HsOutcome};
use crate::replay::ReplayWindow;
use crate::session::{ClientSession, HostSession, HostSink, RxInfo, Timing};

/// Transport error.
#[derive(Debug)]
pub enum NetError {
    /// Socket error.
    Io(io::Error),
    /// Malformed packet.
    Codec(CodecError),
    /// Authentication / buffer error.
    Crypto(CryptoError),
    /// Packet is a replay or too old.
    Replay,
    /// Packet is not a DATA packet.
    NotData,
    /// Handshake failed (timeout, wrong code, key mismatch, unpaired).
    Handshake(String),
}

impl core::fmt::Display for NetError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Codec(e) => write!(f, "codec: {e}"),
            Self::Crypto(e) => write!(f, "crypto: {e}"),
            Self::Replay => f.write_str("replayed packet"),
            Self::NotData => f.write_str("not a data packet"),
            Self::Handshake(m) => write!(f, "handshake: {m}"),
        }
    }
}

impl std::error::Error for NetError {}

impl From<io::Error> for NetError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<CodecError> for NetError {
    fn from(e: CodecError) -> Self {
        Self::Codec(e)
    }
}
impl From<CryptoError> for NetError {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e)
    }
}

/// Encode + seal a DATA packet into `out`. Returns its length.
#[inline]
pub fn seal_packet(
    cipher: &dyn PacketCipher,
    h: &Header,
    p: &PayloadOut<'_>,
    scratch: &mut [u8; MAX_PAYLOAD],
    out: &mut [u8],
) -> Result<usize, NetError> {
    let hl = h.encode(out)?;
    let pl = p.encode(scratch)?;
    let body = scratch.get(..pl).ok_or(CodecError::BufferTooSmall)?;
    let dst = out.get_mut(hl..).ok_or(CodecError::BufferTooSmall)?;
    let cl = cipher.seal(h.packet_no, body, dst)?;
    Ok(hl + cl)
}

/// Parse + replay-check + open a DATA packet. Commits the replay window only
/// after authentication succeeded.
#[inline]
pub fn open_packet<'a>(
    cipher: &dyn PacketCipher,
    replay: &mut ReplayWindow,
    pkt: &[u8],
    scratch: &'a mut [u8; MAX_PAYLOAD],
) -> Result<(Header, PayloadIn<'a>), NetError> {
    let (h, body) = Header::decode(pkt)?;
    if h.kind != kind::DATA {
        return Err(NetError::NotData);
    }
    if !replay.check(h.packet_no) {
        return Err(NetError::Replay);
    }
    let n = cipher.open(h.packet_no, body, scratch)?;
    replay.commit(h.packet_no);
    let plain = scratch.get(..n).ok_or(CodecError::Truncated)?;
    Ok((h, PayloadIn::decode(plain)?))
}

/// Callback run at the start of every hot thread (e.g. raise priority).
pub type ThreadInit = Arc<dyn Fn(&'static str) + Send + Sync>;

/// Commands for the client TX thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxCmd {
    /// Relative motion (already scaled).
    Motion(i32, i32),
    /// Wheel (1/120 notch).
    Wheel(i32, i32),
    /// Absolute position (0..=65535).
    Abs(u16, u16),
    /// Reliable event.
    Reliable(ReliableEvent),
    /// Latest state of gamepad slot `n` (`None` = unplugged). Kept across
    /// reconnections and sent in every packet while present; dropped if the
    /// host does not advertise [`caps::GAMEPAD`].
    Pad(u8, Option<PadState>),
    /// From the RX thread.
    Rx(RxInfo),
    /// Switch to host index `n` (ends the current session with BYE).
    SelectHost(u8),
    /// Change coalescing at runtime.
    SetCoalesce(u32),
    /// Send BYE and stop.
    Shutdown,
}

/// Connection state (see [`LinkStatus::state`]).
pub mod state {
    /// Not connected, waiting before retry.
    pub const BACKOFF: u8 = 0;
    /// Handshake in progress.
    pub const CONNECTING: u8 = 1;
    /// Session established.
    pub const CONNECTED: u8 = 2;
    /// Link stopped.
    pub const STOPPED: u8 = 3;
}

/// Shared, lock-free link status (read by UI / bench / pipeline).
#[derive(Debug, Default)]
pub struct LinkStatus {
    /// One of [`state`].
    pub state: AtomicU8,
    /// Incremented on every new session (pipeline re-sends ENTER on change).
    pub generation: AtomicU64,
    /// Index of the current host.
    pub host_index: AtomicU8,
    /// Host screen `(w << 16) | h`, 0 = unknown.
    pub host_screen: AtomicU32,
    /// Capability bits of the current host ([`caps`]).
    pub host_caps: AtomicU8,
    /// Got at least one authenticated packet from the peer in this session.
    pub alive: AtomicBool,
    /// Smoothed RTT (µs).
    pub srtt_us: AtomicU64,
    /// Packets sent (all sessions).
    pub packets_sent: AtomicU64,
    /// Timer retransmissions (all sessions).
    pub retransmits: AtomicU64,
    /// Packets rejected (auth, replay, malformed).
    pub rejected: AtomicU64,
    /// Reliable events dropped because the queue was full.
    pub queue_overflow: AtomicU64,
    /// Input dropped while not connected.
    pub dropped_offline: AtomicU64,
    /// Last connection error (for the UI/log; not on the hot path).
    pub last_error: std::sync::Mutex<Option<String>>,
}

impl LinkStatus {
    /// Session established (handshake done)?
    pub fn is_connected(&self) -> bool {
        self.state.load(Ordering::Acquire) == state::CONNECTED
    }

    /// Session established **and** the host answered at least once.
    pub fn is_up(&self) -> bool {
        self.is_connected() && self.alive.load(Ordering::Acquire)
    }
}

/// Client link options.
#[derive(Clone, Copy, Debug)]
pub struct ClientOptions {
    /// Protocol timing.
    pub timing: Timing,
    /// Spin instead of blocking in the TX thread (burns one core).
    pub busy_poll: bool,
    /// Capacity of the capture → TX channel.
    pub channel_capacity: usize,
    /// Handshake timeout per attempt.
    pub handshake_timeout: Duration,
    /// Reconnect backoff bounds.
    pub backoff_min: Duration,
    /// Reconnect backoff bounds.
    pub backoff_max: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            timing: Timing::default(),
            busy_poll: false,
            channel_capacity: 4096,
            handshake_timeout: Duration::from_millis(1000),
            backoff_min: Duration::from_millis(50),
            backoff_max: Duration::from_secs(2),
        }
    }
}

/// Cipher shared TX → RX, swapped on each new session.
#[derive(Default)]
struct CipherSlot {
    generation: AtomicU64,
    cipher: Mutex<Option<Arc<dyn PacketCipher>>>,
}

/// A running client link: TX + RX threads with automatic reconnection.
pub struct ClientLink {
    tx: Sender<TxCmd>,
    status: Arc<LinkStatus>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

/// Pseudo-random session id (not security relevant: Noise provides freshness).
fn new_session_id(prev: u16) -> u16 {
    let x = now_ns() ^ (u64::from(std::process::id()) << 17) ^ 0x9E37_79B9_7F4A_7C15;
    let x = x ^ (x >> 29);
    let x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let id = (x >> 48) as u16;
    if id == prev || id == 0 {
        id.wrapping_add(1) | 1
    } else {
        id
    }
}

impl ClientLink {
    /// Start the link. `socket` must be bound (not connected); `targets` are
    /// the known hosts (index 0 is used first).
    pub fn start<C: Connector>(
        socket: UdpSocket,
        targets: Vec<SocketAddr>,
        connector: C,
        opts: ClientOptions,
        init: Option<ThreadInit>,
    ) -> io::Result<Self> {
        if targets.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "sin hosts"));
        }
        let (tx, rx) = crossbeam_channel::bounded(opts.channel_capacity.max(64));
        let (hs_tx, hs_rx) = crossbeam_channel::bounded::<Vec<u8>>(16);
        let status = Arc::new(LinkStatus::default());
        let stop = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(CipherSlot::default());
        let rx_sock = socket.try_clone()?;
        rx_sock.set_read_timeout(Some(Duration::from_millis(50)))?;

        let mut threads = Vec::with_capacity(2);
        {
            let status = Arc::clone(&status);
            let stop = Arc::clone(&stop);
            let slot = Arc::clone(&slot);
            let init = init.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("inputlink-tx".into())
                    .spawn(move || {
                        if let Some(f) = init {
                            f("tx");
                        }
                        let mut t = TxThread {
                            sock: &socket,
                            targets: &targets,
                            connector,
                            opts,
                            rx: &rx,
                            hs_rx: &hs_rx,
                            status: &status,
                            stop: &stop,
                            slot: &slot,
                            current: 0,
                            session_id: 0,
                            pads: [None; MAX_PADS],
                            pads_ok: false,
                        };
                        t.run();
                        status.state.store(state::STOPPED, Ordering::Release);
                        stop.store(true, Ordering::Release);
                    })?,
            );
        }
        {
            let tx = tx.clone();
            let status = Arc::clone(&status);
            let stop = Arc::clone(&stop);
            threads.push(
                std::thread::Builder::new()
                    .name("inputlink-rx".into())
                    .spawn(move || {
                        if let Some(f) = init {
                            f("rx");
                        }
                        rx_loop(&rx_sock, &slot, &tx, &hs_tx, &status, &stop);
                    })?,
            );
        }
        Ok(Self {
            tx,
            status,
            stop,
            threads,
        })
    }

    /// Sender for the capture thread (stable across reconnections).
    pub fn sender(&self) -> Sender<TxCmd> {
        self.tx.clone()
    }

    /// Shared status.
    pub fn status(&self) -> &Arc<LinkStatus> {
        &self.status
    }

    /// Send BYE (best effort) and join the threads.
    pub fn shutdown(mut self) {
        self.stop_threads();
    }

    fn stop_threads(&mut self) {
        let _ = self.tx.try_send(TxCmd::Shutdown);
        for t in self.threads.drain(..) {
            // TX exits on Shutdown and then raises `stop` for RX.
            let _ = t.join();
        }
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for ClientLink {
    fn drop(&mut self) {
        self.stop_threads();
    }
}

enum SessionEnd {
    Timeout,
    SwitchHost(u8),
    Shutdown,
}

struct TxThread<'a, C: Connector> {
    sock: &'a UdpSocket,
    targets: &'a [SocketAddr],
    connector: C,
    opts: ClientOptions,
    rx: &'a Receiver<TxCmd>,
    hs_rx: &'a Receiver<Vec<u8>>,
    status: &'a LinkStatus,
    stop: &'a AtomicBool,
    slot: &'a CipherSlot,
    current: usize,
    session_id: u16,
    /// Latest gamepad states (survive reconnections).
    pads: [Option<PadState>; MAX_PADS],
    /// The current host understands gamepad data.
    pads_ok: bool,
}

impl<C: Connector> TxThread<'_, C> {
    /// Remember a pad state while offline; `true` if `cmd` was one.
    fn keep_pad(&mut self, cmd: &TxCmd) -> bool {
        if let TxCmd::Pad(n, st) = *cmd {
            if let Some(slot) = self.pads.get_mut(usize::from(n)) {
                *slot = st;
            }
            return true;
        }
        false
    }

    fn run(&mut self) {
        let mut backoff = self.opts.backoff_min;
        loop {
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            let Some(&target) = self.targets.get(self.current) else {
                self.current = 0;
                continue;
            };
            self.status
                .host_index
                .store(self.current as u8, Ordering::Release);
            self.status
                .state
                .store(state::CONNECTING, Ordering::Release);
            self.status.alive.store(false, Ordering::Release);
            let connected = self
                .sock
                .connect(target)
                .map_err(NetError::from)
                .and_then(|()| {
                    while self.hs_rx.try_recv().is_ok() {}
                    self.session_id = new_session_id(self.session_id);
                    let io = HandshakeIo {
                        sock: self.sock,
                        rx: self.hs_rx,
                    };
                    self.connector
                        .connect(&io, self.session_id, self.opts.handshake_timeout)
                });
            let conn = match connected {
                Ok(c) => c,
                Err(e) => {
                    if let Ok(mut g) = self.status.last_error.lock() {
                        *g = Some(e.to_string());
                    }
                    self.status.state.store(state::BACKOFF, Ordering::Release);
                    match self.wait_offline(backoff) {
                        Some(SessionEnd::Shutdown) => return,
                        Some(SessionEnd::SwitchHost(n)) => {
                            self.current = usize::from(n);
                            backoff = self.opts.backoff_min;
                        }
                        _ => backoff = (backoff * 2).min(self.opts.backoff_max),
                    }
                    continue;
                }
            };
            backoff = self.opts.backoff_min;
            if let Ok(mut g) = self.slot.cipher.lock() {
                *g = Some(Arc::clone(&conn.cipher));
            }
            self.slot.generation.fetch_add(1, Ordering::AcqRel);
            // No HostInfo = Null connector (tests/bench, same build): all caps.
            let host_caps = conn.host.map_or(u8::MAX, |h| h.caps);
            self.pads_ok = host_caps & caps::GAMEPAD != 0;
            self.status.host_caps.store(host_caps, Ordering::Release);
            if let Some(h) = conn.host {
                self.status.host_screen.store(
                    (u32::from(h.screen_w) << 16) | u32::from(h.screen_h),
                    Ordering::Release,
                );
            }
            // Drop input queued while offline: it is stale by now.
            self.drain_stale();
            self.status.state.store(state::CONNECTED, Ordering::Release);
            self.status.generation.fetch_add(1, Ordering::AcqRel);

            match self.session(&*conn.cipher) {
                SessionEnd::Shutdown => return,
                SessionEnd::SwitchHost(n) => self.current = usize::from(n),
                SessionEnd::Timeout => {
                    if let Ok(mut g) = self.status.last_error.lock() {
                        *g = Some(format!(
                            "el host dejó de responder (más de {} ms sin paquetes)",
                            self.opts.timing.timeout_us / 1000
                        ));
                    }
                    self.status.state.store(state::BACKOFF, Ordering::Release);
                    if let Some(SessionEnd::Shutdown) = self.wait_offline(backoff) {
                        return;
                    }
                }
            }
        }
    }

    fn drain_stale(&mut self) {
        while let Ok(cmd) = self.rx.try_recv() {
            if self.keep_pad(&cmd) {
                continue;
            }
            match cmd {
                TxCmd::SetCoalesce(us) => self.opts.timing.coalesce_us = u64::from(us),
                TxCmd::Shutdown => {
                    self.stop.store(true, Ordering::Release);
                }
                _ => {}
            }
        }
    }

    /// Sleep `d` while consuming commands. Returns a control command, if any.
    fn wait_offline(&mut self, d: Duration) -> Option<SessionEnd> {
        let deadline = Instant::now() + d;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.stop.load(Ordering::Acquire) {
                return self
                    .stop
                    .load(Ordering::Acquire)
                    .then_some(SessionEnd::Shutdown);
            }
            match self.rx.recv_timeout(left) {
                Ok(TxCmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    return Some(SessionEnd::Shutdown);
                }
                Ok(TxCmd::SelectHost(n)) => return Some(SessionEnd::SwitchHost(n)),
                Ok(TxCmd::SetCoalesce(us)) => self.opts.timing.coalesce_us = u64::from(us),
                Ok(cmd) => {
                    if !self.keep_pad(&cmd) {
                        self.status.dropped_offline.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn session(&mut self, cipher: &dyn PacketCipher) -> SessionEnd {
        let mut session = ClientSession::new(self.session_id, self.opts.timing, now_us());
        if self.pads_ok {
            for (n, st) in self.pads.iter().enumerate() {
                if st.is_some() {
                    session.on_pad(n as u8, *st);
                }
            }
        }
        let mut scratch = [0u8; MAX_PAYLOAD];
        let mut out = [0u8; MAX_PACKET];
        let base_packets = self.status.packets_sent.load(Ordering::Relaxed);
        let base_retx = self.status.retransmits.load(Ordering::Relaxed);

        loop {
            let deadline = session.next_deadline();
            let now = now_us();
            let first = if self.opts.busy_poll {
                loop {
                    match self.rx.try_recv() {
                        Ok(c) => break Some(c),
                        Err(TryRecvError::Empty) => {
                            if now_us() >= deadline {
                                break None;
                            }
                            std::hint::spin_loop();
                        }
                        Err(TryRecvError::Disconnected) => break Some(TxCmd::Shutdown),
                    }
                }
            } else if deadline <= now {
                self.rx.try_recv().ok()
            } else {
                match self.rx.recv_timeout(Duration::from_micros(deadline - now)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(TxCmd::Shutdown),
                }
            };

            let now = now_us();
            let mut end = None;
            if let Some(cmd) = first {
                end = self.apply_ordered(&mut session, cmd, now, cipher, &mut scratch, &mut out);
                // Drain whatever queued up meanwhile: natural batching under load.
                let mut budget = 256;
                while end.is_none() && budget > 0 {
                    match self.rx.try_recv() {
                        Ok(c) => {
                            end = self.apply_ordered(
                                &mut session,
                                c,
                                now,
                                cipher,
                                &mut scratch,
                                &mut out,
                            );
                        }
                        Err(_) => break,
                    }
                    budget -= 1;
                }
            }
            if end.is_some() {
                let _ = session.push_reliable(ReliableEvent::Bye);
            }
            flush(self.sock, cipher, &mut session, now, &mut scratch, &mut out);

            let st = session.stats();
            self.status.srtt_us.store(st.srtt_us, Ordering::Relaxed);
            self.status
                .packets_sent
                .store(base_packets + st.packets, Ordering::Relaxed);
            self.status
                .retransmits
                .store(base_retx + st.retransmits, Ordering::Relaxed);
            if let Some(e) = end {
                // Only on shutdown: a host switch must stay instant, and the
                // old host times out (and releases everything) anyway.
                if matches!(e, SessionEnd::Shutdown) {
                    self.linger(&mut session, cipher, &mut scratch, &mut out);
                }
                return e;
            }
            if session.is_timed_out(now) {
                return SessionEnd::Timeout;
            }
        }
    }

    /// After the final BYE: keep retransmitting until the host ACKs it (or
    /// `LINGER` passes), so a single lost packet doesn't turn a clean
    /// goodbye into a heartbeat timeout on the host. Only ACKs are
    /// processed; any other queued command is discarded (the session is
    /// over).
    fn linger(
        &mut self,
        session: &mut ClientSession,
        cipher: &dyn PacketCipher,
        scratch: &mut [u8; MAX_PAYLOAD],
        out: &mut [u8; MAX_PACKET],
    ) {
        const LINGER: Duration = Duration::from_millis(250);
        let give_up = Instant::now() + LINGER;
        while session.unacked() > 0 {
            let now = now_us();
            let until_retx = Duration::from_micros(session.next_deadline().saturating_sub(now));
            let left = give_up.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match self.rx.recv_timeout(until_retx.min(left)) {
                Ok(TxCmd::Rx(info)) => session.on_rx(info, now_us()),
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            flush(self.sock, cipher, session, now_us(), scratch, out);
        }
    }

    /// Keep causal order between reliable events and motion: the host applies
    /// motion before reliable events *within* a packet, so motion that comes
    /// after an unsent click must go in the next packet.
    #[inline]
    fn apply_ordered(
        &mut self,
        session: &mut ClientSession,
        cmd: TxCmd,
        now: u64,
        cipher: &dyn PacketCipher,
        scratch: &mut [u8; MAX_PAYLOAD],
        out: &mut [u8; MAX_PACKET],
    ) -> Option<SessionEnd> {
        if matches!(
            cmd,
            TxCmd::Motion(..) | TxCmd::Wheel(..) | TxCmd::Abs(..) | TxCmd::Pad(..)
        ) && session.has_unsent_reliable()
        {
            flush(self.sock, cipher, session, now, scratch, out);
        }
        self.apply(session, cmd, now)
    }

    #[inline]
    fn apply(&mut self, session: &mut ClientSession, cmd: TxCmd, now: u64) -> Option<SessionEnd> {
        match cmd {
            TxCmd::Motion(dx, dy) => session.on_motion(dx, dy),
            TxCmd::Wheel(v, h) => session.on_wheel(v, h),
            TxCmd::Abs(x, y) => session.on_abs(x, y),
            TxCmd::Pad(n, st) => {
                self.keep_pad(&cmd);
                if self.pads_ok {
                    session.on_pad(n, st);
                }
            }
            TxCmd::Reliable(
                ReliableEvent::PadDown(..) | ReliableEvent::PadUp(..) | ReliableEvent::PadRemove(_),
            ) if !self.pads_ok => {}
            TxCmd::Reliable(ev) => {
                if session.push_reliable(ev).is_err() {
                    self.status.queue_overflow.fetch_add(1, Ordering::Relaxed);
                }
            }
            TxCmd::Rx(info) => {
                session.on_rx(info, now);
                self.status.alive.store(true, Ordering::Release);
            }
            TxCmd::SetCoalesce(us) => {
                self.opts.timing.coalesce_us = u64::from(us);
                session.set_coalesce_us(u64::from(us));
            }
            TxCmd::SelectHost(n) => {
                if usize::from(n) < self.targets.len() && usize::from(n) != self.current {
                    return Some(SessionEnd::SwitchHost(n));
                }
            }
            TxCmd::Shutdown => return Some(SessionEnd::Shutdown),
        }
        None
    }
}

fn flush(
    socket: &UdpSocket,
    cipher: &dyn PacketCipher,
    session: &mut ClientSession,
    now: u64,
    scratch: &mut [u8; MAX_PAYLOAD],
    out: &mut [u8; MAX_PACKET],
) {
    while let Some((h, p)) = session.poll(now) {
        if let Ok(n) = seal_packet(cipher, &h, &p, scratch, out)
            && let Some(pkt) = out.get(..n)
        {
            // A failed send is equivalent to a lost packet: the protocol
            // recovers (cumulative motion, redundant reliable events).
            let _ = socket.send(pkt);
        }
    }
}

#[inline]
fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut
            | io::ErrorKind::Interrupted
            // ICMP port unreachable while the host is down.
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
    )
}

fn rx_loop(
    socket: &UdpSocket,
    slot: &CipherSlot,
    tx: &Sender<TxCmd>,
    hs_tx: &Sender<Vec<u8>>,
    status: &LinkStatus,
    stop: &AtomicBool,
) {
    let mut buf = [0u8; RECV_BUF];
    let mut scratch = [0u8; MAX_PAYLOAD];
    let mut replay = ReplayWindow::new();
    let mut cipher: Option<Arc<dyn PacketCipher>> = None;
    let mut seen_gen = 0u64;
    while !stop.load(Ordering::Acquire) {
        let n = match socket.recv(&mut buf) {
            Ok(n) => n,
            Err(e) if transient(&e) => {
                // Unconnected socket before the first connect(): back off.
                if e.kind() == io::ErrorKind::NotConnected {
                    std::thread::sleep(Duration::from_millis(10));
                }
                continue;
            }
            Err(_) => break,
        };
        let Some(pkt) = buf.get(..n) else { continue };
        let Ok((hdr, _)) = Header::decode(pkt) else {
            status.rejected.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        if hdr.kind != kind::DATA {
            let _ = hs_tx.try_send(pkt.to_vec());
            continue;
        }
        let g = slot.generation.load(Ordering::Acquire);
        if g != seen_gen {
            seen_gen = g;
            cipher = slot.cipher.lock().ok().and_then(|c| c.clone());
            replay = ReplayWindow::new();
        }
        let Some(c) = cipher.as_deref() else { continue };
        match open_packet(c, &mut replay, pkt, &mut scratch) {
            Ok((_, p)) => {
                let info = RxInfo::from_payload(&p);
                match tx.try_send(TxCmd::Rx(info)) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
            Err(_) => {
                status.rejected.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Why a host session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// No packet within the timeout.
    Timeout,
    /// Client sent BYE.
    Bye,
    /// A new session replaced this one.
    Replaced,
    /// Host shutting down.
    Shutdown,
}

/// Host-side event handler: input sink + session lifecycle.
///
/// `on_session_end` **must** release every pressed key/button.
pub trait HostHandler: HostSink {
    /// A client session started.
    fn on_session_start(&mut self, peer: SocketAddr, session: u16, client: &str);
    /// The session ended; release everything.
    fn on_session_end(&mut self, reason: EndReason);
}

/// Host options.
#[derive(Clone, Copy, Debug)]
pub struct HostOptions {
    /// Silence before the client is considered gone.
    pub timeout_us: u64,
    /// Read timeout = housekeeping tick.
    pub tick: Duration,
    /// Spin on a non-blocking socket (burns one core).
    pub busy_poll: bool,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            timeout_us: Timing::default().timeout_us,
            tick: Duration::from_millis(20),
            busy_poll: false,
        }
    }
}

/// Host counters.
#[derive(Debug, Default)]
pub struct HostStatus {
    /// A client session is active.
    pub active: AtomicBool,
    /// Packets accepted.
    pub packets: AtomicU64,
    /// Packets rejected.
    pub rejected: AtomicU64,
}

struct ByeWatch<'a, H: HostHandler> {
    inner: &'a mut H,
    bye: bool,
}

impl<H: HostHandler> HostSink for ByeWatch<'_, H> {
    #[inline]
    fn motion(&mut self, dx: i32, dy: i32) {
        self.inner.motion(dx, dy);
    }
    #[inline]
    fn abs(&mut self, x: u16, y: u16) {
        self.inner.abs(x, y);
    }
    #[inline]
    fn wheel(&mut self, v: i32, h: i32) {
        self.inner.wheel(v, h);
    }
    #[inline]
    fn pad(&mut self, slot: u8, state: PadState) {
        self.inner.pad(slot, state);
    }
    #[inline]
    fn reliable(&mut self, ev: ReliableEvent) {
        if ev == ReliableEvent::Bye {
            self.bye = true;
        }
        self.inner.reliable(ev);
    }
}

struct Active {
    peer: SocketAddr,
    session: HostSession,
    replay: ReplayWindow,
    cipher: Arc<dyn PacketCipher>,
}

struct HostLoop<'a, H: HostHandler, A: Acceptor> {
    sock: &'a UdpSocket,
    acceptor: &'a mut A,
    handler: &'a mut H,
    status: &'a HostStatus,
    opts: HostOptions,
    active: Option<Active>,
    /// Last ended session: late/reordered packets from it must not revive it.
    ended: Option<(SocketAddr, u16)>,
    scratch: [u8; MAX_PAYLOAD],
    scratch_tx: [u8; MAX_PAYLOAD],
    out: [u8; RECV_BUF],
}

/// Run the host loop until `stop` is set. Blocking; call from a dedicated
/// thread. Only peers that complete the [`Acceptor`]'s handshake can inject.
pub fn run_host<H: HostHandler, A: Acceptor>(
    socket: &UdpSocket,
    acceptor: &mut A,
    opts: HostOptions,
    handler: &mut H,
    stop: &AtomicBool,
    status: &HostStatus,
) -> io::Result<()> {
    if opts.busy_poll {
        socket.set_nonblocking(true)?;
    } else {
        socket.set_read_timeout(Some(opts.tick))?;
    }
    let mut l = HostLoop {
        sock: socket,
        acceptor,
        handler,
        status,
        opts,
        active: None,
        ended: None,
        scratch: [0; MAX_PAYLOAD],
        scratch_tx: [0; MAX_PAYLOAD],
        out: [0; RECV_BUF],
    };
    let mut buf = [0u8; RECV_BUF];
    let mut last_tick = now_us();

    while !stop.load(Ordering::Acquire) {
        let recv = socket.recv_from(&mut buf);
        let now = now_us();
        match recv {
            Ok((n, peer)) => {
                if let Some(pkt) = buf.get(..n) {
                    l.packet(pkt, peer, now);
                }
            }
            Err(e) if transient(&e) => {
                if opts.busy_poll {
                    std::hint::spin_loop();
                }
            }
            Err(e) => {
                l.end(EndReason::Shutdown);
                return Err(e);
            }
        }
        l.flush();
        if now.saturating_sub(last_tick) >= 10_000 {
            last_tick = now;
            if l.active
                .as_ref()
                .is_some_and(|a| a.session.is_timed_out(now))
            {
                l.end(EndReason::Timeout);
            }
        }
    }
    l.end(EndReason::Shutdown);
    Ok(())
}

impl<H: HostHandler, A: Acceptor> HostLoop<'_, H, A> {
    fn end(&mut self, reason: EndReason) {
        if let Some(a) = self.active.take() {
            self.ended = Some((a.peer, a.session.session()));
            self.handler.on_session_end(reason);
            self.status.active.store(false, Ordering::Release);
        }
    }

    fn start(
        &mut self,
        peer: SocketAddr,
        session: u16,
        cipher: Arc<dyn PacketCipher>,
        name: &str,
        now: u64,
    ) {
        if self.active.is_some() {
            self.end(EndReason::Replaced);
        }
        self.active = Some(Active {
            peer,
            session: HostSession::new(session, self.opts.timeout_us, now),
            replay: ReplayWindow::new(),
            cipher,
        });
        self.handler.on_session_start(peer, session, name);
        self.status.active.store(true, Ordering::Release);
    }

    fn reject(&self) {
        self.status.rejected.fetch_add(1, Ordering::Relaxed);
    }

    fn flush(&mut self) {
        if let Some(a) = self.active.as_mut() {
            while let Some((h, p)) = a.session.poll() {
                if let Ok(n) = seal_packet(&*a.cipher, &h, &p, &mut self.scratch_tx, &mut self.out)
                    && let Some(pkt) = self.out.get(..n)
                {
                    let _ = self.sock.send_to(pkt, a.peer);
                }
            }
        }
    }

    #[inline]
    fn packet(&mut self, pkt: &[u8], peer: SocketAddr, now: u64) {
        let Ok((hdr, body)) = Header::decode(pkt) else {
            return self.reject();
        };
        if hdr.kind != kind::DATA {
            match self.acceptor.on_handshake(peer, &hdr, body, &mut self.out) {
                HsOutcome::Ignore => self.reject(),
                HsOutcome::Reply(n) => {
                    if let Some(r) = self.out.get(..n) {
                        let _ = self.sock.send_to(r, peer);
                    }
                }
                HsOutcome::Established {
                    cipher,
                    client_name,
                } => self.start(peer, hdr.session, cipher, &client_name, now),
            }
            return;
        }
        let same = self
            .active
            .as_ref()
            .is_some_and(|a| a.peer == peer && a.session.session() == hdr.session);
        if !same {
            // Unknown session: only the Null acceptor (tests) allows implicit
            // sessions, and only into an idle slot.
            let Some(cipher) = self.acceptor.implicit_cipher() else {
                return self.reject();
            };
            if self
                .active
                .as_ref()
                .is_some_and(|a| !a.session.is_timed_out(now))
                || self.ended == Some((peer, hdr.session))
            {
                return self.reject();
            }
            let mut probe = ReplayWindow::new();
            if open_packet(&*cipher, &mut probe, pkt, &mut self.scratch).is_err() {
                return self.reject();
            }
            self.start(peer, hdr.session, cipher, "", now);
        }
        let Some(a) = self.active.as_mut() else {
            return;
        };
        match open_packet(&*a.cipher, &mut a.replay, pkt, &mut self.scratch) {
            Ok((h, p)) => {
                self.status.packets.fetch_add(1, Ordering::Relaxed);
                let mut w = ByeWatch {
                    inner: &mut *self.handler,
                    bye: false,
                };
                a.session.on_payload(h.packet_no, &p, now, &mut w);
                if w.bye {
                    // ACK the BYE before forgetting the session, so the
                    // client can stop retransmitting it right away.
                    self.flush();
                    self.end(EndReason::Bye);
                }
            }
            Err(_) => self.reject(),
        }
    }
}
