//! Noise security: `Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s` via `snow`.
//!
//! ```text
//! HS1  client → host   psk, e                             (empty payload + tag)
//! HS2  host → client   e, ee, s, es                       payload: HostInfo
//! HS3  client → host   s, se                              payload: client name
//! ```
//!
//! * **PSK** = BLAKE2s("inputlink-psk-v1" ‖ 128-bit pairing code), mixed in
//!   **before** the first message (`psk0`):
//!   - the host authenticates HS1 with one hash + AEAD and drops it without
//!     doing any Diffie-Hellman if the code is wrong (cheap anti-DoS);
//!   - the client only accepts (and pins) a host key from an HS2 that proves
//!     knowledge of the code. With `psk3` the client would pin the key of a
//!     MITM that does not know the code before anyone noticed.
//! * **Pinning**: the client pins the host static key per address (first
//!   successful handshake); the host only accepts client static keys in its
//!   authorized list, or any key while a pairing window is open (then pins it).
//! * **Prologue** = "inputlink/1" ‖ session id: a handshake cannot be replayed
//!   into a different session.
//! * Transport: `StatelessTransportState` with the explicit packet number as
//!   nonce, shared lock-free by the TX and RX threads.

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use inputlink_core::codec::{HS_HEADER_LEN, Header, HostInfo, MAX_NAME, kind};
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::{Builder, HandshakeState, StatelessTransportState};

use crate::crypto::{CryptoError, PacketCipher};
use crate::handshake::{Acceptor, Connected, Connector, HandshakeIo, HsOutcome};
use crate::link::NetError;

/// Noise protocol name.
pub const PATTERN: &str = "Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s";
/// X25519 key length.
pub const KEY_LEN: usize = 32;
/// Static public key.
pub type PubKey = [u8; KEY_LEN];

const PSK_LABEL: &[u8] = b"inputlink-psk-v1";
const HS_RESEND: Duration = Duration::from_millis(200);
const PENDING_MAX: usize = 8;
const PENDING_TTL: Duration = Duration::from_secs(5);
/// Max HS1 per second processed by the host (each costs 2 DH ops).
const HS1_RATE: f64 = 20.0;

fn params() -> snow::params::NoiseParams {
    // The constant is a valid pattern; parsing cannot fail.
    match PATTERN.parse() {
        Ok(p) => p,
        Err(_) => unreachable!("PATTERN is valid"),
    }
}

fn hs_err(e: impl core::fmt::Display) -> NetError {
    NetError::Handshake(e.to_string())
}

fn prologue(session: u16) -> [u8; 13] {
    let mut p = [0u8; 13];
    p[..11].copy_from_slice(b"inputlink/1");
    p[11..].copy_from_slice(&session.to_le_bytes());
    p
}

// ------------------------------------------------------------------ hex ---

/// Lowercase hex.
pub fn to_hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(char::from(H[usize::from(x >> 4)]));
        s.push(char::from(H[usize::from(x & 15)]));
    }
    s
}

/// Parse hex into exactly `N` bytes.
pub fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim().as_bytes();
    if s.len() != N * 2 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; N];
    for (o, pair) in out.iter_mut().zip(s.as_chunks::<2>().0) {
        *o = (nib(pair[0])? << 4) | nib(pair[1])?;
    }
    Some(out)
}

fn random(buf: &mut [u8]) -> Result<(), NetError> {
    let mut rng = DefaultResolver
        .resolve_rng()
        .ok_or_else(|| hs_err("sin RNG"))?;
    rng.try_fill_bytes(buf).map_err(hs_err)
}

// ------------------------------------------------------------- identity ---

/// Persistent static X25519 key pair.
#[derive(Clone)]
pub struct Identity {
    /// Private key.
    pub private: [u8; KEY_LEN],
    /// Public key.
    pub public: PubKey,
}

impl core::fmt::Debug for Identity {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Identity({})", fingerprint(&self.public))
    }
}

impl Identity {
    /// New random key pair.
    pub fn generate() -> Result<Self, NetError> {
        let kp = Builder::new(params()).generate_keypair().map_err(hs_err)?;
        let private = kp.private.try_into().map_err(|_| hs_err("clave"))?;
        let public = kp.public.try_into().map_err(|_| hs_err("clave"))?;
        Ok(Self { private, public })
    }

    /// Serialize as `private_hex public_hex`.
    pub fn to_text(&self) -> String {
        format!("{} {}\n", to_hex(&self.private), to_hex(&self.public))
    }

    /// Parse [`Identity::to_text`].
    pub fn from_text(s: &str) -> Option<Self> {
        let mut it = s.split_whitespace();
        let private = from_hex(it.next()?)?;
        let public = from_hex(it.next()?)?;
        Some(Self { private, public })
    }
}

/// Short human fingerprint of a public key (first 8 bytes, grouped).
pub fn fingerprint(k: &PubKey) -> String {
    let h = to_hex(&k[..8]);
    format!("{}:{}:{}:{}", &h[..4], &h[4..8], &h[8..12], &h[12..])
}

// ---------------------------------------------------------- pairing code ---

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// 128-bit pairing code, shown as 26 base32 chars: `XXXXX-XXXXX-XXXXX-XXXXX-XXXXXX`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PairingCode([u8; 16]);

impl core::fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("PairingCode(…)")
    }
}

impl PairingCode {
    /// Fresh random code.
    pub fn generate() -> Result<Self, NetError> {
        let mut b = [0u8; 16];
        random(&mut b)?;
        Ok(Self(b))
    }

    /// Parse, ignoring separators/spaces/case; accepts 0→O, 1→I, 8→B.
    pub fn parse(s: &str) -> Option<Self> {
        let mut acc: u32 = 0;
        let mut bits = 0u32;
        let mut out = [0u8; 16];
        let mut n = 0usize;
        let mut chars = 0usize;
        for c in s.bytes() {
            let c = match c.to_ascii_uppercase() {
                b'-' | b' ' | b'\t' | b'\n' | b'\r' => continue,
                b'0' => b'O',
                b'1' => b'I',
                b'8' => b'B',
                c => c,
            };
            let v = B32.iter().position(|&x| x == c)? as u32;
            chars += 1;
            acc = (acc << 5) | v;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                *out.get_mut(n)? = (acc >> bits) as u8;
                n += 1;
                acc &= (1 << bits) - 1;
            }
        }
        // 26 chars = 130 bits: 2 trailing bits must be zero.
        (chars == 26 && n == 16 && acc == 0).then_some(Self(out))
    }

    /// Raw bytes (for storage).
    pub fn bytes(&self) -> [u8; 16] {
        self.0
    }

    /// From raw bytes.
    pub fn from_bytes(b: [u8; 16]) -> Self {
        Self(b)
    }

    /// Noise PSK derived from the code.
    pub fn psk(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        if let Some(mut h) = DefaultResolver.resolve_hash(&snow::params::HashChoice::Blake2s) {
            h.reset();
            h.input(PSK_LABEL);
            h.input(&self.0);
            h.result(&mut out);
        }
        out
    }
}

impl core::fmt::Display for PairingCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut acc: u32 = 0;
        let mut bits = 0u32;
        let mut s = String::with_capacity(30);
        let push = |s: &mut String, v: u32| {
            if matches!(s.len(), 5 | 11 | 17 | 23) {
                s.push('-');
            }
            s.push(char::from(B32[(v & 31) as usize]));
        };
        for &b in &self.0 {
            acc = (acc << 8) | u32::from(b);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                push(&mut s, acc >> bits);
                acc &= (1 << bits) - 1;
            }
        }
        if bits > 0 {
            push(&mut s, acc << (5 - bits));
        }
        f.write_str(&s)
    }
}

// --------------------------------------------------------------- cipher ---

/// Transport cipher: ChaCha20-Poly1305 with an explicit nonce.
pub struct NoiseCipher(StatelessTransportState);

impl PacketCipher for NoiseCipher {
    #[inline]
    fn seal(&self, nonce: u64, plaintext: &[u8], out: &mut [u8]) -> Result<usize, CryptoError> {
        self.0
            .write_message(nonce, plaintext, out)
            .map_err(|_| CryptoError::BufferTooSmall)
    }

    #[inline]
    fn open(&self, nonce: u64, ciphertext: &[u8], out: &mut [u8]) -> Result<usize, CryptoError> {
        self.0
            .read_message(nonce, ciphertext, out)
            .map_err(|_| CryptoError::Auth)
    }
}

fn hs_packet(k: u8, session: u16, msg: &[u8], out: &mut [u8]) -> Option<usize> {
    let h = Header {
        kind: k,
        session,
        packet_no: 0,
    };
    let n = h.encode(out).ok()?;
    out.get_mut(n..n + msg.len())?.copy_from_slice(msg);
    Some(n + msg.len())
}

fn name_bytes(name: &str) -> &[u8] {
    let mut end = name.len().min(MAX_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name.as_bytes()[..end]
}

// ------------------------------------------------------------ connector ---

/// What the client knows about one host.
#[derive(Clone, Debug)]
pub struct HostKey {
    /// PSK from the host's pairing code.
    pub psk: [u8; 32],
    /// Pinned host static key (`None` until the first handshake).
    pub pinned: Option<PubKey>,
}

/// Called when the client pins a new host key: persist it.
pub type OnHostPinned = Box<dyn FnMut(SocketAddr, PubKey) + Send>;

/// Client side of the handshake.
pub struct NoiseConnector {
    identity: Identity,
    name: String,
    hosts: HashMap<SocketAddr, HostKey>,
    any: Option<[u8; 32]>,
    on_pin: Option<OnHostPinned>,
}

impl NoiseConnector {
    /// `hosts`: per-address PSK and pinned key.
    pub fn new(
        identity: Identity,
        name: &str,
        hosts: HashMap<SocketAddr, HostKey>,
        on_pin: Option<OnHostPinned>,
    ) -> Self {
        Self {
            identity,
            name: name.to_owned(),
            hosts,
            any: None,
            on_pin,
        }
    }

    /// Any address with this PSK, **without pinning**. Benchmarks/tests only:
    /// the PSK still authenticates both sides, but a code holder could
    /// impersonate the host.
    pub fn any_host(identity: Identity, name: &str, psk: [u8; 32]) -> Self {
        Self {
            identity,
            name: name.to_owned(),
            hosts: HashMap::new(),
            any: Some(psk),
            on_pin: None,
        }
    }
}

impl Connector for NoiseConnector {
    fn connect(
        &mut self,
        io: &HandshakeIo<'_>,
        session: u16,
        timeout: Duration,
    ) -> Result<Connected, NetError> {
        let peer = io.peer()?;
        let key = self
            .hosts
            .get(&peer)
            .cloned()
            .or(self.any.map(|psk| HostKey { psk, pinned: None }))
            .ok_or_else(|| hs_err(format!("{peer}: no emparejado (usá `inputlink pair`)")))?;
        let pro = prologue(session);
        let mut hs = Builder::new(params())
            .local_private_key(&self.identity.private)
            .and_then(|b| b.psk(0, &key.psk))
            .and_then(|b| b.prologue(&pro))
            .and_then(Builder::build_initiator)
            .map_err(hs_err)?;
        let mut msg = [0u8; 256];
        let mut pkt = [0u8; 300];
        let n = hs.write_message(&[], &mut msg).map_err(hs_err)?;
        let hs1_len =
            hs_packet(kind::HS1, session, &msg[..n], &mut pkt).ok_or_else(|| hs_err("HS1"))?;
        let hs1 = pkt[..hs1_len].to_vec();

        let deadline = Instant::now() + timeout;
        let mut next_send = Instant::now();
        let info = loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(hs_err(format!(
                    "{peer}: sin respuesta (host apagado, firewall o código de emparejamiento incorrecto)"
                )));
            }
            if now >= next_send {
                io.send(&hs1)?;
                next_send = now + HS_RESEND;
            }
            let Some(p) = io.recv(next_send.min(deadline)) else {
                continue;
            };
            let Ok((h, body)) = Header::decode(&p) else {
                continue;
            };
            if h.kind != kind::HS2 || h.session != session {
                continue;
            }
            let mut payload = [0u8; 128];
            let m = hs
                .read_message(body, &mut payload)
                .map_err(|_| hs_err(format!("{peer}: HS2 inválido (paquete alterado)")))?;
            break HostInfo::decode(&payload[..m]).ok();
        };

        let remote: PubKey = hs
            .get_remote_static()
            .and_then(|k| k.try_into().ok())
            .ok_or_else(|| hs_err("sin clave estática del host"))?;
        match key.pinned {
            Some(p) if p != remote => {
                return Err(hs_err(format!(
                    "{peer}: ¡la clave del host cambió! esperada {} recibida {}. \
                     Si reinstalaste el host, volvé a emparejar; si no, puede ser un ataque",
                    fingerprint(&p),
                    fingerprint(&remote)
                )));
            }
            Some(_) => {}
            None if self.any.is_some() && !self.hosts.contains_key(&peer) => {}
            None => {
                if let Some(e) = self.hosts.get_mut(&peer) {
                    e.pinned = Some(remote);
                }
                if let Some(cb) = self.on_pin.as_mut() {
                    cb(peer, remote);
                }
            }
        }

        let n = hs
            .write_message(name_bytes(&self.name), &mut msg)
            .map_err(hs_err)?;
        let len =
            hs_packet(kind::HS3, session, &msg[..n], &mut pkt).ok_or_else(|| hs_err("HS3"))?;
        // Twice: a lost HS3 would otherwise cost a full timeout + backoff.
        io.send(&pkt[..len])?;
        io.send(&pkt[..len])?;
        let t = hs.into_stateless_transport_mode().map_err(hs_err)?;
        Ok(Connected {
            cipher: Arc::new(NoiseCipher(t)),
            host: info,
        })
    }
}

// ------------------------------------------------------------- acceptor ---

/// Called when the host authorizes a new client during a pairing window.
pub type OnClientPaired = Box<dyn FnMut(PubKey, &str) + Send>;

/// Why the host refused a handshake (for the UI/log).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reject {
    /// HS1 did not authenticate: wrong pairing code (or another install).
    WrongCode,
    /// Correct code, but the client key is not authorized and no pairing
    /// window is open.
    NotAuthorized {
        /// Name the client sent.
        name: String,
        /// Client static key.
        key: PubKey,
    },
}

/// Called when the host refuses a handshake.
pub type OnReject = Box<dyn FnMut(SocketAddr, Reject) + Send>;

struct Pending {
    peer: SocketAddr,
    session: u16,
    hs: HandshakeState,
    hs1: Vec<u8>,
    hs2: Vec<u8>,
    at: Instant,
}

/// Host side of the handshake.
pub struct NoiseAcceptor {
    identity: Identity,
    psk: [u8; 32],
    info: HostInfo,
    authorized: HashMap<PubKey, String>,
    pairing_until: Option<Instant>,
    on_pair: Option<OnClientPaired>,
    on_reject: Option<OnReject>,
    pending: Vec<Pending>,
    tokens: f64,
    last_refill: Instant,
    /// Handshakes rejected because the client is not authorized.
    pub unauthorized: u64,
}

impl NoiseAcceptor {
    /// New acceptor. `authorized`: pinned client keys → names.
    pub fn new(
        identity: Identity,
        code: &PairingCode,
        info: HostInfo,
        authorized: HashMap<PubKey, String>,
    ) -> Self {
        Self {
            identity,
            psk: code.psk(),
            info,
            authorized,
            pairing_until: None,
            on_pair: None,
            on_reject: None,
            pending: Vec::new(),
            tokens: HS1_RATE,
            last_refill: Instant::now(),
            unauthorized: 0,
        }
    }

    /// Accept (and pin) unknown clients that know the code for `window`.
    pub fn open_pairing(&mut self, window: Duration, on_pair: OnClientPaired) {
        self.pairing_until = Some(Instant::now() + window);
        self.on_pair = Some(on_pair);
    }

    /// Report refused handshakes.
    pub fn set_on_reject(&mut self, cb: OnReject) {
        self.on_reject = Some(cb);
    }

    fn reject(&mut self, peer: SocketAddr, why: Reject) {
        self.unauthorized += 1;
        if let Some(cb) = self.on_reject.as_mut() {
            cb(peer, why);
        }
    }

    fn pairing_open(&self) -> bool {
        self.pairing_until.is_some_and(|t| Instant::now() < t)
    }

    fn hs1(&mut self, peer: SocketAddr, hdr: &Header, body: &[u8], out: &mut [u8]) -> HsOutcome {
        // Retransmitted HS1: replay the cached HS2 (keeps the same state).
        if let Some(p) = self
            .pending
            .iter()
            .find(|p| p.peer == peer && p.session == hdr.session && p.hs1 == body)
        {
            return match out.get_mut(..p.hs2.len()) {
                Some(dst) => {
                    dst.copy_from_slice(&p.hs2);
                    HsOutcome::Reply(p.hs2.len())
                }
                None => HsOutcome::Ignore,
            };
        }
        // Token bucket against HS1 floods (each one costs DH operations).
        let now = Instant::now();
        self.tokens =
            (self.tokens + (now - self.last_refill).as_secs_f64() * HS1_RATE).min(HS1_RATE);
        self.last_refill = now;
        if self.tokens < 1.0 {
            return HsOutcome::Ignore;
        }
        self.tokens -= 1.0;

        let pro = prologue(hdr.session);
        let Ok(mut hs) = Builder::new(params())
            .local_private_key(&self.identity.private)
            .and_then(|b| b.psk(0, &self.psk))
            .and_then(|b| b.prologue(&pro))
            .and_then(Builder::build_responder)
        else {
            return HsOutcome::Ignore;
        };
        let mut scratch = [0u8; 64];
        if hs.read_message(body, &mut scratch).is_err() {
            // Wrong pairing code (or garbage): no DH was done.
            self.reject(peer, Reject::WrongCode);
            return HsOutcome::Ignore;
        }
        let mut info = [0u8; 64];
        let Ok(il) = self.info.encode(&mut info) else {
            return HsOutcome::Ignore;
        };
        let mut msg = [0u8; 256];
        let Ok(n) = hs.write_message(&info[..il], &mut msg) else {
            return HsOutcome::Ignore;
        };
        let Some(len) = hs_packet(kind::HS2, hdr.session, &msg[..n], out) else {
            return HsOutcome::Ignore;
        };
        self.pending.retain(|p| {
            p.at.elapsed() < PENDING_TTL && !(p.peer == peer && p.session == hdr.session)
        });
        if self.pending.len() >= PENDING_MAX {
            self.pending.remove(0);
        }
        self.pending.push(Pending {
            peer,
            session: hdr.session,
            hs,
            hs1: body.to_vec(),
            hs2: out[..len].to_vec(),
            at: now,
        });
        HsOutcome::Reply(len)
    }

    fn hs3(&mut self, peer: SocketAddr, hdr: &Header, body: &[u8]) -> HsOutcome {
        let Some(i) = self
            .pending
            .iter()
            .position(|p| p.peer == peer && p.session == hdr.session)
        else {
            return HsOutcome::Ignore; // includes the duplicated HS3
        };
        let mut p = self.pending.swap_remove(i);
        let mut payload = [0u8; 128];
        let Ok(n) = p.hs.read_message(body, &mut payload) else {
            return HsOutcome::Ignore;
        };
        let name = String::from_utf8_lossy(&payload[..n.min(MAX_NAME)]).into_owned();
        let Some(remote) =
            p.hs.get_remote_static()
                .and_then(|k| PubKey::try_from(k).ok())
        else {
            return HsOutcome::Ignore;
        };
        if !self.authorized.contains_key(&remote) {
            if !self.pairing_open() {
                self.reject(peer, Reject::NotAuthorized { name, key: remote });
                return HsOutcome::Ignore;
            }
            self.authorized.insert(remote, name.clone());
            if let Some(cb) = self.on_pair.as_mut() {
                cb(remote, &name);
            }
        }
        match p.hs.into_stateless_transport_mode() {
            Ok(t) => HsOutcome::Established {
                cipher: Arc::new(NoiseCipher(t)),
                client_name: name,
            },
            Err(_) => HsOutcome::Ignore,
        }
    }
}

impl Acceptor for NoiseAcceptor {
    fn on_handshake(
        &mut self,
        peer: SocketAddr,
        hdr: &Header,
        body: &[u8],
        out: &mut [u8],
    ) -> HsOutcome {
        match hdr.kind {
            kind::HS1 => self.hs1(peer, hdr, body, out),
            kind::HS3 => self.hs3(peer, hdr, body),
            _ => HsOutcome::Ignore,
        }
    }
}

/// Complete an in-memory handshake and return (initiator, responder)
/// transport ciphers. For benchmarks.
pub fn cipher_pair() -> Result<(NoiseCipher, NoiseCipher), NetError> {
    let psk = PairingCode::generate()?.psk();
    let (a, b) = (Identity::generate()?, Identity::generate()?);
    let pro = prologue(1);
    let mut i = Builder::new(params())
        .local_private_key(&a.private)
        .and_then(|x| x.psk(0, &psk))
        .and_then(|x| x.prologue(&pro))
        .and_then(Builder::build_initiator)
        .map_err(hs_err)?;
    let mut r = Builder::new(params())
        .local_private_key(&b.private)
        .and_then(|x| x.psk(0, &psk))
        .and_then(|x| x.prologue(&pro))
        .and_then(Builder::build_responder)
        .map_err(hs_err)?;
    let (mut m, mut p) = ([0u8; 256], [0u8; 256]);
    let n = i.write_message(&[], &mut m).map_err(hs_err)?;
    r.read_message(&m[..n], &mut p).map_err(hs_err)?;
    let n = r.write_message(&[], &mut m).map_err(hs_err)?;
    i.read_message(&m[..n], &mut p).map_err(hs_err)?;
    let n = i.write_message(&[], &mut m).map_err(hs_err)?;
    r.read_message(&m[..n], &mut p).map_err(hs_err)?;
    Ok((
        NoiseCipher(i.into_stateless_transport_mode().map_err(hs_err)?),
        NoiseCipher(r.into_stateless_transport_mode().map_err(hs_err)?),
    ))
}

/// One-shot handshake outside a [`crate::ClientLink`] (used by `inputlink pair`).
pub fn connect_once(
    connector: &mut dyn Connector,
    host: SocketAddr,
    timeout: Duration,
) -> Result<Connected, NetError> {
    let bind: SocketAddr = if host.is_ipv4() {
        SocketAddr::from(([0, 0, 0, 0], 0))
    } else {
        SocketAddr::from(([0u16; 8], 0))
    };
    let sock = UdpSocket::bind(bind)?;
    sock.connect(host)?;
    let rx_sock = sock.try_clone()?;
    rx_sock.set_read_timeout(Some(Duration::from_millis(50)))?;
    let (tx, rx) = crossbeam_channel::bounded::<Vec<u8>>(16);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let t = std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        while !stop2.load(std::sync::atomic::Ordering::Acquire) {
            if let Ok(n) = rx_sock.recv(&mut buf)
                && n >= HS_HEADER_LEN
            {
                let _ = tx.try_send(buf[..n].to_vec());
            }
        }
    });
    let io = HandshakeIo {
        sock: &sock,
        rx: &rx,
    };
    let r = connector.connect(&io, 1, timeout);
    stop.store(true, std::sync::atomic::Ordering::Release);
    let _ = t.join();
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_roundtrip_and_typos() {
        for _ in 0..50 {
            let c = PairingCode::generate().unwrap();
            let s = c.to_string();
            assert_eq!(s.len(), 30, "{s}");
            assert_eq!(PairingCode::parse(&s), Some(c));
            assert_eq!(
                PairingCode::parse(&s.to_lowercase().replace('-', " ")),
                Some(c)
            );
        }
        let c = PairingCode::from_bytes([0; 16]);
        assert_eq!(c.to_string(), "AAAAA-AAAAA-AAAAA-AAAAA-AAAAAA");
        // 0 → O is accepted; too short / non-zero padding rejected.
        assert!(PairingCode::parse("AAAAA-AAAAA-AAAAA-AAAAA-AAAAA").is_none());
        assert!(PairingCode::parse("AAAAA-AAAAA-AAAAA-AAAAA-AAAAAB").is_none());
        assert!(PairingCode::parse("AAAAA-AAAAA-AAAAA-AAAAA-AAAAA!").is_none());
        assert_ne!(c.psk(), PairingCode::from_bytes([1; 16]).psk());
    }

    #[test]
    fn hex_and_identity() {
        let id = Identity::generate().unwrap();
        let back = Identity::from_text(&id.to_text()).unwrap();
        assert_eq!(back.public, id.public);
        assert_eq!(back.private, id.private);
        assert!(from_hex::<2>("zz00").is_none());
        assert_eq!(from_hex::<2>("ABff"), Some([0xab, 0xff]));
    }
}
