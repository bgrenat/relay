//! One simulated player using the public Relay SDK.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Instant;

use relay_lua::{LuaConfig, LuaRuntime};
use relay_protocol::{EventArg, Message, NetEvent, PlayerState};
use relay_sdk::{ClientConfig, ClientEvent, RelayClient};

use crate::walker::Walker;

const CLIENT_SCRIPT_EVENT: &str = "relay:client_script";
const PLAYER_LEFT_EVENT: &str = "relay:player_left";
const OUT_OF_RANGE_EVENT: &str = "relay:player_out_of_range";

/// Headless player. Call [`HeadlessPlayer::tick`] at the client tick rate.
pub struct HeadlessPlayer {
    /// Label for logs.
    pub name: String,
    client: RelayClient,
    token_file: PathBuf,
    walker: Walker,
    inbox: Vec<NetEvent>,
    others: BTreeMap<u32, PlayerState>,
    /// Runs client scripts; `None` if Lua could not start.
    scripts: Option<LuaRuntime>,
}

impl HeadlessPlayer {
    /// Binds a local socket and starts connecting to `server` as `name`.
    /// The account token is read from and saved to `<profile_dir>/<name>.token`.
    pub fn connect(
        name: String,
        profile_dir: &Path,
        server: SocketAddr,
        server_key: Option<[u8; 32]>,
        walker: Walker,
        now: Instant,
    ) -> Result<Self, relay_sdk::ClientError> {
        let token_file = profile_dir.join(format!("{name}.token"));
        let token = std::fs::read_to_string(&token_file)
            .ok()
            .map(|value| value.trim().to_owned());
        let mut config = ClientConfig::new(server, name.clone());
        config.server_key = server_key;
        config.token = token;
        let client = RelayClient::connect(config, now)?;
        Ok(Self {
            name,
            client,
            token_file,
            walker,
            inbox: Vec::new(),
            others: BTreeMap::new(),
            scripts: LuaRuntime::new(LuaConfig::default(), ":memory:").ok(),
        })
    }

    /// Server-assigned uid after login.
    pub fn uid(&self) -> Option<u32> {
        self.client.uid()
    }

    /// Script events received so far.
    pub fn inbox(&self) -> &[NetEvent] {
        &self.inbox
    }

    /// Polls the SDK, runs client scripts and sends the current player state.
    /// Returns `false` once the session is lost or login is refused.
    pub fn tick(&mut self, now: Instant, dt: f32) -> Result<bool, relay_sdk::ClientError> {
        for event in self.client.poll(now)? {
            match event {
                ClientEvent::Connected => {}
                ClientEvent::Disconnected(reason) => {
                    println!("[{}] disconnected: {reason:?}", self.name);
                    return Ok(false);
                }
                ClientEvent::LoggedIn {
                    uid,
                    account_id,
                    token,
                    ..
                } => {
                    println!("[{}] logged in: uid {uid}, account {account_id}", self.name);
                    if let Some(token) = token {
                        let saved = self
                            .token_file
                            .parent()
                            .map_or(Ok(()), std::fs::create_dir_all)
                            .and_then(|()| std::fs::write(&self.token_file, token));
                        match saved {
                            Ok(()) => println!(
                                "[{}] new account, token saved to {}",
                                self.name,
                                self.token_file.display()
                            ),
                            Err(e) => println!("[{}] could not save token: {e}", self.name),
                        }
                    }
                }
                ClientEvent::LoginFailed(reason) => {
                    println!("[{}] login failed: {reason}", self.name);
                    return Ok(false);
                }
                ClientEvent::Message(message) => {
                    self.on_message(&message);
                    self.send_script_events(now)?;
                }
            }
        }
        if self.client.uid().is_some() {
            self.walker.step(dt);
            self.client.send_state(self.walker.state(), now)?;
        }
        Ok(true)
    }

    /// Sends an event registered by a server resource.
    pub fn trigger(
        &mut self,
        name: &str,
        args: Vec<EventArg>,
        now: Instant,
    ) -> Result<(), relay_sdk::ClientError> {
        self.client.trigger(name, args, now)
    }

    fn on_message(&mut self, message: &Message) {
        match message {
            Message::NetEvent(event)
                if event.name == PLAYER_LEFT_EVENT || event.name == OUT_OF_RANGE_EVENT =>
            {
                if let [EventArg::Int(uid)] = event.args[..] {
                    if let Ok(uid) = u32::try_from(uid) {
                        if self.others.remove(&uid).is_some() {
                            println!(
                                "[{}] uid {uid} left, {} visible",
                                self.name,
                                self.others.len()
                            );
                        }
                    }
                }
                self.inbox.push(event.clone());
            }
            Message::PlayerStates { states, .. } => {
                let before = self.others.len();
                for state in states
                    .iter()
                    .filter(|state| Some(state.uid) != self.client.uid())
                {
                    self.others.insert(state.uid, *state);
                }
                if self.others.len() != before {
                    println!("[{}] sees {} other player(s)", self.name, self.others.len());
                }
            }
            Message::NetEvent(event) if event.name == CLIENT_SCRIPT_EVENT => {
                self.load_script(&event.args);
            }
            Message::NetEvent(event) => {
                self.run_scripts(event);
                println!("[{}] < {} {:?}", self.name, event.name, event.args);
                self.inbox.push(event.clone());
            }
            Message::PositionRejected { reason, corrected } => {
                println!(
                    "[{}] position rejected ({reason:?}), snapping back",
                    self.name
                );
                self.walker.snap_to(corrected.pos);
            }
            _ => {} // Vehicle states are not needed by this headless sample.
        }
    }

    fn load_script(&mut self, args: &[EventArg]) {
        let ([EventArg::Str(name), EventArg::Str(code)], Some(scripts)) = (args, &mut self.scripts)
        else {
            return;
        };
        if let Err(error) = scripts.load_client_script(name, code) {
            println!("[{}] client script {name} failed: {error}", self.name);
        }
    }

    fn run_scripts(&mut self, event: &NetEvent) {
        if let Some(scripts) = &mut self.scripts {
            for error in scripts
                .trigger_server_event(&event.name, &event.args)
                .errors
            {
                println!("[{}] script error: {error}", self.name);
            }
        }
    }

    /// Forwards client-script events queued by `TriggerServerEvent`.
    fn send_script_events(&mut self, now: Instant) -> Result<(), relay_sdk::ClientError> {
        let queued = self
            .scripts
            .as_mut()
            .map(LuaRuntime::take_outgoing)
            .unwrap_or_default();
        for outgoing in queued {
            self.client
                .trigger(&outgoing.event.name, outgoing.event.args, now)?;
        }
        Ok(())
    }
}

impl Drop for HeadlessPlayer {
    /// Tells the server we are leaving, so the session and account are freed promptly.
    fn drop(&mut self) {
        if let Err(error) = self.client.disconnect(Instant::now()) {
            println!("[{}] disconnect failed: {error}", self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player() -> HeadlessPlayer {
        HeadlessPlayer {
            name: "test".into(),
            client: RelayClient::connect(
                ClientConfig::new("127.0.0.1:9".parse().unwrap(), "test"),
                Instant::now(),
            )
            .unwrap(),
            token_file: PathBuf::new(),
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
            let event = NetEvent {
                source: -1,
                name: name.into(),
                args: vec![EventArg::Int(7)],
            };
            player.on_message(&Message::NetEvent(event.clone()));
            assert!(!player.others.contains_key(&7));
            assert!(player.others.contains_key(&8));
            assert_eq!(player.inbox, vec![event]);
        }
    }

    #[test]
    fn malformed_departures_do_not_remove_a_player() {
        let mut player = player();
        player.others.insert(7, player.walker.state());
        for args in [
            vec![],
            vec![EventArg::Int(-1)],
            vec![EventArg::Int(i64::MAX)],
            vec![EventArg::Str("7".into())],
            vec![EventArg::Int(7), EventArg::Nil],
        ] {
            let event = NetEvent {
                source: -1,
                name: PLAYER_LEFT_EVENT.into(),
                args,
            };
            player.on_message(&Message::NetEvent(event));
            assert!(player.others.contains_key(&7));
        }
    }
}
