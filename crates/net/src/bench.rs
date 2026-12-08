//! End-to-end loopback latency harness: synthetic capture → TX thread →
//! seal → UDP → host thread → open → decode → sink (the injector stand-in).
//!
//! Each motion event is `dx = 1`, so the host's cumulative total identifies
//! the event and its send timestamp. Reliable (key) events are measured the
//! same way through their own counter.

use std::io;
use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use inputlink_core::clock::now_ns;
use inputlink_core::{KeyCode, ReliableEvent};

use crate::handshake::{Acceptor, Connector};
use crate::link::{
    ClientLink, ClientOptions, EndReason, HostHandler, HostOptions, HostStatus, ThreadInit, TxCmd,
    run_host,
};
use crate::session::HostSink;

/// Percentile summary in nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    /// Samples measured.
    pub samples: usize,
    /// Median.
    pub p50: u64,
    /// 99th percentile.
    pub p99: u64,
    /// 99.9th percentile.
    pub p999: u64,
    /// Worst case.
    pub max: u64,
    /// Mean.
    pub mean: u64,
}

impl Summary {
    /// Summarize (sorts in place).
    pub fn from_samples(v: &mut [u64]) -> Self {
        if v.is_empty() {
            return Self::default();
        }
        v.sort_unstable();
        let pick = |q: f64| -> u64 {
            let i = ((v.len() as f64 - 1.0) * q).round() as usize;
            v.get(i).copied().unwrap_or(0)
        };
        let sum: u128 = v.iter().map(|&x| u128::from(x)).sum();
        Self {
            samples: v.len(),
            p50: pick(0.50),
            p99: pick(0.99),
            p999: pick(0.999),
            max: v.last().copied().unwrap_or(0),
            mean: u64::try_from(sum / v.len() as u128).unwrap_or(u64::MAX),
        }
    }
}

impl core::fmt::Display for Summary {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let us = |ns: u64| ns as f64 / 1000.0;
        write!(
            f,
            "n={:<7} p50={:>8.1}µs p99={:>8.1}µs p99.9={:>8.1}µs max={:>8.1}µs mean={:>8.1}µs",
            self.samples,
            us(self.p50),
            us(self.p99),
            us(self.p999),
            us(self.max),
            us(self.mean)
        )
    }
}

/// Benchmark parameters.
#[derive(Clone, Copy, Debug)]
pub struct E2eParams {
    /// Motion events to generate.
    pub events: usize,
    /// Generation rate (mouse polling rate).
    pub rate_hz: u32,
    /// One key down/up pair every N motion events (0 = none).
    pub key_every: usize,
    /// Link options (coalescing, busy-poll…).
    pub client: ClientOptions,
    /// Host busy-poll.
    pub host_busy_poll: bool,
}

impl Default for E2eParams {
    fn default() -> Self {
        Self {
            events: 20_000,
            rate_hz: 1000,
            key_every: 20,
            client: ClientOptions::default(),
            host_busy_poll: false,
        }
    }
}

/// Benchmark result.
#[derive(Clone, Copy, Debug, Default)]
pub struct E2eReport {
    /// Motion event → host sink latency.
    pub motion: Summary,
    /// Key event → host sink latency.
    pub keys: Summary,
    /// Motion events that arrived merged with others (coalesced or lost).
    pub merged: u64,
    /// Smoothed RTT seen by the client (µs).
    pub srtt_us: u64,
    /// Packets sent by the client.
    pub packets: u64,
}

struct BenchSink {
    motion_sent: Arc<Vec<AtomicU64>>,
    key_sent: Arc<Vec<AtomicU64>>,
    total: usize,
    keys: usize,
    motion_lat: Vec<u64>,
    key_lat: Vec<u64>,
    merged: u64,
}

impl HostSink for BenchSink {
    #[inline]
    fn motion(&mut self, dx: i32, _dy: i32) {
        let t = now_ns();
        let step = usize::try_from(dx).unwrap_or(0);
        if step != 1 {
            self.merged += 1;
        }
        self.total += step;
        if let Some(s) = self.motion_sent.get(self.total) {
            let sent = s.load(Ordering::Acquire);
            if sent != 0 && self.motion_lat.len() < self.motion_lat.capacity() {
                self.motion_lat.push(t.saturating_sub(sent));
            }
        }
    }
    fn abs(&mut self, _x: u16, _y: u16) {}
    fn wheel(&mut self, _v: i32, _h: i32) {}
    #[inline]
    fn reliable(&mut self, ev: ReliableEvent) {
        let t = now_ns();
        if matches!(ev, ReliableEvent::KeyDown(_) | ReliableEvent::KeyUp(_)) {
            self.keys += 1;
            if let Some(s) = self.key_sent.get(self.keys) {
                let sent = s.load(Ordering::Acquire);
                if sent != 0 && self.key_lat.len() < self.key_lat.capacity() {
                    self.key_lat.push(t.saturating_sub(sent));
                }
            }
        }
    }
}

impl HostHandler for BenchSink {
    fn on_session_start(&mut self, _p: std::net::SocketAddr, _s: u16, _c: &str) {}
    fn on_session_end(&mut self, _r: EndReason) {}
}

/// Run the loopback benchmark with the given handshake pair.
pub fn run_e2e<C: Connector, A: Acceptor + 'static>(
    p: E2eParams,
    connector: C,
    mut acceptor: A,
    init: Option<ThreadInit>,
) -> io::Result<E2eReport> {
    let host_sock = UdpSocket::bind("127.0.0.1:0")?;
    let host_addr = host_sock.local_addr()?;
    let nkeys = p.events.checked_div(p.key_every).map_or(0, |k| 2 * (k + 1));
    let motion_sent: Arc<Vec<AtomicU64>> =
        Arc::new((0..=p.events + 1).map(|_| AtomicU64::new(0)).collect());
    let key_sent: Arc<Vec<AtomicU64>> =
        Arc::new((0..=nkeys + 1).map(|_| AtomicU64::new(0)).collect());

    let stop = Arc::new(AtomicBool::new(false));
    let host_thread = {
        let stop = Arc::clone(&stop);
        let mut sink = BenchSink {
            motion_sent: Arc::clone(&motion_sent),
            key_sent: Arc::clone(&key_sent),
            total: 0,
            keys: 0,
            motion_lat: Vec::with_capacity(p.events),
            key_lat: Vec::with_capacity(nkeys),
            merged: 0,
        };
        let init = init.clone();
        let opts = HostOptions {
            busy_poll: p.host_busy_poll,
            ..HostOptions::default()
        };
        std::thread::Builder::new()
            .name("bench-host".into())
            .spawn(move || {
                if let Some(f) = init {
                    f("host");
                }
                let status = HostStatus::default();
                let r = run_host(&host_sock, &mut acceptor, opts, &mut sink, &stop, &status);
                (r, sink)
            })?
    };

    let client_sock = UdpSocket::bind("127.0.0.1:0")?;
    let link = ClientLink::start(client_sock, vec![host_addr], connector, p.client, init)?;
    let tx = link.sender();

    // Wait for the session and let the first ping/pong settle.
    for _ in 0..300 {
        if link.status().alive.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !link.status().alive.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "no se pudo conectar al host de bench",
        ));
    }
    std::thread::sleep(Duration::from_millis(20));

    let period_ns = 1_000_000_000u64 / u64::from(p.rate_hz.max(1));
    let mut next = now_ns();
    let mut key_idx = 0usize;
    let key = KeyCode::keyboard(0x04);
    for i in 0..p.events {
        while now_ns() < next {
            std::hint::spin_loop();
        }
        next += period_ns;
        if let Some(s) = motion_sent.get(i + 1) {
            s.store(now_ns(), Ordering::Release);
        }
        if tx.send(TxCmd::Motion(1, 0)).is_err() {
            break;
        }
        if p.key_every != 0 && i % p.key_every == p.key_every / 2 {
            let ev = if key_idx.is_multiple_of(2) {
                ReliableEvent::KeyDown(key)
            } else {
                ReliableEvent::KeyUp(key)
            };
            key_idx += 1;
            if let Some(s) = key_sent.get(key_idx) {
                s.store(now_ns(), Ordering::Release);
            }
            if tx.send(TxCmd::Reliable(ev)).is_err() {
                break;
            }
        }
    }
    std::thread::sleep(Duration::from_millis(100));
    let srtt_us = link.status().srtt_us.load(Ordering::Relaxed);
    let packets = link.status().packets_sent.load(Ordering::Relaxed);
    link.shutdown();
    stop.store(true, Ordering::Release);
    let (r, mut sink) = host_thread
        .join()
        .map_err(|_| io::Error::other("host thread panicked"))?;
    r?;
    Ok(E2eReport {
        motion: Summary::from_samples(&mut sink.motion_lat),
        keys: Summary::from_samples(&mut sink.key_lat),
        merged: sink.merged,
        srtt_us,
        packets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        let mut v: Vec<u64> = (1..=1000).collect();
        let s = Summary::from_samples(&mut v);
        assert_eq!(s.p50, 501);
        assert_eq!(s.p99, 990);
        assert_eq!(s.p999, 999);
        assert_eq!(s.max, 1000);
        assert_eq!(Summary::from_samples(&mut []), Summary::default());
    }
}
