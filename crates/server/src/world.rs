//! Player registry: server-assigned ids and last accepted state.

use std::collections::HashMap;
use std::time::Instant;

use relay_protocol::{PlayerState, RejectReason};
use relay_transport::PeerId;

use crate::validate::{Limits, validate};

/// One connected player.
#[derive(Debug, Clone)]
struct Slot {
    uid: u32,
    state: Option<PlayerState>,
    accepted_at: Instant,
    dirty: bool,
    account: Option<i64>,
    login_attempts: u32,
}

/// A refused update and the state the client must snap back to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rejection {
    /// Why.
    pub reason: RejectReason,
    /// Last accepted state, or the spawn state if none yet.
    pub corrected: PlayerState,
}

/// Authoritative player states. Only validated updates are ever stored.
#[derive(Debug)]
pub struct World {
    players: HashMap<PeerId, Slot>,
    next_uid: u32,
    limits: Limits,
}

impl World {
    /// Empty world using `limits` for every update.
    pub fn new(limits: Limits) -> Self {
        Self {
            players: HashMap::new(),
            next_uid: 1,
            limits,
        }
    }

    /// Registers `peer` and returns its new uid (never reused while running).
    pub fn join(&mut self, peer: PeerId, now: Instant) -> u32 {
        let uid = self.next_uid;
        self.next_uid = self.next_uid.wrapping_add(1).max(1);
        self.players.insert(
            peer,
            Slot {
                uid,
                state: None,
                accepted_at: now,
                dirty: false,
                account: None,
                login_attempts: 0,
            },
        );
        uid
    }

    /// Account `peer` is logged into, if any.
    pub fn account(&self, peer: PeerId) -> Option<i64> {
        self.players.get(&peer).and_then(|s| s.account)
    }

    /// Whether some connected player is logged into `account`.
    pub fn account_online(&self, account: i64) -> bool {
        self.players.values().any(|s| s.account == Some(account))
    }

    /// Marks `peer` as logged into `account`.
    pub fn set_account(&mut self, peer: PeerId, account: i64) {
        if let Some(s) = self.players.get_mut(&peer) {
            s.account = Some(account);
        }
    }

    /// Counts a login attempt for `peer` and returns the total so far.
    pub fn note_login_attempt(&mut self, peer: PeerId) -> u32 {
        self.players.get_mut(&peer).map_or(0, |s| {
            s.login_attempts += 1;
            s.login_attempts
        })
    }

    /// Last accepted state of every logged-in player except `exclude`
    /// (players that never sent a valid state are skipped).
    pub fn snapshot(&self, exclude: PeerId) -> Vec<PlayerState> {
        self.players
            .iter()
            .filter(|(p, s)| **p != exclude && s.account.is_some())
            .filter_map(|(_, s)| s.state)
            .collect()
    }

    /// Every logged-in player that has a state, with it.
    pub fn present(&self) -> impl Iterator<Item = (PeerId, PlayerState)> + '_ {
        self.players
            .iter()
            .filter(|(_, s)| s.account.is_some())
            .filter_map(|(p, s)| s.state.map(|state| (*p, state)))
    }

    /// `(uid, account_id)` of every logged-in player, by uid.
    pub fn logged_in(&self) -> Vec<(u32, i64)> {
        let mut all: Vec<_> =
            self.players.values().filter_map(|s| s.account.map(|a| (s.uid, a))).collect();
        all.sort_unstable();
        all
    }

    /// Last accepted state of `peer`.
    pub fn state(&self, peer: PeerId) -> Option<&PlayerState> {
        self.players.get(&peer).and_then(|s| s.state.as_ref())
    }

    /// Peers that completed login (the only ones that see the game).
    pub fn logged_in_peers(&self) -> impl Iterator<Item = PeerId> + '_ {
        self.players.iter().filter(|(_, s)| s.account.is_some()).map(|(p, _)| *p)
    }

    /// Removes `peer`. No-op if unknown.
    pub fn leave(&mut self, peer: PeerId) {
        self.players.remove(&peer);
    }

    /// Connected players.
    pub fn peers(&self) -> impl Iterator<Item = PeerId> + '_ {
        self.players.keys().copied()
    }

    /// Server-assigned uid of `peer`.
    pub fn uid(&self, peer: PeerId) -> Option<u32> {
        self.players.get(&peer).map(|s| s.uid)
    }

    /// Logged-in peer currently holding `uid`.
    pub fn peer_of(&self, uid: u32) -> Option<PeerId> {
        self.players
            .iter()
            .find(|(_, s)| s.uid == uid && s.account.is_some())
            .map(|(p, _)| *p)
    }

    /// Validates and stores a client update. The client's `uid` is ignored and
    /// replaced by the server-assigned one. Unknown peers are ignored (`Ok`).
    pub fn apply_state(
        &mut self,
        peer: PeerId,
        mut next: PlayerState,
        now: Instant,
    ) -> Result<(), Rejection> {
        let spawn = self.spawn_state(0);
        let Some(slot) = self.players.get_mut(&peer) else { return Ok(()) };
        next.uid = slot.uid;
        let dt = now.duration_since(slot.accepted_at).as_secs_f32();
        if let Err(reason) = validate(slot.state.as_ref(), &next, dt, &self.limits) {
            let corrected = slot.state.unwrap_or(PlayerState { uid: slot.uid, ..spawn });
            return Err(Rejection { reason, corrected });
        }
        slot.state = Some(next);
        slot.accepted_at = now;
        slot.dirty = true;
        Ok(())
    }

    /// States accepted since the last call, clearing their dirty flag.
    pub fn take_dirty(&mut self) -> Vec<(PeerId, PlayerState)> {
        self.players
            .iter_mut()
            .filter(|(_, s)| s.dirty)
            .filter_map(|(p, s)| {
                s.dirty = false;
                s.state.map(|st| (*p, st))
            })
            .collect()
    }

    fn spawn_state(&self, uid: u32) -> PlayerState {
        PlayerState {
            uid,
            pos: self.limits.spawn,
            heading: 0.0,
            speed: 0.0,
            is_seated: false,
            vehicle_uid: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerConfig;
    use std::time::Duration;

    fn world() -> World {
        World::new(Limits::from_config(&ServerConfig::default()))
    }

    fn peer(n: u16) -> PeerId {
        PeerId::from(([127, 0, 0, 1], n))
    }

    fn state(uid: u32, x: f32) -> PlayerState {
        PlayerState {
            uid,
            pos: [x, 0.0, 16.0],
            heading: 0.0,
            speed: 1.0,
            is_seated: false,
            vehicle_uid: None,
        }
    }

    #[test]
    fn uid_is_server_assigned_not_client_claimed() {
        let (mut w, t) = (world(), Instant::now());
        let uid = w.join(peer(1), t);
        w.apply_state(peer(1), state(999, 0.0), t).unwrap();
        assert_eq!(w.take_dirty(), vec![(peer(1), state(uid, 0.0))]);
        assert!(w.take_dirty().is_empty(), "dirty flag cleared");
    }

    #[test]
    fn rejection_returns_last_accepted() {
        let (mut w, t) = (world(), Instant::now());
        let uid = w.join(peer(1), t);
        w.apply_state(peer(1), state(uid, 1.0), t).unwrap();
        let r = w
            .apply_state(peer(1), state(uid, 150.0), t + Duration::from_millis(33))
            .unwrap_err();
        assert_eq!(r.reason, RejectReason::TooFast);
        assert_eq!(r.corrected.pos[0], 1.0);
    }

    #[test]
    fn first_rejection_snaps_to_spawn() {
        let (mut w, t) = (world(), Instant::now());
        let uid = w.join(peer(1), t);
        let r = w.apply_state(peer(1), state(uid, 500.0), t).unwrap_err();
        assert_eq!(r.reason, RejectReason::OutOfBounds);
        assert_eq!(r.corrected.pos, ServerConfig::default().spawn);
        assert_eq!(r.corrected.uid, uid);
    }

    #[test]
    fn unknown_and_departed_peers_ignored() {
        let (mut w, t) = (world(), Instant::now());
        assert!(w.apply_state(peer(9), state(0, 0.0), t).is_ok());
        w.join(peer(1), t);
        w.leave(peer(1));
        assert_eq!(w.peers().count(), 0);
        assert!(w.take_dirty().is_empty());
    }
}
