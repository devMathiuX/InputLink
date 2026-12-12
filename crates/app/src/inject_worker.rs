//! Injection off the network thread.
//!
//! On Windows `SendInput` runs every low-level mouse/keyboard hook in the
//! system before it returns. A game or an anti-cheat that installs one and
//! answers late (FiveM, for example) can hold a single call for hundreds of
//! milliseconds. If that happened on the network thread, the host would stop
//! answering pings and the client would declare the connection lost.
//!
//! So the network thread only queues what it decoded ([`QueuedHost`]) and a
//! dedicated thread ([`InjectWorker`]) injects it. While the injector is
//! stuck, motion, wheel and pad snapshots that pile up are merged (only the
//! sum / the latest state matters), so it catches up at once; keys, buttons
//! and session events keep their order and are never dropped.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use inputlink_core::{PadState, ReliableEvent};
use inputlink_net::{EndReason, HostHandler, HostSink};
use tracing::warn;

/// One call to replay on the injecting thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Relative motion.
    Motion(i32, i32),
    /// Absolute position.
    Abs(u16, u16),
    /// Wheel.
    Wheel(i32, i32),
    /// Gamepad snapshot.
    Pad(u8, PadState),
    /// Ordered event.
    Reliable(ReliableEvent),
    /// Session started.
    Start(SocketAddr, u16, String),
    /// Session ended.
    End(EndReason),
}

impl Op {
    /// Can be merged with a later op of the same kind.
    fn mergeable(&self) -> bool {
        matches!(
            self,
            Op::Motion(..) | Op::Abs(..) | Op::Wheel(..) | Op::Pad(..)
        )
    }
}

#[derive(Default)]
struct State {
    ops: VecDeque<Op>,
    stop: bool,
}

/// Queue between the network thread and the injecting thread.
#[derive(Default)]
pub struct InjectQueue {
    state: Mutex<State>,
    ready: Condvar,
}

impl InjectQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `op`, merging it into a pending op of the same kind when the
    /// result is the same (nothing ordered in between).
    pub fn push(&self, op: Op) {
        let mut st = self.lock();
        if op.mergeable() {
            for old in st.ops.iter_mut().rev() {
                if !old.mergeable() {
                    break;
                }
                match (&mut *old, &op) {
                    (Op::Motion(x, y), Op::Motion(dx, dy)) => {
                        *x = x.saturating_add(*dx);
                        *y = y.saturating_add(*dy);
                        return;
                    }
                    (Op::Wheel(v, h), Op::Wheel(dv, dh)) => {
                        *v = v.saturating_add(*dv);
                        *h = h.saturating_add(*dh);
                        return;
                    }
                    (Op::Abs(x, y), Op::Abs(nx, ny)) => {
                        (*x, *y) = (*nx, *ny);
                        return;
                    }
                    (Op::Pad(s, cur), Op::Pad(ns, new)) if s == ns => {
                        *cur = *new;
                        return;
                    }
                    _ => {}
                }
            }
        }
        st.ops.push_back(op);
        drop(st);
        self.ready.notify_one();
    }

    /// Wait for work; `false` once stopped and drained.
    fn take(&self, into: &mut Vec<Op>) -> bool {
        let mut st = self.lock();
        while st.ops.is_empty() && !st.stop {
            st = self.ready.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        into.extend(st.ops.drain(..));
        !into.is_empty() || !st.stop
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.ready.notify_all();
    }

    /// Ops waiting (tests).
    pub fn pending(&self) -> Vec<Op> {
        self.lock().ops.iter().cloned().collect()
    }
}

/// Network-side handler: queues everything for the injecting thread.
pub struct QueuedHost {
    q: Arc<InjectQueue>,
}

impl QueuedHost {
    /// Handler feeding `q`.
    pub fn new(q: Arc<InjectQueue>) -> Self {
        Self { q }
    }
}

impl HostSink for QueuedHost {
    #[inline]
    fn motion(&mut self, dx: i32, dy: i32) {
        self.q.push(Op::Motion(dx, dy));
    }
    #[inline]
    fn abs(&mut self, x: u16, y: u16) {
        self.q.push(Op::Abs(x, y));
    }
    #[inline]
    fn wheel(&mut self, v: i32, h: i32) {
        self.q.push(Op::Wheel(v, h));
    }
    #[inline]
    fn pad(&mut self, slot: u8, state: PadState) {
        self.q.push(Op::Pad(slot, state));
    }
    #[inline]
    fn reliable(&mut self, ev: ReliableEvent) {
        self.q.push(Op::Reliable(ev));
    }
}

impl HostHandler for QueuedHost {
    fn on_session_start(&mut self, peer: SocketAddr, session: u16, client: &str) {
        self.q.push(Op::Start(peer, session, client.to_owned()));
    }
    fn on_session_end(&mut self, reason: EndReason) {
        self.q.push(Op::End(reason));
    }
}

/// An injection call slower than this gets a warning.
const SLOW: Duration = Duration::from_millis(100);
/// At most one warning of each kind per this long.
const WARN_EVERY: Duration = Duration::from_secs(30);

/// Replays queued ops into a handler on its own thread.
pub struct InjectWorker {
    q: Arc<InjectQueue>,
    thread: Option<JoinHandle<()>>,
}

impl InjectWorker {
    /// Start the thread. `errors` reads the injector's failure counter.
    /// `init` runs first on the new thread (priority).
    pub fn spawn<H, E>(
        mut handler: H,
        errors: E,
        init: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<(Self, Arc<InjectQueue>)>
    where
        H: HostHandler + Send + 'static,
        E: Fn(&H) -> u64 + Send + 'static,
    {
        let q = Arc::new(InjectQueue::default());
        let thread = {
            let q = Arc::clone(&q);
            std::thread::Builder::new()
                .name("inputlink-inject".into())
                .spawn(move || {
                    init();
                    run(&q, &mut handler, &errors);
                    // `handler` drops here: HostSide releases everything.
                })?
        };
        Ok((
            Self {
                q: Arc::clone(&q),
                thread: Some(thread),
            },
            q,
        ))
    }

    /// Finish what is queued, then stop.
    pub fn stop(&mut self) {
        self.q.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for InjectWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run<H: HostHandler>(q: &InjectQueue, h: &mut H, errors: &impl Fn(&H) -> u64) {
    let mut batch = Vec::new();
    let mut seen_errors = errors(h);
    let mut warned_slow: Option<Instant> = None;
    let mut warned_err: Option<Instant> = None;
    let due = |w: Option<Instant>| w.is_none_or(|t| t.elapsed() >= WARN_EVERY);
    while q.take(&mut batch) {
        for op in batch.drain(..) {
            let t0 = Instant::now();
            apply(h, op);
            let took = t0.elapsed();
            if took >= SLOW && due(warned_slow) {
                warned_slow = Some(Instant::now());
                warn!(
                    ms = took.as_millis() as u64,
                    "inyectar entrada tardó mucho: algún programa (un juego o su \
                     antitrampas) la está frenando. La conexión sigue; el mouse \
                     puede ir a saltos mientras pase"
                );
            }
        }
        let e = errors(h);
        if e > seen_errors && due(warned_err) {
            warned_err = Some(Instant::now());
            warn!(
                fallidas = e - seen_errors,
                "el sistema rechazó entrada inyectada. Si el juego corre como \
                 administrador, abrí InputLink como administrador también"
            );
        }
        seen_errors = e;
    }
}

fn apply<H: HostHandler>(h: &mut H, op: Op) {
    match op {
        Op::Motion(x, y) => h.motion(x, y),
        Op::Abs(x, y) => h.abs(x, y),
        Op::Wheel(v, w) => h.wheel(v, w),
        Op::Pad(s, st) => h.pad(s, st),
        Op::Reliable(ev) => h.reliable(ev),
        Op::Start(peer, session, name) => h.on_session_start(peer, session, &name),
        Op::End(r) => h.on_session_end(r),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inputlink_core::{KeyCode, MouseButton};

    #[test]
    fn merges_continuous_ops_but_keeps_ordered_ones() {
        let q = InjectQueue::default();
        let pad = |lx| PadState {
            lx,
            ..PadState::NEUTRAL
        };
        q.push(Op::Motion(1, 2));
        q.push(Op::Pad(0, pad(1)));
        q.push(Op::Motion(3, 4));
        q.push(Op::Pad(0, pad(2)));
        q.push(Op::Pad(1, pad(9)));
        q.push(Op::Wheel(120, 0));
        q.push(Op::Wheel(120, 0));
        q.push(Op::Reliable(ReliableEvent::ButtonDown(MouseButton::Left)));
        q.push(Op::Motion(5, 6));
        q.push(Op::Reliable(ReliableEvent::KeyDown(KeyCode::keyboard(4))));
        q.push(Op::Reliable(ReliableEvent::KeyDown(KeyCode::keyboard(4))));
        q.push(Op::End(EndReason::Timeout));
        q.push(Op::Abs(1, 1));
        q.push(Op::Abs(2, 2));
        assert_eq!(
            q.pending(),
            vec![
                Op::Motion(4, 6),
                Op::Pad(0, pad(2)),
                Op::Pad(1, pad(9)),
                Op::Wheel(240, 0),
                Op::Reliable(ReliableEvent::ButtonDown(MouseButton::Left)),
                Op::Motion(5, 6),
                Op::Reliable(ReliableEvent::KeyDown(KeyCode::keyboard(4))),
                Op::Reliable(ReliableEvent::KeyDown(KeyCode::keyboard(4))),
                Op::End(EndReason::Timeout),
                Op::Abs(2, 2),
            ]
        );
    }

    #[test]
    fn worker_replays_in_order_and_drains_on_stop() {
        use crate::host::HostSide;
        use inputlink_core::InputEvent;
        use inputlink_platform::InputInjector;
        use inputlink_platform::synthetic::{Injected, RecordingInjector};

        let rec = RecordingInjector::default();
        let (mut w, q) =
            InjectWorker::spawn(HostSide::new(rec.clone()), |h| h.injector().errors(), || {})
                .unwrap();
        let mut net = QueuedHost::new(q);
        let a = KeyCode::keyboard(4);
        net.reliable(ReliableEvent::KeyDown(a));
        net.motion(3, 4);
        net.on_session_end(EndReason::Timeout);
        w.stop();
        assert_eq!(
            rec.take(),
            vec![
                Injected::Event(InputEvent::Key {
                    code: a,
                    down: true
                }),
                Injected::Event(InputEvent::MouseMove { dx: 3, dy: 4 }),
                Injected::Event(InputEvent::Key {
                    code: a,
                    down: false
                }),
            ]
        );
    }
}
