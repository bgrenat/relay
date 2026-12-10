//! `relay-transport` — reliable UDP over `std::net` plus a TCP side channel.
//!
//! - [`Endpoint`]: one UDP socket multiplexing many peers. Handshake with a
//!   stateless cookie (anti-spoofing, no amplification), per-peer session
//!   token, acks piggybacked on every datagram, reliable messages resent until
//!   acknowledged and deduplicated on receipt. Delivery order is NOT guaranteed.
//! - [`tcp`]: length-prefixed frames for heavy RPCs, bound to a UDP session by token.
//!
//! Time is passed in (`now: Instant`) so behaviour is deterministic in tests.
//! Every session datagram is encrypted and authenticated (`relay-crypto`).
//! No networking crate is used: sockets are `std::net`.

mod endpoint;
mod error;
pub mod frame;
mod limiter;
mod ordered;
mod peer;
mod sender;
pub mod tcp;
pub mod window;

pub use endpoint::{Delivery, DisconnectReason, DropFilter, Endpoint, Event, PeerId};
pub use peer::PeerStats;
pub use error::TransportError;
pub use relay_crypto::{KeyPair, PublicBytes};
pub use relay_protocol::PROTOCOL_VERSION;

/// Bytes the transport adds around every payload: frame header + encryption.
pub const DATAGRAM_OVERHEAD: usize = frame::FRAME_HEADER_LEN + relay_crypto::SEAL_OVERHEAD;

use std::net::SocketAddr;
use std::time::Duration;

/// Transport tuning. Every value comes from `server.cfg` or these defaults.
#[derive(Debug, Clone)]
pub struct TransportConfig {
    /// UDP address to bind (`0.0.0.0:41760` for a server, `127.0.0.1:0` for a client).
    pub bind_addr: SocketAddr,
    /// Accept incoming `ConnectRequest`s (server) or only outgoing connects (client).
    pub accept_incoming: bool,
    /// Maximum simultaneous sessions.
    pub max_peers: usize,
    /// Maximum datagram size, frame header included. 1200 stays under common MTUs.
    pub max_datagram: usize,
    /// Resend an unacked reliable message after this long.
    pub resend_after: Duration,
    /// Give up on a peer after a reliable message was sent this many times.
    pub max_sends: u32,
    /// Drop a peer silent for this long.
    pub peer_timeout: Duration,
    /// Send a ping if nothing was sent for this long.
    pub keepalive: Duration,
    /// Abandon an outgoing connect after this long.
    pub connect_timeout: Duration,
    /// Reliable messages awaiting ack per peer. Must be below 1024.
    pub max_in_flight: usize,
    /// Server identity secret. `None` generates a throwaway one.
    pub identity: Option<[u8; 32]>,
    /// Client: refuse a server whose identity key differs (prevents
    /// man-in-the-middle). `None` accepts any server.
    pub expected_server_key: Option<PublicBytes>,
    /// Server: simultaneous sessions allowed from one IP address.
    pub max_peers_per_ip: usize,
    /// Server: connect requests per second accepted from one IP address.
    pub max_handshakes_per_ip: u32,
    /// Largest [`Delivery::Ordered`] message accepted or sent.
    pub max_message: usize,
    /// Send datagrams from a dedicated thread. They leave at the next
    /// [`Endpoint::flush`] or [`Endpoint::poll`].
    pub send_thread: bool,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], 41_760)),
            accept_incoming: true,
            max_peers: 128,
            max_datagram: 1200,
            resend_after: Duration::from_millis(100),
            max_sends: 20,
            peer_timeout: Duration::from_millis(5000),
            keepalive: Duration::from_millis(1000),
            connect_timeout: Duration::from_millis(5000),
            max_in_flight: 256,
            identity: None,
            expected_server_key: None,
            max_peers_per_ip: 128,
            max_handshakes_per_ip: 256,
            max_message: 64 * 1024,
            send_thread: false,
        }
    }
}
