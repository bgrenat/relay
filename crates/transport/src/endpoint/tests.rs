//! Loopback tests: real sockets on 127.0.0.1, virtual time.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn cfg(accept: bool) -> TransportConfig {
    TransportConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        accept_incoming: accept,
        ..TransportConfig::default()
    }
}

/// Polls every endpoint a few times at virtual time `now`, collecting events.
fn pump(eps: &mut [&mut Endpoint], now: Instant) -> Vec<Vec<Event>> {
    let mut out: Vec<Vec<Event>> = eps.iter().map(|_| Vec::new()).collect();
    for _ in 0..10 {
        for (i, ep) in eps.iter_mut().enumerate() {
            out[i].extend(ep.poll(now).unwrap());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    out
}

fn connected_pair() -> (Endpoint, Endpoint, Instant) {
    let mut server = Endpoint::bind(cfg(true)).unwrap();
    let mut client = Endpoint::bind(cfg(false)).unwrap();
    let t = Instant::now();
    client.connect(server.local_addr().unwrap(), t).unwrap();
    let ev = pump(&mut [&mut server, &mut client], t);
    assert!(matches!(ev[0][..], [Event::Connected(_)]), "server: {:?}", ev[0]);
    assert!(matches!(ev[1][..], [Event::Connected(_)]), "client: {:?}", ev[1]);
    (server, client, t)
}

fn received(events: &[Event]) -> Vec<Vec<u8>> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Received { packet, .. } => Some(packet.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn handshake_then_unreliable_roundtrip() {
    let (mut server, mut client, t) = connected_pair();
    let srv = server.local_addr().unwrap();
    let heartbeat = relay_protocol::Message::PlayerStates { tick: 0, states: vec![] };
    let packet = relay_protocol::encode(&heartbeat, 0).unwrap();
    client.send(srv, &packet, Delivery::Unreliable, t).unwrap();
    let ev = pump(&mut [&mut server, &mut client], t);
    assert_eq!(received(&ev[0]), vec![packet]);
    assert_eq!(server.session_token(client.local_addr().unwrap()), client.session_token(srv));
}

#[test]
fn reliable_survives_loss_and_is_delivered_once() {
    let (mut server, mut client, t) = connected_pair();
    let srv = server.local_addr().unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    let d = dropped.clone();
    client.set_drop_filter(Some(Box::new(move |dg: &[u8]| {
        dg[0] == FrameKind::DataReliable as u8 && d.fetch_add(1, Ordering::SeqCst) < 3
    })));
    client.send(srv, b"important", Delivery::Reliable, t).unwrap();

    let mut got = Vec::new();
    let rto = TransportConfig::default().resend_after;
    for step in 0..8 {
        let ev = pump(&mut [&mut server, &mut client], t + rto * step);
        got.extend(received(&ev[0]));
    }
    assert_eq!(dropped.load(Ordering::SeqCst), 4, "3 drops then 1 delivered send");
    assert_eq!(got, vec![b"important".to_vec()]);
}

#[test]
fn silent_peer_times_out() {
    let (mut server, client, t) = connected_pair();
    let caddr = client.local_addr().unwrap();
    drop(client);
    let timeout = TransportConfig::default().peer_timeout;
    let ev = pump(&mut [&mut server], t + timeout);
    assert!(ev[0].contains(&Event::Disconnected {
        peer: caddr,
        reason: DisconnectReason::Timeout
    }));
    assert_eq!(server.peers().count(), 0);
}

#[test]
fn connect_to_nobody_fails_after_timeout() {
    let ghost = UdpSocket::bind("127.0.0.1:0").unwrap(); // bound, never answers
    let addr = ghost.local_addr().unwrap();
    let mut client = Endpoint::bind(cfg(false)).unwrap();
    let t = Instant::now();
    client.connect(addr, t).unwrap();
    let ev = pump(&mut [&mut client], t + TransportConfig::default().connect_timeout);
    assert!(ev[0].contains(&Event::Disconnected {
        peer: addr,
        reason: DisconnectReason::ConnectFailed
    }));
}

#[test]
fn one_socket_multiplexes_many_peers() {
    let mut server = Endpoint::bind(cfg(true)).unwrap();
    let srv = server.local_addr().unwrap();
    let mut clients: Vec<Endpoint> = (0..3).map(|_| Endpoint::bind(cfg(false)).unwrap()).collect();
    let t = Instant::now();
    for c in &mut clients {
        c.connect(srv, t).unwrap();
    }
    {
        let mut all: Vec<&mut Endpoint> = std::iter::once(&mut server).chain(clients.iter_mut()).collect();
        pump(&mut all, t);
    }
    assert_eq!(server.peers().count(), 3);

    for (i, c) in clients.iter().enumerate() {
        let msg = format!("to client {i}");
        server.send(c.local_addr().unwrap(), msg.as_bytes(), Delivery::Reliable, t).unwrap();
    }
    let mut all: Vec<&mut Endpoint> = std::iter::once(&mut server).chain(clients.iter_mut()).collect();
    let ev = pump(&mut all, t);
    for i in 0..3 {
        assert_eq!(received(&ev[i + 1]), vec![format!("to client {i}").into_bytes()]);
    }
}

#[test]
fn corrupt_and_spoofed_datagrams_are_ignored() {
    let (mut server, client, t) = connected_pair();
    let srv = server.local_addr().unwrap();
    let attacker = UdpSocket::bind("127.0.0.1:0").unwrap();

    attacker.send_to(b"garbage that is long enough to be a header", srv).unwrap();
    // Valid CRC but no session for this address.
    let token = server.session_token(client.local_addr().unwrap()).unwrap();
    let forged = encode_frame(
        &FrameHeader { kind: FrameKind::Data, token, seq: 0, ack: 0, ack_bits: 0, rel_id: 0 },
        b"forged",
    );
    attacker.send_to(&forged, srv).unwrap();

    let ev = pump(&mut [&mut server], t);
    assert!(received(&ev[0]).is_empty());
}

#[test]
fn unsolicited_connect_gets_small_challenge_only() {
    let mut server = Endpoint::bind(cfg(true)).unwrap();
    let srv = server.local_addr().unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").unwrap();
    raw.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let req = encode_frame(
        &control(FrameKind::ConnectRequest, 0),
        &encode_handshake(42, 0, CONNECT_BODY_LEN),
    );
    raw.send_to(&req, srv).unwrap();
    let ev = pump(&mut [&mut server], Instant::now());
    assert!(ev[0].is_empty(), "no session without cookie");

    let mut buf = [0u8; 2048];
    let (n, _) = raw.recv_from(&mut buf).unwrap();
    let (h, _) = decode_frame(&buf[..n]).unwrap();
    assert_eq!(h.kind, FrameKind::Challenge);
    assert!(n <= req.len(), "challenge {n} > request {}", req.len());
}

#[test]
fn oversized_send_is_refused() {
    let (_server, mut client, t) = connected_pair();
    let srv = _server.local_addr().unwrap();
    let big = vec![0u8; TransportConfig::default().max_datagram];
    assert!(matches!(
        client.send(srv, &big, Delivery::Unreliable, t),
        Err(TransportError::TooLarge { .. })
    ));
}

#[test]
fn payload_never_appears_in_clear_on_the_wire() {
    let (mut server, mut client, t) = connected_pair();
    let srv = server.local_addr().unwrap();
    let leaked = Arc::new(AtomicUsize::new(0));
    let l = leaked.clone();
    client.set_drop_filter(Some(Box::new(move |dg: &[u8]| {
        if dg.windows(12).any(|w| w == b"secret-token") {
            l.fetch_add(1, Ordering::SeqCst);
        }
        false
    })));
    client.send(srv, b"secret-token", Delivery::Reliable, t).unwrap();
    let ev = pump(&mut [&mut server, &mut client], t);
    assert_eq!(received(&ev[0]), vec![b"secret-token".to_vec()]);
    assert_eq!(leaked.load(Ordering::SeqCst), 0);
}

#[test]
fn pinned_server_key_accepts_the_right_server_only() {
    for right_key in [true, false] {
        let mut server = Endpoint::bind(cfg(true)).unwrap();
        let expected = if right_key { server.public_key() } else { [9; 32] };
        let mut client =
            Endpoint::bind(TransportConfig { expected_server_key: Some(expected), ..cfg(false) })
                .unwrap();
        let t = Instant::now();
        client.connect(server.local_addr().unwrap(), t).unwrap();
        let ev = pump(&mut [&mut server, &mut client], t);
        if right_key {
            assert!(matches!(ev[1][..], [Event::Connected(_)]), "{:?}", ev[1]);
        } else {
            assert!(
                matches!(ev[1][..], [Event::Disconnected { reason: DisconnectReason::ConnectFailed, .. }]),
                "{:?}",
                ev[1]
            );
        }
    }
}

#[test]
fn sessions_per_ip_are_capped() {
    let mut server = Endpoint::bind(TransportConfig { max_peers_per_ip: 1, ..cfg(true) }).unwrap();
    let mut a = Endpoint::bind(cfg(false)).unwrap();
    let mut b = Endpoint::bind(cfg(false)).unwrap();
    let t = Instant::now();
    a.connect(server.local_addr().unwrap(), t).unwrap();
    pump(&mut [&mut server, &mut a], t);
    b.connect(server.local_addr().unwrap(), t).unwrap();
    let ev = pump(&mut [&mut server, &mut b], t);
    assert_eq!(server.peers().count(), 1);
    assert!(matches!(ev[1][..], [Event::Disconnected { reason: DisconnectReason::ConnectFailed, .. }]));
}

#[test]
fn large_ordered_messages_survive_loss_in_order() {
    let (mut server, mut client, t) = connected_pair();
    let srv = server.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    // Drop one outgoing data datagram in five.
    client.set_drop_filter(Some(Box::new(move |dg: &[u8]| {
        dg[0] == FrameKind::DataOrdered as u8 && c.fetch_add(1, Ordering::SeqCst) % 5 == 0
    })));
    let big: Vec<u8> = (0..60_000u32).map(|i| i as u8).collect();
    client.send(srv, &big, Delivery::Ordered, t).unwrap();
    client.send(srv, b"after", Delivery::Ordered, t).unwrap();

    let mut got = Vec::new();
    let mut now = t;
    for _ in 0..20 {
        let ev = pump(&mut [&mut server, &mut client], now);
        got.extend(received(&ev[0]));
        now += Duration::from_millis(110);
    }
    assert_eq!(got, vec![big, b"after".to_vec()]);
    let stats = client.stats(srv).unwrap();
    assert!(stats.resent > 0, "{stats:?}");
}

#[test]
fn ordered_message_above_the_limit_is_refused_by_the_sender() {
    let (server, mut client, t) = connected_pair();
    let huge = vec![0u8; TransportConfig::default().max_message + 1];
    let r = client.send(server.local_addr().unwrap(), &huge, Delivery::Ordered, t);
    assert!(matches!(r, Err(TransportError::TooLarge { .. })));
}

#[test]
fn send_thread_delivers_after_flush_and_on_drop() {
    let local = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let config = crate::TransportConfig { bind_addr: local, send_thread: true, ..Default::default() };
    let mut server = crate::Endpoint::bind(config).unwrap();
    let mut client = crate::Endpoint::bind(crate::TransportConfig {
        bind_addr: local,
        accept_incoming: false,
        ..Default::default()
    })
    .unwrap();
    let now = std::time::Instant::now();
    let addr = server.local_addr().unwrap();
    client.connect(addr, now).unwrap();
    let mut received = Vec::new();
    let mut pump = |server: Option<&mut crate::Endpoint>, client: &mut crate::Endpoint| {
        let mut server = server;
        for _ in 0..20 {
            if let Some(s) = server.as_deref_mut() {
                s.poll(now).unwrap();
            }
            received.extend(client.poll(now).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::mem::take(&mut received)
    };
    pump(Some(&mut server), &mut client);
    let peer = client.local_addr().unwrap();
    server.send(peer, b"hello", crate::Delivery::Unreliable, now).unwrap();
    server.flush().unwrap();
    let got = pump(Some(&mut server), &mut client);
    assert!(got.contains(&crate::Event::Received { peer: addr, packet: b"hello".to_vec() }), "{got:?}");

    server.disconnect(peer, now).unwrap();
    drop(server);
    let got = pump(None, &mut client);
    assert!(got.iter().any(|e| matches!(e, crate::Event::Disconnected { .. })), "{got:?}");
}
