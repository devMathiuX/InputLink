//! Plain-language connection diagnosis for the client (CLI log and GUI).

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use inputlink_net::LinkStatus;
use inputlink_net::link::state;

use crate::firewall;

/// Connection health as the user should understand it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    /// Trying (first seconds).
    Connecting,
    /// Connected and the host answers.
    Up,
    /// Something is wrong: explanation with what to do.
    Problem(String),
}

/// Raw facts sampled from [`LinkStatus`].
#[derive(Clone, Debug, Default)]
pub struct Sample {
    /// `link::state::*`.
    pub state: u8,
    /// Host answered in this session.
    pub alive: bool,
    /// Last connection error.
    pub last_error: Option<String>,
}

impl Sample {
    /// Read the link status.
    pub fn of(st: &LinkStatus) -> Self {
        Self {
            state: st.state.load(Ordering::Acquire),
            alive: st.alive.load(Ordering::Acquire),
            last_error: st.last_error.lock().ok().and_then(|g| g.clone()),
        }
    }
}

/// Tracks the link over time and explains failures.
#[derive(Debug)]
pub struct Diagnoser {
    target: SocketAddr,
    started: Instant,
    ever_up: bool,
    connected_at: Option<Instant>,
    silent_session: bool,
    down_since: Option<Instant>,
}

/// Grace before calling a non-answering link a problem.
pub const GRACE: Duration = Duration::from_secs(3);
const NO_ACK: Duration = Duration::from_millis(1500);

impl Diagnoser {
    /// Start tracking a connection to `target`.
    pub fn new(target: SocketAddr, now: Instant) -> Self {
        Self {
            target,
            started: now,
            ever_up: false,
            connected_at: None,
            silent_session: false,
            down_since: None,
        }
    }

    /// Change the host being diagnosed.
    pub fn set_target(&mut self, target: SocketAddr, now: Instant) {
        *self = Self::new(target, now);
    }

    /// Update with a new sample.
    pub fn update(&mut self, s: &Sample, now: Instant) -> Health {
        let connected = s.state == state::CONNECTED;
        if connected && s.alive {
            self.ever_up = true;
            self.silent_session = false;
            self.down_since = None;
            self.connected_at = Some(now);
            return Health::Up;
        }
        if connected {
            let at = *self.connected_at.get_or_insert(now);
            if now - at > NO_ACK {
                self.silent_session = true;
            }
        } else {
            self.connected_at = None;
        }
        let down = *self.down_since.get_or_insert(now);
        if self.silent_session {
            return Health::Problem(not_authorized(self.target));
        }
        let waited = if self.ever_up {
            now - down
        } else {
            now - self.started
        };
        if waited < GRACE {
            return if self.ever_up {
                Health::Problem("Se cortó la conexión con el host; reintentando…".into())
            } else {
                Health::Connecting
            };
        }
        let err = s.last_error.as_deref().unwrap_or("");
        Health::Problem(if err.contains("no emparejado") {
            format!(
                "Este equipo todavía no está emparejado con {}. Escribí el código que muestra el host y tocá «Emparejar».",
                self.target
            )
        } else if err.contains("cambió") {
            err.to_owned()
        } else {
            no_answer(self.target)
        })
    }
}

/// Host does the handshake but never answers data: it refused us.
pub fn not_authorized(target: SocketAddr) -> String {
    format!(
        "El host {target} responde pero no acepta a este equipo: no está emparejado con él \
         (o el host se reinstaló). En el host tocá «Emparejar otro equipo» \
         (o `inputlink host --pair`) y volvé a emparejar con el código nuevo."
    )
}

/// Host never answers.
pub fn no_answer(target: SocketAddr) -> String {
    format!(
        "El host {target} no responde. Revisá, en este orden:\n\
         1. Que InputLink esté abierto en la otra máquina, en modo Host.\n\
         2. Que la IP sea exactamente la que muestra el host en pantalla.\n\
         3. El firewall del host: {}\n\
         4. Que las dos máquinas estén en la misma red (no Wi-Fi de invitados ni VPN de por medio).",
        firewall::hint(target.port())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> SocketAddr {
        "192.168.1.50:24850".parse().unwrap()
    }

    fn s(state: u8, alive: bool, err: Option<&str>) -> Sample {
        Sample {
            state,
            alive,
            last_error: err.map(str::to_owned),
        }
    }

    #[test]
    fn grace_then_no_answer() {
        let t0 = Instant::now();
        let mut d = Diagnoser::new(t(), t0);
        let e = Some("handshake: x: sin respuesta (host apagado…)");
        assert_eq!(
            d.update(&s(state::BACKOFF, false, e), t0),
            Health::Connecting
        );
        match d.update(
            &s(state::BACKOFF, false, e),
            t0 + GRACE + Duration::from_millis(1),
        ) {
            Health::Problem(m) => {
                assert!(m.contains("no responde"), "{m}");
                assert!(m.contains("firewall"), "{m}");
            }
            h => panic!("{h:?}"),
        }
    }

    #[test]
    fn up_then_lost() {
        let t0 = Instant::now();
        let mut d = Diagnoser::new(t(), t0);
        assert_eq!(d.update(&s(state::CONNECTED, true, None), t0), Health::Up);
        let h = d.update(&s(state::BACKOFF, false, None), t0 + Duration::from_secs(1));
        assert!(
            matches!(h, Health::Problem(ref m) if m.contains("reintentando")),
            "{h:?}"
        );
    }

    #[test]
    fn handshake_without_answers_means_not_authorized() {
        let t0 = Instant::now();
        let mut d = Diagnoser::new(t(), t0);
        d.update(&s(state::CONNECTED, false, None), t0);
        let h = d.update(
            &s(state::CONNECTED, false, None),
            t0 + Duration::from_secs(2),
        );
        assert!(
            matches!(h, Health::Problem(ref m) if m.contains("no acepta")),
            "{h:?}"
        );
        // Stays explained across the reconnect cycle.
        let h = d.update(&s(state::BACKOFF, false, None), t0 + Duration::from_secs(3));
        assert!(
            matches!(h, Health::Problem(ref m) if m.contains("no acepta")),
            "{h:?}"
        );
        // Recovers when paired.
        assert_eq!(
            d.update(
                &s(state::CONNECTED, true, None),
                t0 + Duration::from_secs(9)
            ),
            Health::Up
        );
    }

    #[test]
    fn unpaired_message() {
        let t0 = Instant::now();
        let mut d = Diagnoser::new(t(), t0);
        let h = d.update(
            &s(
                state::BACKOFF,
                false,
                Some("handshake: x: no emparejado (usá…)"),
            ),
            t0 + Duration::from_secs(5),
        );
        assert!(
            matches!(h, Health::Problem(ref m) if m.contains("emparejado")),
            "{h:?}"
        );
    }
}
