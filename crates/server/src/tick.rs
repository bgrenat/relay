//! Fixed-rate tick scheduling and the over-budget watchdog. Pure, clock injected.

use std::time::{Duration, Instant};

/// Ticks of lag tolerated before the schedule is reset instead of bursting.
const MAX_LAG_TICKS: u32 = 5;

/// Fixed-step scheduler. Deadlines accumulate (`next += interval`) so the
/// average rate is exact; if the server falls more than [`MAX_LAG_TICKS`]
/// behind, the schedule restarts from `now` rather than running a burst.
#[derive(Debug, Clone)]
pub struct TickClock {
    interval: Duration,
    next: Instant,
}

impl TickClock {
    /// Clock ticking `hz` times per second, first tick due at `start`. `hz` must be > 0.
    pub fn new(hz: u32, start: Instant) -> Self {
        assert!(hz > 0, "tick rate must be positive");
        Self {
            interval: Duration::from_secs(1) / hz,
            next: start,
        }
    }

    /// Duration of one tick.
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Time left before the next tick is due (zero if already due).
    pub fn until_next(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
    }

    /// Marks the due tick as run. Returns how many ticks were skipped because
    /// the server fell too far behind (0 normally).
    pub fn advance(&mut self, now: Instant) -> u32 {
        self.next += self.interval;
        let lag = now.saturating_duration_since(self.next);
        if lag > self.interval * MAX_LAG_TICKS {
            let skipped = (lag.as_nanos() / self.interval.as_nanos()) as u32;
            self.next = now + self.interval;
            return skipped;
        }
        0
    }
}

/// Flags ticks whose work took longer than the budget.
#[derive(Debug, Clone, Copy)]
pub struct Watchdog {
    budget: Duration,
}

impl Watchdog {
    /// Watchdog warning above `budget_ms` milliseconds.
    pub fn new(budget_ms: u64) -> Self {
        Self {
            budget: Duration::from_millis(budget_ms),
        }
    }

    /// Warning text if tick `tick` took `elapsed`, `None` if within budget.
    pub fn check(&self, tick: u64, elapsed: Duration) -> Option<String> {
        (elapsed > self.budget).then(|| {
            format!(
                "WATCHDOG: tick {tick} took {:.1} ms (budget {} ms)",
                elapsed.as_secs_f64() * 1000.0,
                self.budget.as_millis()
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thirty_hz_interval_and_waits() {
        let t = Instant::now();
        let mut c = TickClock::new(30, t);
        assert_eq!(c.interval(), Duration::from_nanos(33_333_333));
        assert_eq!(c.until_next(t), Duration::ZERO);
        assert_eq!(c.advance(t), 0);
        assert_eq!(c.until_next(t), c.interval());
    }

    #[test]
    fn deadlines_accumulate_without_drift() {
        let t = Instant::now();
        let mut c = TickClock::new(30, t);
        let mut now = t;
        for _ in 0..30 {
            c.advance(now);
            now += c.until_next(now);
        }
        let drift = now.duration_since(t).abs_diff(Duration::from_secs(1));
        assert!(drift < Duration::from_micros(10), "{drift:?}");
    }

    #[test]
    fn long_stall_resets_instead_of_bursting() {
        let t = Instant::now();
        let mut c = TickClock::new(30, t);
        let late = t + Duration::from_secs(1);
        assert!(c.advance(late) >= 25);
        assert_eq!(c.until_next(late), c.interval());
    }

    #[test]
    fn small_lag_catches_up() {
        let t = Instant::now();
        let mut c = TickClock::new(30, t);
        assert_eq!(c.advance(t + c.interval() * 2), 0);
        assert_eq!(c.until_next(t + c.interval() * 2), Duration::ZERO);
    }

    #[test]
    fn watchdog_flags_overrun_only() {
        let w = Watchdog::new(50);
        assert!(w.check(1, Duration::from_millis(50)).is_none());
        let msg = w.check(7, Duration::from_millis(51)).unwrap();
        assert!(msg.contains("tick 7"));
    }
}
