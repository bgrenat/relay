//! Non-blocking Rust SDK for connecting to Relay servers.
//!
//! Call [`RelayClient::poll`] regularly (typically at the game tick rate),
//! then use [`RelayClient::send_state`] and [`RelayClient::trigger`] to send
//! player state and script events. Pin the server identity key in
//! [`ClientConfig::server_key`] when connecting over an untrusted network.

use std::net::SocketAddr;
use std::time::Instant;

use relay_protocol::{EventArg, Message, NetEvent, PlayerState, VehicleState, decode, encode};
use relay_transport::{
    Delivery, DisconnectReason, Endpoint, Event, TransportConfig, TransportError,
};
use thiserror::Error;

/// Login event sent by the server after the transport handshake.
const WELCOME_EVENT: &str = "relay:welcome";
const LOGIN_EVENT: &str = "relay:login";
const LOGIN_OK_EVENT: &str = "relay:login_ok";
const LOGIN_FAILED_EVENT: &str = "relay:login_failed";

/// Configuration used to establish a Relay session.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// UDP server endpoint.
    pub server: SocketAddr,
    /// Account name, 3–24 ASCII letters, digits, `_` or `-`.
    pub name: String,
    /// Account token from a previous successful login; `None` creates an account.
    pub token: Option<String>,
    /// Expected server public key. If set, a different server is rejected.
    pub server_key: Option<[u8; 32]>,
    /// Local UDP address. Port 0 asks the OS to select a free port.
    pub bind_addr: SocketAddr,
}

impl ClientConfig {
    /// Creates a client config bound to an ephemeral loopback port.
    pub fn new(server: SocketAddr, name: impl Into<String>) -> Self {
        Self {
            server,
            name: name.into(),
            token: None,
            server_key: None,
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        }
    }
}

/// Failure to create or drive a Relay session.
#[derive(Debug, Error)]
pub enum ClientError {
    /// A socket, handshake or delivery operation failed.
    #[error("transport: {0}")]
    Transport(#[from] TransportError),
    /// The client attempted a logged-in operation before authentication.
    #[error("the Relay account is not logged in")]
    NotLoggedIn,
    /// The account name cannot be encoded as a Relay account name.
    #[error("invalid Relay account name")]
    InvalidName,
}

/// Events surfaced by [`RelayClient::poll`].
#[derive(Debug, Clone, PartialEq)]
pub enum ClientEvent {
    /// The encrypted transport session is established.
    Connected,
    /// Account login succeeded. A returned token is new and should be saved.
    LoggedIn {
        /// Server-assigned session id.
        uid: u32,
        /// Durable account id.
        account_id: u64,
        /// Canonical account name.
        name: String,
        /// New account token, returned only on account creation.
        token: Option<String>,
    },
    /// Account login was refused.
    LoginFailed(String),
    /// A protocol message arrived from the server.
    Message(Message),
    /// The server session ended.
    Disconnected(DisconnectReason),
}

/// A single non-blocking client session.
pub struct RelayClient {
    endpoint: Endpoint,
    server: SocketAddr,
    name: String,
    token: Option<String>,
    uid: Option<u32>,
    login_sent: bool,
}

impl RelayClient {
    /// Binds a UDP socket and begins the encrypted handshake with the server.
    pub fn connect(config: ClientConfig, now: Instant) -> Result<Self, ClientError> {
        if !valid_name(&config.name) {
            return Err(ClientError::InvalidName);
        }
        let mut endpoint = Endpoint::bind(TransportConfig {
            bind_addr: config.bind_addr,
            accept_incoming: false,
            expected_server_key: config.server_key,
            ..TransportConfig::default()
        })?;
        endpoint.connect(config.server, now)?;
        Ok(Self {
            endpoint,
            server: config.server,
            name: config.name,
            token: config.token,
            uid: None,
            login_sent: false,
        })
    }

    /// Server-assigned session id after a successful login.
    pub fn uid(&self) -> Option<u32> {
        self.uid
    }

    /// Polls transport events and returns decoded server messages.
    ///
    /// On `relay:welcome`, the SDK sends the configured account login request.
    pub fn poll(&mut self, now: Instant) -> Result<Vec<ClientEvent>, ClientError> {
        let mut output = Vec::new();
        for event in self.endpoint.poll(now)? {
            match event {
                Event::Connected(_) => output.push(ClientEvent::Connected),
                Event::Disconnected { reason, .. } => {
                    self.uid = None;
                    output.push(ClientEvent::Disconnected(reason));
                }
                Event::Received { packet, .. } => {
                    let Ok((message, _)) = decode(&packet) else {
                        continue;
                    };
                    if let Message::NetEvent(net) = &message {
                        if net.name == WELCOME_EVENT && !self.login_sent {
                            self.send_login(now)?;
                            self.login_sent = true;
                            continue;
                        }
                        if net.name == LOGIN_OK_EVENT {
                            if let Some(logged_in) = login_ok(&net.args) {
                                self.uid = Some(logged_in.0);
                                if let Some(token) = &logged_in.3 {
                                    self.token = Some(token.clone());
                                }
                                output.push(ClientEvent::LoggedIn {
                                    uid: logged_in.0,
                                    account_id: logged_in.1,
                                    name: logged_in.2,
                                    token: logged_in.3,
                                });
                                continue;
                            }
                        }
                        if net.name == LOGIN_FAILED_EVENT {
                            output.push(ClientEvent::LoginFailed(event_text(&net.args)));
                            continue;
                        }
                    }
                    output.push(ClientEvent::Message(message));
                }
            }
        }
        Ok(output)
    }

    /// Sends the local player's state to the server.
    pub fn send_state(&mut self, mut state: PlayerState, now: Instant) -> Result<(), ClientError> {
        state.uid = self.uid.ok_or(ClientError::NotLoggedIn)?;
        self.send(&Message::PlayerState(state), Delivery::Unreliable, now)
    }

    /// Sends the local driver's vehicle state to the server.
    pub fn send_vehicle_state(
        &mut self,
        state: VehicleState,
        now: Instant,
    ) -> Result<(), ClientError> {
        self.require_login()?;
        self.send(&Message::VehicleState(state), Delivery::Unreliable, now)
    }

    /// Sends an event registered by a server resource.
    pub fn trigger(
        &mut self,
        name: impl Into<String>,
        args: Vec<EventArg>,
        now: Instant,
    ) -> Result<(), ClientError> {
        self.require_login()?;
        let event = NetEvent {
            source: 0,
            name: name.into(),
            args,
        };
        self.send(&Message::NetEvent(event), Delivery::Ordered, now)
    }

    /// Closes the encrypted session (best effort).
    pub fn disconnect(&mut self, now: Instant) -> Result<(), ClientError> {
        self.endpoint.disconnect(self.server, now)?;
        self.uid = None;
        Ok(())
    }

    fn require_login(&self) -> Result<(), ClientError> {
        self.uid.map(|_| ()).ok_or(ClientError::NotLoggedIn)
    }

    fn send_login(&mut self, now: Instant) -> Result<(), ClientError> {
        let mut args = vec![EventArg::Str(self.name.clone())];
        if let Some(token) = &self.token {
            args.push(EventArg::Str(token.clone()));
        }
        let event = NetEvent {
            source: 0,
            name: LOGIN_EVENT.into(),
            args,
        };
        self.send(&Message::NetEvent(event), Delivery::Ordered, now)
    }

    fn send(&mut self, msg: &Message, delivery: Delivery, now: Instant) -> Result<(), ClientError> {
        let packet = encode(msg, 0).expect("SDK messages fit the protocol packet limit");
        self.endpoint.send(self.server, &packet, delivery, now)?;
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    (3..=24).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn login_ok(args: &[EventArg]) -> Option<(u32, u64, String, Option<String>)> {
    let [
        EventArg::Int(uid),
        EventArg::Int(account_id),
        EventArg::Str(name),
        token,
    ] = args
    else {
        return None;
    };
    Some((
        u32::try_from(*uid).ok()?,
        u64::try_from(*account_id).ok()?,
        name.clone(),
        match token {
            EventArg::Str(value) => Some(value.clone()),
            EventArg::Nil => None,
            _ => return None,
        },
    ))
}

fn event_text(args: &[EventArg]) -> String {
    match args.first() {
        Some(EventArg::Str(value)) => value.clone(),
        _ => "server refused login".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_names_match_server_constraints() {
        assert!(valid_name("player_1"));
        assert!(!valid_name("ab"));
        assert!(!valid_name("équipe"));
        assert!(!valid_name("name with spaces"));
    }

    #[test]
    fn login_reply_preserves_only_a_new_token() {
        let fresh = vec![
            EventArg::Int(7),
            EventArg::Int(42),
            EventArg::Str("player".into()),
            EventArg::Str("secret".into()),
        ];
        assert_eq!(
            login_ok(&fresh),
            Some((7, 42, "player".into(), Some("secret".into())))
        );
        let returning = vec![
            EventArg::Int(7),
            EventArg::Int(42),
            EventArg::Str("player".into()),
            EventArg::Nil,
        ];
        assert_eq!(login_ok(&returning), Some((7, 42, "player".into(), None)));
    }
}
