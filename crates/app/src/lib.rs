//! # inputlink (app)
//!
//! CLI, configuration and orchestration of the capture, network and
//! injection threads. See `docs/ARCHITECTURE.md`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#![warn(missing_docs)]

pub mod client;
pub mod config;
pub mod host;
pub mod mdns;
pub mod run;
pub mod trust;
