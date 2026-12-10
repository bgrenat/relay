//! Login handshake on top of a transport session.
//!
//! Client → server: `relay:login (name [, token])`.
//! Server → client: `relay:login_ok (uid, account_id, name, new_token | nil)`
//!                  or `relay:login_failed (reason)`.
//! Until login succeeds, every other message from the player is ignored.

use std::time::Instant;

use relay_protocol::{EventArg, Message, NetEvent};
use relay_transport::{Delivery, PeerId};

use super::{PLAYER_JOINED_EVENT, Server, log_script_errors};
use crate::accounts;
use crate::interest::Visible;

/// Event a client sends to log in.
pub const LOGIN_EVENT: &str = "relay:login";
/// Reply on success.
pub const LOGIN_OK_EVENT: &str = "relay:login_ok";
/// Reply on failure.
pub const LOGIN_FAILED_EVENT: &str = "relay:login_failed";
/// Failed attempts allowed per session before the server disconnects it.
const MAX_LOGIN_ATTEMPTS: u32 = 5;

impl Server {
    /// Puts a login request in line. One peer holds at most enough places to
    /// get itself disconnected for brute force; further requests are dropped.
    pub(super) fn queue_login(&mut self, peer: PeerId, args: Vec<EventArg>) {
        let waiting = self.pending_logins.iter().filter(|(p, _)| *p == peer).count();
        if waiting <= MAX_LOGIN_ATTEMPTS as usize {
            self.pending_logins.push_back((peer, args));
        }
    }

    /// Handles up to `max_logins_per_tick` waiting requests, oldest first, so a
    /// burst of arrivals cannot stall one tick.
    pub(super) fn process_logins(&mut self, now: Instant) {
        for _ in 0..self.max_logins_per_tick {
            let Some((peer, args)) = self.pending_logins.pop_front() else { return };
            // Gone, or logged in by an earlier request.
            if self.world.uid(peer).is_some() && self.world.account(peer).is_none() {
                self.on_login(peer, &args, now);
            }
        }
        // Replies and join events queued by scripts leave this tick.
        self.route_outgoing(now);
    }
    pub(super) fn on_login(&mut self, peer: PeerId, args: &[EventArg], now: Instant) {
        if self.world.note_login_attempt(peer) > MAX_LOGIN_ATTEMPTS {
            log::warn!("! {peer}: too many login attempts, disconnecting");
            let _ = self.endpoint.disconnect(peer, now);
            self.world.leave(peer);
            return;
        }
        let (name, token) = match args {
            [EventArg::Str(n)] | [EventArg::Str(n), EventArg::Nil] => (n.as_str(), None),
            [EventArg::Str(n), EventArg::Str(t)] => (n.as_str(), Some(t.as_str())),
            _ => return self.reply(peer, LOGIN_FAILED_EVENT, vec![str_arg("expected (name [, token])")], now),
        };
        let login = match accounts::login(self.scripts.database(), name, token) {
            Ok(l) => l,
            Err(e) => return self.reply(peer, LOGIN_FAILED_EVENT, vec![str_arg(&e.to_string())], now),
        };
        if self.world.account_online(login.account_id) {
            return self.reply(peer, LOGIN_FAILED_EVENT, vec![str_arg("account already connected")], now);
        }
        let Some(uid) = self.world.uid(peer) else { return };
        self.world.set_account(peer, login.account_id);
        log::info!("+ uid {uid} logged in as {} (account {})", login.name, login.account_id);

        let token_arg = login.new_token.as_deref().map_or(EventArg::Nil, str_arg);
        let ok = vec![
            EventArg::Int(i64::from(uid)),
            EventArg::Int(login.account_id),
            str_arg(&login.name),
            token_arg,
        ];
        self.reply(peer, LOGIN_OK_EVENT, ok, now);
        self.send_client_scripts(peer, now);
        self.send_snapshot(peer, now);

        let joined = [EventArg::Int(i64::from(uid)), EventArg::Int(login.account_id), str_arg(&login.name)];
        let r = self.scripts.trigger_server_event(PLAYER_JOINED_EVENT, &joined);
        log_script_errors(&r.errors);
    }

    fn send_client_scripts(&mut self, peer: PeerId, now: Instant) {
        for (resource, code) in self.client_scripts.clone() {
            let args = vec![str_arg(&resource), str_arg(&code)];
            self.reply(peer, super::CLIENT_SCRIPT_EVENT, args, now);
        }
    }

    /// Sends a newly logged-in player everyone else's current state (reliable,
    /// batched), so idle players are visible before they next move.
    fn send_snapshot(&mut self, peer: PeerId, now: Instant) {
        let players = self.world.snapshot(peer);
        let vehicles = self.vehicles.snapshot(peer);
        self.visible.insert(peer, Visible::knowing(players.iter().map(|s| s.uid)));
        self.send_states(peer, &players, &vehicles, Delivery::Reliable, now);
    }

    fn reply(&mut self, peer: PeerId, name: &str, args: Vec<EventArg>, now: Instant) {
        let ev = NetEvent { source: -1, name: name.into(), args };
        self.send(peer, &Message::NetEvent(ev), Delivery::Reliable, now);
    }
}

fn str_arg(s: &str) -> EventArg {
    EventArg::Str(s.to_string())
}
