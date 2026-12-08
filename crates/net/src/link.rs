//! Blocking UDP transport threads (no async runtime).
//!
//! * Client: **TX thread** owns [`ClientSession`]; the capture thread and the
//!   **RX thread** feed it through one bounded `crossbeam` channel (array
//!   buffer, no heap per message).
//! * Host: one thread does recv → open → decode → inject → ACK.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use inputlink_core::ReliableEvent;
use inputlink_core::clock::now_us;
use inputlink_core::codec::{
    CodecError, HEADER_LEN, Header, MAX_PACKET, MAX_PAYLOAD, PayloadIn, PayloadOut, RECV_BUF, kind,
};

use crate::crypto::{CryptoError, PacketCipher};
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
}

impl core::fmt::Display for NetError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Codec(e) => write!(f, "codec: {e}"),
            Self::Crypto(e) => write!(f, "crypto: {e}"),
            Self::Replay => f.write_str("replayed packet"),
            Self::NotData => f.write_str("not a data packet"),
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
    /// From the RX thread.
    Rx(RxInfo),
    /// Send BYE and stop.
    Shutdown,
}

/// Shared, lock-free link status (read by UI / bench / reconnect logic).
#[derive(Debug, Default)]
pub struct LinkStatus {
    /// Got at least one authenticated packet from the peer.
    pub alive: AtomicBool,
    /// Link ended (timeout, error or shutdown).
    pub dead: AtomicBool,
    /// Smoothed RTT (µs).
    pub srtt_us: AtomicU64,
    /// Packets sent.
    pub packets_sent: AtomicU64,
    /// Timer retransmissions.
    pub retransmits: AtomicU64,
    /// Packets rejected (auth, replay, malformed).
    pub rejected: AtomicU64,
    /// Reliable events dropped because the queue was full.
    pub queue_overflow: AtomicU64,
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
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            timing: Timing::default(),
            busy_poll: false,
            channel_capacity: 4096,
        }
    }
}

/// A running client link (TX + RX threads).
pub struct ClientLink {
    tx: Sender<TxCmd>,
    status: Arc<LinkStatus>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl ClientLink {
    /// Start the TX/RX threads on a socket already `connect`ed to the host.
    pub fn start(
        socket: UdpSocket,
        cipher: Arc<dyn PacketCipher>,
        session: u16,
        opts: ClientOptions,
        init: Option<ThreadInit>,
    ) -> io::Result<Self> {
        let (tx, rx) = crossbeam_channel::bounded(opts.channel_capacity.max(64));
        let status = Arc::new(LinkStatus::default());
        let stop = Arc::new(AtomicBool::new(false));
        let rx_sock = socket.try_clone()?;
        rx_sock.set_read_timeout(Some(Duration::from_millis(50)))?;

        let mut threads = Vec::with_capacity(2);
        {
            let cipher = Arc::clone(&cipher);
            let status = Arc::clone(&status);
            let stop = Arc::clone(&stop);
            let init = init.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("inputlink-tx".into())
                    .spawn(move || {
                        if let Some(f) = init {
                            f("tx");
                        }
                        tx_loop(&socket, &*cipher, session, opts, &rx, &status);
                        status.dead.store(true, Ordering::Release);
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
                        rx_loop(&rx_sock, &*cipher, &tx, &status, &stop);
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

    /// Sender for the capture thread.
    pub fn sender(&self) -> Sender<TxCmd> {
        self.tx.clone()
    }

    /// Shared status.
    pub fn status(&self) -> &Arc<LinkStatus> {
        &self.status
    }

    /// `true` once the link died.
    pub fn is_dead(&self) -> bool {
        self.status.dead.load(Ordering::Acquire)
    }

    /// Send BYE (best effort) and join the threads.
    pub fn shutdown(mut self) {
        self.stop_threads();
    }

    fn stop_threads(&mut self) {
        let _ = self.tx.try_send(TxCmd::Shutdown);
        self.stop.store(true, Ordering::Release);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for ClientLink {
    fn drop(&mut self) {
        self.stop_threads();
    }
}

fn apply(session: &mut ClientSession, cmd: TxCmd, now: u64, status: &LinkStatus) -> bool {
    match cmd {
        TxCmd::Motion(dx, dy) => session.on_motion(dx, dy),
        TxCmd::Wheel(v, h) => session.on_wheel(v, h),
        TxCmd::Abs(x, y) => session.on_abs(x, y),
        TxCmd::Reliable(ev) => {
            if session.push_reliable(ev).is_err() {
                status.queue_overflow.fetch_add(1, Ordering::Relaxed);
            }
        }
        TxCmd::Rx(info) => {
            session.on_rx(info, now);
            status.alive.store(true, Ordering::Release);
        }
        TxCmd::Shutdown => return false,
    }
    true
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
        if let Ok(n) = seal_packet(cipher, &h, &p, scratch, out) {
            if let Some(pkt) = out.get(..n) {
                // A failed send is equivalent to a lost packet: the protocol
                // recovers (cumulative motion, redundant reliable events).
                let _ = socket.send(pkt);
            }
        }
    }
}

fn tx_loop(
    socket: &UdpSocket,
    cipher: &dyn PacketCipher,
    session_id: u16,
    opts: ClientOptions,
    rx: &Receiver<TxCmd>,
    status: &LinkStatus,
) {
    let mut session = ClientSession::new(session_id, opts.timing, now_us());
    let mut scratch = [0u8; MAX_PAYLOAD];
    let mut out = [0u8; MAX_PACKET];
    let mut running = true;

    while running {
        let deadline = session.next_deadline();
        let now = now_us();
        let first = if opts.busy_poll {
            loop {
                match rx.try_recv() {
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
            rx.try_recv().ok()
        } else {
            match rx.recv_timeout(Duration::from_micros(deadline - now)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(TxCmd::Shutdown),
            }
        };

        let now = now_us();
        if let Some(cmd) = first {
            running = apply(&mut session, cmd, now, status);
            // Drain whatever queued up meanwhile: natural batching under load.
            let mut budget = 256;
            while running && budget > 0 {
                match rx.try_recv() {
                    Ok(c) => running = apply(&mut session, c, now, status),
                    Err(_) => break,
                }
                budget -= 1;
            }
        }
        if !running {
            let _ = session.push_reliable(ReliableEvent::Bye);
        }
        flush(socket, cipher, &mut session, now, &mut scratch, &mut out);

        let st = session.stats();
        status.srtt_us.store(st.srtt_us, Ordering::Relaxed);
        status.packets_sent.store(st.packets, Ordering::Relaxed);
        status.retransmits.store(st.retransmits, Ordering::Relaxed);
        if session.is_timed_out(now) {
            break;
        }
    }
}

fn rx_loop(
    socket: &UdpSocket,
    cipher: &dyn PacketCipher,
    tx: &Sender<TxCmd>,
    status: &LinkStatus,
    stop: &AtomicBool,
) {
    let mut buf = [0u8; RECV_BUF];
    let mut scratch = [0u8; MAX_PAYLOAD];
    let mut replay = ReplayWindow::new();
    while !stop.load(Ordering::Acquire) {
        let n = match socket.recv(&mut buf) {
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                        // ICMP port unreachable while the host is down.
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        let Some(pkt) = buf.get(..n) else { continue };
        match open_packet(cipher, &mut replay, pkt, &mut scratch) {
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
    fn on_session_start(&mut self, peer: SocketAddr, session: u16);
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
}

/// Run the host loop until `stop` is set. Blocking; call from a dedicated thread.
///
/// Without a handshake layer, a new session id from any address replaces an
/// idle/ended session. The Noise layer (Fase 7) restricts this to paired peers.
pub fn run_host<H: HostHandler>(
    socket: &UdpSocket,
    cipher: &dyn PacketCipher,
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
    let mut buf = [0u8; RECV_BUF];
    let mut scratch = [0u8; MAX_PAYLOAD];
    let mut scratch_tx = [0u8; MAX_PAYLOAD];
    let mut out = [0u8; MAX_PACKET];
    let mut active: Option<Active> = None;
    let mut last_tick = now_us();

    let end = |active: &mut Option<Active>, handler: &mut H, reason: EndReason| {
        if active.take().is_some() {
            handler.on_session_end(reason);
            status.active.store(false, Ordering::Release);
        }
    };

    while !stop.load(Ordering::Acquire) {
        let recv = socket.recv_from(&mut buf);
        let now = now_us();
        match recv {
            Ok((n, peer)) => {
                if let Some(pkt) = buf.get(..n) {
                    handle_host_packet(
                        pkt,
                        peer,
                        now,
                        cipher,
                        &mut active,
                        handler,
                        &mut scratch,
                        status,
                        opts.timeout_us,
                    );
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                ) =>
            {
                if opts.busy_poll {
                    std::hint::spin_loop();
                }
            }
            Err(e) => {
                end(&mut active, handler, EndReason::Shutdown);
                return Err(e);
            }
        }

        if let Some(a) = active.as_mut() {
            while let Some((h, p)) = a.session.poll() {
                if let Ok(n) = seal_packet(cipher, &h, &p, &mut scratch_tx, &mut out) {
                    if let Some(pkt) = out.get(..n) {
                        let _ = socket.send_to(pkt, a.peer);
                    }
                }
            }
        }
        // Housekeeping at most every tick.
        if now.saturating_sub(last_tick) >= 10_000 {
            last_tick = now;
            if active.as_ref().is_some_and(|a| a.session.is_timed_out(now)) {
                end(&mut active, handler, EndReason::Timeout);
            }
        }
    }
    end(&mut active, handler, EndReason::Shutdown);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn handle_host_packet<H: HostHandler>(
    pkt: &[u8],
    peer: SocketAddr,
    now: u64,
    cipher: &dyn PacketCipher,
    active: &mut Option<Active>,
    handler: &mut H,
    scratch: &mut [u8; MAX_PAYLOAD],
    status: &HostStatus,
    timeout_us: u64,
) {
    if pkt.len() < HEADER_LEN {
        status.rejected.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let Ok((hdr, _)) = Header::decode(pkt) else {
        status.rejected.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let same = active
        .as_ref()
        .is_some_and(|a| a.peer == peer && a.session.session() == hdr.session);
    if !same {
        // Only take over an idle/ended slot. Unauthenticated until Fase 7.
        let can_replace = active.as_ref().is_none_or(|a| a.session.is_timed_out(now));
        if !can_replace {
            status.rejected.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let mut probe = ReplayWindow::new();
        let mut tmp = [0u8; MAX_PAYLOAD];
        if open_packet(cipher, &mut probe, pkt, &mut tmp).is_err() {
            status.rejected.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if active.take().is_some() {
            handler.on_session_end(EndReason::Replaced);
        }
        *active = Some(Active {
            peer,
            session: HostSession::new(hdr.session, timeout_us, now),
            replay: ReplayWindow::new(),
        });
        handler.on_session_start(peer, hdr.session);
        status.active.store(true, Ordering::Release);
    }
    let Some(a) = active.as_mut() else { return };
    match open_packet(cipher, &mut a.replay, pkt, scratch) {
        Ok((h, p)) => {
            status.packets.fetch_add(1, Ordering::Relaxed);
            let mut w = ByeWatch {
                inner: handler,
                bye: false,
            };
            a.session.on_payload(h.packet_no, &p, now, &mut w);
            if w.bye {
                // ACK the BYE is pointless; just end.
                *active = None;
                handler.on_session_end(EndReason::Bye);
                status.active.store(false, Ordering::Release);
            }
        }
        Err(_) => {
            status.rejected.fetch_add(1, Ordering::Relaxed);
        }
    }
}
