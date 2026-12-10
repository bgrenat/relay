//! Transport frame: 19-byte header in front of every UDP datagram.
//!
//! ```text
//! offset size field
//! 0      1    kind      (FrameKind)
//! 1      4    token     session token, 0 before Welcome
//! 5      2    seq       datagram sequence number
//! 7      2    ack       latest seq received from the remote
//! 9      4    ack_bits  bit i set = seq (ack - 1 - i) received
//! 13     2    rel_id    reliable message id (DataReliable only)
//! 15     4    crc32     over the whole frame, this field zeroed
//! 19     N    body
//! ```

use crate::TransportError;

/// Size of the frame header in bytes.
pub const FRAME_HEADER_LEN: usize = 19;

/// Body size of a `ConnectRequest`, padded so a `Challenge` is never larger
/// than the request that caused it (no amplification).
pub const CONNECT_BODY_LEN: usize = 64;

const CRC_RANGE: std::ops::Range<usize> = 15..19;

/// Frame kind byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    /// Client → server: `nonce u64 | cookie u64 | zero padding`.
    ConnectRequest = 1,
    /// Server → client: `nonce u64 | cookie u64`.
    Challenge = 2,
    /// Server → client: session accepted, token in header.
    Welcome = 3,
    /// Unreliable payload (protocol packet).
    Data = 4,
    /// Reliable payload (protocol packet), deduplicated by `rel_id`.
    DataReliable = 5,
    /// Keepalive, carries acks only.
    Ping = 6,
    /// Either side closes the session.
    Disconnect = 7,
    /// Reliable chunk of an ordered message.
    DataOrdered = 8,
}

impl FrameKind {
    fn from_u8(v: u8) -> Result<Self, TransportError> {
        Ok(match v {
            1 => Self::ConnectRequest,
            2 => Self::Challenge,
            3 => Self::Welcome,
            4 => Self::Data,
            5 => Self::DataReliable,
            6 => Self::Ping,
            7 => Self::Disconnect,
            8 => Self::DataOrdered,
            _ => return Err(TransportError::InvalidFrame("unknown kind")),
        })
    }
}

/// Decoded frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    /// Frame kind.
    pub kind: FrameKind,
    /// Session token (0 during handshake).
    pub token: u32,
    /// Datagram sequence number.
    pub seq: u16,
    /// Latest remote sequence number received.
    pub ack: u16,
    /// Receipt bitfield for the 32 sequence numbers before `ack`.
    pub ack_bits: u32,
    /// Reliable message id; meaningful only for [`FrameKind::DataReliable`].
    pub rel_id: u16,
}

/// Builds a complete datagram: header + `body`, CRC filled in.
pub fn encode_frame(h: &FrameHeader, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; FRAME_HEADER_LEN + body.len()];
    out[0] = h.kind as u8;
    out[1..5].copy_from_slice(&h.token.to_le_bytes());
    out[5..7].copy_from_slice(&h.seq.to_le_bytes());
    out[7..9].copy_from_slice(&h.ack.to_le_bytes());
    out[9..13].copy_from_slice(&h.ack_bits.to_le_bytes());
    out[13..15].copy_from_slice(&h.rel_id.to_le_bytes());
    out[FRAME_HEADER_LEN..].copy_from_slice(body);
    let crc = frame_crc(&out);
    out[CRC_RANGE].copy_from_slice(&crc.to_le_bytes());
    out
}

/// Parses a datagram, verifying its CRC. Returns the header and the body slice.
pub fn decode_frame(bytes: &[u8]) -> Result<(FrameHeader, &[u8]), TransportError> {
    if bytes.len() < FRAME_HEADER_LEN {
        return Err(TransportError::InvalidFrame("shorter than header"));
    }
    let stored = u32::from_le_bytes(le4(&bytes[CRC_RANGE]));
    if stored != frame_crc(bytes) {
        return Err(TransportError::InvalidFrame("CRC mismatch"));
    }
    let h = FrameHeader {
        kind: FrameKind::from_u8(bytes[0])?,
        token: u32::from_le_bytes(le4(&bytes[1..5])),
        seq: u16::from_le_bytes([bytes[5], bytes[6]]),
        ack: u16::from_le_bytes([bytes[7], bytes[8]]),
        ack_bits: u32::from_le_bytes(le4(&bytes[9..13])),
        rel_id: u16::from_le_bytes([bytes[13], bytes[14]]),
    };
    Ok((h, &bytes[FRAME_HEADER_LEN..]))
}

/// The header bytes authenticated by encryption (everything but the CRC).
pub(crate) fn authenticated_header(h: &FrameHeader) -> [u8; CRC_RANGE.start] {
    let mut out = [0u8; CRC_RANGE.start];
    out.copy_from_slice(&encode_frame(h, &[])[..CRC_RANGE.start]);
    out
}

/// Encodes a connect/challenge body: `nonce | cookie`, zero-padded to `len`.
pub fn encode_handshake(nonce: u64, cookie: u64, len: usize) -> Vec<u8> {
    let mut b = vec![0u8; len.max(16)];
    b[0..8].copy_from_slice(&nonce.to_le_bytes());
    b[8..16].copy_from_slice(&cookie.to_le_bytes());
    b
}

/// Decodes `(nonce, cookie)` from a connect/challenge body of at least `min_len` bytes.
pub fn decode_handshake(body: &[u8], min_len: usize) -> Result<(u64, u64), TransportError> {
    if body.len() < min_len.max(16) {
        return Err(TransportError::InvalidFrame("handshake body too short"));
    }
    let nonce = u64::from_le_bytes(body[0..8].try_into().expect("8 bytes"));
    let cookie = u64::from_le_bytes(body[8..16].try_into().expect("8 bytes"));
    Ok((nonce, cookie))
}

fn frame_crc(frame: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(&frame[..CRC_RANGE.start]);
    h.update(&[0u8; 4]);
    h.update(&frame[CRC_RANGE.end..]);
    h.finalize()
}

fn le4(b: &[u8]) -> [u8; 4] {
    [b[0], b[1], b[2], b[3]]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> FrameHeader {
        FrameHeader {
            kind: FrameKind::DataReliable,
            token: 0xDEAD_BEEF,
            seq: 65_535,
            ack: 12,
            ack_bits: 0b1011,
            rel_id: 7,
        }
    }

    #[test]
    fn frame_roundtrip() {
        let bytes = encode_frame(&header(), b"payload");
        let (h, body) = decode_frame(&bytes).unwrap();
        assert_eq!(h, header());
        assert_eq!(body, b"payload");
    }

    #[test]
    fn every_bit_flip_is_rejected() {
        let good = encode_frame(&header(), b"abc");
        for bit in 0..good.len() * 8 {
            let mut bad = good.clone();
            bad[bit / 8] ^= 1 << (bit % 8);
            assert!(decode_frame(&bad).is_err(), "bit {bit}");
        }
    }

    #[test]
    fn short_frame_rejected() {
        assert!(decode_frame(&[0u8; FRAME_HEADER_LEN - 1]).is_err());
    }

    #[test]
    fn challenge_not_larger_than_request() {
        let req = encode_handshake(1, 0, CONNECT_BODY_LEN);
        let chal = encode_handshake(1, 2, 16);
        assert!(chal.len() <= req.len());
        assert_eq!(decode_handshake(&req, CONNECT_BODY_LEN).unwrap(), (1, 0));
        assert!(decode_handshake(&chal, CONNECT_BODY_LEN).is_err());
    }
}
