//! `relay-crypto` — session keys and datagram sealing.
//!
//! Handshake: the client sends an ephemeral X25519 key; the server answers with
//! its own ephemeral key and its long-term *identity* key. Both Diffie-Hellman
//! results feed the session keys, so only the holder of the identity secret can
//! complete the session: a client that pins the identity key is protected
//! against an active man in the middle. A client that does not pin is only
//! protected against passive eavesdropping.
//!
//! Each direction has its own ChaCha20-Poly1305 key. A datagram carries a
//! 64-bit counter used as nonce; [`Session::open`] refuses replays.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};
use thiserror::Error;
use x25519_dalek::{PublicKey, StaticSecret};

/// Size of a public or secret key.
pub const KEY_LEN: usize = 32;
/// Bytes [`Session::seal`] adds to a plaintext: counter (8) + tag (16).
pub const SEAL_OVERHEAD: usize = 24;
/// Datagrams older than this many counters are refused.
const REPLAY_WINDOW: u64 = 1024;

/// Public key bytes.
pub type PublicBytes = [u8; KEY_LEN];

/// Cryptographic failures.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CryptoError {
    /// The operating system could not provide randomness.
    #[error("no OS randomness")]
    Randomness,
    /// Ciphertext was altered, truncated or sealed with another key.
    #[error("authentication failed")]
    Authentication,
    /// Counter already seen or too old.
    #[error("replayed datagram")]
    Replay,
    /// The peer sent a degenerate key.
    #[error("invalid public key")]
    InvalidKey,
}

/// An X25519 key pair (ephemeral or long-term identity).
#[derive(Clone)]
pub struct KeyPair {
    secret: StaticSecret,
    public: PublicBytes,
}

impl KeyPair {
    /// Fresh random pair.
    pub fn generate() -> Result<Self, CryptoError> {
        let mut bytes = [0u8; KEY_LEN];
        getrandom::getrandom(&mut bytes).map_err(|_| CryptoError::Randomness)?;
        Ok(Self::from_secret(bytes))
    }

    /// Rebuilds a pair from a stored secret.
    pub fn from_secret(bytes: [u8; KEY_LEN]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    /// Public half.
    pub fn public(&self) -> PublicBytes {
        self.public
    }

    /// Secret half, for persisting the server identity. Keep it private.
    pub fn secret_bytes(&self) -> [u8; KEY_LEN] {
        self.secret.to_bytes()
    }

    fn dh(&self, their: &PublicBytes) -> Result<[u8; KEY_LEN], CryptoError> {
        let shared = self.secret.diffie_hellman(&PublicKey::from(*their));
        if !shared.was_contributory() {
            return Err(CryptoError::InvalidKey);
        }
        Ok(shared.to_bytes())
    }
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyPair(..)")
    }
}

/// The three public keys of one handshake.
#[derive(Debug, Clone, Copy)]
pub struct Transcript {
    /// Client ephemeral key.
    pub client: PublicBytes,
    /// Server ephemeral key.
    pub server: PublicBytes,
    /// Server identity key.
    pub identity: PublicBytes,
}

/// Sealing and opening state for one established session.
pub struct Session {
    send: ChaCha20Poly1305,
    recv: ChaCha20Poly1305,
    next_counter: u64,
    highest_seen: Option<u64>,
    seen: [u64; (REPLAY_WINDOW / 64) as usize],
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session(..)")
    }
}

impl Session {
    /// Client side: `ephemeral` is the pair whose public half is `t.client`.
    pub fn client(ephemeral: &KeyPair, t: &Transcript) -> Result<Self, CryptoError> {
        let ee = ephemeral.dh(&t.server)?;
        let es = ephemeral.dh(&t.identity)?;
        Ok(Self::derive(&ee, &es, t, true))
    }

    /// Server side: `ephemeral` matches `t.server`, `identity` matches `t.identity`.
    pub fn server(
        ephemeral: &KeyPair,
        identity: &KeyPair,
        t: &Transcript,
    ) -> Result<Self, CryptoError> {
        let ee = ephemeral.dh(&t.client)?;
        let es = identity.dh(&t.client)?;
        Ok(Self::derive(&ee, &es, t, false))
    }

    fn derive(ee: &[u8], es: &[u8], t: &Transcript, is_client: bool) -> Self {
        let key = |label: &[u8]| {
            let mut h = Sha256::new();
            for part in [label, ee, es, &t.client, &t.server, &t.identity] {
                h.update(part);
            }
            ChaCha20Poly1305::new(Key::from_slice(&h.finalize()))
        };
        let to_server = key(b"relay v1 client to server");
        let to_client = key(b"relay v1 server to client");
        let (send, recv) = if is_client { (to_server, to_client) } else { (to_client, to_server) };
        Self { send, recv, next_counter: 0, highest_seen: None, seen: [0; 16] }
    }

    /// Encrypts `plain`, authenticating `aad` too.
    /// Output: `counter u64 LE | ciphertext | tag`.
    pub fn seal(&mut self, aad: &[u8], plain: &[u8]) -> Vec<u8> {
        let counter = self.next_counter;
        self.next_counter += 1;
        let sealed = self
            .send
            .encrypt(&nonce(counter), Payload { msg: plain, aad })
            .expect("datagram-sized plaintext always encrypts");
        let mut out = counter.to_le_bytes().to_vec();
        out.extend_from_slice(&sealed);
        out
    }

    /// Inverse of the remote's [`Session::seal`]. Each counter is accepted once.
    pub fn open(&mut self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let (head, body) = sealed.split_first_chunk::<8>().ok_or(CryptoError::Authentication)?;
        let counter = u64::from_le_bytes(*head);
        if self.is_replay(counter) {
            return Err(CryptoError::Replay);
        }
        let plain = self
            .recv
            .decrypt(&nonce(counter), Payload { msg: body, aad })
            .map_err(|_| CryptoError::Authentication)?;
        self.mark_seen(counter);
        Ok(plain)
    }

    fn is_replay(&self, counter: u64) -> bool {
        match self.highest_seen {
            Some(h) if counter <= h => h - counter >= REPLAY_WINDOW || self.bit(counter),
            _ => false,
        }
    }

    fn bit(&self, counter: u64) -> bool {
        let i = counter % REPLAY_WINDOW;
        self.seen[(i / 64) as usize] & (1 << (i % 64)) != 0
    }

    fn mark_seen(&mut self, counter: u64) {
        // Slots between the old and new highest counter belong to unseen values.
        let start = self.highest_seen.map_or(0, |h| h + 1);
        if counter >= start {
            let gap = (counter - start).min(REPLAY_WINDOW);
            for c in counter - gap..=counter {
                let i = c % REPLAY_WINDOW;
                self.seen[(i / 64) as usize] &= !(1 << (i % 64));
            }
            self.highest_seen = Some(counter);
        }
        let i = counter % REPLAY_WINDOW;
        self.seen[(i / 64) as usize] |= 1 << (i % 64);
    }
}

fn nonce(counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[..8].copy_from_slice(&counter.to_le_bytes());
    *Nonce::from_slice(&n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Session, Session) {
        let (c, s, id) = (
            KeyPair::generate().unwrap(),
            KeyPair::generate().unwrap(),
            KeyPair::generate().unwrap(),
        );
        let t = Transcript { client: c.public(), server: s.public(), identity: id.public() };
        (Session::client(&c, &t).unwrap(), Session::server(&s, &id, &t).unwrap())
    }

    #[test]
    fn both_directions_roundtrip_and_hide_the_plaintext() {
        let (mut c, mut s) = pair();
        let sealed = c.seal(b"hdr", b"secret token");
        assert_eq!(sealed.len(), 12 + SEAL_OVERHEAD);
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        assert_eq!(s.open(b"hdr", &sealed).unwrap(), b"secret token");
        let back = s.seal(b"", b"ok");
        assert_eq!(c.open(b"", &back).unwrap(), b"ok");
    }

    #[test]
    fn tampering_with_body_or_header_is_refused() {
        let (mut c, mut s) = pair();
        let sealed = c.seal(b"hdr", b"data");
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(s.open(b"hdr", &bad), Err(CryptoError::Authentication));
        assert_eq!(s.open(b"HDR", &sealed), Err(CryptoError::Authentication));
        assert!(s.open(b"hdr", &sealed).is_ok(), "failed attempts do not burn the counter");
    }

    #[test]
    fn replays_and_very_old_datagrams_are_refused() {
        let (mut c, mut s) = pair();
        let all: Vec<_> = (0..1500).map(|_| c.seal(b"", b"x")).collect();
        assert!(s.open(b"", &all[5]).is_ok());
        assert_eq!(s.open(b"", &all[5]), Err(CryptoError::Replay));
        assert!(s.open(b"", &all[3]).is_ok(), "reordering inside the window is fine");
        assert!(s.open(b"", &all[1400]).is_ok());
        assert_eq!(s.open(b"", &all[10]), Err(CryptoError::Replay), "outside the window");
        assert!(s.open(b"", &all[1029]).is_ok(), "slot of counter 5 was cleared");
    }

    #[test]
    fn sessions_have_distinct_keys() {
        let (mut c1, _) = pair();
        let (_, mut s2) = pair();
        assert_eq!(s2.open(b"", &c1.seal(b"", b"x")), Err(CryptoError::Authentication));
    }

    #[test]
    fn wrong_identity_secret_cannot_complete_the_session() {
        let (c, s) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let (real, fake) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let t = Transcript { client: c.public(), server: s.public(), identity: real.public() };
        let mut client = Session::client(&c, &t).unwrap();
        let mut impostor = Session::server(&s, &fake, &t).unwrap();
        assert!(impostor.open(b"", &client.seal(b"", b"x")).is_err());
    }
}
