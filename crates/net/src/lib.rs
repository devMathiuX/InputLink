//! # inputlink-net
//!
//! Low-latency transport for InputLink over plain UDP, using native blocking
//! threads (no async runtime on the hot path).
//!
//! * [`session`]: pure client/host protocol state machines.
//! * [`link`]: UDP threads ([`link::ClientLink`], [`link::run_host`]).
//! * [`crypto`]: stateless packet AEAD trait.
//! * [`noise`]: Noise XXpsk0 handshake, pairing codes, key pinning.
//! * [`replay`]: anti-replay window.
//! * [`bench`]: end-to-end loopback latency measurement.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#![warn(missing_docs)]

pub mod bench;
pub mod crypto;
pub mod handshake;
pub mod link;
pub mod noise;
pub mod replay;
pub mod session;

pub use crypto::{NullCipher, PacketCipher};
pub use handshake::{Acceptor, Connector, NullAcceptor, NullConnector};
pub use link::{
    ClientLink, ClientOptions, EndReason, HostHandler, HostOptions, HostStatus, LinkStatus, TxCmd,
    run_host,
};
pub use noise::{Identity, NoiseAcceptor, NoiseConnector, PairingCode};
pub use session::{HostSink, Timing};
