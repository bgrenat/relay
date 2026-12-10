//! Per-peer reliability state: sequence numbers, acks, resend queue.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use relay_crypto::Session;

use crate::frame::{FrameHeader, FrameKind, authenticated_header, encode_frame};
use crate::ordered::{self, Reassembly};
use crate::window::{SeqWindow, acked_seqs};
use crate::TransportError;

/// Datagram sequence history kept for acks and duplicate detection.
const SEQ_HISTORY: usize = 64;
/// Reliable id history for duplicate detection. Must exceed max in-flight.
pub(crate) const REL_HISTORY: usize = 1024;

#[derive(Debug)]
struct Pending {
    kind: FrameKind,
    packet: Vec<u8>,
    last_sent: Instant,
    sends: u32,
    seqs: Vec<u16>,
}

/// Outcome of a resend pass.
#[derive(Debug)]
pub(crate) enum Resend {
    /// Datagrams to put on the wire.
    Send(Vec<Vec<u8>>),
    /// A reliable message hit the resend limit: the link is dead.
    Exhausted,
}

/// Link quality of one session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeerStats {
    /// Smoothed round-trip time; zero until the first acknowledgement.
    pub rtt: Duration,
    /// Reliable messages sent.
    pub reliable_sent: u64,
    /// Retransmissions (an estimate of packet loss).
    pub resent: u64,
}

/// Reliability state for one connected remote.
#[derive(Debug)]
pub(crate) struct Peer {
    pub token: u32,
    /// Encryption state; `None` only in unit tests.
    session: Option<Session>,
    /// Handshake reply to repeat if the client missed it (server side).
    pub welcome: Vec<u8>,
    pub last_recv: Instant,
    pub last_send: Instant,
    /// A reliable message arrived since our last datagram: ack it this poll.
    pub needs_ack: bool,
    next_seq: u16,
    next_rel: u16,
    recv_seqs: SeqWindow,
    recv_rel: SeqWindow,
    in_flight: HashMap<u16, Pending>,
    seq_to_rel: HashMap<u16, u16>,
    next_order: u16,
    pub reassembly: Reassembly,
    pub stats: PeerStats,
}

impl Peer {
    pub fn encrypted(token: u32, session: Session, now: Instant) -> Self {
        Self { session: Some(session), ..Self::new(token, now) }
    }

    /// Verifies and decrypts the body of an incoming frame.
    pub fn open(&mut self, h: &FrameHeader, body: &[u8]) -> Option<Vec<u8>> {
        match self.session.as_mut() {
            Some(s) => s.open(&authenticated_header(h), body).ok(),
            None => Some(body.to_vec()),
        }
    }

    pub fn new(token: u32, now: Instant) -> Self {
        Self {
            token,
            session: None,
            welcome: Vec::new(),
            last_recv: now,
            last_send: now,
            needs_ack: false,
            next_seq: 0,
            next_rel: 0,
            recv_seqs: SeqWindow::new(SEQ_HISTORY),
            recv_rel: SeqWindow::new(REL_HISTORY),
            in_flight: HashMap::new(),
            seq_to_rel: HashMap::new(),
            next_order: 0,
            reassembly: Reassembly::default(),
            stats: PeerStats::default(),
        }
    }

    /// Reliable messages not yet acknowledged.
    #[cfg(test)]
    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// Builds a datagram of `kind` with a fresh seq and current acks.
    pub fn build(&mut self, kind: FrameKind, rel_id: u16, body: &[u8], now: Instant) -> Vec<u8> {
        let (ack, ack_bits) = self.recv_seqs.ack_fields();
        let h = FrameHeader {
            kind,
            token: self.token,
            seq: self.next_seq,
            ack,
            ack_bits,
            rel_id,
        };
        self.next_seq = self.next_seq.wrapping_add(1);
        self.last_send = now;
        self.needs_ack = false;
        match self.session.as_mut() {
            Some(s) => encode_frame(&h, &s.seal(&authenticated_header(&h), body)),
            None => encode_frame(&h, body),
        }
    }

    /// Queues `packet` for reliable delivery and returns its first datagram.
    pub fn send_reliable(
        &mut self,
        packet: Vec<u8>,
        now: Instant,
        max_in_flight: usize,
    ) -> Result<Vec<u8>, TransportError> {
        if self.in_flight.len() >= max_in_flight {
            return Err(TransportError::WindowFull(self.in_flight.len()));
        }
        Ok(self.queue(FrameKind::DataReliable, packet, now))
    }

    /// Splits `message` into chunks of `room` bytes and returns their
    /// datagrams. All of them are queued, or none if the window lacks space.
    pub fn send_ordered(
        &mut self,
        message: &[u8],
        room: usize,
        now: Instant,
        max_in_flight: usize,
    ) -> Result<Vec<Vec<u8>>, TransportError> {
        let chunks = ordered::split(message, room, self.next_order);
        if self.in_flight.len() + chunks.len() > max_in_flight {
            return Err(TransportError::WindowFull(self.in_flight.len()));
        }
        self.next_order = self.next_order.wrapping_add(chunks.len() as u16);
        Ok(chunks.into_iter().map(|c| self.queue(FrameKind::DataOrdered, c, now)).collect())
    }

    fn queue(&mut self, kind: FrameKind, packet: Vec<u8>, now: Instant) -> Vec<u8> {
        self.stats.reliable_sent += 1;
        let rel_id = self.next_rel;
        self.next_rel = self.next_rel.wrapping_add(1);
        let seq = self.next_seq;
        let datagram = self.build(kind, rel_id, &packet, now);
        self.seq_to_rel.insert(seq, rel_id);
        self.in_flight.insert(
            rel_id,
            Pending {
                kind,
                packet,
                last_sent: now,
                sends: 1,
                seqs: vec![seq],
            },
        );
        datagram
    }

    /// Handles an incoming frame header from this peer.
    /// Returns `false` if the datagram is a duplicate and must be dropped.
    pub fn on_frame(&mut self, h: &FrameHeader, now: Instant) -> bool {
        self.last_recv = now;
        for seq in acked_seqs(h.ack, h.ack_bits) {
            if let Some(rel) = self.seq_to_rel.remove(&seq) {
                if let Some(p) = self.in_flight.remove(&rel) {
                    // Only first transmissions give an unambiguous round trip.
                    if p.sends == 1 {
                        let sample = now.duration_since(p.last_sent);
                        self.stats.rtt = if self.stats.rtt.is_zero() {
                            sample
                        } else {
                            (self.stats.rtt * 7 + sample) / 8
                        };
                    }
                    for s in p.seqs {
                        self.seq_to_rel.remove(&s);
                    }
                }
            }
        }
        self.recv_seqs.record(h.seq)
    }

    /// Whether reliable message `rel_id` is new (deliver) or a duplicate (drop).
    /// Duplicates still schedule an ack: the sender evidently missed ours.
    pub fn accept_reliable(&mut self, rel_id: u16) -> bool {
        self.needs_ack = true;
        self.recv_rel.record(rel_id)
    }

    /// Re-sends every reliable message unacked for `resend_after`.
    pub fn resends(&mut self, now: Instant, resend_after: Duration, max_sends: u32) -> Resend {
        let due: Vec<u16> = self
            .in_flight
            .iter()
            .filter(|(_, p)| now.duration_since(p.last_sent) >= resend_after)
            .map(|(id, _)| *id)
            .collect();
        let mut out = Vec::with_capacity(due.len());
        for rel_id in due {
            let Some(p) = self.in_flight.get(&rel_id) else { continue };
            if p.sends >= max_sends {
                return Resend::Exhausted;
            }
            let (kind, packet) = (p.kind, p.packet.clone());
            let seq = self.next_seq;
            out.push(self.build(kind, rel_id, &packet, now));
            self.stats.resent += 1;
            self.seq_to_rel.insert(seq, rel_id);
            if let Some(p) = self.in_flight.get_mut(&rel_id) {
                p.sends += 1;
                p.last_sent = now;
                p.seqs.push(seq);
            }
        }
        Resend::Send(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::decode_frame;

    const RTO: Duration = Duration::from_millis(50);

    fn deliver(from: &mut Peer, to: &mut Peer, datagram: &[u8], now: Instant) -> Option<Vec<u8>> {
        let (h, body) = decode_frame(datagram).unwrap();
        if !to.on_frame(&h, now) {
            return None;
        }
        if h.kind == FrameKind::DataReliable && !to.accept_reliable(h.rel_id) {
            return None;
        }
        let _ = from;
        Some(body.to_vec())
    }

    #[test]
    fn ack_clears_in_flight() {
        let t = Instant::now();
        let (mut a, mut b) = (Peer::new(1, t), Peer::new(1, t));
        let d = a.send_reliable(b"hi".to_vec(), t, 8).unwrap();
        assert_eq!(deliver(&mut a, &mut b, &d, t).unwrap(), b"hi");
        let ping = b.build(FrameKind::Ping, 0, &[], t);
        deliver(&mut b, &mut a, &ping, t);
        assert_eq!(a.in_flight(), 0);
    }

    #[test]
    fn lost_reliable_is_resent_and_delivered_once() {
        let t = Instant::now();
        let (mut a, mut b) = (Peer::new(1, t), Peer::new(1, t));
        let _lost = a.send_reliable(b"msg".to_vec(), t, 8).unwrap();
        let Resend::Send(early) = a.resends(t + RTO / 2, RTO, 5) else { panic!() };
        assert!(early.is_empty());
        let Resend::Send(again) = a.resends(t + RTO, RTO, 5) else { panic!() };
        assert_eq!(again.len(), 1);
        assert_eq!(deliver(&mut a, &mut b, &again[0], t + RTO).unwrap(), b"msg");
        // A second copy (e.g. late original) must be dropped.
        let Resend::Send(third) = a.resends(t + RTO * 2, RTO, 5) else { panic!() };
        assert!(deliver(&mut a, &mut b, &third[0], t + RTO * 2).is_none());
    }

    #[test]
    fn duplicate_datagram_dropped() {
        let t = Instant::now();
        let (mut a, mut b) = (Peer::new(1, t), Peer::new(1, t));
        let d = a.build(FrameKind::Data, 0, b"x", t);
        assert!(deliver(&mut a, &mut b, &d, t).is_some());
        assert!(deliver(&mut a, &mut b, &d, t).is_none());
    }

    #[test]
    fn resend_limit_exhausts() {
        let t = Instant::now();
        let mut a = Peer::new(1, t);
        a.send_reliable(b"x".to_vec(), t, 8).unwrap();
        let mut now = t;
        for _ in 0..2 {
            now += RTO;
            assert!(matches!(a.resends(now, RTO, 3), Resend::Send(_)));
        }
        assert!(matches!(a.resends(now + RTO, RTO, 3), Resend::Exhausted));
    }

    #[test]
    fn window_full_is_an_error() {
        let t = Instant::now();
        let mut a = Peer::new(1, t);
        for _ in 0..4 {
            a.send_reliable(vec![0], t, 4).unwrap();
        }
        assert!(matches!(
            a.send_reliable(vec![0], t, 4),
            Err(TransportError::WindowFull(4))
        ));
    }
}
