//! Compact, fixed-layout binary codec. See `docs/ARCHITECTURE.md` §4.
//!
//! * Little-endian everywhere.
//! * No allocation: encoders write into caller buffers, decoders borrow.
//! * No panics: every access is bounds-checked and returns [`CodecError`].

use crate::event::{KeyCode, MouseButton, MouseMode, ReliableEvent};
use crate::gamepad::{MAX_PADS, PadButton, PadState};

/// Protocol version byte.
pub const VERSION: u8 = 1;

/// Packet kinds (header byte 1).
pub mod kind {
    /// Noise handshake message 1 (client → host).
    pub const HS1: u8 = 0x01;
    /// Noise handshake message 2 (host → client).
    pub const HS2: u8 = 0x02;
    /// Noise handshake message 3 (client → host).
    pub const HS3: u8 = 0x03;
    /// Encrypted data packet.
    pub const DATA: u8 = 0x10;
}

/// DATA header length: version, kind, session, packet number.
pub const HEADER_LEN: usize = 12;
/// Handshake header length: version, kind, session.
pub const HS_HEADER_LEN: usize = 4;
/// AEAD tag length (Poly1305).
pub const TAG_LEN: usize = 16;
/// Max reliable events carried by one packet (= sender window).
pub const MAX_RELIABLE: usize = 64;
/// Largest possible plaintext payload.
pub const MAX_PAYLOAD: usize =
    1 + 8 + 4 + 8 + 4 + 5 + 4 * MAX_RELIABLE + 8 + 8 + 1 + 1 + PadState::WIRE_LEN * MAX_PADS;
/// Largest possible DATA packet on the wire.
pub const MAX_PACKET: usize = HEADER_LEN + MAX_PAYLOAD + TAG_LEN;
/// Receive buffer size (handshakes are bigger than data packets).
pub const RECV_BUF: usize = 1500;

/// Payload flag bits.
pub mod flags {
    /// Cumulative relative motion.
    pub const REL: u8 = 0x01;
    /// Absolute position.
    pub const ABS: u8 = 0x02;
    /// Cumulative wheel.
    pub const WHEEL: u8 = 0x04;
    /// Cumulative reliable ACK.
    pub const ACK: u8 = 0x08;
    /// Reliable events run.
    pub const RELIABLE: u8 = 0x10;
    /// Ping with sender timestamp.
    pub const PING: u8 = 0x20;
    /// Pong echoing a ping timestamp.
    pub const PONG: u8 = 0x40;
    /// An extension byte ([`ext`]) follows the PONG section.
    pub const EXT: u8 = 0x80;
}

/// Extension flag bits (byte present only if [`flags::EXT`] is set).
pub mod ext {
    /// Gamepad states: `mask: u8` (slots, bits 0..=3) + 12 B per set bit.
    pub const PADS: u8 = 0x01;
    /// Every bit not defined yet; must be zero.
    pub const RESERVED: u8 = !PADS;
}

/// Host capability bits, sent after the name in [`HostInfo`] (older hosts
/// send nothing: no capabilities).
pub mod caps {
    /// The host understands gamepad data and can create virtual pads.
    pub const GAMEPAD: u8 = 0x01;
}

/// Codec failure. Never panics, never allocates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// Input shorter than the layout requires.
    Truncated,
    /// Output buffer too small.
    BufferTooSmall,
    /// Unknown protocol version.
    BadVersion(u8),
    /// Unknown packet kind.
    BadKind(u8),
    /// Reserved flag set or trailing bytes.
    Malformed,
    /// Unknown reliable event encoding.
    BadEvent,
    /// More than [`MAX_RELIABLE`] events.
    TooManyEvents,
}

impl core::fmt::Display for CodecError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for CodecError {}

// ---------------------------------------------------------------- cursors ---

struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> Writer<'a> {
    #[inline]
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    fn put<const K: usize>(&mut self, bytes: [u8; K]) -> Result<(), CodecError> {
        let end = self.pos + K;
        let dst = self
            .buf
            .get_mut(self.pos..end)
            .ok_or(CodecError::BufferTooSmall)?;
        dst.copy_from_slice(&bytes);
        self.pos = end;
        Ok(())
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    #[inline]
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    fn take<const K: usize>(&mut self) -> Result<[u8; K], CodecError> {
        let end = self.pos + K;
        let src = self.buf.get(self.pos..end).ok_or(CodecError::Truncated)?;
        let mut out = [0u8; K];
        out.copy_from_slice(src);
        self.pos = end;
        Ok(out)
    }

    #[inline]
    fn slice(&mut self, len: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos + len;
        let s = self.buf.get(self.pos..end).ok_or(CodecError::Truncated)?;
        self.pos = end;
        Ok(s)
    }

    #[inline]
    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take::<1>()?[0])
    }
    #[inline]
    fn u16(&mut self) -> Result<u16, CodecError> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    #[inline]
    fn u32(&mut self) -> Result<u32, CodecError> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    #[inline]
    fn i32(&mut self) -> Result<i32, CodecError> {
        Ok(i32::from_le_bytes(self.take()?))
    }
    #[inline]
    fn u64(&mut self) -> Result<u64, CodecError> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    #[inline]
    fn rest(&self) -> &'a [u8] {
        self.buf.get(self.pos..).unwrap_or(&[])
    }
}

// ----------------------------------------------------------------- header ---

/// Outer packet header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// One of [`kind`].
    pub kind: u8,
    /// Session id chosen by the client.
    pub session: u16,
    /// Packet number / AEAD nonce (DATA only, 0 otherwise).
    pub packet_no: u64,
}

impl Header {
    /// Header length for this kind.
    #[inline]
    pub const fn len(&self) -> usize {
        if self.kind == kind::DATA {
            HEADER_LEN
        } else {
            HS_HEADER_LEN
        }
    }

    /// Always false; present for clippy's `len_without_is_empty`.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        false
    }

    /// Write into `out`, returns bytes written.
    #[inline]
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut w = Writer::new(out);
        w.put([VERSION, self.kind])?;
        w.put(self.session.to_le_bytes())?;
        if self.kind == kind::DATA {
            w.put(self.packet_no.to_le_bytes())?;
        }
        Ok(w.pos)
    }

    /// Parse a header; returns it and the remaining bytes.
    #[inline]
    pub fn decode(buf: &[u8]) -> Result<(Self, &[u8]), CodecError> {
        let mut r = Reader::new(buf);
        let v = r.u8()?;
        if v != VERSION {
            return Err(CodecError::BadVersion(v));
        }
        let k = r.u8()?;
        let session = r.u16()?;
        let packet_no = match k {
            kind::DATA => r.u64()?,
            kind::HS1 | kind::HS2 | kind::HS3 => 0,
            other => return Err(CodecError::BadKind(other)),
        };
        Ok((
            Self {
                kind: k,
                session,
                packet_no,
            },
            r.rest(),
        ))
    }
}

// -------------------------------------------------------- reliable events ---

mod ev {
    pub const KEY_DOWN: u8 = 0x01;
    pub const KEY_UP: u8 = 0x02;
    pub const BTN_DOWN: u8 = 0x03;
    pub const BTN_UP: u8 = 0x04;
    pub const RELEASE_ALL: u8 = 0x05;
    pub const ENTER: u8 = 0x06;
    pub const LEAVE: u8 = 0x07;
    pub const SET_MODE: u8 = 0x08;
    pub const BYE: u8 = 0x09;
    pub const PAD_DOWN: u8 = 0x0A;
    pub const PAD_UP: u8 = 0x0B;
    pub const PAD_REMOVE: u8 = 0x0C;
}

impl ReliableEvent {
    /// 4-byte wire form: `[kind, arg, code_lo, code_hi]`.
    #[inline]
    pub const fn to_wire(self) -> [u8; 4] {
        let (k, arg, code) = match self {
            Self::KeyDown(c) => (ev::KEY_DOWN, 0, c.0),
            Self::KeyUp(c) => (ev::KEY_UP, 0, c.0),
            Self::ButtonDown(b) => (ev::BTN_DOWN, b as u8, 0),
            Self::ButtonUp(b) => (ev::BTN_UP, b as u8, 0),
            Self::ReleaseAll => (ev::RELEASE_ALL, 0, 0),
            Self::Enter(m) => (ev::ENTER, m as u8, 0),
            Self::Leave => (ev::LEAVE, 0, 0),
            Self::SetMode(m) => (ev::SET_MODE, m as u8, 0),
            Self::Bye => (ev::BYE, 0, 0),
            Self::PadDown(p, b) => (ev::PAD_DOWN, p, b.bit()),
            Self::PadUp(p, b) => (ev::PAD_UP, p, b.bit()),
            Self::PadRemove(p) => (ev::PAD_REMOVE, p, 0),
        };
        let c = code.to_le_bytes();
        [k, arg, c[0], c[1]]
    }

    /// Parse the 4-byte wire form.
    #[inline]
    pub const fn from_wire(b: [u8; 4]) -> Result<Self, CodecError> {
        let code = KeyCode(u16::from_le_bytes([b[2], b[3]]));
        let btn = MouseButton::from_u8(b[1]);
        let mode = MouseMode::from_u8(b[1]);
        let pad = b[1];
        let pad_ok = (pad as usize) < MAX_PADS;
        let pad_btn = PadButton::from_bit(code.0);
        if let (ev::PAD_DOWN | ev::PAD_UP, true, Some(pb)) = (b[0], pad_ok, pad_btn) {
            return Ok(if b[0] == ev::PAD_DOWN {
                Self::PadDown(pad, pb)
            } else {
                Self::PadUp(pad, pb)
            });
        }
        Ok(match (b[0], btn, mode) {
            (ev::KEY_DOWN, _, _) => Self::KeyDown(code),
            (ev::KEY_UP, _, _) => Self::KeyUp(code),
            (ev::BTN_DOWN, Some(bt), _) => Self::ButtonDown(bt),
            (ev::BTN_UP, Some(bt), _) => Self::ButtonUp(bt),
            (ev::RELEASE_ALL, _, _) => Self::ReleaseAll,
            (ev::ENTER, _, Some(m)) => Self::Enter(m),
            (ev::LEAVE, _, _) => Self::Leave,
            (ev::SET_MODE, _, Some(m)) => Self::SetMode(m),
            (ev::BYE, _, _) => Self::Bye,
            (ev::PAD_REMOVE, _, _) if pad_ok => Self::PadRemove(pad),
            _ => return Err(CodecError::BadEvent),
        })
    }
}

// ---------------------------------------------------------------- payload ---

/// Plaintext payload to encode. Every section is optional.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PayloadOut<'a> {
    /// Cumulative relative motion (wrapping).
    pub rel: Option<(i32, i32)>,
    /// Absolute position, normalized 0..=65535.
    pub abs: Option<(u16, u16)>,
    /// Cumulative wheel (wrapping), 1/120 notch.
    pub wheel: Option<(i32, i32)>,
    /// Cumulative ACK of reliable sequence numbers.
    pub ack: Option<u32>,
    /// `(first_rseq, events)`: contiguous run of reliable events.
    pub reliable: Option<(u32, &'a [ReliableEvent])>,
    /// Ping timestamp (µs).
    pub ping: Option<u64>,
    /// Pong echo (µs).
    pub pong: Option<u64>,
    /// Gamepad states (latest wins).
    pub pads: Option<Pads>,
}

/// Latest state of the active gamepads: `mask` bit `i` = slot `i` present.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pads {
    /// Slots present (bits 0..[`MAX_PADS`]).
    pub mask: u8,
    /// State per slot (only slots in `mask` are meaningful).
    pub state: [PadState; MAX_PADS],
}

impl Pads {
    /// Valid slot bits.
    pub const SLOT_MASK: u8 = (1 << MAX_PADS) - 1;

    /// `(slot, state)` for every present slot.
    pub fn iter(&self) -> impl Iterator<Item = (u8, PadState)> + '_ {
        self.state
            .iter()
            .enumerate()
            .filter(|(i, _)| self.mask & (1 << i) != 0)
            .map(|(i, s)| (i as u8, *s))
    }

    #[inline]
    fn encoded_len(&self) -> usize {
        1 + PadState::WIRE_LEN * (self.mask & Self::SLOT_MASK).count_ones() as usize
    }
}

impl PayloadOut<'_> {
    /// Exact encoded size.
    #[inline]
    pub fn encoded_len(&self) -> usize {
        1 + self.rel.map_or(0, |_| 8)
            + self.abs.map_or(0, |_| 4)
            + self.wheel.map_or(0, |_| 8)
            + self.ack.map_or(0, |_| 4)
            + self.reliable.map_or(0, |(_, e)| 5 + 4 * e.len())
            + self.ping.map_or(0, |_| 8)
            + self.pong.map_or(0, |_| 8)
            + self.pads.map_or(0, |p| 1 + p.encoded_len())
    }

    /// Encode into `out`; returns bytes written.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut f = 0u8;
        if self.rel.is_some() {
            f |= flags::REL;
        }
        if self.abs.is_some() {
            f |= flags::ABS;
        }
        if self.wheel.is_some() {
            f |= flags::WHEEL;
        }
        if self.ack.is_some() {
            f |= flags::ACK;
        }
        if self.reliable.is_some() {
            f |= flags::RELIABLE;
        }
        if self.ping.is_some() {
            f |= flags::PING;
        }
        if self.pong.is_some() {
            f |= flags::PONG;
        }
        if self.pads.is_some() {
            f |= flags::EXT;
        }
        let mut w = Writer::new(out);
        w.put([f])?;
        if let Some((x, y)) = self.rel {
            w.put(x.to_le_bytes())?;
            w.put(y.to_le_bytes())?;
        }
        if let Some((x, y)) = self.abs {
            w.put(x.to_le_bytes())?;
            w.put(y.to_le_bytes())?;
        }
        if let Some((v, h)) = self.wheel {
            w.put(v.to_le_bytes())?;
            w.put(h.to_le_bytes())?;
        }
        if let Some(a) = self.ack {
            w.put(a.to_le_bytes())?;
        }
        if let Some((first, events)) = self.reliable {
            if events.len() > MAX_RELIABLE {
                return Err(CodecError::TooManyEvents);
            }
            w.put(first.to_le_bytes())?;
            // len <= 64 checked above.
            w.put([events.len() as u8])?;
            for e in events {
                w.put(e.to_wire())?;
            }
        }
        if let Some(t) = self.ping {
            w.put(t.to_le_bytes())?;
        }
        if let Some(t) = self.pong {
            w.put(t.to_le_bytes())?;
        }
        if let Some(p) = self.pads {
            if p.mask & !Pads::SLOT_MASK != 0 {
                return Err(CodecError::Malformed);
            }
            w.put([ext::PADS, p.mask])?;
            for (_, s) in p.iter() {
                w.put(s.to_wire())?;
            }
        }
        Ok(w.pos)
    }
}

/// Validated run of reliable events borrowed from a decoded payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReliableRun<'a> {
    /// Sequence number of the first event.
    pub first: u32,
    raw: &'a [u8],
}

impl<'a> ReliableRun<'a> {
    /// Number of events.
    #[inline]
    pub fn len(&self) -> usize {
        self.raw.len() / 4
    }

    /// `true` if the run carries no events.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    /// `(rseq, event)` pairs, in order. Events were validated at decode time.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (u32, ReliableEvent)> + 'a {
        let first = self.first;
        self.raw
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(move |(i, c)| {
                ReliableEvent::from_wire(*c)
                    .ok()
                    .map(|e| (first.wrapping_add(i as u32), e))
            })
    }
}

/// Decoded plaintext payload (borrows the input buffer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PayloadIn<'a> {
    /// Cumulative relative motion.
    pub rel: Option<(i32, i32)>,
    /// Absolute position.
    pub abs: Option<(u16, u16)>,
    /// Cumulative wheel.
    pub wheel: Option<(i32, i32)>,
    /// Cumulative ACK.
    pub ack: Option<u32>,
    /// Reliable run.
    pub reliable: Option<ReliableRun<'a>>,
    /// Ping timestamp.
    pub ping: Option<u64>,
    /// Pong echo.
    pub pong: Option<u64>,
    /// Gamepad states.
    pub pads: Option<Pads>,
}

impl<'a> PayloadIn<'a> {
    /// Decode and fully validate a payload.
    pub fn decode(buf: &'a [u8]) -> Result<Self, CodecError> {
        let mut r = Reader::new(buf);
        let f = r.u8()?;
        let mut p = PayloadIn::default();
        if f & flags::REL != 0 {
            p.rel = Some((r.i32()?, r.i32()?));
        }
        if f & flags::ABS != 0 {
            p.abs = Some((r.u16()?, r.u16()?));
        }
        if f & flags::WHEEL != 0 {
            p.wheel = Some((r.i32()?, r.i32()?));
        }
        if f & flags::ACK != 0 {
            p.ack = Some(r.u32()?);
        }
        if f & flags::RELIABLE != 0 {
            let first = r.u32()?;
            let count = r.u8()? as usize;
            if count > MAX_RELIABLE {
                return Err(CodecError::TooManyEvents);
            }
            let raw = r.slice(count * 4)?;
            for c in raw.as_chunks::<4>().0 {
                ReliableEvent::from_wire(*c)?;
            }
            p.reliable = Some(ReliableRun { first, raw });
        }
        if f & flags::PING != 0 {
            p.ping = Some(r.u64()?);
        }
        if f & flags::PONG != 0 {
            p.pong = Some(r.u64()?);
        }
        if f & flags::EXT != 0 {
            let x = r.u8()?;
            if x & ext::RESERVED != 0 {
                return Err(CodecError::Malformed);
            }
            if x & ext::PADS != 0 {
                let mask = r.u8()?;
                if mask & !Pads::SLOT_MASK != 0 {
                    return Err(CodecError::Malformed);
                }
                let mut pads = Pads {
                    mask,
                    ..Pads::default()
                };
                for (i, s) in pads.state.iter_mut().enumerate() {
                    if mask & (1 << i) != 0 {
                        *s = PadState::from_wire(r.take()?);
                    }
                }
                p.pads = Some(pads);
            }
        }
        if !r.rest().is_empty() {
            return Err(CodecError::Malformed);
        }
        Ok(p)
    }
}

// --------------------------------------------------------- handshake info ---

/// Max name length carried in handshake info.
pub const MAX_NAME: usize = 32;

/// Host description, sent inside the encrypted HS2 payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostInfo {
    /// Primary screen width in pixels.
    pub screen_w: u16,
    /// Primary screen height in pixels.
    pub screen_h: u16,
    name: [u8; MAX_NAME],
    name_len: u8,
    /// Capability bits ([`caps`]); 0 from hosts older than 0.4.
    pub caps: u8,
}

impl HostInfo {
    /// Build, truncating `name` to [`MAX_NAME`] bytes on a char boundary.
    pub fn new(screen_w: u16, screen_h: u16, name: &str) -> Self {
        let (buf, len) = pack_name(name);
        Self {
            screen_w,
            screen_h,
            name: buf,
            name_len: len,
            caps: 0,
        }
    }

    /// Same, advertising capability bits ([`caps`]).
    pub fn with_caps(mut self, caps: u8) -> Self {
        self.caps = caps;
        self
    }

    /// Host display name.
    pub fn name(&self) -> &str {
        unpack_name(&self.name, self.name_len)
    }

    /// Encode; returns bytes written.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut w = Writer::new(out);
        w.put(self.screen_w.to_le_bytes())?;
        w.put(self.screen_h.to_le_bytes())?;
        w.put([self.name_len])?;
        let n = self.name_len as usize;
        let dst = w
            .buf
            .get_mut(w.pos..w.pos + n)
            .ok_or(CodecError::BufferTooSmall)?;
        dst.copy_from_slice(self.name.get(..n).ok_or(CodecError::Malformed)?);
        w.pos += n;
        // Older clients stop reading after the name, so this byte is ignored.
        w.put([self.caps])?;
        Ok(w.pos)
    }

    /// Decode.
    pub fn decode(buf: &[u8]) -> Result<Self, CodecError> {
        let mut r = Reader::new(buf);
        let screen_w = r.u16()?;
        let screen_h = r.u16()?;
        let n = r.u8()? as usize;
        if n > MAX_NAME {
            return Err(CodecError::Malformed);
        }
        let raw = r.slice(n)?;
        let s = core::str::from_utf8(raw).map_err(|_| CodecError::Malformed)?;
        // Optional (absent from older hosts).
        let caps = r.u8().unwrap_or(0);
        Ok(Self::new(screen_w, screen_h, s).with_caps(caps))
    }
}

fn pack_name(name: &str) -> ([u8; MAX_NAME], u8) {
    let mut end = name.len().min(MAX_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let mut buf = [0u8; MAX_NAME];
    if let (Some(dst), Some(src)) = (buf.get_mut(..end), name.as_bytes().get(..end)) {
        dst.copy_from_slice(src);
    }
    (buf, end as u8)
}

fn unpack_name(buf: &[u8; MAX_NAME], len: u8) -> &str {
    buf.get(..len as usize)
        .and_then(|b| core::str::from_utf8(b).ok())
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_events() -> Vec<ReliableEvent> {
        let mut v = vec![
            ReliableEvent::KeyDown(KeyCode::keyboard(0x04)),
            ReliableEvent::KeyUp(KeyCode::consumer(0xCD)),
            ReliableEvent::ReleaseAll,
            ReliableEvent::Enter(MouseMode::Relative),
            ReliableEvent::Enter(MouseMode::Absolute),
            ReliableEvent::Leave,
            ReliableEvent::SetMode(MouseMode::Absolute),
            ReliableEvent::Bye,
        ];
        for b in MouseButton::ALL {
            v.push(ReliableEvent::ButtonDown(b));
            v.push(ReliableEvent::ButtonUp(b));
        }
        for (i, b) in PadButton::ALL.into_iter().enumerate() {
            let pad = (i % MAX_PADS) as u8;
            v.push(ReliableEvent::PadDown(pad, b));
            v.push(ReliableEvent::PadUp(pad, b));
        }
        v.push(ReliableEvent::PadRemove(3));
        v
    }

    #[test]
    fn header_roundtrip() {
        for k in [kind::HS1, kind::HS2, kind::HS3, kind::DATA] {
            let h = Header {
                kind: k,
                session: 0xBEEF,
                packet_no: if k == kind::DATA { u64::MAX - 3 } else { 0 },
            };
            let mut buf = [0u8; 32];
            let n = h.encode(&mut buf).unwrap();
            assert_eq!(n, h.len());
            buf[n] = 0xAA;
            let (d, rest) = Header::decode(&buf[..n + 1]).unwrap();
            assert_eq!(d, h);
            assert_eq!(rest, &[0xAA]);
        }
    }

    #[test]
    fn header_byte_layout() {
        let h = Header {
            kind: kind::DATA,
            session: 0x0201,
            packet_no: 0x0807_0605_0403_0201,
        };
        let mut buf = [0u8; HEADER_LEN];
        h.encode(&mut buf).unwrap();
        assert_eq!(buf, [1, 0x10, 1, 2, 1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn header_rejects_garbage() {
        assert_eq!(Header::decode(&[]), Err(CodecError::Truncated));
        assert_eq!(
            Header::decode(&[9, 1, 0, 0]),
            Err(CodecError::BadVersion(9))
        );
        assert_eq!(
            Header::decode(&[1, 0x55, 0, 0]),
            Err(CodecError::BadKind(0x55))
        );
        assert_eq!(
            Header::decode(&[1, 0x10, 0, 0, 1]),
            Err(CodecError::Truncated)
        );
        let mut small = [0u8; 4];
        let h = Header {
            kind: kind::DATA,
            session: 1,
            packet_no: 1,
        };
        assert_eq!(h.encode(&mut small), Err(CodecError::BufferTooSmall));
    }

    #[test]
    fn reliable_event_wire_roundtrip() {
        for e in all_events() {
            assert_eq!(ReliableEvent::from_wire(e.to_wire()), Ok(e));
        }
        assert_eq!(
            ReliableEvent::KeyDown(KeyCode(0x0004)).to_wire(),
            [0x01, 0, 0x04, 0]
        );
        assert_eq!(
            ReliableEvent::ButtonDown(MouseButton::Back).to_wire(),
            [0x03, 4, 0, 0]
        );
        assert_eq!(
            ReliableEvent::from_wire([0x03, 0, 0, 0]),
            Err(CodecError::BadEvent)
        );
        assert_eq!(
            ReliableEvent::from_wire([0x06, 7, 0, 0]),
            Err(CodecError::BadEvent)
        );
        assert_eq!(
            ReliableEvent::from_wire([0xEE, 0, 0, 0]),
            Err(CodecError::BadEvent)
        );
    }

    #[test]
    fn mouse_only_payload_is_9_bytes() {
        let p = PayloadOut {
            rel: Some((-5, 7)),
            ..Default::default()
        };
        let mut buf = [0u8; MAX_PAYLOAD];
        let n = p.encode(&mut buf).unwrap();
        assert_eq!(n, 9);
        assert_eq!(n, p.encoded_len());
        assert_eq!(&buf[..9], &[0x01, 0xFB, 0xFF, 0xFF, 0xFF, 7, 0, 0, 0]);
        assert_eq!(HEADER_LEN + n + TAG_LEN, 37);
    }

    #[test]
    fn full_payload_roundtrip() {
        let events = all_events();
        let p = PayloadOut {
            rel: Some((i32::MIN, i32::MAX)),
            abs: Some((0, 65535)),
            wheel: Some((120, -240)),
            ack: Some(u32::MAX),
            reliable: Some((u32::MAX - 2, &events)),
            ping: Some(123_456),
            pong: Some(u64::MAX),
            pads: Some(Pads {
                mask: 0b1010,
                state: [
                    PadState::NEUTRAL,
                    PadState {
                        buttons: PadButton::A.bit() | PadButton::Guide.bit(),
                        lt: 1,
                        rt: 255,
                        lx: i16::MIN,
                        ly: i16::MAX,
                        rx: -5,
                        ry: 5,
                    },
                    PadState::NEUTRAL,
                    PadState {
                        lt: 9,
                        ..PadState::NEUTRAL
                    },
                ],
            }),
        };
        let mut buf = [0u8; MAX_PAYLOAD];
        let n = p.encode(&mut buf).unwrap();
        assert_eq!(n, p.encoded_len());
        let d = PayloadIn::decode(&buf[..n]).unwrap();
        assert_eq!(d.rel, p.rel);
        assert_eq!(d.abs, p.abs);
        assert_eq!(d.wheel, p.wheel);
        assert_eq!(d.ack, p.ack);
        assert_eq!(d.ping, p.ping);
        assert_eq!(d.pong, p.pong);
        assert_eq!(d.pads, p.pads);
        let run = d.reliable.unwrap();
        assert_eq!(run.len(), events.len());
        let got: Vec<_> = run.iter().collect();
        for (i, (seq, e)) in got.iter().enumerate() {
            assert_eq!(*seq, (u32::MAX - 2).wrapping_add(i as u32));
            assert_eq!(*e, events[i]);
        }
    }

    #[test]
    fn max_payload_fits() {
        let events = [ReliableEvent::ReleaseAll; MAX_RELIABLE];
        let p = PayloadOut {
            rel: Some((1, 1)),
            abs: Some((1, 1)),
            wheel: Some((1, 1)),
            ack: Some(1),
            reliable: Some((0, &events)),
            ping: Some(1),
            pong: Some(1),
            pads: Some(Pads {
                mask: Pads::SLOT_MASK,
                state: [PadState::NEUTRAL; MAX_PADS],
            }),
        };
        assert_eq!(p.encoded_len(), MAX_PAYLOAD);
        let mut buf = [0u8; MAX_PAYLOAD];
        assert_eq!(p.encode(&mut buf), Ok(MAX_PAYLOAD));
        let too_many = [ReliableEvent::ReleaseAll; MAX_RELIABLE + 1];
        let p2 = PayloadOut {
            reliable: Some((0, &too_many)),
            ..Default::default()
        };
        let mut big = [0u8; 1024];
        assert_eq!(p2.encode(&mut big), Err(CodecError::TooManyEvents));
    }

    #[test]
    fn payload_rejects_garbage() {
        assert_eq!(PayloadIn::decode(&[]), Err(CodecError::Truncated));
        assert_eq!(PayloadIn::decode(&[0x80]), Err(CodecError::Truncated));
        assert_eq!(PayloadIn::decode(&[0x80, 0x02]), Err(CodecError::Malformed));
        assert_eq!(
            PayloadIn::decode(&[0x80, ext::PADS, 0x10]),
            Err(CodecError::Malformed)
        );
        assert_eq!(
            PayloadIn::decode(&[0x80, ext::PADS, 0x01, 0, 0]),
            Err(CodecError::Truncated)
        );
        assert_eq!(PayloadIn::decode(&[0x01, 0, 0]), Err(CodecError::Truncated));
        assert_eq!(PayloadIn::decode(&[0x00, 0]), Err(CodecError::Malformed));
        // count > 64
        assert_eq!(
            PayloadIn::decode(&[0x10, 0, 0, 0, 0, 65]),
            Err(CodecError::TooManyEvents)
        );
        // invalid event inside the run
        assert_eq!(
            PayloadIn::decode(&[0x10, 0, 0, 0, 0, 1, 0xEE, 0, 0, 0]),
            Err(CodecError::BadEvent)
        );
    }

    /// Deterministic fuzz: decoding arbitrary bytes must never panic.
    #[test]
    fn decode_never_panics() {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut buf = [0u8; 400];
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 400) as usize;
            for (i, b) in buf.iter_mut().enumerate().take(len) {
                *b = (x.rotate_left(i as u32 % 64) & 0xFF) as u8;
            }
            let _ = PayloadIn::decode(&buf[..len]);
            let _ = Header::decode(&buf[..len]);
            let _ = HostInfo::decode(&buf[..len]);
        }
    }

    #[test]
    fn host_info_roundtrip_and_truncation() {
        let h = HostInfo::new(2560, 1440, "gaming-pc");
        let mut buf = [0u8; 64];
        let n = h.encode(&mut buf).unwrap();
        let d = HostInfo::decode(&buf[..n]).unwrap();
        assert_eq!(d, h);
        assert_eq!(d.name(), "gaming-pc");
        assert_eq!(d.caps, 0);
        let hc = HostInfo::new(1, 2, "x").with_caps(caps::GAMEPAD);
        let n = hc.encode(&mut buf).unwrap();
        assert_eq!(HostInfo::decode(&buf[..n]).unwrap().caps, caps::GAMEPAD);
        // Older host: no caps byte at all.
        assert_eq!(HostInfo::decode(&buf[..n - 1]).unwrap().caps, 0);
        let long = "ñ".repeat(40); // 80 bytes, 2-byte chars
        let h2 = HostInfo::new(1, 1, &long);
        assert_eq!(h2.name().len(), 32);
        assert!(h2.name().chars().all(|c| c == 'ñ'));
    }
}
