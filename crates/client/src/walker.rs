//! Plausible movement: walk a circle around the spawn at constant speed.

use relay_protocol::PlayerState;

/// Walks a circle of `radius` metres around `center` at `speed` m/s.
/// Heading follows the tangent, so turn rate is `speed / radius` rad/s.
#[derive(Debug, Clone)]
pub struct Walker {
    center: [f32; 3],
    radius: f32,
    speed: f32,
    angle: f32,
}

impl Walker {
    /// New walker starting at `phase` radians on the circle.
    pub fn new(center: [f32; 3], radius: f32, speed: f32, phase: f32) -> Self {
        Self {
            center,
            radius,
            speed,
            angle: phase,
        }
    }

    /// Advances by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        self.angle = (self.angle + self.speed / self.radius * dt) % std::f32::consts::TAU;
    }

    /// Moves back to a server-corrected position (after `PositionRejected`).
    pub fn snap_to(&mut self, pos: [f32; 3]) {
        let (dx, dy) = (pos[0] - self.center[0], pos[1] - self.center[1]);
        self.angle = dy.atan2(dx);
    }

    /// Current state to send (uid is ignored by the server).
    pub fn state(&self) -> PlayerState {
        let (s, c) = self.angle.sin_cos();
        PlayerState {
            uid: 0,
            pos: [
                self.center[0] + self.radius * c,
                self.center[1] + self.radius * s,
                self.center[2],
            ],
            heading: self.angle + std::f32::consts::FRAC_PI_2,
            speed: self.speed,
            is_seated: false,
            vehicle_uid: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_on_circle_at_constant_speed() {
        let mut w = Walker::new([0.0, 0.0, 16.0], 20.0, 3.0, 0.0);
        let a = w.state();
        w.step(1.0);
        let b = w.state();
        let moved = ((a.pos[0] - b.pos[0]).powi(2) + (a.pos[1] - b.pos[1]).powi(2)).sqrt();
        assert!((moved - 3.0).abs() < 0.05, "{moved}");
        assert!(((b.pos[0].powi(2) + b.pos[1].powi(2)).sqrt() - 20.0).abs() < 1e-3);
    }
}
