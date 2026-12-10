//! One simulated player: its own UDP endpoint, movement and inbox.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Instant;

use relay_lua::{LuaConfig, LuaRuntime};
use relay_protocol::{EventArg, Message, NetEvent, PlayerState, decode, encode};
use relay_transport::{Delivery, Endpoint, Event, TransportConfig, TransportError};

use crate::walker::Walker;

/// Event the server sends with our uid right after connecting.
pub const WELCOME_EVENT: &str = "relay:welcome";
/// Login request and replies.
const LOGIN_EVENT: &str = "relay:login";
const LOGIN_OK_EVENT: &str = "relay:login_ok";
/// The server sends a resource's client script: `(resource, source)`.
const CLIENT_SCRIPT_EVENT: &str = "relay:client_script";
const LOGIN_FAILED_EVENT: &str = "relay:login_failed";
/// Server tells us another player left: `(uid)`.
const PLAYER_LEFT_EVENT: &str = "relay:player_left";
/// A player moved out of our area of interest: `(uid)`.
const OUT_OF_RANGE_EVENT: &str = "relay:player_out_of_range";

/// Login progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Auth {
    /// Waiting for the transport session and welcome.
    Connecting,
    /// Welcome received, login must be sent.
    SendLogin,
    /// Login sent, waiting for the reply.
    Waiting,
    /// Logged in.
    Ready,
    /// Server refused the login.
    Failed,
}

/// Headless player. Call [`HeadlessPlayer::tick`] at the client tick rate.
pub struct HeadlessPlayer {
    /// Label for logs.
    pub name: String,
    endpoint: Endpoint,
    server: SocketAddr,
    connected: bool,
    auth: Auth,
    token_file: PathBuf,
    uid: Option<u32>,
    walker: Walker,
    inbox: Vec<NetEvent>,
    others: BTreeMap<u32, PlayerState>,
    /// Runs the client scripts; `None` if Lua could not start.
    scripts: Option<LuaRuntime>,
}

impl HeadlessPlayer {
    /// Binds a local socket and starts connecting to `server` as account `name`.
    /// The account token is read from / saved to `<profile_dir>/<name>.token`.
    pub fn connect(
        name: String,
        profile_dir: &Path,
        server: SocketAddr,
        server_key: Option<[u8; 32]>,
        walker: Walker,
        now: Instant,
    ) -> Result<Self, TransportError> {
        let mut endpoint = Endpoint::bind(TransportConfig {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            accept_incoming: false,
            expected_server_key: server_key,
            ..TransportConfig::default()
        })?;
        endpoint.connect(server, now)?;
        let token_file = profile_dir.join(format!("{name}.token"));
        Ok(Self {
            name,
            endpoint,
            server,
            connected: false,
            auth: Auth::Connecting,
            token_file,
            uid: None,
            walker,
            inbox: Vec::new(),
            others: BTreeMap::new(),
            scripts: LuaRuntime::new(LuaConfig::default(), ":memory:").ok(),
        })
    }

    /// Server-assigned uid, once logged in.
    pub fn uid(&self) -> Option<u32> {
        self.uid
    }

    /// Script events received so far (welcome excluded).
    pub fn inbox(&self) -> &[NetEvent] {
        &self.inbox
    }

    /// Polls the network, then (if connected) moves and sends our state.
    /// Returns `false` once the session is lost.
    pub fn tick(&mut self, now: Instant, dt: f32) -> Result<bool, TransportError> {
        for ev in self.endpoint.poll(now)? {
            match ev {
                Event::Connected(_) => self.connected = true,
                Event::Disconnected { reason, .. } => {
                    println!("[{}] disconnected: {reason:?}", self.name);
                    return Ok(false);
                }
                Event::Received { packet, .. } => {
                    self.on_packet(&packet);
                    self.send_script_events(now)?;
                }
            }
        }
        match self.auth {
            Auth::Failed => return Ok(false),
            Auth::SendLogin => self.send_login(now)?,
            _ => {}
        }
        if self.connected && self.auth == Auth::Ready {
            self.walker.step(dt);
            self.send(&Message::PlayerState(self.walker.state()), Delivery::Unreliable, now)?;
        }
        Ok(true)
    }

    /// Sends a script event to the server (reliable).
    pub fn trigger(&mut self, name: &str, args: Vec<EventArg>, now: Instant) -> Result<(), TransportError> {
        let ev = NetEvent { source: 0, name: name.into(), args };
        self.send(&Message::NetEvent(ev), Delivery::Reliable, now)
    }

    fn send(&mut self, msg: &Message, delivery: Delivery, now: Instant) -> Result<(), TransportError> {
        let delivery = match msg {
            Message::NetEvent(_) => Delivery::Ordered,
            _ => delivery,
        };
        let packet = encode(msg, 0).expect("client messages are small");
        self.endpoint.send(self.server, &packet, delivery, now)
    }

    fn on_packet(&mut self, packet: &[u8]) {
        match decode(packet) {
            Ok((Message::NetEvent(ev), _)) if ev.name == WELCOME_EVENT => self.auth = Auth::SendLogin,
            Ok((Message::NetEvent(ev), _)) if ev.name == LOGIN_OK_EVENT => self.on_login_ok(&ev.args),
            Ok((Message::NetEvent(ev), _)) if ev.name == LOGIN_FAILED_EVENT => {
                println!("[{}] login failed: {:?}", self.name, ev.args);
                self.auth = Auth::Failed;
            }
            Ok((Message::NetEvent(ev), _))
                if ev.name == PLAYER_LEFT_EVENT || ev.name == OUT_OF_RANGE_EVENT =>
            {
                if let [EventArg::Int(uid)] = ev.args[..] {
                    if let Ok(uid) = u32::try_from(uid) {
                        if self.others.remove(&uid).is_some() {
                            println!("[{}] uid {uid} left, {} visible", self.name, self.others.len());
                        }
                    }
                }
                self.inbox.push(ev);
            }
            Ok((Message::PlayerStates { states, .. }, _)) => {
                let before = self.others.len();
                for s in states.into_iter().filter(|s| Some(s.uid) != self.uid) {
                    self.others.insert(s.uid, s);
                }
                if self.others.len() != before {
                    println!("[{}] sees {} other player(s)", self.name, self.others.len());
                }
            }
            Ok((Message::NetEvent(ev), _)) if ev.name == CLIENT_SCRIPT_EVENT => {
                self.load_script(&ev.args);
            }
            Ok((Message::NetEvent(ev), _)) => {
                self.run_scripts(&ev);
                println!("[{}] < {} {:?}", self.name, ev.name, ev.args);
                self.inbox.push(ev);
            }
            Ok((Message::PositionRejected { reason, corrected }, _)) => {
                println!("[{}] position rejected ({reason:?}), snapping back", self.name);
                self.walker.snap_to(corrected.pos);
            }
            Ok(_) => {} // single states / vehicles: not used by the headless client
            Err(e) => println!("[{}] bad packet: {e}", self.name),
        }
    }
}

impl HeadlessPlayer {
    fn send_login(&mut self, now: Instant) -> Result<(), TransportError> {
        let mut args = vec![EventArg::Str(self.name.clone())];
        if let Ok(token) = std::fs::read_to_string(&self.token_file) {
            args.push(EventArg::Str(token.trim().to_string()));
        }
        self.auth = Auth::Waiting;
        self.trigger(LOGIN_EVENT, args, now)
    }

    fn on_login_ok(&mut self, args: &[EventArg]) {
        let [EventArg::Int(uid), EventArg::Int(account), _, token] = args else {
            println!("[{}] malformed login reply: {args:?}", self.name);
            self.auth = Auth::Failed;
            return;
        };
        self.uid = u32::try_from(*uid).ok();
        self.auth = Auth::Ready;
        println!("[{}] logged in: uid {uid}, account {account}", self.name);
        if let EventArg::Str(t) = token {
            let saved = self
                .token_file
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&self.token_file, t));
            match saved {
                Ok(()) => println!("[{}] new account, token saved to {}", self.name, self.token_file.display()),
                Err(e) => println!("[{}] could not save token: {e}", self.name),
            }
        }
    }
}

impl Drop for HeadlessPlayer {
    /// Tells the server we are leaving, so the session (and the account it
    /// holds) is freed now instead of after the server's peer timeout.
    fn drop(&mut self) {
        if let Err(e) = self.endpoint.disconnect(self.server, Instant::now()) {
            println!("[{}] disconnect failed: {e}", self.name);
        }
    }
}

impl HeadlessPlayer {
    fn load_script(&mut self, args: &[EventArg]) {
        let ([EventArg::Str(name), EventArg::Str(code)], Some(scripts)) = (args, &mut self.scripts)
        else {
            return;
        };
        if let Err(e) = scripts.load_client_script(name, code) {
            println!("[{}] client script {name} failed: {e}", self.name);
        }
    }

    fn run_scripts(&mut self, ev: &NetEvent) {
        if let Some(scripts) = &mut self.scripts {
            for e in scripts.trigger_server_event(&ev.name, &ev.args).errors {
                println!("[{}] script error: {e}", self.name);
            }
        }
    }

    /// Forwards what client scripts passed to `TriggerServerEvent`.
    fn send_script_events(&mut self, now: Instant) -> Result<(), TransportError> {
        let queued = self.scripts.as_mut().map(LuaRuntime::take_outgoing).unwrap_or_default();
        for out in queued {
            self.trigger(&out.event.name, out.event.args, now)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player() -> HeadlessPlayer {
        HeadlessPlayer {
            name: "test".into(),
            endpoint: Endpoint::bind(TransportConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                accept_incoming: false,
                ..TransportConfig::default()
            }).unwrap(),
            server: "127.0.0.1:9".parse().unwrap(),
            connected: false,
            auth: Auth::Connecting,
            token_file: PathBuf::new(),
            uid: None,
            walker: Walker::new([0.0; 3], 20.0, 3.0, 0.0),
            inbox: Vec::new(),
            others: BTreeMap::new(),
            scripts: None,
        }
    }

    #[test]
    fn departure_events_remove_only_the_named_player() {
        for name in [PLAYER_LEFT_EVENT, OUT_OF_RANGE_EVENT] {
            let mut player = player();
            let state = player.walker.state();
            player.others.insert(7, state);
            player.others.insert(8, state);
            let event = NetEvent { source: -1, name: name.into(), args: vec![EventArg::Int(7)] };
            player.on_packet(&encode(&Message::NetEvent(event.clone()), 0).unwrap());
            assert!(!player.others.contains_key(&7));
            assert!(player.others.contains_key(&8));
            assert_eq!(player.inbox, vec![event]);
        }
    }

    #[test]
    fn malformed_departures_do_not_remove_a_player() {
        let mut player = player();
        player.others.insert(7, player.walker.state());
        for args in [vec![], vec![EventArg::Int(-1)], vec![EventArg::Int(i64::MAX)],
                     vec![EventArg::Str("7".into())], vec![EventArg::Int(7), EventArg::Nil]] {
            let event = NetEvent { source: -1, name: PLAYER_LEFT_EVENT.into(), args };
            player.on_packet(&encode(&Message::NetEvent(event), 0).unwrap());
            assert!(player.others.contains_key(&7));
        }
    }
}
