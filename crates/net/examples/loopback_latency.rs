//! `cargo run --release -p inputlink-net --example loopback_latency`
//!
//! End-to-end loopback latency of the transport (no OS input APIs).

use std::sync::Arc;

use inputlink_net::bench::{E2eParams, run_e2e};
use inputlink_net::{ClientOptions, NullCipher};

fn main() -> std::io::Result<()> {
    for (label, rate, coalesce, busy) in [
        ("1 kHz, sin coalescing", 1000, 0, false),
        ("8 kHz, sin coalescing", 8000, 0, false),
        ("8 kHz, coalesce 1000 µs", 8000, 1000, false),
        ("1 kHz, busy-poll", 1000, 0, true),
    ] {
        let mut client = ClientOptions {
            busy_poll: busy,
            ..ClientOptions::default()
        };
        client.timing.coalesce_us = coalesce;
        let p = E2eParams {
            events: 20_000,
            rate_hz: rate,
            key_every: 20,
            client,
            host_busy_poll: busy,
        };
        let r = run_e2e(p, Arc::new(NullCipher), Arc::new(NullCipher), None)?;
        println!("== {label}");
        println!("  mouse: {}", r.motion);
        println!("  teclas: {}", r.keys);
        println!(
            "  paquetes={} fusionados={} srtt={}µs",
            r.packets, r.merged, r.srtt_us
        );
    }
    Ok(())
}
