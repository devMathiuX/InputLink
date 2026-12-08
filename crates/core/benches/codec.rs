use criterion::{Criterion, criterion_group, criterion_main};
use inputlink_core::codec::{Header, MAX_PACKET, MAX_PAYLOAD, PayloadIn, PayloadOut, kind};
use inputlink_core::{KeyCode, ReliableEvent, keymap};
use std::hint::black_box;

fn bench_codec(c: &mut Criterion) {
    let mut buf = [0u8; MAX_PACKET];

    c.bench_function("encode_header+mouse_payload", |b| {
        let mut x = 0i32;
        b.iter(|| {
            x = x.wrapping_add(3);
            let h = Header {
                kind: kind::DATA,
                session: 7,
                packet_no: x as u64,
            };
            let n = h.encode(&mut buf).unwrap_or(0);
            let p = PayloadOut {
                rel: Some((black_box(x), black_box(-x))),
                ..Default::default()
            };
            black_box(p.encode(&mut buf[n..]).unwrap_or(0))
        })
    });

    let mut enc = [0u8; MAX_PAYLOAD];
    let mouse_len = PayloadOut {
        rel: Some((10, -10)),
        ..Default::default()
    }
    .encode(&mut enc)
    .unwrap_or(0);
    c.bench_function("decode_mouse_payload", |b| {
        b.iter(|| black_box(PayloadIn::decode(black_box(&enc[..mouse_len]))))
    });

    let events = [
        ReliableEvent::KeyDown(KeyCode::keyboard(0x1A)),
        ReliableEvent::KeyDown(KeyCode::keyboard(0x2C)),
        ReliableEvent::KeyUp(KeyCode::keyboard(0x1A)),
    ];
    let mut enc2 = [0u8; MAX_PAYLOAD];
    let full_len = PayloadOut {
        rel: Some((1, 2)),
        ack: Some(5),
        reliable: Some((100, &events)),
        ..Default::default()
    }
    .encode(&mut enc2)
    .unwrap_or(0);
    c.bench_function("decode_mouse+3keys_payload", |b| {
        b.iter(|| {
            let p = PayloadIn::decode(black_box(&enc2[..full_len]));
            let mut n = 0u32;
            if let Ok(Some(run)) = p.map(|p| p.reliable) {
                for (s, _) in run.iter() {
                    n = n.wrapping_add(s);
                }
            }
            black_box(n)
        })
    });

    c.bench_function("keymap_evdev_to_hid_to_win", |b| {
        let mut k = 0u16;
        b.iter(|| {
            k = (k + 1) % 200;
            black_box(keymap::from_evdev(black_box(k)).and_then(keymap::to_win_scancode))
        })
    });
}

criterion_group!(benches, bench_codec);
criterion_main!(benches);
