//! UDP endpoint: one socket, many peers, handshake, reliability, timeouts.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use relay_crypto::{KEY_LEN, KeyPair, PublicBytes, Session, Transcript};

use crate::frame::{
    CONNECT_BODY_LEN, FrameHeader, FrameKind, decode_frame, decode_handshake, encode_frame,
    encode_handshake,
};
use crate::limiter::HandshakeLimiter;
use crate::ordered::CHUNK_HEADER_LEN;
use crate::peer::{Peer, PeerStats, REL_HISTORY, Resend};
use crate::sender::SendThread;
use crate::{DATAGRAM_OVERHEAD, TransportConfig, TransportError};

/// A peer is identified by its UDP address.
pub type PeerId = SocketAddr;

/// Test/chaos hook: return `true` to drop an outgoing datagram.
pub type DropFilter = Box<dyn FnMut(&[u8]) -> bool + Send>;

/// Upper bound on datagrams read per [`Endpoint::poll`], so one flood cannot stall a tick.
const MAX_RECV_PER_POLL: usize = 4096;
/// Offset of the client public key in a `ConnectRequest` body.
const CLIENT_KEY_AT: usize = 16;
/// Windows `WSAEMSGSIZE`: datagram larger than the receive buffer.
const WSAEMSGSIZE: i32 = 10040;

/// Delivery guarantee for [`Endpoint::send`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Fire and forget (positions).
    Unreliable,
    /// Resent until acked, delivered at most once, unordered (events, RPCs).
    Reliable,
    /// Reliable, delivered in sending order, and split across datagrams when
    /// large (script events, chat).
    Ordered,
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectReason {
    /// Nothing received for `peer_timeout`.
    Timeout,
    /// The remote sent `Disconnect`.
    Closed,
    /// A reliable message reached `max_sends`.
    ResendLimit,
    /// Outgoing connect refused or timed out.
    ConnectFailed,
}

/// Something that happened during [`Endpoint::poll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Session established.
    Connected(PeerId),
    /// A payload arrived (a `relay-protocol` packet, not yet decoded).
    Received {
        /// Sender.
        peer: PeerId,
        /// Payload bytes.
        packet: Vec<u8>,
    },
    /// Session ended.
    Disconnected {
        /// Former peer.
        peer: PeerId,
        /// Cause.
        reason: DisconnectReason,
    },
}

#[derive(Debug)]
struct Connecting {
    nonce: u64,
    cookie: u64,
    started: Instant,
    last_try: Instant,
    keys: KeyPair,
}

/// Non-blocking UDP endpoint multiplexing many peers on one socket.
///
/// Drive it by calling [`Endpoint::poll`] regularly (every tick).
pub struct Endpoint {
    socket: UdpSocket,
    config: TransportConfig,
    peers: HashMap<SocketAddr, Peer>,
    connecting: HashMap<SocketAddr, Connecting>,
    secret: RandomState,
    counter: u64,
    drop_filter: Option<DropFilter>,
    events: Vec<Event>,
    identity: KeyPair,
    limiter: HandshakeLimiter,
    bytes_sent: u64,
    socket_time: Duration,
    datagrams_sent: u64,
    sender: Option<SendThread>,
}

impl Endpoint {
    /// Binds a non-blocking socket on `config.bind_addr`.
    pub fn bind(config: TransportConfig) -> Result<Self, TransportError> {
        assert!(config.max_in_flight < REL_HISTORY, "max_in_flight must be < {REL_HISTORY}");
        let socket = UdpSocket::bind(config.bind_addr)?;
        socket.set_nonblocking(true)?;
        let identity = match config.identity {
            Some(secret) => KeyPair::from_secret(secret),
            None => KeyPair::generate()?,
        };
        let sender = match config.send_thread {
            true => Some(SendThread::spawn(socket.try_clone()?)?),
            false => None,
        };
        Ok(Self {
            sender,
            identity,
            limiter: HandshakeLimiter::default(),
            bytes_sent: 0,
            socket_time: Duration::ZERO,
            datagrams_sent: 0,
            socket,
            config,
            peers: HashMap::new(),
            connecting: HashMap::new(),
            secret: RandomState::new(),
            counter: 0,
            drop_filter: None,
            events: Vec::new(),
        })
    }

    /// Address actually bound (useful with port 0).
    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.socket.local_addr()?)
    }

    /// Public identity key clients can pin.
    pub fn public_key(&self) -> PublicBytes {
        self.identity.public()
    }

    /// Connected peers.
    pub fn peers(&self) -> impl Iterator<Item = PeerId> + '_ {
        self.peers.keys().copied()
    }

    /// Session token of a connected peer (binds a TCP stream to this session).
    pub fn session_token(&self, peer: PeerId) -> Option<u32> {
        self.peers.get(&peer).map(|p| p.token)
    }

    /// UDP payload bytes handed to the socket since the endpoint was bound.
    pub fn bytes_sent(&self) -> u64 {
        self.bytes_sent
    }

    /// Total time the caller spent sending (`send_to`, or handing over to the
    /// send thread) and datagrams sent, for profiling.
    pub fn socket_totals(&self) -> (Duration, u64) {
        (self.socket_time, self.datagrams_sent)
    }

    /// Link quality of a connected peer.
    pub fn stats(&self, peer: PeerId) -> Option<PeerStats> {
        self.peers.get(&peer).map(|p| p.stats)
    }

    /// Installs a hook that can drop outgoing datagrams (loss simulation).
    pub fn set_drop_filter(&mut self, filter: Option<DropFilter>) {
        self.drop_filter = filter;
    }

    /// Starts connecting to `server`. Completion is reported by `poll` as
    /// [`Event::Connected`] or `Disconnected { reason: ConnectFailed }`.
    pub fn connect(&mut self, server: SocketAddr, now: Instant) -> Result<(), TransportError> {
        let nonce = self.random_u64(server);
        let keys = KeyPair::generate()?;
        self.connecting.insert(
            server,
            Connecting {
                nonce,
                cookie: 0,
                started: now,
                last_try: now,
                keys,
            },
        );
        self.send_connect_request(server)
    }

    /// Sends `packet` to `peer`. Fails if the peer is unknown, the datagram is
    /// too large, or (reliable) the in-flight window is full.
    pub fn send(
        &mut self,
        peer: PeerId,
        packet: &[u8],
        delivery: Delivery,
        now: Instant,
    ) -> Result<(), TransportError> {
        if delivery == Delivery::Ordered {
            return self.send_ordered(peer, packet, now);
        }
        let size = DATAGRAM_OVERHEAD + packet.len();
        if size > self.config.max_datagram {
            return Err(TransportError::TooLarge {
                size,
                max: self.config.max_datagram,
            });
        }
        let max_in_flight = self.config.max_in_flight;
        let p = self.peers.get_mut(&peer).ok_or(TransportError::UnknownPeer(peer))?;
        let datagram = match delivery {
            Delivery::Unreliable => p.build(FrameKind::Data, 0, packet, now),
            _ => p.send_reliable(packet.to_vec(), now, max_in_flight)?,
        };
        self.send_raw(peer, &datagram)
    }

    fn send_ordered(&mut self, peer: PeerId, packet: &[u8], now: Instant) -> Result<(), TransportError> {
        if packet.len() > self.config.max_message {
            return Err(TransportError::TooLarge { size: packet.len(), max: self.config.max_message });
        }
        let room = self.config.max_datagram.saturating_sub(DATAGRAM_OVERHEAD + CHUNK_HEADER_LEN);
        let max_in_flight = self.config.max_in_flight;
        let p = self.peers.get_mut(&peer).ok_or(TransportError::UnknownPeer(peer))?;
        for datagram in p.send_ordered(packet, room, now, max_in_flight)? {
            self.send_raw(peer, &datagram)?;
        }
        Ok(())
    }

    /// Closes the session with `peer` (best effort notification, no event).
    pub fn disconnect(&mut self, peer: PeerId, now: Instant) -> Result<(), TransportError> {
        if let Some(mut p) = self.peers.remove(&peer) {
            let d = p.build(FrameKind::Disconnect, 0, &[], now);
            self.send_raw(peer, &d)?;
        }
        Ok(())
    }

    /// Reads every pending datagram, runs resends/keepalives/timeouts and
    /// returns what happened since the last call.
    pub fn poll(&mut self, now: Instant) -> Result<Vec<Event>, TransportError> {
        self.receive_all(now)?;
        self.maintain_connecting(now)?;
        self.maintain_peers(now)?;
        self.flush()?;
        Ok(std::mem::take(&mut self.events))
    }

    /// Releases datagrams queued for the send thread. Call it after sending;
    /// does nothing without [`TransportConfig::send_thread`].
    pub fn flush(&mut self) -> Result<(), TransportError> {
        let Some(sender) = self.sender.as_mut() else { return Ok(()) };
        let started = Instant::now();
        let sent = sender.flush();
        self.socket_time += started.elapsed();
        Ok(sent?)
    }

    // ---------- receive path ----------

    fn receive_all(&mut self, now: Instant) -> Result<(), TransportError> {
        let mut buf = vec![0u8; self.config.max_datagram + 1];
        for _ in 0..MAX_RECV_PER_POLL {
            match self.socket.recv_from(&mut buf) {
                Ok((n, addr)) if n <= self.config.max_datagram => {
                    let datagram = buf[..n].to_vec();
                    self.handle_datagram(addr, &datagram, now)?;
                }
                Ok(_) => {} // oversized: drop
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if is_transient(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn handle_datagram(
        &mut self,
        addr: SocketAddr,
        bytes: &[u8],
        now: Instant,
    ) -> Result<(), TransportError> {
        let Ok((h, body)) = decode_frame(bytes) else {
            return Ok(()); // corrupt or foreign datagram: drop silently
        };
        match h.kind {
            FrameKind::ConnectRequest if self.config.accept_incoming => {
                self.on_connect_request(addr, body, now)
            }
            FrameKind::ConnectRequest => Ok(()),
            FrameKind::Challenge => self.on_challenge(addr, body),
            FrameKind::Welcome => {
                self.on_welcome(addr, &h, body, now);
                Ok(())
            }
            _ => {
                self.on_session_frame(addr, &h, body, now);
                Ok(())
            }
        }
    }

    fn on_connect_request(
        &mut self,
        addr: SocketAddr,
        body: &[u8],
        now: Instant,
    ) -> Result<(), TransportError> {
        let Ok((nonce, cookie)) = decode_handshake(body, CONNECT_BODY_LEN) else {
            return Ok(());
        };
        if !self.limiter.allow(addr.ip(), self.config.max_handshakes_per_ip, now) {
            return Ok(());
        }
        if let Some(p) = self.peers.get(&addr) {
            let w = encode_frame(&control(FrameKind::Welcome, p.token), &p.welcome); // ours was lost
            return self.send_raw(addr, &w);
        }
        let expected = self.secret.hash_one((addr, nonce));
        if cookie != expected {
            let chal = encode_frame(&control(FrameKind::Challenge, 0), &encode_handshake(nonce, expected, 16));
            return self.send_raw(addr, &chal);
        }
        let from_this_ip = self.peers.keys().filter(|p| p.ip() == addr.ip()).count();
        if self.peers.len() >= self.config.max_peers || from_this_ip >= self.config.max_peers_per_ip {
            return self.send_raw(addr, &encode_frame(&control(FrameKind::Disconnect, 0), &[]));
        }
        let Some(client) = key_at(body, CLIENT_KEY_AT) else { return Ok(()) };
        let ephemeral = KeyPair::generate()?;
        let transcript =
            Transcript { client, server: ephemeral.public(), identity: self.identity.public() };
        let Ok(session) = Session::server(&ephemeral, &self.identity, &transcript) else {
            return Ok(()); // degenerate client key
        };
        let mut peer = Peer::encrypted(self.new_token(addr), session, now);
        peer.welcome = [transcript.server, transcript.identity].concat();
        let w = encode_frame(&control(FrameKind::Welcome, peer.token), &peer.welcome);
        self.peers.insert(addr, peer);
        self.events.push(Event::Connected(addr));
        self.send_raw(addr, &w)
    }

    fn on_challenge(&mut self, addr: SocketAddr, body: &[u8]) -> Result<(), TransportError> {
        let Ok((nonce, cookie)) = decode_handshake(body, 16) else {
            return Ok(());
        };
        match self.connecting.get_mut(&addr) {
            Some(c) if c.nonce == nonce => {
                c.cookie = cookie;
                self.send_connect_request(addr)
            }
            _ => Ok(()),
        }
    }

    fn on_welcome(&mut self, addr: SocketAddr, h: &FrameHeader, body: &[u8], now: Instant) {
        let (Some(server), Some(identity)) = (key_at(body, 0), key_at(body, KEY_LEN)) else {
            return;
        };
        if h.token == 0 {
            return;
        }
        let Some(c) = self.connecting.remove(&addr) else { return };
        let pinned = self.config.expected_server_key;
        let transcript = Transcript { client: c.keys.public(), server, identity };
        match Session::client(&c.keys, &transcript) {
            Ok(session) if pinned.is_none_or(|k| k == identity) => {
                self.peers.insert(addr, Peer::encrypted(h.token, session, now));
                self.events.push(Event::Connected(addr));
            }
            _ => self.events.push(disconnected(addr, DisconnectReason::ConnectFailed)),
        }
    }

    fn on_session_frame(&mut self, addr: SocketAddr, h: &FrameHeader, body: &[u8], now: Instant) {
        if h.kind == FrameKind::Disconnect && self.connecting.remove(&addr).is_some() {
            self.events.push(disconnected(addr, DisconnectReason::ConnectFailed));
            return;
        }
        let Some(peer) = self.peers.get_mut(&addr) else { return };
        if h.token != peer.token {
            return; // spoofed or stale session
        }
        // Authenticate before the frame may change any session state.
        let Some(body) = peer.open(h, body) else { return };
        if !peer.on_frame(h, now) {
            return; // duplicate datagram
        }
        let body = body.as_slice();
        match h.kind {
            FrameKind::Data => self.push_received(addr, body),
            FrameKind::DataReliable => {
                if peer.accept_reliable(h.rel_id) {
                    self.push_received(addr, body);
                }
            }
            FrameKind::DataOrdered => {
                if peer.accept_reliable(h.rel_id) {
                    match peer.reassembly.push(body, self.config.max_message) {
                        Ok(messages) => self.events.extend(
                            messages.into_iter().map(|packet| Event::Received { peer: addr, packet }),
                        ),
                        Err(_) => {
                            self.peers.remove(&addr);
                            self.events.push(disconnected(addr, DisconnectReason::Closed));
                        }
                    }
                }
            }
            FrameKind::Disconnect => {
                self.peers.remove(&addr);

                self.events.push(disconnected(addr, DisconnectReason::Closed));
            }
            _ => {} // Ping, duplicate reliable: acks already processed
        }
    }

    fn push_received(&mut self, peer: PeerId, body: &[u8]) {
        self.events.push(Event::Received {
            peer,
            packet: body.to_vec(),
        });
    }

    // ---------- timers ----------

    fn maintain_connecting(&mut self, now: Instant) -> Result<(), TransportError> {
        let cfg = &self.config;
        let failed: Vec<SocketAddr> = self
            .connecting
            .iter()
            .filter(|(_, c)| now.duration_since(c.started) >= cfg.connect_timeout)
            .map(|(a, _)| *a)
            .collect();
        for addr in failed {
            self.connecting.remove(&addr);
            self.events.push(disconnected(addr, DisconnectReason::ConnectFailed));
        }
        let retry: Vec<SocketAddr> = self
            .connecting
            .iter_mut()
            .filter(|(_, c)| now.duration_since(c.last_try) >= cfg.resend_after)
            .map(|(a, c)| {
                c.last_try = now;
                *a
            })
            .collect();
        for addr in retry {
            self.send_connect_request(addr)?;
        }
        Ok(())
    }

    fn maintain_peers(&mut self, now: Instant) -> Result<(), TransportError> {
        let cfg = self.config.clone();
        let mut outgoing = Vec::new();
        let mut dead = Vec::new();
        for (addr, p) in &mut self.peers {
            if now.duration_since(p.last_recv) >= cfg.peer_timeout {
                dead.push((*addr, DisconnectReason::Timeout));
                continue;
            }
            match p.resends(now, cfg.resend_after, cfg.max_sends) {
                Resend::Exhausted => dead.push((*addr, DisconnectReason::ResendLimit)),
                Resend::Send(ds) => outgoing.extend(ds.into_iter().map(|d| (*addr, d))),
            }
            if p.needs_ack || now.duration_since(p.last_send) >= cfg.keepalive {
                outgoing.push((*addr, p.build(FrameKind::Ping, 0, &[], now)));
            }
        }
        for (addr, reason) in dead {
            self.peers.remove(&addr);
            self.events.push(disconnected(addr, reason));
        }
        for (addr, d) in outgoing {
            self.send_raw(addr, &d)?;
        }
        Ok(())
    }

    // ---------- helpers ----------

    fn send_connect_request(&mut self, server: SocketAddr) -> Result<(), TransportError> {
        let Some(c) = self.connecting.get(&server) else { return Ok(()) };
        let mut body = encode_handshake(c.nonce, c.cookie, CONNECT_BODY_LEN);
        body[CLIENT_KEY_AT..CLIENT_KEY_AT + KEY_LEN].copy_from_slice(&c.keys.public());
        self.send_raw(server, &encode_frame(&control(FrameKind::ConnectRequest, 0), &body))
    }

    fn send_raw(&mut self, addr: SocketAddr, datagram: &[u8]) -> Result<(), TransportError> {
        if let Some(f) = self.drop_filter.as_mut() {
            if f(datagram) {
                return Ok(());
            }
        }
        self.bytes_sent += datagram.len() as u64;
        self.datagrams_sent += 1;
        if let Some(sender) = self.sender.as_mut() {
            sender.push(addr, datagram.to_vec());
            return Ok(());
        }
        let started = Instant::now();
        let sent = self.socket.send_to(datagram, addr);
        self.socket_time += started.elapsed();
        match sent {
            Ok(_) => Ok(()),
            Err(e) if is_lossy_send_error(&e) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn random_u64(&mut self, salt: SocketAddr) -> u64 {
        self.counter = self.counter.wrapping_add(1);
        self.secret.hash_one((salt, self.counter, "nonce"))
    }

    fn new_token(&mut self, addr: SocketAddr) -> u32 {
        loop {
            let t = self.random_u64(addr) as u32;
            if t != 0 {
                return t;
            }
        }
    }
}

fn key_at(body: &[u8], at: usize) -> Option<PublicBytes> {
    body.get(at..at + KEY_LEN)?.try_into().ok()
}

fn control(kind: FrameKind, token: u32) -> FrameHeader {
    FrameHeader {
        kind,
        token,
        seq: 0,
        ack: 0,
        ack_bits: 0,
        rel_id: 0,
    }
}

fn disconnected(peer: PeerId, reason: DisconnectReason) -> Event {
    Event::Disconnected { peer, reason }
}

/// Send errors that only mean this datagram is lost (UDP is lossy).
pub(crate) fn is_lossy_send_error(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::WouldBlock || is_transient(e)
}

/// Errors UDP sockets report for one remote that must not kill the endpoint
/// (ICMP port unreachable surfaces as ConnectionReset on Windows).
fn is_transient(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused | ErrorKind::Interrupted
    ) || e.raw_os_error() == Some(WSAEMSGSIZE)
}

#[cfg(test)]
mod tests;
