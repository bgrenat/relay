//! Transport errors.

use thiserror::Error;

/// Every way a transport operation can fail.
#[derive(Debug, Error)]
pub enum TransportError {
    /// Underlying socket error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Key generation failed.
    #[error("crypto: {0}")]
    Crypto(#[from] relay_crypto::CryptoError),

    /// Datagram would exceed the configured maximum size.
    #[error("datagram too large: {size} bytes (max {max})")]
    TooLarge {
        /// Datagram size.
        size: usize,
        /// Configured limit.
        max: usize,
    },

    /// Frame bytes are malformed (length, kind or CRC).
    #[error("invalid frame: {0}")]
    InvalidFrame(&'static str),

    /// No connected peer with this id.
    #[error("unknown peer {0}")]
    UnknownPeer(std::net::SocketAddr),

    /// Too many reliable messages awaiting acknowledgement for this peer.
    #[error("reliable window full ({0} messages in flight)")]
    WindowFull(usize),

    /// TCP frame length above the configured limit.
    #[error("TCP frame too large: {size} bytes (max {max})")]
    TcpFrameTooLarge {
        /// Announced frame size.
        size: usize,
        /// Configured limit.
        max: usize,
    },
}
