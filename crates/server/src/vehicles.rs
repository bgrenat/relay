//! Vehicle registry. A vehicle is moved only by its driver, i.e. the player
//! whose accepted [`PlayerState::vehicle_uid`](relay_protocol::PlayerState)
//! names it and who claimed it first.

use std::collections::HashMap;
use std::time::Instant;

use relay_protocol::{PlayerState, VehicleState};
use relay_transport::PeerId;

use crate::validate::{Limits, validate};

/// Why a vehicle update was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleRefusal {
    /// Sender is not seated in this vehicle, or someone else drives it.
    NotDriver,
    /// Movement failed the same physics checks as players.
    Implausible,
    /// The server already holds `max_vehicles` vehicles.
    Budget,
}

#[derive(Debug)]
struct Entry {
    state: VehicleState,
    driver: Option<PeerId>,
    accepted_at: Instant,
    dirty: bool,
}

/// Authoritative vehicle states.
#[derive(Debug)]
pub struct Vehicles {
    entries: HashMap<u64, Entry>,
    limits: Limits,
    max: usize,
}

impl Vehicles {
    /// Empty registry holding at most `max` vehicles.
    pub fn new(limits: Limits, max: usize) -> Self {
        Self { entries: HashMap::new(), limits, max }
    }

    /// Validates and stores an update sent by `peer`, whose last accepted player
    /// state is `sender`.
    pub fn apply(
        &mut self,
        peer: PeerId,
        sender: Option<&PlayerState>,
        next: VehicleState,
        now: Instant,
    ) -> Result<(), VehicleRefusal> {
        if sender.and_then(|s| s.vehicle_uid) != Some(next.uid) {
            return Err(VehicleRefusal::NotDriver);
        }
        let previous = self.entries.get(&next.uid);
        if previous.is_some_and(|e| e.driver.is_some_and(|d| d != peer)) {
            return Err(VehicleRefusal::NotDriver);
        }
        if previous.is_none() && self.entries.len() >= self.max {
            return Err(VehicleRefusal::Budget);
        }
        let dt = previous.map_or(0.0, |e| now.duration_since(e.accepted_at).as_secs_f32());
        let prev = previous.map(|e| as_body(&e.state));
        validate(prev.as_ref(), &as_body(&next), dt, &self.limits)
            .map_err(|_| VehicleRefusal::Implausible)?;
        self.entries.insert(
            next.uid,
            Entry { state: next, driver: Some(peer), accepted_at: now, dirty: true },
        );
        Ok(())
    }

    /// Frees every vehicle driven by `peer` except `keep`. The vehicles stay
    /// where they are and can be claimed by someone else.
    pub fn release(&mut self, peer: PeerId, keep: Option<u64>) {
        for (uid, e) in &mut self.entries {
            if e.driver == Some(peer) && Some(*uid) != keep {
                e.driver = None;
            }
        }
    }

    /// Vehicles changed since the last call, with their driver.
    pub fn take_dirty(&mut self) -> Vec<(Option<PeerId>, VehicleState)> {
        self.entries
            .values_mut()
            .filter(|e| e.dirty)
            .map(|e| {
                e.dirty = false;
                (e.driver, e.state)
            })
            .collect()
    }

    /// Every vehicle except those driven by `exclude`.
    pub fn snapshot(&self, exclude: PeerId) -> Vec<VehicleState> {
        self.entries
            .values()
            .filter(|e| e.driver != Some(exclude))
            .map(|e| e.state)
            .collect()
    }
}

/// A vehicle seen as a moving body, so player physics checks apply to it.
fn as_body(v: &VehicleState) -> PlayerState {
    PlayerState {
        uid: 0,
        pos: v.pos,
        heading: v.heading,
        speed: v.speed,
        is_seated: false,
        vehicle_uid: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerConfig;
    use std::time::Duration;

    fn vehicles(max: usize) -> Vehicles {
        Vehicles::new(Limits::from_config(&ServerConfig::default()), max)
    }

    fn peer(n: u16) -> PeerId {
        PeerId::from(([127, 0, 0, 1], n))
    }

    fn seated(vehicle: u64) -> PlayerState {
        PlayerState { is_seated: true, vehicle_uid: Some(vehicle), ..as_body(&car(vehicle, 0.0)) }
    }

    fn car(uid: u64, x: f32) -> VehicleState {
        VehicleState { uid, pos: [x, 0.0, 16.0], heading: 0.0, speed: 5.0, model_id: 1 }
    }

    #[test]
    fn only_the_seated_driver_can_move_it() {
        let (mut v, t) = (vehicles(10), Instant::now());
        assert_eq!(v.apply(peer(1), None, car(7, 0.0), t), Err(VehicleRefusal::NotDriver));
        v.apply(peer(1), Some(&seated(7)), car(7, 0.0), t).unwrap();
        assert_eq!(
            v.apply(peer(2), Some(&seated(7)), car(7, 0.1), t),
            Err(VehicleRefusal::NotDriver)
        );
    }

    #[test]
    fn released_vehicle_can_be_taken_over() {
        let (mut v, t) = (vehicles(10), Instant::now());
        v.apply(peer(1), Some(&seated(7)), car(7, 0.0), t).unwrap();
        v.release(peer(1), None);
        v.apply(peer(2), Some(&seated(7)), car(7, 0.1), t).unwrap();
    }

    #[test]
    fn teleport_and_budget_are_refused() {
        let (mut v, t) = (vehicles(1), Instant::now());
        v.apply(peer(1), Some(&seated(7)), car(7, 0.0), t).unwrap();
        let later = t + Duration::from_millis(33);
        assert_eq!(
            v.apply(peer(1), Some(&seated(7)), car(7, 100.0), later),
            Err(VehicleRefusal::Implausible)
        );
        assert_eq!(
            v.apply(peer(2), Some(&seated(8)), car(8, 0.0), t),
            Err(VehicleRefusal::Budget)
        );
    }
}
