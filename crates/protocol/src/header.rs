//! Fixed 14-byte packet header and CRC32.
//!
//! Layout (little-endian):
//!
//! ```text
//! offset  size  field
//! 0       4     magic        = MAGIC ("RLY1")
//! 4       1     version      = PROTOCOL_VERSION
//! 5       1     msg_type     (MessageType)
//! 6       1     flags        (reserved for transport, opaque here)
//! 7       1     reserved     = 0
//! 8       2     payload_len
//! 10      4     crc32        over header (crc field zeroed) + payload
//! 14      N     payload
//! ```

use crate::{MAGIC, MessageType, PROTOCOL_VERSION, ProtocolError};

/// Size of the encoded header in bytes.
pub const HEADER_LEN: usize = 14;

/// Largest payload a header can describe.
pub const MAX_PAYLOAD_LEN: usize = u16::MAX as usize;

const CRC_RANGE: std::ops::Range<usize> = 10..14;

/// Decoded packet header.
///
/// Invariant once produced by [`PacketHeader::parse`]: magic, version and
/// reserved byte are valid and `msg_type` is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    /// Kind of body that follows.
    pub msg_type: MessageType,
    /// Transport-level flags; this crate carries them without interpreting them.
    pub flags: u8,
    /// Payload length in bytes.
    pub payload_len: u16,
    /// CRC32 of header (crc field zeroed) + payload.
    pub crc32: u32,
}

impl PacketHeader {
    /// Writes the header into the first [`HEADER_LEN`] bytes of `out`.
    ///
    /// Panics if `out` is shorter than [`HEADER_LEN`] (caller bug, not input error).
    pub fn write_to(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        out[4] = PROTOCOL_VERSION;
        out[5] = self.msg_type.as_u8();
        out[6] = self.flags;
        out[7] = 0;
        out[8..10].copy_from_slice(&self.payload_len.to_le_bytes());
        out[CRC_RANGE].copy_from_slice(&self.crc32.to_le_bytes());
    }

    /// Parses and validates the header fields of `bytes`.
    ///
    /// Checks magic, version, reserved byte and message type. Does NOT check
    /// length or CRC; [`crate::decode`] does that on the full packet.
    pub fn parse(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() < HEADER_LEN {
            return Err(ProtocolError::Truncated {
                expected: HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if magic != MAGIC {
            return Err(ProtocolError::BadMagic(magic));
        }
        if bytes[4] != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(bytes[4]));
        }
        if bytes[7] != 0 {
            return Err(ProtocolError::ReservedNotZero(bytes[7]));
        }
        Ok(Self {
            msg_type: MessageType::from_u8(bytes[5])?,
            flags: bytes[6],
            payload_len: u16::from_le_bytes([bytes[8], bytes[9]]),
            crc32: u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]),
        })
    }
}

/// CRC32 (IEEE) of a whole packet with its crc field treated as zero.
///
/// `packet` must be at least [`HEADER_LEN`] bytes. Used both to fill the
/// header when encoding and to verify it when decoding.
pub fn packet_crc32(packet: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(&packet[..CRC_RANGE.start]);
    h.update(&[0u8; 4]);
    h.update(&packet[CRC_RANGE.end..]);
    h.finalize()
}
