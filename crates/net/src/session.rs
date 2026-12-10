//! Pure protocol state machines. No sockets, no clocks: `now` (µs) is passed in
//! and packets are returned, so every behaviour is unit-testable.
//!
//! * [`ClientSession`]: motion accumulation + coalescing, reliable queue with
//!   redundancy + cumulative ACK, retransmission timer, heartbeat, RTT.
//! * [`HostSession`]: reliable in-order delivery, cumulative-motion diffing,
//!   out-of-order motion rejection, ACK/PONG generation, liveness.

use inputlink_core::codec::{Header, MAX_RELIABLE, Pads, PayloadIn, PayloadOut, kind};
use inputlink_core::{PadState, ReliableEvent};

/// `a - b` in serial-number arithmetic (wrapping u32).
#[inline]
pub(crate) const fn seq_diff(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b) as i32
}

/// Timing knobs (µs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// Minimum spacing between motion packets. 0 = send every event.
    pub coalesce_us: u64,
    /// Heartbeat (ping) interval.
    pub heartbeat_us: u64,
    /// Peer considered dead after this much silence.
    pub timeout_us: u64,
    /// Retransmission timeout lower bound.
    pub rto_min_us: u64,
    /// Retransmission timeout upper bound.
    pub rto_max_us: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            coalesce_us: 0,
            heartbeat_us: 100_000,
            timeout_us: 350_000,
            rto_min_us: 2_000,
            rto_max_us: 50_000,
        }
    }
}

/// What the RX side learned from one packet, forwarded to the TX owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RxInfo {
    /// Cumulative ACK.
    pub ack: Option<u32>,
    /// Pong echo of our ping timestamp.
    pub pong: Option<u64>,
    /// Peer ping timestamp to echo.
    pub ping: Option<u64>,
}

impl RxInfo {
    /// Extract from a decoded payload.
    pub fn from_payload(p: &PayloadIn<'_>) -> Self {
        Self {
            ack: p.ack,
            pong: p.pong,
            ping: p.ping,
        }
    }
}

/// Reliable events kept until ACKed (only the oldest [`MAX_RELIABLE`] go
/// in each packet; the run stays contiguous).
pub const QUEUE_CAP: usize = 256;

/// The reliable queue is full: the peer has not ACKed [`QUEUE_CAP`] events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueFull;

/// Client counters (read by stats/bench).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientStats {
    /// Packets produced.
    pub packets: u64,
    /// Packets sent only because of the retransmission timer.
    pub retransmits: u64,
    /// Smoothed RTT (µs), 0 = unknown.
    pub srtt_us: u64,
    /// Last RTT sample (µs).
    pub rtt_last_us: u64,
}

/// Client (controller) side.
#[derive(Clone, Debug)]
pub struct ClientSession {
    t: Timing,
    session: u16,
    packet_no: u64,

    cum_rel: (i32, i32),
    sent_rel: (i32, i32),
    cum_wheel: (i32, i32),
    sent_wheel: (i32, i32),
    abs: (u16, u16),
    abs_dirty: bool,
    abs_used: bool,
    last_motion_tx: u64,
    /// One redundant "tail" packet after a motion burst repairs a lost last
    /// motion packet within ~RTO instead of at the next heartbeat.
    tail_due: Option<u64>,
    /// Latest gamepad states; carried in every packet while present.
    pads: Pads,
    pads_dirty: bool,

    queue: [ReliableEvent; QUEUE_CAP],
    qlen: usize,
    first_seq: u32,
    rel_dirty: bool,
    last_rel_tx: u64,

    last_tx: u64,
    last_rx: u64,
    last_ping: u64,
    pending_pong: Option<u64>,
    stats: ClientStats,
}

impl ClientSession {
    /// New session starting at `now`.
    pub fn new(session: u16, t: Timing, now: u64) -> Self {
        Self {
            t,
            session,
            packet_no: 0,
            cum_rel: (0, 0),
            sent_rel: (0, 0),
            cum_wheel: (0, 0),
            sent_wheel: (0, 0),
            abs: (0, 0),
            abs_dirty: false,
            abs_used: false,
            last_motion_tx: 0,
            tail_due: None,
            pads: Pads::default(),
            pads_dirty: false,
            queue: [ReliableEvent::ReleaseAll; QUEUE_CAP],
            qlen: 0,
            first_seq: 1,
            rel_dirty: false,
            last_rel_tx: now,
            last_tx: now,
            last_rx: now,
            // Ping right away so RTT and liveness are known quickly.
            last_ping: now.saturating_sub(t.heartbeat_us),
            pending_pong: None,
            stats: ClientStats::default(),
        }
    }

    /// Session id.
    pub fn session(&self) -> u16 {
        self.session
    }

    /// Counters.
    pub fn stats(&self) -> ClientStats {
        self.stats
    }

    /// Change the coalescing interval at runtime.
    pub fn set_coalesce_us(&mut self, us: u64) {
        self.t.coalesce_us = us;
    }

    /// Reliable events queued but not yet sent once.
    #[inline]
    pub fn has_unsent_reliable(&self) -> bool {
        self.rel_dirty
    }

    /// Events waiting for ACK.
    pub fn unacked(&self) -> usize {
        self.qlen
    }

    /// Accumulate relative motion (already sensitivity-scaled).
    #[inline]
    pub fn on_motion(&mut self, dx: i32, dy: i32) {
        self.cum_rel.0 = self.cum_rel.0.wrapping_add(dx);
        self.cum_rel.1 = self.cum_rel.1.wrapping_add(dy);
    }

    /// Accumulate wheel.
    #[inline]
    pub fn on_wheel(&mut self, v: i32, h: i32) {
        self.cum_wheel.0 = self.cum_wheel.0.wrapping_add(v);
        self.cum_wheel.1 = self.cum_wheel.1.wrapping_add(h);
    }

    /// Latest absolute position (latest wins).
    #[inline]
    pub fn on_abs(&mut self, x: u16, y: u16) {
        self.abs = (x, y);
        self.abs_dirty = true;
        self.abs_used = true;
    }

    /// Latest state of gamepad `slot` (`None` = gone: stop sending it).
    #[inline]
    pub fn on_pad(&mut self, slot: u8, state: Option<PadState>) {
        let i = usize::from(slot);
        let Some(s) = self.pads.state.get_mut(i) else {
            return;
        };
        let bit = 1u8 << i;
        match state {
            Some(st) => {
                if self.pads.mask & bit == 0 || *s != st {
                    *s = st;
                    self.pads.mask |= bit;
                    self.pads_dirty = true;
                }
            }
            None => {
                if self.pads.mask & bit != 0 {
                    *s = PadState::NEUTRAL;
                    self.pads.mask &= !bit;
                    self.pads_dirty = true;
                }
            }
        }
    }

    /// Queue a reliable event; it goes out on the next `poll`.
    #[inline]
    pub fn push_reliable(&mut self, ev: ReliableEvent) -> Result<(), QueueFull> {
        let slot = self.queue.get_mut(self.qlen).ok_or(QueueFull)?;
        *slot = ev;
        self.qlen += 1;
        self.rel_dirty = true;
        Ok(())
    }

    /// Feed what the RX thread decoded.
    pub fn on_rx(&mut self, info: RxInfo, now: u64) {
        self.last_rx = now;
        if let Some(ack) = info.ack {
            self.on_ack(ack);
        }
        if let Some(t) = info.pong {
            let sample = now.saturating_sub(t);
            self.stats.rtt_last_us = sample;
            self.stats.srtt_us = if self.stats.srtt_us == 0 {
                sample
            } else {
                (self.stats.srtt_us * 7 + sample) / 8
            };
        }
        if let Some(t) = info.ping {
            self.pending_pong = Some(t);
        }
    }

    fn on_ack(&mut self, ack: u32) {
        // Number of queued events covered by this ACK.
        let covered = seq_diff(ack, self.first_seq).saturating_add(1);
        if covered <= 0 {
            return;
        }
        let n = (covered as usize).min(self.qlen);
        self.queue.copy_within(n..self.qlen, 0);
        self.qlen -= n;
        self.first_seq = self.first_seq.wrapping_add(n as u32);
    }

    #[inline]
    fn motion_pending(&self) -> bool {
        self.cum_rel != self.sent_rel
            || self.cum_wheel != self.sent_wheel
            || self.abs_dirty
            || self.pads_dirty
    }

    /// Current retransmission timeout.
    #[inline]
    pub fn rto_us(&self) -> u64 {
        let base = if self.stats.srtt_us == 0 {
            self.t.rto_min_us * 2
        } else {
            self.stats.srtt_us * 2
        };
        base.clamp(self.t.rto_min_us, self.t.rto_max_us)
    }

    /// No packet received for longer than the timeout.
    #[inline]
    pub fn is_timed_out(&self, now: u64) -> bool {
        now.saturating_sub(self.last_rx) > self.t.timeout_us
    }

    /// Earliest absolute time (µs) at which `poll` may have something to do.
    pub fn next_deadline(&self) -> u64 {
        let mut d = self.last_ping + self.t.heartbeat_us;
        d = d.min(self.last_rx + self.t.timeout_us + 1);
        if self.qlen > 0 {
            d = d.min(self.last_rel_tx + self.rto_us());
        }
        if self.motion_pending() {
            d = d.min(self.last_motion_tx + self.t.coalesce_us);
        }
        if let Some(t) = self.tail_due {
            d = d.min(t);
        }
        if self.rel_dirty || self.pending_pong.is_some() {
            d = 0;
        }
        d
    }

    /// Produce the next packet, if one is due.
    pub fn poll(&mut self, now: u64) -> Option<(Header, PayloadOut<'_>)> {
        let motion_pending = self.motion_pending();
        let motion_due = motion_pending
            && (self.t.coalesce_us == 0
                || now.saturating_sub(self.last_motion_tx) >= self.t.coalesce_us
                || self.rel_dirty);
        let retransmit_due = self.qlen > 0
            && !self.rel_dirty
            && now.saturating_sub(self.last_rel_tx) >= self.rto_us();
        let ping_due = now.saturating_sub(self.last_ping) >= self.t.heartbeat_us;
        let tail_due = !motion_pending && self.tail_due.is_some_and(|t| now >= t);

        if !(motion_due
            || tail_due
            || self.rel_dirty
            || retransmit_due
            || ping_due
            || self.pending_pong.is_some())
        {
            return None;
        }

        // Every packet carries the current cumulative totals (8 B each), so any
        // packet repairs a lost motion packet; the host ignores zero deltas.
        let mut p = PayloadOut::default();
        if self.cum_rel != (0, 0) || self.sent_rel != (0, 0) {
            p.rel = Some(self.cum_rel);
        }
        if self.cum_wheel != (0, 0) || self.sent_wheel != (0, 0) {
            p.wheel = Some(self.cum_wheel);
        }
        if self.abs_used {
            p.abs = Some(self.abs);
        }
        if self.pads.mask != 0 {
            p.pads = Some(self.pads);
        }
        if motion_pending {
            self.sent_rel = self.cum_rel;
            self.sent_wheel = self.cum_wheel;
            self.abs_dirty = false;
            self.pads_dirty = false;
            self.last_motion_tx = now;
            self.tail_due = Some(now + self.rto_us());
        } else if tail_due {
            self.tail_due = None;
        }
        if self.qlen > 0 {
            if retransmit_due && !motion_due && !ping_due && self.pending_pong.is_none() {
                self.stats.retransmits += 1;
            }
            self.last_rel_tx = now;
            self.rel_dirty = false;
        }
        if ping_due {
            p.ping = Some(now);
            self.last_ping = now;
        }
        p.pong = self.pending_pong.take();
        self.last_tx = now;
        self.packet_no += 1;
        self.stats.packets += 1;
        let h = Header {
            kind: kind::DATA,
            session: self.session,
            packet_no: self.packet_no,
        };
        if let Some(q) = self.queue.get(..self.qlen.min(MAX_RELIABLE))
            && !q.is_empty()
        {
            p.reliable = Some((self.first_seq, q));
        }
        Some((h, p))
    }
}

/// Receives decoded input on the host and injects it.
pub trait HostSink {
    /// Relative motion delta.
    fn motion(&mut self, dx: i32, dy: i32);
    /// Absolute position (0..=65535 on both axes).
    fn abs(&mut self, x: u16, y: u16);
    /// Wheel delta (1/120 notch).
    fn wheel(&mut self, v: i32, h: i32);
    /// Reliable event, in order, exactly once.
    fn reliable(&mut self, ev: ReliableEvent);
    /// Latest state of gamepad `slot`, from every packet that carries it
    /// (not deduplicated: the sink compares with what it applied).
    fn pad(&mut self, slot: u8, state: PadState) {
        let _ = (slot, state);
    }
}

/// Host counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostStats {
    /// DATA packets accepted.
    pub packets: u64,
    /// Motion sections dropped because a newer one was already applied.
    pub stale_motion: u64,
    /// Reliable events received again (redundancy) and skipped.
    pub dup_reliable: u64,
}

/// Host (target) side.
#[derive(Clone, Debug)]
pub struct HostSession {
    session: u16,
    timeout_us: u64,
    packet_no: u64,
    last_rel_pkt: u64,
    cum_rel: (i32, i32),
    last_wheel_pkt: u64,
    cum_wheel: (i32, i32),
    last_abs_pkt: u64,
    last_abs: Option<(u16, u16)>,
    last_pads_pkt: u64,
    expected: u32,
    ack_dirty: bool,
    pending_pong: Option<u64>,
    last_rx: u64,
    stats: HostStats,
}

impl HostSession {
    /// New session at `now`.
    pub fn new(session: u16, timeout_us: u64, now: u64) -> Self {
        Self {
            session,
            timeout_us,
            packet_no: 0,
            last_rel_pkt: 0,
            cum_rel: (0, 0),
            last_wheel_pkt: 0,
            cum_wheel: (0, 0),
            last_abs_pkt: 0,
            last_abs: None,
            last_pads_pkt: 0,
            expected: 1,
            ack_dirty: false,
            pending_pong: None,
            last_rx: now,
            stats: HostStats::default(),
        }
    }

    /// Session id.
    pub fn session(&self) -> u16 {
        self.session
    }

    /// Counters.
    pub fn stats(&self) -> HostStats {
        self.stats
    }

    /// No packet for longer than the timeout.
    #[inline]
    pub fn is_timed_out(&self, now: u64) -> bool {
        now.saturating_sub(self.last_rx) > self.timeout_us
    }

    /// Apply an authenticated, replay-checked payload.
    pub fn on_payload<S: HostSink + ?Sized>(
        &mut self,
        packet_no: u64,
        p: &PayloadIn<'_>,
        now: u64,
        sink: &mut S,
    ) {
        self.last_rx = now;
        self.stats.packets += 1;

        if let Some(c) = p.rel {
            if packet_no > self.last_rel_pkt {
                let dx = c.0.wrapping_sub(self.cum_rel.0);
                let dy = c.1.wrapping_sub(self.cum_rel.1);
                self.cum_rel = c;
                self.last_rel_pkt = packet_no;
                if dx != 0 || dy != 0 {
                    sink.motion(dx, dy);
                }
            } else {
                self.stats.stale_motion += 1;
            }
        }
        if let Some((x, y)) = p.abs {
            if packet_no > self.last_abs_pkt {
                self.last_abs_pkt = packet_no;
                if self.last_abs != Some((x, y)) {
                    self.last_abs = Some((x, y));
                    sink.abs(x, y);
                }
            } else {
                self.stats.stale_motion += 1;
            }
        }
        if let Some(c) = p.wheel
            && packet_no > self.last_wheel_pkt
        {
            let v = c.0.wrapping_sub(self.cum_wheel.0);
            let h = c.1.wrapping_sub(self.cum_wheel.1);
            self.cum_wheel = c;
            self.last_wheel_pkt = packet_no;
            if v != 0 || h != 0 {
                sink.wheel(v, h);
            }
        }
        // Pad states before reliable events, like motion: the reliable run
        // only holds edges at or before this packet's state.
        if let Some(pads) = p.pads {
            if packet_no > self.last_pads_pkt {
                self.last_pads_pkt = packet_no;
                for (slot, st) in pads.iter() {
                    sink.pad(slot, st);
                }
            } else {
                self.stats.stale_motion += 1;
            }
        }
        if let Some(run) = p.reliable {
            self.ack_dirty = true;
            for (seq, ev) in run.iter() {
                let d = seq_diff(seq, self.expected);
                if d < 0 {
                    self.stats.dup_reliable += 1;
                } else if d == 0 {
                    self.expected = self.expected.wrapping_add(1);
                    sink.reliable(ev);
                } else {
                    // Gap: impossible with contiguous runs, wait for resend.
                    break;
                }
            }
        }
        if let Some(t) = p.ping {
            self.pending_pong = Some(t);
        }
    }

    /// Produce an ACK/PONG packet if one is due.
    pub fn poll(&mut self) -> Option<(Header, PayloadOut<'static>)> {
        if !self.ack_dirty && self.pending_pong.is_none() {
            return None;
        }
        let mut p = PayloadOut::default();
        if self.ack_dirty {
            p.ack = Some(self.expected.wrapping_sub(1));
            self.ack_dirty = false;
        }
        p.pong = self.pending_pong.take();
        self.packet_no += 1;
        Some((
            Header {
                kind: kind::DATA,
                session: self.session,
                packet_no: self.packet_no,
            },
            p,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inputlink_core::codec::MAX_PAYLOAD;
    use inputlink_core::{KeyCode, MouseButton};

    #[derive(Default)]
    struct Rec {
        motion: (i64, i64),
        wheel: (i64, i64),
        abs: Vec<(u16, u16)>,
        rel: Vec<ReliableEvent>,
        pads: Vec<(u8, PadState)>,
    }

    impl HostSink for Rec {
        fn motion(&mut self, dx: i32, dy: i32) {
            self.motion.0 += i64::from(dx);
            self.motion.1 += i64::from(dy);
        }
        fn abs(&mut self, x: u16, y: u16) {
            self.abs.push((x, y));
        }
        fn wheel(&mut self, v: i32, h: i32) {
            self.wheel.0 += i64::from(v);
            self.wheel.1 += i64::from(h);
        }
        fn reliable(&mut self, ev: ReliableEvent) {
            self.rel.push(ev);
        }
        fn pad(&mut self, slot: u8, state: PadState) {
            self.pads.push((slot, state));
        }
    }

    #[test]
    fn pad_state_rides_every_packet_and_rejects_stale() {
        use inputlink_core::PadButton;
        let mut c = ClientSession::new(1, Timing::default(), 1_000_000);
        let mut host = HostSession::new(1, 350_000, 1_000_000);
        let mut rec = Rec::default();
        let _ = c.poll(1_000_000); // initial ping
        let st = PadState {
            buttons: PadButton::A.bit(),
            lx: 1000,
            ..PadState::NEUTRAL
        };
        c.on_pad(2, Some(st));
        let (h, p) = c.poll(1_000_001).unwrap();
        let first = wire(h, p);
        assert_eq!(p.pads.unwrap().mask, 0b100);
        // Same state again: nothing new to send.
        c.on_pad(2, Some(st));
        assert!(c.poll(1_000_002).is_none());
        // A key press still carries the pad state (repairs a lost one).
        c.push_reliable(key(4)).unwrap();
        let (h, p) = c.poll(1_000_003).unwrap();
        let second = wire(h, p);
        assert_eq!(p.pads.unwrap().state[2], st);
        deliver(&mut host, &second, 1_000_010, &mut rec);
        deliver(&mut host, &first, 1_000_011, &mut rec); // reordered: stale
        assert_eq!(rec.pads, vec![(2, st)]);
        // Gone: no longer sent.
        c.on_pad(2, None);
        let (_, p) = c.poll(1_000_020).unwrap();
        assert!(p.pads.is_none());
        c.on_pad(9, Some(st)); // out of range: ignored
        assert!(c.poll(1_000_021).is_none());
    }

    /// Encode→decode a polled packet, like the wire does.
    fn wire(h: Header, p: PayloadOut<'_>) -> (u64, Vec<u8>) {
        let mut buf = [0u8; MAX_PAYLOAD];
        let n = p.encode(&mut buf).unwrap();
        (h.packet_no, buf[..n].to_vec())
    }

    fn deliver(host: &mut HostSession, pkt: &(u64, Vec<u8>), now: u64, sink: &mut Rec) {
        let p = PayloadIn::decode(&pkt.1).unwrap();
        host.on_payload(pkt.0, &p, now, sink);
    }

    fn host_to_client(host: &mut HostSession, client: &mut ClientSession, now: u64) {
        while let Some((h, p)) = host.poll() {
            let pkt = wire(h, p);
            let d = PayloadIn::decode(&pkt.1).unwrap();
            client.on_rx(RxInfo::from_payload(&d), now);
        }
    }

    fn key(n: u8) -> ReliableEvent {
        ReliableEvent::KeyDown(KeyCode::keyboard(n))
    }

    #[test]
    fn motion_sent_immediately_without_coalescing() {
        let mut c = ClientSession::new(1, Timing::default(), 1_000_000);
        let _ = c.poll(1_000_000); // initial ping
        c.on_motion(3, -2);
        let (h, p) = c.poll(1_000_001).unwrap();
        assert_eq!(p.rel, Some((3, -2)));
        assert_eq!(h.packet_no, 2);
        assert!(c.poll(1_000_002).is_none());
    }

    #[test]
    fn coalescing_leading_edge_then_rate_limited() {
        let t = Timing {
            coalesce_us: 1000,
            ..Timing::default()
        };
        let mut c = ClientSession::new(1, t, 10_000_000);
        let _ = c.poll(10_000_000);
        let t0 = 10_005_000;
        c.on_motion(1, 0);
        assert_eq!(c.poll(t0).unwrap().1.rel, Some((1, 0)), "leading edge");
        c.on_motion(1, 0);
        assert!(c.poll(t0 + 100).is_none());
        c.on_motion(1, 0);
        assert!(c.poll(t0 + 999).is_none());
        assert_eq!(c.next_deadline(), t0 + 1000);
        assert_eq!(c.poll(t0 + 1000).unwrap().1.rel, Some((3, 0)));
    }

    #[test]
    fn click_flushes_pending_motion_in_same_packet() {
        let t = Timing {
            coalesce_us: 5000,
            ..Timing::default()
        };
        let mut c = ClientSession::new(1, t, 10_000_000);
        let _ = c.poll(10_000_000);
        c.on_motion(1, 1);
        let _ = c.poll(10_000_001);
        c.on_motion(5, 5);
        c.push_reliable(ReliableEvent::ButtonDown(MouseButton::Left))
            .unwrap();
        let (_, p) = c.poll(10_000_002).unwrap();
        assert_eq!(p.rel, Some((6, 6)));
        assert_eq!(p.reliable.unwrap().1.len(), 1);
    }

    #[test]
    fn lost_motion_recovered_by_next_packet() {
        let now = 1_000_000;
        let mut c = ClientSession::new(1, Timing::default(), now);
        let mut h = HostSession::new(1, 350_000, now);
        let mut sink = Rec::default();
        let _ = c.poll(now);
        c.on_motion(10, 0);
        let _lost = c.poll(now + 1).map(|(h, p)| wire(h, p));
        c.on_motion(5, 1);
        let pkt = c.poll(now + 2).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &pkt, now + 2, &mut sink);
        assert_eq!(sink.motion, (15, 1));
    }

    #[test]
    fn lost_last_motion_repaired_by_tail_packet() {
        let now = 1_000_000;
        let mut c = ClientSession::new(1, Timing::default(), now);
        let mut h = HostSession::new(1, 350_000, now);
        let mut sink = Rec::default();
        let _ = c.poll(now);
        c.on_motion(7, 7);
        let _lost = c.poll(now + 1);
        assert!(c.poll(now + 2).is_none());
        let due = c.next_deadline();
        assert!(due <= now + 1 + c.rto_us());
        let pkt = c.poll(due).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &pkt, due, &mut sink);
        assert_eq!(sink.motion, (7, 7));
        // Only one tail per burst.
        assert!(c.poll(due + 1).is_none());
    }

    #[test]
    fn reordered_old_motion_is_ignored() {
        let now = 1_000_000;
        let mut c = ClientSession::new(1, Timing::default(), now);
        let mut h = HostSession::new(1, 350_000, now);
        let mut sink = Rec::default();
        let _ = c.poll(now);
        c.on_motion(1, 0);
        let p1 = c.poll(now + 1).map(|(h, p)| wire(h, p)).unwrap();
        c.on_motion(1, 0);
        let p2 = c.poll(now + 2).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &p2, now + 3, &mut sink);
        deliver(&mut h, &p1, now + 4, &mut sink);
        assert_eq!(sink.motion, (2, 0));
        assert_eq!(h.stats().stale_motion, 1);
    }

    #[test]
    fn wheel_and_abs() {
        let now = 1_000_000;
        let mut c = ClientSession::new(1, Timing::default(), now);
        let mut h = HostSession::new(1, 350_000, now);
        let mut sink = Rec::default();
        let _ = c.poll(now);
        c.on_wheel(120, 0);
        c.on_wheel(120, -30);
        c.on_abs(100, 200);
        c.on_abs(300, 400);
        let pkt = c.poll(now + 1).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &pkt, now + 1, &mut sink);
        assert_eq!(sink.wheel, (240, -30));
        assert_eq!(sink.abs, vec![(300, 400)]);
    }

    #[test]
    fn reliable_redundancy_recovers_loss_without_timer() {
        let now = 1_000_000;
        let mut c = ClientSession::new(1, Timing::default(), now);
        let mut h = HostSession::new(1, 350_000, now);
        let mut sink = Rec::default();
        let _ = c.poll(now);
        c.push_reliable(key(4)).unwrap();
        let _lost = c.poll(now + 1).map(|(h, p)| wire(h, p));
        c.push_reliable(key(5)).unwrap();
        let pkt = c.poll(now + 2).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &pkt, now + 2, &mut sink);
        assert_eq!(sink.rel, vec![key(4), key(5)]);
        host_to_client(&mut h, &mut c, now + 3);
        assert_eq!(c.unacked(), 0);
    }

    #[test]
    fn duplicates_delivered_once() {
        let now = 1_000_000;
        let mut c = ClientSession::new(1, Timing::default(), now);
        let mut h = HostSession::new(1, 350_000, now);
        let mut sink = Rec::default();
        let _ = c.poll(now);
        c.push_reliable(key(4)).unwrap();
        let a = c.poll(now + 1).map(|(h, p)| wire(h, p)).unwrap();
        c.push_reliable(key(5)).unwrap();
        let b = c.poll(now + 2).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &a, now + 3, &mut sink);
        deliver(&mut h, &b, now + 4, &mut sink);
        deliver(&mut h, &a, now + 5, &mut sink);
        assert_eq!(sink.rel, vec![key(4), key(5)]);
        assert_eq!(h.stats().dup_reliable, 2);
    }

    #[test]
    fn retransmit_after_rto_when_idle() {
        let now = 1_000_000;
        let mut c = ClientSession::new(1, Timing::default(), now);
        let _ = c.poll(now);
        c.push_reliable(key(4)).unwrap();
        let _lost = c.poll(now + 1);
        assert!(c.poll(now + 2).is_none());
        let rto = c.rto_us();
        assert_eq!(c.next_deadline(), now + 1 + rto);
        let (_, p) = c.poll(now + 1 + rto).unwrap();
        assert_eq!(p.reliable.unwrap().1, &[key(4)]);
        assert_eq!(c.stats().retransmits, 1);
    }

    #[test]
    fn queue_full_reports_error() {
        let mut c = ClientSession::new(1, Timing::default(), 0);
        for i in 0..QUEUE_CAP {
            c.push_reliable(key(i as u8)).unwrap();
        }
        let (_, p) = c.poll(1).unwrap();
        assert_eq!(p.reliable.unwrap().1.len(), MAX_RELIABLE, "per-packet cap");
        assert_eq!(c.push_reliable(key(1)), Err(QueueFull));
    }

    #[test]
    fn partial_ack_trims_front() {
        let mut c = ClientSession::new(1, Timing::default(), 0);
        for i in 0..5 {
            c.push_reliable(key(i)).unwrap();
        }
        c.on_rx(
            RxInfo {
                ack: Some(2),
                ..Default::default()
            },
            1,
        );
        assert_eq!(c.unacked(), 3);
        let (_, p) = c.poll(2).unwrap();
        let (first, evs) = p.reliable.unwrap();
        assert_eq!(first, 3);
        assert_eq!(evs, &[key(2), key(3), key(4)]);
        // Stale ACK is ignored.
        c.on_rx(
            RxInfo {
                ack: Some(1),
                ..Default::default()
            },
            3,
        );
        assert_eq!(c.unacked(), 3);
    }

    #[test]
    fn seq_wraparound() {
        let mut c = ClientSession::new(1, Timing::default(), 0);
        let mut h = HostSession::new(1, 350_000, 0);
        c.first_seq = u32::MAX - 1;
        h.expected = u32::MAX - 1;
        let mut sink = Rec::default();
        for i in 0..4 {
            c.push_reliable(key(i)).unwrap();
        }
        let pkt = c.poll(1).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &pkt, 1, &mut sink);
        assert_eq!(sink.rel.len(), 4);
        host_to_client(&mut h, &mut c, 2);
        assert_eq!(c.unacked(), 0);
        assert_eq!(c.first_seq, 2);
    }

    #[test]
    fn heartbeat_ping_pong_rtt_and_timeout() {
        let t = Timing::default();
        let mut c = ClientSession::new(1, t, 1_000_000);
        let mut h = HostSession::new(1, t.timeout_us, 1_000_000);
        let mut sink = Rec::default();
        let pkt = c.poll(1_000_000).map(|(h, p)| wire(h, p)).unwrap();
        deliver(&mut h, &pkt, 1_000_100, &mut sink);
        host_to_client(&mut h, &mut c, 1_000_250);
        assert_eq!(c.stats().rtt_last_us, 250);
        assert!(c.poll(1_000_300).is_none());
        assert!(c.poll(1_000_000 + t.heartbeat_us).is_some());
        assert!(!c.is_timed_out(1_000_250 + t.timeout_us));
        assert!(c.is_timed_out(1_000_251 + t.timeout_us));
        assert!(h.is_timed_out(1_000_101 + t.timeout_us));
    }

    #[test]
    fn client_answers_host_ping() {
        let mut c = ClientSession::new(1, Timing::default(), 1_000_000);
        let _ = c.poll(1_000_000);
        c.on_rx(
            RxInfo {
                ping: Some(42),
                ..Default::default()
            },
            1_000_001,
        );
        assert_eq!(c.next_deadline(), 0);
        assert_eq!(c.poll(1_000_002).unwrap().1.pong, Some(42));
    }
}
