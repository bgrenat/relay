//! One server tick: network in, validation, scripts, broadcast out.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use relay_lua::{LuaConfig, LuaRuntime, LuaRuntimeError, Outgoing, Target};
use relay_protocol::{
    EventArg, Message, NetEvent, PlayerState, STATE_BATCH_OVERHEAD, VEHICLE_STATE_LEN,
    VehicleState, decode, encode, split_player_states,
};
use relay_transport::{
    DATAGRAM_OVERHEAD, Delivery, Endpoint, Event, PeerId, PublicBytes, TransportConfig,
    TransportError,
};
use thiserror::Error;

use crate::config::ServerConfig;
use crate::interest::{Rates, Visible, in_range};
use crate::profile::Profile;
use crate::validate::Limits;
use crate::vehicles::Vehicles;
use crate::world::World;

/// Event every resource receives once all resources are loaded.
pub const SERVER_STARTED_EVENT: &str = "relay:server_started";
/// Server-local event `(uid, account_id, name)` once a player has logged in.
pub const PLAYER_JOINED_EVENT: &str = "relay:player_joined";
/// Server-local event `(uid, account_id)` when a logged-in player leaves.
pub const PLAYER_LEFT_EVENT: &str = "relay:player_left";
/// Server-local event sent once before shutdown (last chance to notify players).
pub const SERVER_STOPPING_EVENT: &str = "relay:server_stopping";
/// Sent to a client when player `(uid)` moves out of its area of interest.
pub const OUT_OF_RANGE_EVENT: &str = "relay:player_out_of_range";
/// Sent after login, once per resource: `(resource, lua_source)`.
pub const CLIENT_SCRIPT_EVENT: &str = "relay:client_script";
/// Sent to a new client: `(uid)`, so it knows its own server-assigned id.
pub const WELCOME_EVENT: &str = "relay:welcome";

/// Most arguments a client event may carry.
const MAX_EVENT_ARGS: usize = 16;
/// Most bytes of strings and values a client event may carry.
const MAX_EVENT_BYTES: usize = 1024;

/// Startup failures.
#[derive(Debug, Error)]
pub enum ServerError {
    /// Socket could not be bound.
    #[error("transport: {0}")]
    Transport(#[from] TransportError),
    /// Database or resource failed to load.
    #[error("scripts: {0}")]
    Scripts(#[from] LuaRuntimeError),
    /// Identity key file unreadable or damaged.
    #[error("identity key: {0}")]
    Identity(std::io::Error),
    /// Account table could not be created.
    #[error("accounts: {0}")]
    Accounts(#[from] rusqlite::Error),
}

/// Counters for one tick (logging and tests).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TickReport {
    /// Valid states accepted.
    pub accepted: usize,
    /// States refused.
    pub rejected: usize,
    /// State datagrams broadcast (each carries a batch of states).
    pub broadcast: usize,
    /// Undecodable packets dropped.
    pub malformed: usize,
    /// Client events dispatched to scripts.
    pub events: usize,
    /// Client events refused (unregistered, rate limited, invalid).
    pub events_refused: usize,
    /// Messages ignored because the sender has not logged in.
    pub unauthenticated: usize,
}

/// Logic server. Owns the socket, the world and the scripts.
pub struct Server {
    endpoint: Endpoint,
    world: World,
    vehicles: Vehicles,
    scripts: LuaRuntime,
    tick: u64,
    /// Largest protocol packet that fits one datagram.
    max_packet_len: usize,
    vehicle_capacity: usize,
    profile: Profile,
    /// Socket totals at the last [`Server::take_profile`].
    socket_mark: (Duration, u64),
    enabled_resources: Vec<String>,
    resources_dir: String,
    /// `(resource, client.lua)` sent to every player at login.
    client_scripts: Vec<(String, String)>,
    interest_radius: f32,
    rates: Rates,
    /// Login requests waiting for their turn, at most one per peer.
    pending_logins: VecDeque<(PeerId, Vec<EventArg>)>,
    max_logins_per_tick: usize,
    /// Player uids each recipient currently sees, with their unsent changes.
    visible: HashMap<PeerId, Visible>,
}

/// Squared horizontal distance, metres².
fn distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

/// Vehicle states of `item_len` bytes that fit in one datagram of `max_datagram` bytes
/// (at least 1).
pub fn batch_capacity(max_datagram: usize, item_len: usize) -> usize {
    let room = max_datagram.saturating_sub(DATAGRAM_OVERHEAD + STATE_BATCH_OVERHEAD);
    (room / item_len).max(1)
}

impl Server {
    /// Binds on `0.0.0.0:udp_port` and loads the enabled resources.
    pub fn bind(cfg: &ServerConfig) -> Result<Self, ServerError> {
        Self::with_bind_addr(cfg, SocketAddr::from(([0, 0, 0, 0], cfg.udp_port)))
    }

    /// Same as [`Server::bind`] on an explicit address (tests use port 0).
    pub fn with_bind_addr(cfg: &ServerConfig, addr: SocketAddr) -> Result<Self, ServerError> {
        let identity = match cfg.identity_key_path.as_str() {
            "" => None,
            path => Some(
                crate::identity::load_or_create(Path::new(path)).map_err(ServerError::Identity)?,
            ),
        };
        let transport = TransportConfig {
            identity,
            max_peers_per_ip: cfg.max_sessions_per_ip,
            max_handshakes_per_ip: cfg.max_handshakes_per_ip,
            bind_addr: addr,
            accept_incoming: true,
            max_peers: cfg.max_players,
            max_datagram: cfg.udp_broadcast_size,
            send_thread: cfg.send_thread,
            peer_timeout: Duration::from_millis(cfg.disconnect_timeout_ms),
            ..TransportConfig::default()
        };
        let mut server = Self {
            endpoint: Endpoint::bind(transport)?,
            world: World::new(Limits::from_config(cfg)),
            vehicles: Vehicles::new(Limits::from_config(cfg), cfg.max_vehicles),
            scripts: load_scripts(cfg)?,
            tick: 0,
            profile: Profile::default(),
            socket_mark: (Duration::ZERO, 0),
            enabled_resources: cfg.enabled_resources.clone(),
            resources_dir: cfg.resources_dir.clone(),
            client_scripts: load_client_scripts(&cfg.resources_dir, &cfg.enabled_resources),
            interest_radius: cfg.interest_radius,
            rates: Rates::from_config(cfg),
            pending_logins: VecDeque::new(),
            max_logins_per_tick: cfg.max_logins_per_tick,
            visible: HashMap::new(),
            max_packet_len: cfg.udp_broadcast_size.saturating_sub(DATAGRAM_OVERHEAD),
            vehicle_capacity: batch_capacity(cfg.udp_broadcast_size, VEHICLE_STATE_LEN),
        };
        let report = server.scripts.trigger_server_event(SERVER_STARTED_EVENT, &[]);
        log_script_errors(&report.errors);
        let now = Instant::now();
        server.route_outgoing(now);
        Ok(server)
    }

    /// Bound UDP address.
    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        self.endpoint.local_addr()
    }

    /// Public key clients can pin to authenticate this server.
    pub fn public_key(&self) -> PublicBytes {
        self.endpoint.public_key()
    }

    /// Phase timings since the previous call.
    pub fn take_profile(&mut self) -> Profile {
        let (socket, datagrams) = self.endpoint.socket_totals();
        let mut p = std::mem::take(&mut self.profile);
        p.socket = socket - self.socket_mark.0;
        p.datagrams = datagrams - self.socket_mark.1;
        // `seal` was measured around the whole endpoint send.
        p.seal = p.seal.saturating_sub(p.socket);
        self.socket_mark = (socket, datagrams);
        p
    }

    /// Time accumulated so far in encoding and sending.
    fn send_time(&self) -> Duration {
        self.profile.encode + self.profile.seal
    }

    /// Connected sessions.
    pub fn player_count(&self) -> usize {
        self.world.peers().count()
    }

    /// Bytes sent on the socket since start.
    pub fn bytes_sent(&self) -> u64 {
        self.endpoint.bytes_sent()
    }

    /// Ticks run so far.
    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    /// Runs one tick at time `now`: read network, validate, run scripts,
    /// broadcast. Only socket-level failures are errors.
    pub fn tick(&mut self, now: Instant) -> Result<TickReport, TransportError> {
        let mut report = TickReport::default();
        let started = Instant::now();
        let socket_before = self.endpoint.socket_totals().0;
        let events = self.endpoint.poll(now)?;
        // Sends made while polling (acks, resends) are counted as socket time.
        let polling_sends = self.endpoint.socket_totals().0 - socket_before;
        self.profile.receive += started.elapsed().saturating_sub(polling_sends);

        let (started, before) = (Instant::now(), self.send_time());
        for event in events {
            self.on_event(event, now, &mut report);
        }
        self.process_logins(now);
        self.route_outgoing(now);
        self.profile.handle += started.elapsed().saturating_sub(self.send_time() - before);

        let (started, before) = (Instant::now(), self.send_time());
        self.broadcast(now, &mut report);
        self.profile.select += started.elapsed().saturating_sub(self.send_time() - before);
        self.endpoint.flush()?;
        self.profile.ticks += 1;
        self.tick += 1;
        Ok(report)
    }

    /// Graceful stop: runs `relay:server_stopping`, sends what scripts queued,
    /// then disconnects every player. The database closes when `self` drops.
    pub fn shutdown(&mut self, now: Instant) {
        let r = self.scripts.trigger_server_event(SERVER_STOPPING_EVENT, &[]);
        log_script_errors(&r.errors);
        self.route_outgoing(now);
        let peers: Vec<PeerId> = self.world.peers().collect();
        for peer in peers {
            if let Err(e) = self.endpoint.disconnect(peer, now) {
                log::warn!("disconnect {peer} failed: {e}");
            }
            self.world.leave(peer);
        }
        if let Err(e) = self.endpoint.flush() {
            log::warn!("flush at shutdown failed: {e}");
        }
    }

    fn on_event(&mut self, event: Event, now: Instant, report: &mut TickReport) {
        match event {
            Event::Connected(peer) => {
                let uid = self.world.join(peer, now);
                log::info!("+ {peer} joined as uid {uid}");
                let welcome = NetEvent {
                    source: -1,
                    name: WELCOME_EVENT.into(),
                    args: vec![EventArg::Int(i64::from(uid))],
                };
                self.send(peer, &Message::NetEvent(welcome), Delivery::Reliable, now);
            }
            Event::Disconnected { peer, reason } => {
                self.drop_player(peer, now);
                log::info!("- {peer} left ({reason:?})");
            }
            Event::Received { peer, packet } => match decode(&packet) {
                Ok((msg, _)) => self.on_message(peer, msg, now, report),
                Err(_) => report.malformed += 1,
            },
        }
    }

    /// Forgets a player whose session ended: tells scripts and other clients,
    /// frees their vehicle.
    fn drop_player(&mut self, peer: PeerId, now: Instant) {
        let known = self.world.uid(peer).zip(self.world.account(peer));
        self.world.leave(peer);
        self.vehicles.release(peer, None);
        self.visible.remove(&peer);
        self.pending_logins.retain(|(p, _)| *p != peer);
        if let Some((uid, account)) = known {
            self.scripts.player_left(uid);
            let args = [EventArg::Int(i64::from(uid)), EventArg::Int(account)];
            let r = self.scripts.trigger_server_event(PLAYER_LEFT_EVENT, &args);
            log_script_errors(&r.errors);
            self.announce_departure(uid, now);
        }
    }

    fn on_message(&mut self, peer: PeerId, msg: Message, now: Instant, report: &mut TickReport) {
        if self.world.account(peer).is_none() {
            match msg {
                Message::NetEvent(ev) if ev.name == login::LOGIN_EVENT => self.queue_login(peer, ev.args),
                _ => report.unauthenticated += 1,
            }
            return;
        }
        match msg {
            Message::PlayerState(state) => match self.world.apply_state(peer, state, now) {
                Ok(()) => {
                    report.accepted += 1;
                    self.vehicles.release(peer, state.vehicle_uid);
                }
                Err(r) => {
                    report.rejected += 1;
                    let reply = Message::PositionRejected { reason: r.reason, corrected: r.corrected };
                    self.send(peer, &reply, Delivery::Reliable, now);
                }
            },
            Message::NetEvent(ev) => self.on_net_event(peer, ev, now, report),
            Message::VehicleState(vehicle) => self.on_vehicle(peer, vehicle, now, report),
            // The rest is server→client only.
            _ => {}
        }
    }

    fn on_vehicle(&mut self, peer: PeerId, v: VehicleState, now: Instant, report: &mut TickReport) {
        match self.vehicles.apply(peer, self.world.state(peer), v, now) {
            Ok(()) => report.accepted += 1,
            Err(_) => report.rejected += 1,
        }
    }

    /// The sender is what the server knows, never what the client claims.
    fn on_net_event(&mut self, peer: PeerId, mut ev: NetEvent, now: Instant, report: &mut TickReport) {
        let Some(uid) = self.world.uid(peer) else { return };
        ev.source = uid as i32;
        if ev.args.len() > MAX_EVENT_ARGS || event_bytes(&ev.args) > MAX_EVENT_BYTES {
            report.events_refused += 1;
            return;
        }
        match self.scripts.dispatch_client_event(uid, &ev, now) {
            Ok(r) => {
                report.events += 1;
                log_script_errors(&r.errors);
            }
            Err(e) => {
                report.events_refused += 1;
                log::debug!("event from uid {uid} refused: {e}");
            }
        }
    }

    fn route_outgoing(&mut self, now: Instant) {
        for Outgoing { target, event } in self.scripts.take_outgoing() {
            let peers: Vec<PeerId> = match target {
                Target::All => self.world.logged_in_peers().collect(),
                Target::Player(uid) => self.world.peer_of(uid).into_iter().collect(),
            };
            let msg = Message::NetEvent(event);
            for peer in peers {
                self.send(peer, &msg, Delivery::Reliable, now);
            }
        }
    }

    /// Tells every logged-in client that `uid` left (reliable), so they can
    /// drop it from their view.
    fn announce_departure(&mut self, uid: u32, now: Instant) {
        let peers: Vec<PeerId> = self.world.logged_in_peers().collect();
        for peer in peers {
            self.notify(peer, PLAYER_LEFT_EVENT, uid, now);
        }
    }

    /// Sends each player the states that changed this tick, except its own,
    /// packed into as few datagrams as fit.
    fn broadcast(&mut self, now: Instant, report: &mut TickReport) {
        let players = self.world.take_dirty();
        let vehicles = self.vehicles.take_dirty();
        if players.is_empty()
            && vehicles.is_empty()
            && !self.visible.values().any(Visible::has_pending)
        {
            return;
        }
        let changed: HashSet<u32> = players.iter().map(|(_, s)| s.uid).collect();
        let peers: Vec<PeerId> = self.world.logged_in_peers().collect();
        // Taken once: every recipient looks at the same states.
        let everyone: Vec<(PeerId, PlayerState, bool)> = self
            .world
            .present()
            .map(|(p, s)| (p, s, changed.contains(&s.uid)))
            .collect();
        let mut around = Vec::with_capacity(everyone.len());
        for peer in peers {
            // A player who has not moved yet has no position: show everything.
            let centre = self.world.state(peer).map(|s| s.pos);
            let near = |pos| centre.is_none_or(|c| in_range(c, pos, self.interest_radius));
            around.clear();
            around.extend(
                everyone
                    .iter()
                    .filter(|(p, s, _)| *p != peer && near(s.pos))
                    .map(|(_, s, moved)| (centre.map_or(0.0, |c| distance_sq(c, s.pos)), (*s, *moved))),
            );
            self.rates.rank(&mut around);
            let (rates, tick) = (self.rates, self.tick);
            let inside = around.iter().enumerate().map(|(rank, &(d, (s, moved)))| {
                // Offset by uid so slow updates spread over the ticks.
                let due = (tick + u64::from(s.uid)) % rates.period(rank, d) == 0;
                (s.uid, s, moved, due)
            });
            let cars: Vec<VehicleState> = vehicles
                .iter()
                .filter(|(driver, v)| *driver != Some(peer) && near(v.pos))
                .map(|(_, v)| *v)
                .collect();
            let update = self.visible.entry(peer).or_default().update(inside);
            for uid in update.left {
                // Departed players are announced separately.
                if self.world.peer_of(uid).is_some() {
                    self.notify(peer, OUT_OF_RANGE_EVENT, uid, now);
                }
            }
            report.broadcast +=
                self.send_states(peer, &update.send, &cars, Delivery::Unreliable, now);
        }
    }

    /// Sends the server event `name (uid)` to one client.
    fn notify(&mut self, peer: PeerId, name: &str, uid: u32, now: Instant) {
        let args = vec![EventArg::Int(i64::from(uid))];
        let ev = NetEvent { source: -1, name: name.into(), args };
        self.send(peer, &Message::NetEvent(ev), Delivery::Reliable, now);
    }

    /// Sends `players` and `vehicles` to `peer` in datagram-sized batches
    /// stamped with the current tick. Returns the number of packets sent.
    fn send_states(
        &mut self,
        peer: PeerId,
        players: &[PlayerState],
        vehicles: &[VehicleState],
        delivery: Delivery,
        now: Instant,
    ) -> usize {
        // Wraps after years at 30 Hz; clients compare with wrapping arithmetic.
        let tick = self.tick as u32;
        let mut sent = 0;
        for chunk in split_player_states(players, self.max_packet_len) {
            let msg = Message::PlayerStates { tick, states: chunk.to_vec() };
            sent += usize::from(self.send(peer, &msg, delivery, now));
        }
        for chunk in vehicles.chunks(self.vehicle_capacity) {
            let msg = Message::VehicleStates { tick, states: chunk.to_vec() };
            sent += usize::from(self.send(peer, &msg, delivery, now));
        }
        sent
    }

    /// Sends one message; per-peer failures are logged, never fatal.
    fn send(&mut self, peer: PeerId, msg: &Message, delivery: Delivery, now: Instant) -> bool {
        // Script events must arrive in order and may exceed one datagram.
        let delivery = match msg {
            Message::NetEvent(_) => Delivery::Ordered,
            _ => delivery,
        };
        let started = Instant::now();
        let encoded = encode(msg, 0);
        self.profile.encode += started.elapsed();
        let packet = match encoded {
            Ok(p) => p,
            Err(e) => {
                log::warn!("cannot encode message for {peer}: {e}");
                return false;
            }
        };
        let started = Instant::now();
        let sent = self.endpoint.send(peer, &packet, delivery, now);
        self.profile.seal += started.elapsed();
        match sent {
            Ok(()) => true,
            // Disconnected during this tick; its event is still queued.
            Err(TransportError::UnknownPeer(_)) => false,
            Err(e) => {
                log::warn!("send to {peer} failed: {e}");
                false
            }
        }
    }
}

/// Approximate payload size of event arguments.
fn event_bytes(args: &[EventArg]) -> usize {
    args.iter()
        .map(|a| match a {
            EventArg::Str(s) => s.len(),
            EventArg::List(items) => 1 + event_bytes(items),
            _ => 8,
        })
        .sum()
}

/// Reads the `client.lua` of each resource; resources without one are skipped.
fn load_client_scripts(dir: &str, resources: &[String]) -> Vec<(String, String)> {
    resources
        .iter()
        .filter_map(|name| {
            let path = Path::new(dir).join(name).join("client.lua");
            std::fs::read_to_string(path).ok().map(|code| (name.clone(), code))
        })
        .collect()
}

fn load_scripts(cfg: &ServerConfig) -> Result<LuaRuntime, LuaRuntimeError> {
    let lua_cfg = LuaConfig {
        call_budget: Duration::from_millis(cfg.lua_call_budget_ms),
        memory_limit: cfg.lua_memory_limit_mb * 1024 * 1024,
        max_events_per_second: cfg.max_events_per_second,
        ..LuaConfig::default()
    };
    let mut rt = LuaRuntime::new(lua_cfg, &cfg.db_path)?;
    crate::schema::migrate(rt.database())?;
    for name in &cfg.enabled_resources {
        rt.load_resource(name, &Path::new(&cfg.resources_dir).join(name))?;
        log::info!("resource {name} loaded");
    }
    Ok(rt)
}

fn log_script_errors(errors: &[String]) {
    for e in errors {
        log::error!("script error: {e}");
    }
}

mod admin;
mod login;

#[cfg(test)]
mod tests;
