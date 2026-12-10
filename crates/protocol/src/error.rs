//! Protocol errors.

use thiserror::Error;

/// Every way encoding or decoding a packet can fail.
///
/// Decoding never panics: any malformed input maps to one of these variants.
#[derive(Debug, Error)]
pub enum ProtocolError {
    /// Fewer bytes than a header, or fewer than `header + payload_len`.
    #[error("truncated packet: got {actual} bytes, need {expected}")]
    Truncated {
        /// Bytes required.
        expected: usize,
        /// Bytes received.
        actual: usize,
    },

    /// More bytes than `header + payload_len`.
    #[error("trailing bytes: got {actual} bytes, expected exactly {expected}")]
    TrailingBytes {
        /// Bytes expected.
        expected: usize,
        /// Bytes received.
        actual: usize,
    },

    /// First four bytes are not [`crate::MAGIC`].
    #[error("bad magic: {0:#010X}")]
    BadMagic(u32),

    /// Header version differs from [`crate::PROTOCOL_VERSION`].
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u8),

    /// Message type byte has no matching [`crate::MessageType`].
    #[error("unknown message type {0:#04X}")]
    UnknownMessageType(u8),

    /// Reserved header byte is not zero.
    #[error("reserved header byte is {0:#04X}, must be 0")]
    ReservedNotZero(u8),

    /// Checksum in the header does not match the packet contents.
    #[error("CRC32 mismatch: header says {expected:#010X}, computed {actual:#010X}")]
    CrcMismatch {
        /// CRC stored in the header.
        expected: u32,
        /// CRC computed over the received bytes.
        actual: u32,
    },

    /// Payload larger than [`crate::MAX_PAYLOAD_LEN`].
    #[error("payload too large: {0} bytes (max {max})", max = crate::MAX_PAYLOAD_LEN)]
    PayloadTooLarge(usize),

    /// A player state batch cannot be written or read.
    #[error("bad player state batch: {0}")]
    BadStateBatch(&'static str),

    /// Payload bytes are not a valid bincode encoding of the expected body.
    #[error("payload codec error: {0}")]
    Codec(#[from] bincode::Error),
}
