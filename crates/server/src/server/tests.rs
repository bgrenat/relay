//! Headless integration: real server, real transport clients, no game.

use super::*;
use relay_protocol::{EventArg, PlayerState, RejectReason, VEHICLE_STATE_LEN, split_player_states};
use relay_sdk::{ClientConfig, ClientEvent, RelayClient};
use std::path::Path;

fn client() -> Endpoint {
    Endpoint::bind(TransportConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        accept_incoming: false,
        ..TransportConfig::default()
    })
    .unwrap()
}

#[test]
fn rust_sdk_connects_logs_in_and_uses_server_resource_events() {
    let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources");
    let cfg = ServerConfig {
        db_path: ":memory:".into(),
        resources_dir: resources.to_string_lossy().into_owned(),
        enabled_resources: vec!["chat".into()],
        ..ServerConfig::default()
    };
    let mut server = Server::with_bind_addr(&cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let mut client = RelayClient::connect(
        ClientConfig {
            server_key: Some(server.public_key()),
            ..ClientConfig::new(server_addr, "sdk_player")
        },
        Instant::now(),
    )
    .unwrap();
    let start = Instant::now();
    let timeout = Duration::from_secs(3);
    let mut logged_in = false;
    let mut chat_seen = false;
    let mut sent_chat = false;
    let mut sent_state = false;

    while start.elapsed() < timeout && !chat_seen {
        let now = Instant::now();
        for event in client.poll(now).unwrap() {
            match event {
                ClientEvent::LoggedIn { uid, token, .. } => {
                    logged_in = true;
                    assert!(uid > 0);
                    assert!(token.is_some());
                }
                ClientEvent::Message(Message::NetEvent(event))
                    if event.name == "relay:chat:message"
                        && event.args.get(1) == Some(&EventArg::Str("sdk roundtrip".into())) =>
                {
                    chat_seen = true;
                }
                ClientEvent::LoginFailed(reason) => panic!("login failed: {reason}"),
                _ => {}
            }
        }
        server.tick(now).unwrap();
        if logged_in && !sent_state {
            client
                .send_state(
                    PlayerState {
                        uid: 0,
                        pos: [0.0, 0.0, 16.0],
                        heading: 0.0,
                        speed: 0.0,
                        is_seated: false,
                        vehicle_uid: None,
                    },
                    now,
                )
                .unwrap();
            sent_state = true;
        }
        if logged_in && !sent_chat {
            client
                .trigger(
                    "relay:chat:send",
                    vec![EventArg::Str("sdk roundtrip".into())],
                    now,
                )
                .unwrap();
            sent_chat = true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    assert!(logged_in, "SDK never logged into the real server");
    assert!(sent_state, "SDK did not accept a player state after login");
    assert!(
        chat_seen,
        "server resource did not deliver the SDK's chat event"
    );
}

struct Rig {
    server: Server,
    clients: Vec<Endpoint>,
    srv: SocketAddr,
    now: Instant,
}

impl Rig {
    fn new(n: usize) -> Self {
        Self::with_config(
            n,
            ServerConfig {
                db_path: ":memory:".into(),
                ..ServerConfig::default()
            },
        )
    }

    /// Server running the shipped `chat` and `money_donor` resources.
    fn with_shipped_resources(n: usize) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources");
        Self::with_config(
            n,
            ServerConfig {
                db_path: ":memory:".into(),
                resources_dir: dir.to_string_lossy().into_owned(),
                enabled_resources: vec!["chat".into(), "money_donor".into()],
                ..ServerConfig::default()
            },
        )
    }

    fn uid(&self, client: usize) -> u32 {
        self.server
            .world
            .uid(self.clients[client].local_addr().unwrap())
            .unwrap()
    }

    fn with_config(n: usize, cfg: ServerConfig) -> Self {
        let server = Server::with_bind_addr(&cfg, SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let srv = server.local_addr().unwrap();
        let mut rig = Self {
            server,
            clients: (0..n).map(|_| client()).collect(),
            srv,
            now: Instant::now(),
        };
        for c in &mut rig.clients {
            c.connect(srv, rig.now).unwrap();
        }
        rig.pump();
        for i in 0..n {
            rig.login(i, &format!("player{i}"), None);
        }
        rig.pump();
        rig
    }

    /// Sends `relay:login (name [, token])` from client `i`.
    fn login(&mut self, i: usize, name: &str, token: Option<&str>) {
        let mut args = vec![EventArg::Str(name.into())];
        if let Some(t) = token {
            args.push(EventArg::Str(t.into()));
        }
        let ev = NetEvent {
            source: 0,
            name: login::LOGIN_EVENT.into(),
            args,
        };
        self.send(i, &Message::NetEvent(ev), Delivery::Reliable);
    }

    fn account(&self, client: usize) -> i64 {
        self.server
            .world
            .account(self.clients[client].local_addr().unwrap())
            .unwrap()
    }

    /// Runs server ticks and client polls; returns decoded messages per client.
    fn pump(&mut self) -> (Vec<TickReport>, Vec<Vec<Message>>) {
        let mut reports = Vec::new();
        let mut inbox = vec![Vec::new(); self.clients.len()];
        for _ in 0..10 {
            reports.push(self.server.tick(self.now).unwrap());
            for (i, c) in self.clients.iter_mut().enumerate() {
                for ev in c.poll(self.now).unwrap() {
                    if let Event::Received { packet, .. } = ev {
                        inbox[i].push(decode(&packet).unwrap().0);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        (reports, inbox)
    }

    fn send(&mut self, client: usize, msg: &Message, delivery: Delivery) {
        let p = encode(msg, 0).unwrap();
        self.clients[client]
            .send(self.srv, &p, delivery, self.now)
            .unwrap();
    }
}

fn state(uid: u32, x: f32) -> PlayerState {
    PlayerState {
        uid,
        pos: [x, 0.0, 16.0],
        heading: 0.0,
        speed: 2.0,
        is_seated: false,
        vehicle_uid: None,
    }
}

fn sum(reports: &[TickReport]) -> TickReport {
    reports
        .iter()
        .fold(TickReport::default(), |a, r| TickReport {
            accepted: a.accepted + r.accepted,
            rejected: a.rejected + r.rejected,
            broadcast: a.broadcast + r.broadcast,
            malformed: a.malformed + r.malformed,
            events: a.events + r.events,
            events_refused: a.events_refused + r.events_refused,
            unauthenticated: a.unauthenticated + r.unauthenticated,
        })
}

#[test]
fn starts_without_game_files_and_accepts_players() {
    let rig = Rig::new(2);
    assert_eq!(rig.server.world.peers().count(), 2);
    assert!(rig.server.tick_count() > 0);
}

#[test]
fn valid_state_is_broadcast_to_others_with_server_uid() {
    let mut rig = Rig::new(2);
    rig.send(
        0,
        &Message::PlayerState(state(4242, 1.0)),
        Delivery::Unreliable,
    );
    let (reports, inbox) = rig.pump();
    assert_eq!(sum(&reports).accepted, 1);

    let uid = rig
        .server
        .world
        .uid(rig.clients[0].local_addr().unwrap())
        .unwrap();
    assert!(
        matches!(&inbox[1][..], [Message::PlayerStates { states, .. }] if states == &vec![state(uid, 1.0)])
    );
    assert!(
        inbox[0].is_empty(),
        "sender does not get its own state back"
    );
}

#[test]
fn teleport_is_rejected_and_not_broadcast() {
    let mut rig = Rig::new(2);
    rig.send(
        0,
        &Message::PlayerState(state(0, 1.0)),
        Delivery::Unreliable,
    );
    rig.pump();
    rig.send(
        0,
        &Message::PlayerState(state(0, 150.0)),
        Delivery::Unreliable,
    );
    let (reports, inbox) = rig.pump();

    assert_eq!(sum(&reports).rejected, 1);
    assert!(
        inbox[1].is_empty(),
        "bad state must not reach other players"
    );
    match &inbox[0][..] {
        [Message::PositionRejected { reason, corrected }] => {
            assert_eq!(*reason, RejectReason::TooFast);
            assert_eq!(corrected.pos[0], 1.0);
        }
        other => panic!("expected rejection, got {other:?}"),
    }
}

const ECHO: &str = r#"
RegisterNetEvent("t:say", function(text)
    TriggerClientEvent("t:said", -1, source, text)
end)
"#;

#[test]
fn net_event_runs_script_with_server_uid_and_reaches_all() {
    let mut rig = Rig::new(2);
    rig.server.scripts.load_source("echo", ECHO).unwrap();
    let ev = NetEvent {
        source: 999,
        name: "t:say".into(),
        args: vec![EventArg::Str("Bonjour".into())],
    };
    rig.send(0, &Message::NetEvent(ev), Delivery::Reliable);
    let (reports, inbox) = rig.pump();
    assert_eq!(sum(&reports).events, 1);

    let uid = rig
        .server
        .world
        .uid(rig.clients[0].local_addr().unwrap())
        .unwrap();
    let expected = Message::NetEvent(NetEvent {
        source: -1,
        name: "t:said".into(),
        args: vec![
            EventArg::Int(i64::from(uid)),
            EventArg::Str("Bonjour".into()),
        ],
    });
    assert_eq!(inbox[0], vec![expected.clone()]);
    assert_eq!(inbox[1], vec![expected]);
}

#[test]
fn unregistered_event_is_refused() {
    let mut rig = Rig::new(1);
    let ev = NetEvent {
        source: 0,
        name: "t:nobody".into(),
        args: vec![],
    };
    rig.send(0, &Message::NetEvent(ev), Delivery::Reliable);
    let (reports, inbox) = rig.pump();
    assert_eq!(sum(&reports).events_refused, 1);
    assert!(inbox[0].is_empty());
}

#[test]
fn malformed_packet_is_counted_not_fatal() {
    let mut rig = Rig::new(1);
    rig.clients[0]
        .send(
            rig.srv,
            b"not a protocol packet",
            Delivery::Unreliable,
            rig.now,
        )
        .unwrap();
    let (reports, _) = rig.pump();
    assert_eq!(sum(&reports).malformed, 1);
}

// ---------- shipped resources, end to end ----------

fn events<'a>(inbox: &'a [Message], name: &str) -> Vec<&'a [EventArg]> {
    inbox
        .iter()
        .filter_map(|m| match m {
            Message::NetEvent(e) if e.name == name => Some(e.args.as_slice()),
            _ => None,
        })
        .collect()
}

fn net(name: &str, args: Vec<EventArg>) -> Message {
    Message::NetEvent(NetEvent {
        source: 0,
        name: name.into(),
        args,
    })
}

fn count(rig: &Rig, sql: &str) -> i64 {
    match rig.server.scripts.database().query(sql, &[]).unwrap()[0][0].1 {
        rusqlite::types::Value::Integer(n) => n,
        ref v => panic!("{v:?}"),
    }
}

fn balance(rig: &Rig, client: usize) -> i64 {
    count(
        rig,
        &format!(
            "SELECT balance FROM balances WHERE account_id = {}",
            rig.account(client)
        ),
    )
}

#[test]
fn chat_message_reaches_other_player_and_is_logged() {
    let mut rig = Rig::with_shipped_resources(2);
    let a = rig.uid(0);
    rig.send(
        0,
        &net(
            "relay:chat:send",
            vec![EventArg::Str("  Bonjour \n".into())],
        ),
        Delivery::Reliable,
    );
    let (_, inbox) = rig.pump();

    let expected: &[EventArg] = &[EventArg::Int(i64::from(a)), EventArg::Str("Bonjour".into())];
    assert_eq!(events(&inbox[1], "relay:chat:message"), vec![expected]);
    assert_eq!(events(&inbox[0], "relay:chat:message"), vec![expected]);
    assert_eq!(
        count(
            &rig,
            "SELECT COUNT(*) FROM chat_log WHERE message = 'Bonjour'"
        ),
        1
    );
}

#[test]
fn chat_rejects_oversized_message() {
    let mut rig = Rig::with_shipped_resources(2);
    rig.send(
        0,
        &net("relay:chat:send", vec![EventArg::Str("x".repeat(300))]),
        Delivery::Reliable,
    );
    let (_, inbox) = rig.pump();
    assert_eq!(events(&inbox[0], "relay:chat:error").len(), 1);
    assert!(events(&inbox[1], "relay:chat:message").is_empty());
}

#[test]
fn money_transfer_is_recorded_in_sqlite() {
    let mut rig = Rig::with_shipped_resources(2);
    let (a, b) = (rig.uid(0), rig.uid(1));
    rig.send(
        0,
        &net(
            "relay:money:give",
            vec![EventArg::Int(i64::from(b)), EventArg::Int(1000)],
        ),
        Delivery::Reliable,
    );
    let (_, inbox) = rig.pump();

    assert_eq!(
        events(&inbox[0], "relay:money:sent"),
        vec![
            &[
                EventArg::Int(i64::from(b)),
                EventArg::Int(1000),
                EventArg::Int(4000)
            ][..]
        ]
    );
    assert_eq!(
        events(&inbox[1], "relay:money:received"),
        vec![
            &[
                EventArg::Int(i64::from(a)),
                EventArg::Int(1000),
                EventArg::Int(6000)
            ][..]
        ]
    );
    assert_eq!((balance(&rig, 0), balance(&rig, 1)), (4000, 6000));
    let (fa, fb) = (rig.account(0), rig.account(1));
    let sql = format!(
        "SELECT COUNT(*) FROM donations WHERE donor_account = {fa} AND receiver_account = {fb} AND amount = 1000"
    );
    assert_eq!(count(&rig, &sql), 1);
}

#[test]
fn money_overdraw_float_and_self_gift_are_refused() {
    let mut rig = Rig::with_shipped_resources(2);
    let (a, b) = (rig.uid(0), rig.uid(1));
    for args in [
        vec![EventArg::Int(i64::from(b)), EventArg::Int(6000)], // more than balance
        vec![EventArg::Int(i64::from(b)), EventArg::Float(10.5)], // not whole dollars
        vec![EventArg::Int(i64::from(a)), EventArg::Int(10)],   // to self
        vec![EventArg::Int(9999), EventArg::Int(10)],           // unknown player
    ] {
        rig.send(0, &net("relay:money:give", args), Delivery::Reliable);
    }
    let (_, inbox) = rig.pump();
    let errors = events(&inbox[0], "relay:money:error");
    assert_eq!(errors.len(), 4, "{errors:?}");
    assert!(errors.contains(&&[EventArg::Str("insufficient funds".into())][..]));
    assert_eq!((balance(&rig, 0), balance(&rig, 1)), (5000, 5000));
    assert_eq!(count(&rig, "SELECT COUNT(*) FROM donations"), 0);
}

#[test]
fn new_client_is_told_its_uid() {
    let mut rig = Rig::with_shipped_resources(0);
    rig.clients.push(client());
    rig.clients[0].connect(rig.srv, rig.now).unwrap();
    let (_, inbox) = rig.pump();
    let uid = rig.uid(0);
    assert_eq!(
        events(&inbox[0], WELCOME_EVENT),
        vec![&[EventArg::Int(i64::from(uid))][..]]
    );
}

#[test]
fn shutdown_runs_scripts_and_disconnects_everyone() {
    let mut rig = Rig::new(2);
    rig.server
        .scripts
        .load_source("bye", "AddEventHandler('relay:server_stopping', function() TriggerClientEvent('t:bye', -1) end)")
        .unwrap();
    rig.server.shutdown(rig.now);
    assert_eq!(rig.server.world.peers().count(), 0);

    for c in &mut rig.clients {
        let mut got_bye = false;
        let mut closed = false;
        for _ in 0..10 {
            for ev in c.poll(rig.now).unwrap() {
                match ev {
                    Event::Received { packet, .. } => {
                        got_bye |= matches!(decode(&packet).unwrap().0, Message::NetEvent(e) if e.name == "t:bye");
                    }
                    Event::Disconnected { reason, .. } => {
                        closed = reason == relay_transport::DisconnectReason::Closed
                    }
                    Event::Connected(_) => {}
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(got_bye && closed, "bye={got_bye} closed={closed}");
    }
}

#[test]
fn batches_fit_datagram() {
    assert_eq!(batch_capacity(10, VEHICLE_STATE_LEN), 1, "never zero");
    let states = vec![state(1, 0.0); 200];
    let batches = split_player_states(&states, 1200 - DATAGRAM_OVERHEAD);
    assert!(
        batches[0].len() > 80,
        "compact records: {}",
        batches[0].len()
    );
    for batch in batches {
        let msg = Message::PlayerStates {
            tick: 0,
            states: batch.to_vec(),
        };
        assert!(encode(&msg, 0).unwrap().len() + DATAGRAM_OVERHEAD <= 1200);
    }
}

#[test]
fn one_datagram_carries_all_changed_states() {
    let mut rig = Rig::new(3);
    // Accept two states in the same tick, then broadcast once.
    for i in 0..2 {
        let peer = rig.clients[i].local_addr().unwrap();
        rig.server
            .world
            .apply_state(peer, state(0, i as f32), rig.now)
            .unwrap();
    }
    let (reports, inbox) = rig.pump();
    assert_eq!(reports[0].broadcast, 3, "one datagram per recipient");
    match &inbox[2][..] {
        [Message::PlayerStates { states: v, .. }] => {
            assert_eq!(v.len(), 2, "player 2 sees both others in one packet")
        }
        other => panic!("{other:?}"),
    }
}

// ---------- accounts ----------

fn token_from(inbox: &[Message]) -> String {
    match events(inbox, login::LOGIN_OK_EVENT)[..] {
        [[_, _, _, EventArg::Str(t)]] => t.clone(),
        ref other => panic!("{other:?}"),
    }
}

#[test]
fn nothing_is_accepted_before_login() {
    let mut rig = Rig::with_config(
        0,
        ServerConfig {
            db_path: ":memory:".into(),
            ..ServerConfig::default()
        },
    );
    rig.clients.push(client());
    rig.clients.push(client());
    for c in &mut rig.clients {
        c.connect(rig.srv, rig.now).unwrap();
    }
    rig.pump();
    rig.login(1, "watcher", None);
    rig.send(
        0,
        &Message::PlayerState(state(0, 1.0)),
        Delivery::Unreliable,
    );
    rig.send(0, &net("t:any", vec![]), Delivery::Reliable);
    let (reports, inbox) = rig.pump();
    assert_eq!(sum(&reports).unauthenticated, 2);
    assert_eq!(sum(&reports).accepted, 0);
    assert!(events(&inbox[1], "t:any").is_empty());
    assert!(
        !inbox[1]
            .iter()
            .any(|m| matches!(m, Message::PlayerStates { .. }))
    );
}

#[test]
fn money_survives_reconnect_with_token() {
    let mut rig = Rig::with_shipped_resources(0);
    for _ in 0..2 {
        rig.clients.push(client());
    }
    for c in &mut rig.clients {
        c.connect(rig.srv, rig.now).unwrap();
    }
    rig.pump();
    rig.login(0, "alice", None);
    rig.login(1, "bob", None);
    let (_, inbox) = rig.pump();
    let alice_token = token_from(&inbox[0]);
    let alice_account = rig.account(0);

    let bob_uid = i64::from(rig.uid(1));
    rig.send(
        0,
        &net(
            "relay:money:give",
            vec![EventArg::Int(bob_uid), EventArg::Int(1500)],
        ),
        Delivery::Reliable,
    );
    rig.pump();
    assert_eq!(balance(&rig, 0), 3500);

    // Alice leaves and comes back on a new socket (new uid), same account.
    let old = rig.clients.remove(0);
    let old_addr = old.local_addr().unwrap();
    drop(old);
    rig.server.world.leave(old_addr);
    rig.clients.insert(0, client());
    rig.clients[0].connect(rig.srv, rig.now).unwrap();
    rig.pump();
    rig.login(0, "alice", Some(&alice_token));
    let (_, inbox) = rig.pump();
    assert_eq!(events(&inbox[0], login::LOGIN_OK_EVENT).len(), 1);
    assert_eq!(rig.account(0), alice_account);
    assert_eq!(balance(&rig, 0), 3500, "balance kept across sessions");
}

#[test]
fn bad_token_duplicate_session_and_brute_force_are_refused() {
    let mut rig = Rig::new(1); // player0 logged in
    rig.clients.push(client());
    rig.clients[1].connect(rig.srv, rig.now).unwrap();
    rig.pump();

    rig.login(1, "player0", Some("wrong"));
    let (_, inbox) = rig.pump();
    assert_eq!(
        events(&inbox[1], login::LOGIN_FAILED_EVENT),
        vec![&[EventArg::Str("invalid credentials".into())][..]]
    );

    rig.login(1, "player0", None);
    let (_, inbox) = rig.pump();
    assert_eq!(
        events(&inbox[1], login::LOGIN_FAILED_EVENT),
        vec![&[EventArg::Str("name already taken".into())][..]]
    );

    for _ in 0..4 {
        rig.login(1, "player0", Some("wrong"));
    }
    rig.pump();
    let addr = rig.clients[1].local_addr().unwrap();
    assert!(
        rig.server.world.uid(addr).is_none(),
        "disconnected after too many attempts"
    );
}

// ---------- M1.1 snapshot on arrival ----------

#[test]
fn late_joiner_receives_idle_players_after_login() {
    let mut rig = Rig::new(2);
    // Both move once, then stay idle.
    for i in 0..2 {
        let peer = rig.clients[i].local_addr().unwrap();
        rig.server
            .world
            .apply_state(peer, state(0, i as f32), rig.now)
            .unwrap();
    }
    rig.pump();

    rig.clients.push(client());
    rig.clients[2].connect(rig.srv, rig.now).unwrap();
    rig.pump();
    let (_, before) = rig.pump();
    assert!(
        !before[2]
            .iter()
            .any(|m| matches!(m, Message::PlayerStates { .. })),
        "nothing before login"
    );

    rig.login(2, "late", None);
    let (_, inbox) = rig.pump();
    let mut uids: Vec<u32> = inbox[2]
        .iter()
        .filter_map(|m| match m {
            Message::PlayerStates { states: v, .. } => {
                Some(v.iter().map(|s| s.uid).collect::<Vec<_>>())
            }
            _ => None,
        })
        .flatten()
        .collect();
    uids.sort_unstable();
    assert_eq!(
        uids,
        vec![rig.uid(0), rig.uid(1)],
        "sees both idle players, not itself"
    );
}

#[test]
fn snapshot_skips_players_without_state() {
    let mut rig = Rig::new(1); // logged in, never moved
    rig.clients.push(client());
    rig.clients[1].connect(rig.srv, rig.now).unwrap();
    rig.pump();
    rig.login(1, "late", None);
    let (_, inbox) = rig.pump();
    assert!(
        !inbox[1]
            .iter()
            .any(|m| matches!(m, Message::PlayerStates { .. }))
    );
}

// ---------- M1.2 departure visible ----------

#[test]
fn clients_are_told_when_a_logged_in_player_leaves() {
    let mut rig = Rig::new(3);
    let gone = rig.uid(0);
    let mut leaver = rig.clients.remove(0);
    leaver.disconnect(rig.srv, rig.now).unwrap();
    let (_, inbox) = rig.pump();
    for (i, msgs) in inbox.iter().enumerate() {
        assert_eq!(
            events(msgs, PLAYER_LEFT_EVENT),
            vec![&[EventArg::Int(i64::from(gone))][..]],
            "client {i}"
        );
    }
}

#[test]
fn unauthenticated_departure_is_not_announced() {
    let mut rig = Rig::new(1);
    rig.clients.push(client());
    rig.clients[1].connect(rig.srv, rig.now).unwrap();
    rig.pump();
    let mut anon = rig.clients.remove(1);
    anon.disconnect(rig.srv, rig.now).unwrap();
    let (_, inbox) = rig.pump();
    assert!(events(&inbox[0], PLAYER_LEFT_EVENT).is_empty());
}

// ---------- M1.4 vehicles ----------

#[test]
fn driver_vehicle_is_broadcast_to_others_and_to_late_joiners() {
    let mut rig = Rig::new(2);
    let mut driver = state(0, 0.0);
    driver.is_seated = true;
    driver.vehicle_uid = Some(7);
    let car = VehicleState {
        uid: 7,
        pos: [0.0, 0.0, 16.0],
        heading: 0.0,
        speed: 1.0,
        model_id: 3,
    };
    rig.send(0, &Message::PlayerState(driver), Delivery::Reliable);
    rig.pump();
    rig.send(0, &Message::VehicleState(car), Delivery::Reliable);
    let (_, inbox) = rig.pump();
    let sees = |msgs: &[Message]| {
        msgs.iter()
            .any(|m| matches!(m, Message::VehicleStates { states, .. } if states == &vec![car]))
    };
    assert!(sees(&inbox[1]));
    assert!(!sees(&inbox[0]), "driver does not get its own vehicle back");

    rig.clients.push(client());
    rig.clients[2].connect(rig.srv, rig.now).unwrap();
    rig.pump();
    rig.login(2, "late", None);
    let (_, inbox) = rig.pump();
    assert!(sees(&inbox[2]));
}

#[test]
fn vehicle_update_from_non_driver_is_rejected() {
    let mut rig = Rig::new(2);
    let car = VehicleState {
        uid: 7,
        pos: [0.0, 0.0, 16.0],
        heading: 0.0,
        speed: 1.0,
        model_id: 3,
    };
    rig.send(1, &Message::VehicleState(car), Delivery::Reliable);
    let (reports, inbox) = rig.pump();
    assert_eq!(sum(&reports).rejected, 1);
    assert!(
        !inbox[0]
            .iter()
            .any(|m| matches!(m, Message::VehicleStates { .. }))
    );
}
// ---------- M2 limits ----------

#[test]
fn oversized_client_events_are_refused() {
    let mut rig = Rig::new(1);
    rig.send(
        0,
        &net(
            "t:any",
            vec![EventArg::Str("x".repeat(MAX_EVENT_BYTES + 1))],
        ),
        Delivery::Reliable,
    );
    rig.send(
        0,
        &net("t:any", vec![EventArg::Nil; MAX_EVENT_ARGS + 1]),
        Delivery::Reliable,
    );
    let (reports, _) = rig.pump();
    assert_eq!(sum(&reports).events_refused, 2);
    assert_eq!(sum(&reports).events, 0);
}

// ---------- M4 area of interest ----------

#[test]
fn distant_players_are_hidden_and_reappear_when_close() {
    let cfg = ServerConfig {
        db_path: ":memory:".into(),
        interest_radius: 10.0,
        ..ServerConfig::default()
    };
    let mut rig = Rig::with_config(2, cfg);
    let (a, b) = (
        rig.clients[0].local_addr().unwrap(),
        rig.clients[1].local_addr().unwrap(),
    );
    rig.server
        .world
        .apply_state(a, state(0, 0.0), rig.now)
        .unwrap();
    rig.server
        .world
        .apply_state(b, state(0, 5.0), rig.now)
        .unwrap();
    let (_, inbox) = rig.pump();
    assert!(
        inbox[0]
            .iter()
            .any(|m| matches!(m, Message::PlayerStates { .. }))
    );

    // B walks away (enough virtual time for the movement to be plausible).
    rig.now += Duration::from_secs(2);
    rig.server
        .world
        .apply_state(b, state(0, 50.0), rig.now)
        .unwrap();
    let (_, inbox) = rig.pump();
    assert_eq!(events(&inbox[0], OUT_OF_RANGE_EVENT).len(), 1);
    assert!(
        !inbox[0]
            .iter()
            .any(|m| matches!(m, Message::PlayerStates { .. }))
    );

    // A walks to B, who stays idle: B must still be sent to A.
    rig.now += Duration::from_secs(2);
    rig.server
        .world
        .apply_state(a, state(0, 45.0), rig.now)
        .unwrap();
    let (_, inbox) = rig.pump();
    assert!(
        inbox[0].iter().any(
            |m| matches!(m, Message::PlayerStates { states, .. } if states[0].uid == rig.uid(1))
        )
    );
}

// ---------- M5 operator console ----------

#[test]
fn final_rate_limited_state_is_sent_without_further_movement() {
    let cfg = ServerConfig {
        db_path: ":memory:".into(),
        near_max_players: 0,
        mid_max_players: 0,
        far_rate_hz: 3,
        send_thread: false,
        ..ServerConfig::default()
    };
    let mut rig = Rig::with_config(2, cfg);
    let mover = rig.clients[0].local_addr().unwrap();
    rig.server
        .world
        .apply_state(mover, state(0, 0.0), rig.now)
        .unwrap();
    rig.pump();

    // At 30 Hz, this player is due once every ten ticks. Stop just after
    // that tick, then send no more updates from either client.
    let uid = rig.uid(0);
    rig.server.tick = (10 - u64::from(uid) % 10) % 10 + 1;
    rig.server
        .world
        .apply_state(mover, state(0, 1.0), rig.now)
        .unwrap();
    rig.server.tick(rig.now).unwrap();
    assert!(rig.server.visible.values().any(Visible::has_pending));
    assert!(rig.server.world.take_dirty().is_empty());
    let (_, inbox) = rig.pump();
    assert!(inbox[1].iter().any(|m| matches!(
        m, Message::PlayerStates { states, .. }
            if states.iter().any(|s| s.uid == uid && s.pos[0] == 1.0)
    )));
    assert!(!rig.server.visible.values().any(Visible::has_pending));
}

#[test]
fn kick_removes_the_player_and_tells_the_others() {
    let mut rig = Rig::new(2);
    let uid = rig.uid(0);
    assert!(
        rig.server
            .admin("players", rig.now)
            .starts_with("2 logged in")
    );
    assert_eq!(
        rig.server.admin(&format!("kick {uid}"), rig.now),
        format!("kicked uid {uid}")
    );
    let (_, inbox) = rig.pump();
    assert_eq!(events(&inbox[1], PLAYER_LEFT_EVENT).len(), 1);
    assert!(
        rig.server
            .admin("players", rig.now)
            .starts_with("1 logged in")
    );
    assert_eq!(rig.server.admin("kick 999", rig.now), "no player 999");
    assert!(
        rig.server
            .admin("nonsense", rig.now)
            .starts_with("commands:")
    );
}

#[test]
fn restarted_resource_still_knows_connected_players() {
    let mut rig = Rig::with_shipped_resources(2);
    assert_eq!(
        rig.server.admin("restart money_donor", rig.now),
        "money_donor restarted"
    );
    let target = i64::from(rig.uid(1));
    rig.send(
        0,
        &net(
            "relay:money:give",
            vec![EventArg::Int(target), EventArg::Int(100)],
        ),
        Delivery::Reliable,
    );
    rig.pump();
    assert_eq!(balance(&rig, 0), 4900);
}

#[test]
fn client_scripts_are_sent_at_login() {
    let mut rig = Rig::with_shipped_resources(0);
    rig.clients.push(client());
    rig.clients[0].connect(rig.srv, rig.now).unwrap();
    rig.pump();
    rig.login(0, "scripted", None);
    let (_, inbox) = rig.pump();
    let names: Vec<_> = events(&inbox[0], CLIENT_SCRIPT_EVENT)
        .iter()
        .map(|a| a[0].clone())
        .collect();
    assert_eq!(
        names,
        vec![
            EventArg::Str("chat".into()),
            EventArg::Str("money_donor".into())
        ]
    );
}

#[test]
fn logins_are_spread_over_ticks() {
    let mut rig = Rig::with_config(
        3,
        ServerConfig {
            db_path: ":memory:".into(),
            max_logins_per_tick: 1,
            ..ServerConfig::default()
        },
    );
    for i in 0..3 {
        rig.server.queue_login(
            rig.clients[i].local_addr().unwrap(),
            vec![EventArg::Str(format!("late{i}"))],
        );
    }
    // `Rig` already logged the three in, so these are no-ops that still drain.
    rig.server.tick(rig.now).unwrap();
    assert_eq!(rig.server.pending_logins.len(), 2);
}
