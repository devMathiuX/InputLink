//! # inputlink (app)
//!
//! CLI, configuration and orchestration of the capture, network and
//! injection threads. See `docs/ARCHITECTURE.md`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#![warn(missing_docs)]

pub mod client;
pub mod config;
pub mod diag;
pub mod firewall;
#[cfg(feature = "gui")]
pub mod gui;
#[cfg(feature = "gui")]
pub mod gui_theme;
#[cfg(all(feature = "gui", target_os = "windows"))]
mod gui_tray;
#[cfg(all(feature = "gui", feature = "updates"))]
mod gui_update;
pub mod host;
pub mod inject_worker;
pub mod linux_perms;
pub mod logbuf;
pub mod mdns;
pub mod netinfo;
pub mod pads;
pub mod run;
pub mod service;
pub mod trust;
#[cfg(feature = "updates")]
pub mod update;

/// Entry point of the graphical app (`inputlink-gui`, `inputlink gui`).
#[cfg(feature = "gui")]
pub fn gui_main() -> Result<(), run::AnyError> {
    let path = config::default_path();
    let cfg = config::Config::load(&path)?;
    let logs = logbuf::LogBuffer::default();
    run::init_logging(&cfg.general.log_level, Some(logs.clone()));
    run::install_panic_safety();
    gui::run(cfg, path, logs)
}
