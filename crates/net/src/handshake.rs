//! Session establishment abstraction. The transport threads call a
//! [`Connector`] (client) or an [`Acceptor`] (host); Noise implements both in
//! [`crate::noise`]. [`NullConnector`]/[`NullAcceptor`] skip authentication and
//! exist only for tests and loopback benchmarks.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use inputlink_core::codec::{Header, HostInfo};

use crate::crypto::{NullCipher, PacketCipher};
use crate::link::NetError;

/// Handshake I/O for the client TX thread. Handshake replies are routed here
/// by the RX thread (they never reach the data path).
pub struct HandshakeIo<'a> {
    pub(crate) sock: &'a UdpSocket,
    pub(crate) rx: &'a Receiver<Vec<u8>>,
}

impl HandshakeIo<'_> {
    /// Send a raw handshake packet to the current host.
    pub fn send(&self, pkt: &[u8]) -> Result<(), NetError> {
        self.sock.send(pkt)?;
        Ok(())
    }

    /// Address of the host being contacted.
    pub fn peer(&self) -> Result<SocketAddr, NetError> {
        Ok(self.sock.peer_addr()?)
    }

    /// Wait for the next handshake packet until `deadline`.
    pub fn recv(&self, deadline: Instant) -> Option<Vec<u8>> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        self.rx.recv_timeout(left).ok()
    }
}

/// Result of a successful client handshake.
pub struct Connected {
    /// Transport cipher for this session.
    pub cipher: Arc<dyn PacketCipher>,
    /// What the host told us about itself.
    pub host: Option<HostInfo>,
}

/// Client-side session establishment.
pub trait Connector: Send + 'static {
    /// Establish `session` with the host behind `io`, within `timeout`.
    fn connect(
        &mut self,
        io: &HandshakeIo<'_>,
        session: u16,
        timeout: Duration,
    ) -> Result<Connected, NetError>;
}

/// No handshake, no security. Tests/benchmarks only.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullConnector;

impl Connector for NullConnector {
    fn connect(
        &mut self,
        _io: &HandshakeIo<'_>,
        _session: u16,
        _timeout: Duration,
    ) -> Result<Connected, NetError> {
        Ok(Connected {
            cipher: Arc::new(NullCipher),
            host: None,
        })
    }
}

/// Host decision for a handshake packet.
pub enum HsOutcome {
    /// Drop silently.
    Ignore,
    /// Send `out[..n]` back to the peer.
    Reply(usize),
    /// Handshake complete: start a session with this cipher.
    Established {
        /// Transport cipher.
        cipher: Arc<dyn PacketCipher>,
        /// Client display name.
        client_name: String,
    },
}

/// Host-side session establishment.
pub trait Acceptor: Send {
    /// Handle a handshake packet (`kind` HS1/HS3).
    fn on_handshake(
        &mut self,
        peer: SocketAddr,
        hdr: &Header,
        body: &[u8],
        out: &mut [u8],
    ) -> HsOutcome;

    /// Cipher for DATA from an unknown session without a handshake.
    /// `Some` only for [`NullAcceptor`].
    fn implicit_cipher(&self) -> Option<Arc<dyn PacketCipher>> {
        None
    }
}

/// Accepts any DATA without a handshake. Tests/benchmarks only.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullAcceptor;

impl Acceptor for NullAcceptor {
    fn on_handshake(&mut self, _: SocketAddr, _: &Header, _: &[u8], _: &mut [u8]) -> HsOutcome {
        HsOutcome::Ignore
    }
    fn implicit_cipher(&self) -> Option<Arc<dyn PacketCipher>> {
        Some(Arc::new(NullCipher))
    }
}
