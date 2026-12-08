#![allow(clippy::expect_used, clippy::unwrap_used)]

use criterion::{Criterion, criterion_group, criterion_main};
use inputlink_core::codec::{Header, MAX_PACKET, MAX_PAYLOAD, PayloadOut, kind};
use inputlink_net::crypto::{NullCipher, PacketCipher};
use inputlink_net::link::{open_packet, seal_packet};
use inputlink_net::replay::ReplayWindow;
use std::hint::black_box;

fn bench_cipher(c: &mut Criterion, name: &str, tx: &dyn PacketCipher, rx: &dyn PacketCipher) {
    let mut scratch = [0u8; MAX_PAYLOAD];
    let mut out = [0u8; MAX_PACKET];
    let mut n = 0u64;
    c.bench_function(&format!("{name}/seal_mouse_packet"), |b| {
        b.iter(|| {
            n += 1;
            let h = Header {
                kind: kind::DATA,
                session: 1,
                packet_no: n,
            };
            let p = PayloadOut {
                rel: Some((n as i32, 0)),
                ..Default::default()
            };
            black_box(seal_packet(tx, &h, &p, &mut scratch, &mut out).ok())
        })
    });

    let h = Header {
        kind: kind::DATA,
        session: 1,
        packet_no: 1,
    };
    let p = PayloadOut {
        rel: Some((5, 5)),
        ..Default::default()
    };
    let len = seal_packet(tx, &h, &p, &mut scratch, &mut out).unwrap_or(0);
    let pkt = out[..len].to_vec();
    c.bench_function(&format!("{name}/open_mouse_packet"), |b| {
        b.iter(|| {
            let mut w = ReplayWindow::new();
            let mut s = [0u8; MAX_PAYLOAD];
            black_box(open_packet(rx, &mut w, black_box(&pkt), &mut s).is_ok())
        })
    });
}

fn benches(c: &mut Criterion) {
    bench_cipher(c, "null", &NullCipher, &NullCipher);
    let (client, host) = inputlink_net::noise::cipher_pair().expect("handshake");
    bench_cipher(c, "noise", &client, &host);
}

criterion_group!(packet, benches);
criterion_main!(packet);
