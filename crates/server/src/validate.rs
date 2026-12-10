//! Server-authoritative checks on client state updates. Pure functions.

use relay_protocol::{PlayerState, RejectReason};

use crate::config::ServerConfig;

/// Measured movement may exceed the speed limit by this factor (network jitter).
const SPEED_TOLERANCE: f32 = 1.25;
/// Distance slack in metres added to every movement check.
const POSITION_SLACK_M: f32 = 0.5;
/// Heading slack in radians added to every turn check.
const TURN_SLACK_RAD: f32 = 0.1;

/// Limits applied by [`validate`], taken from the config.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Maximum speed, m/s.
    pub max_speed: f32,
    /// Maximum heading change, rad/s.
    pub max_turn_rate: f32,
    /// Allowed horizontal radius around `spawn`, metres.
    pub world_radius: f32,
    /// World centre.
    pub spawn: [f32; 3],
    /// Smallest time step used for rate checks (one tick), seconds.
    pub min_dt: f32,
}

impl Limits {
    /// Builds limits from the server config.
    pub fn from_config(cfg: &ServerConfig) -> Self {
        Self {
            max_speed: cfg.max_vehicle_speed,
            max_turn_rate: cfg.max_turn_rate,
            world_radius: cfg.world_radius,
            spawn: cfg.spawn,
            min_dt: 1.0 / cfg.tick_rate_hz as f32,
        }
    }
}

/// Checks `next` against the last accepted state `prev`, `dt_secs` seconds earlier.
///
/// Order: finiteness, reported speed, world bounds, then (with `prev`)
/// distance travelled and heading change per second. `dt_secs` is clamped up
/// to `limits.min_dt` so bursts of updates in one tick are not over-penalised.
pub fn validate(
    prev: Option<&PlayerState>,
    next: &PlayerState,
    dt_secs: f32,
    limits: &Limits,
) -> Result<(), RejectReason> {
    if !next.is_finite() {
        return Err(RejectReason::NonFinite);
    }
    if next.speed.abs() > limits.max_speed {
        return Err(RejectReason::TooFast);
    }
    if horizontal_distance(next.pos, limits.spawn) > limits.world_radius {
        return Err(RejectReason::OutOfBounds);
    }
    let Some(prev) = prev else { return Ok(()) };
    let dt = dt_secs.max(limits.min_dt);

    let moved = distance(prev.pos, next.pos);
    if moved > limits.max_speed * SPEED_TOLERANCE * dt + POSITION_SLACK_M {
        return Err(RejectReason::TooFast);
    }
    if angle_delta(prev.heading, next.heading).abs() > limits.max_turn_rate * dt + TURN_SLACK_RAD {
        return Err(RejectReason::ImpossibleTurn);
    }
    Ok(())
}

/// Shortest signed difference `b - a`, wrapped to `[-π, π]`.
pub fn angle_delta(a: f32, b: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (b - a + PI).rem_euclid(TAU) - PI
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn horizontal_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits::from_config(&ServerConfig::default())
    }

    fn at(x: f32, heading: f32) -> PlayerState {
        PlayerState {
            uid: 1,
            pos: [x, 0.0, 16.0],
            heading,
            speed: 5.0,
            is_seated: false,
            vehicle_uid: None,
        }
    }

    #[test]
    fn plausible_move_accepted() {
        assert_eq!(validate(Some(&at(0.0, 0.0)), &at(1.0, 0.1), 0.1, &limits()), Ok(()));
        assert_eq!(validate(None, &at(5.0, 0.0), 0.0, &limits()), Ok(()));
    }

    #[test]
    fn non_finite_rejected() {
        let mut s = at(0.0, 0.0);
        s.pos[2] = f32::NAN;
        assert_eq!(validate(None, &s, 0.1, &limits()), Err(RejectReason::NonFinite));
    }

    #[test]
    fn reported_or_measured_speed_rejected() {
        let mut s = at(0.0, 0.0);
        s.speed = 100.0;
        assert_eq!(validate(None, &s, 0.1, &limits()), Err(RejectReason::TooFast));
        // 50 m in 0.1 s = 500 m/s even though reported speed is fine.
        assert_eq!(
            validate(Some(&at(0.0, 0.0)), &at(50.0, 0.0), 0.1, &limits()),
            Err(RejectReason::TooFast)
        );
    }

    #[test]
    fn teleport_within_one_tick_burst_still_caught() {
        // dt of 0 is clamped to one tick; 10 m in 1/30 s is far too fast.
        assert_eq!(
            validate(Some(&at(0.0, 0.0)), &at(10.0, 0.0), 0.0, &limits()),
            Err(RejectReason::TooFast)
        );
    }

    #[test]
    fn impossible_turn_rejected_and_wraparound_allowed() {
        assert_eq!(
            validate(Some(&at(0.0, 0.0)), &at(0.0, 3.0), 0.1, &limits()),
            Err(RejectReason::ImpossibleTurn)
        );
        // 3.1 → -3.1 is a 0.08 rad turn across ±π, not 6.2 rad.
        assert_eq!(validate(Some(&at(0.0, 3.1)), &at(0.0, -3.1), 0.1, &limits()), Ok(()));
    }

    #[test]
    fn out_of_bounds_rejected() {
        assert_eq!(validate(None, &at(250.0, 0.0), 0.1, &limits()), Err(RejectReason::OutOfBounds));
    }

    #[test]
    fn angle_delta_wraps() {
        assert!((angle_delta(3.1, -3.1) - 0.0832).abs() < 1e-3);
        assert!((angle_delta(0.0, 1.0) - 1.0).abs() < 1e-6);
    }
}
