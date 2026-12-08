//! Packet ciphers. The transport only needs stateless AEAD with an explicit
//! nonce (= packet number), so a cipher can be shared by the TX and RX threads
//! through an `Arc` without any lock.

use inputlink_core::codec::TAG_LEN;

/// AEAD failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoError {
    /// Output buffer too small.
    BufferTooSmall,
    /// Authentication failed (tampered, wrong key, wrong nonce).
    Auth,
}

impl core::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for CryptoError {}

/// Stateless packet AEAD. `seal` writes `plaintext.len() + TAG_LEN` bytes.
pub trait PacketCipher: Send + Sync + 'static {
    /// Encrypt + authenticate `plaintext` into `out`. Returns bytes written.
    fn seal(&self, nonce: u64, plaintext: &[u8], out: &mut [u8]) -> Result<usize, CryptoError>;
    /// Verify + decrypt `ciphertext` into `out`. Returns plaintext length.
    fn open(&self, nonce: u64, ciphertext: &[u8], out: &mut [u8]) -> Result<usize, CryptoError>;
}

/// **No encryption, no authentication.** Only for tests and for measuring the
/// cost of real crypto in benchmarks. Keeps the 16-byte tag (zeros) so packet
/// sizes are identical to the real thing. Never selectable from the CLI.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullCipher;

impl PacketCipher for NullCipher {
    #[inline]
    fn seal(&self, _nonce: u64, plaintext: &[u8], out: &mut [u8]) -> Result<usize, CryptoError> {
        let n = plaintext.len();
        let dst = out
            .get_mut(..n + TAG_LEN)
            .ok_or(CryptoError::BufferTooSmall)?;
        let (body, tag) = dst.split_at_mut(n);
        body.copy_from_slice(plaintext);
        tag.fill(0);
        Ok(n + TAG_LEN)
    }

    #[inline]
    fn open(&self, _nonce: u64, ciphertext: &[u8], out: &mut [u8]) -> Result<usize, CryptoError> {
        let n = ciphertext
            .len()
            .checked_sub(TAG_LEN)
            .ok_or(CryptoError::Auth)?;
        let (body, tag) = ciphertext.split_at(n);
        if tag.iter().any(|&b| b != 0) {
            return Err(CryptoError::Auth);
        }
        out.get_mut(..n)
            .ok_or(CryptoError::BufferTooSmall)?
            .copy_from_slice(body);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_roundtrip_and_tamper() {
        let c = NullCipher;
        let mut ct = [0u8; 64];
        let n = c.seal(1, b"hello", &mut ct).unwrap();
        assert_eq!(n, 5 + TAG_LEN);
        let mut pt = [0u8; 64];
        assert_eq!(c.open(1, &ct[..n], &mut pt), Ok(5));
        assert_eq!(&pt[..5], b"hello");
        ct[n - 1] = 1;
        assert_eq!(c.open(1, &ct[..n], &mut pt), Err(CryptoError::Auth));
        assert_eq!(c.open(1, &ct[..3], &mut pt), Err(CryptoError::Auth));
        assert_eq!(
            c.seal(1, b"hello", &mut [0u8; 8]),
            Err(CryptoError::BufferTooSmall)
        );
    }
}
