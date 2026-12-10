//! Client side of gamepad forwarding: one thread reads the local joysticks
//! and, only while this machine controls the host, sends them over the link.
//!
//! The forwarder sends two things for every change:
//! * the full [`PadState`] as latest state ([`TxCmd::Pad`]), carried in every
//!   packet, so the host converges even if packets are lost;
//! * every button edge on the reliable channel, so a quick tap is never
//!   swallowed by a lost packet.
//!
//! When control returns to the local machine it sends "everything released"
//! (the host also does it by itself on LEAVE), and on the next entry it
//! sends the current state again.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crossbeam_channel::Sender;
use inputlink_core::{MAX_PADS, PadButton, PadState, ReliableEvent};
use inputlink_net::TxCmd;
use inputlink_platform::CaptureControl;
use inputlink_platform::gamepad::{PadEvent, PadSource};
use tracing::{info, warn};

use crate::client::ClientShared;

/// How long a poll may block: bounds how fast a local/remote switch is seen.
const POLL: Duration = Duration::from_millis(10);

/// Pure forwarding logic (no threads, no OS): testable.
pub struct PadForwarder {
    tx: Sender<TxCmd>,
    /// Physical state per slot (`None` = no pad).
    cur: [Option<PadState>; MAX_PADS],
    /// What the host was told (`None` = nothing sent for this slot).
    sent: [Option<PadState>; MAX_PADS],
    active: bool,
    /// Commands dropped because the channel was full.
    pub dropped: u64,
}

impl PadForwarder {
    /// New, inactive.
    pub fn new(tx: Sender<TxCmd>) -> Self {
        Self {
            tx,
            cur: [None; MAX_PADS],
            sent: [None; MAX_PADS],
            active: false,
            dropped: 0,
        }
    }

    /// Forwarding right now?
    pub fn active(&self) -> bool {
        self.active
    }

    fn send(&mut self, cmd: TxCmd) {
        if self.tx.try_send(cmd).is_err() {
            self.dropped += 1;
        }
    }

    /// Tell the host about `slot` moving from what it knows to `new`.
    fn sync(&mut self, slot: u8, new: PadState) {
        let i = usize::from(slot);
        let Some(&prev) = self.sent.get(i) else {
            return;
        };
        if prev == Some(new) {
            return;
        }
        let old = prev.unwrap_or(PadState::NEUTRAL);
        // State first: it goes in the same packet as the edges below.
        self.send(TxCmd::Pad(slot, Some(new)));
        let changed = old.buttons ^ new.buttons;
        if changed != 0 {
            for b in PadButton::ALL {
                if changed & b.bit() != 0 {
                    let ev = if new.is_down(b) {
                        ReliableEvent::PadDown(slot, b)
                    } else {
                        ReliableEvent::PadUp(slot, b)
                    };
                    self.send(TxCmd::Reliable(ev));
                }
            }
        }
        if let Some(s) = self.sent.get_mut(i) {
            *s = Some(new);
        }
    }

    /// Start or stop forwarding (remote control on/off).
    pub fn set_active(&mut self, on: bool) {
        if on == self.active {
            return;
        }
        self.active = on;
        for slot in 0..MAX_PADS as u8 {
            let i = usize::from(slot);
            if on {
                if let Some(Some(st)) = self.cur.get(i).copied() {
                    self.sync(slot, st);
                }
            } else if matches!(self.sent.get(i), Some(Some(_))) {
                self.sync(slot, PadState::NEUTRAL);
            }
        }
    }

    /// Feed one event from the pad source.
    pub fn on_event(&mut self, ev: PadEvent) {
        match ev {
            PadEvent::Connected(slot) => {
                if let Some(c) = self.cur.get_mut(usize::from(slot)) {
                    *c = Some(PadState::NEUTRAL);
                }
            }
            PadEvent::State(slot, st) => {
                if let Some(c) = self.cur.get_mut(usize::from(slot)) {
                    *c = Some(st);
                }
                if self.active {
                    self.sync(slot, st);
                }
            }
            PadEvent::Disconnected(slot) => {
                let i = usize::from(slot);
                if let Some(c) = self.cur.get_mut(i) {
                    *c = None;
                }
                if matches!(self.sent.get(i), Some(Some(_))) {
                    if let Some(s) = self.sent.get_mut(i) {
                        *s = None;
                    }
                    self.send(TxCmd::Pad(slot, None));
                    self.send(TxCmd::Reliable(ReliableEvent::PadRemove(slot)));
                }
            }
        }
    }
}

/// Body of the gamepad thread. Returns when `ctl` is stopped.
pub fn run(tx: Sender<TxCmd>, ctl: Arc<CaptureControl>, shared: Arc<ClientShared>) {
    let mut src: Box<dyn PadSource> = match inputlink_platform::gamepad::native_pad_source() {
        Ok(s) => s,
        Err(e) => {
            warn!("joystick no disponible: {e}");
            if let Ok(mut g) = shared.pad_error.lock() {
                *g = Some(e.to_string());
            }
            return;
        }
    };
    let mut fwd = PadForwarder::new(tx);
    let mut exclusive = false;
    while !ctl.stopped() {
        let on = shared.pads_enabled.load(Ordering::Acquire)
            && shared.remote.load(Ordering::Acquire)
            && !shared.paused.load(Ordering::Acquire);
        if on != fwd.active() {
            fwd.set_active(on);
            if on {
                info!("joystick: enviando al host");
            }
        }
        // Linux: hide the pad from local games while it drives the host.
        if on != exclusive {
            src.set_exclusive(on);
            exclusive = on;
        }
        let mut changed = false;
        src.poll(POLL, &mut |ev| {
            changed |= !matches!(ev, PadEvent::State(..));
            fwd.on_event(ev);
        });
        if changed && let Ok(mut g) = shared.pads.lock() {
            *g = src.names().into_iter().map(|(_, n)| n).collect();
        }
    }
    fwd.set_active(false);
    src.set_exclusive(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(rx: &crossbeam_channel::Receiver<TxCmd>) -> Vec<String> {
        rx.try_iter().map(|c| format!("{c:?}")).collect()
    }

    #[test]
    fn forwards_only_while_active_and_resyncs() {
        let (tx, rx) = crossbeam_channel::bounded(64);
        let mut f = PadForwarder::new(tx);
        let a = PadState {
            buttons: PadButton::A.bit(),
            lx: 100,
            ..PadState::NEUTRAL
        };
        f.on_event(PadEvent::Connected(0));
        f.on_event(PadEvent::State(0, a));
        assert!(drain(&rx).is_empty(), "local: nothing sent");

        f.set_active(true);
        let got = drain(&rx);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("Pad(0, Some("));
        assert_eq!(got[1], "Reliable(PadDown(0, A))");

        // Same state again: nothing.
        f.on_event(PadEvent::State(0, a));
        assert!(drain(&rx).is_empty());

        // Back to local: released + centred.
        f.set_active(false);
        let got = drain(&rx);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[1], "Reliable(PadUp(0, A))");
        f.on_event(PadEvent::State(0, PadState::NEUTRAL));
        f.on_event(PadEvent::State(0, a));
        assert!(drain(&rx).is_empty(), "local again");

        // Re-entry: current state again.
        f.set_active(true);
        assert_eq!(drain(&rx).len(), 2);

        // Unplug: state gone + remove.
        f.on_event(PadEvent::Disconnected(0));
        let got = drain(&rx);
        assert_eq!(got, vec!["Pad(0, None)", "Reliable(PadRemove(0))"]);
        f.on_event(PadEvent::State(9, a)); // bad slot: ignored
        assert!(drain(&rx).is_empty());
    }
}
