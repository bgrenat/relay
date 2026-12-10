//! Periodic summary of tick cost and outgoing traffic.

use std::time::{Duration, Instant};

/// Collects tick durations and emits one summary per interval.
#[derive(Debug)]
pub struct Stats {
    interval: Duration,
    since: Instant,
    bytes_before: u64,
    samples: Vec<Duration>,
}

impl Stats {
    /// Reports every `interval`; zero disables reporting.
    pub fn new(interval: Duration, now: Instant) -> Self {
        Self { interval, since: now, bytes_before: 0, samples: Vec::new() }
    }

    /// Records one tick. `bytes_sent` is the running total of the socket.
    pub fn record(
        &mut self,
        tick: Duration,
        now: Instant,
        players: usize,
        bytes_sent: u64,
    ) -> Option<String> {
        if self.interval.is_zero() {
            return None;
        }
        self.samples.push(tick);
        let elapsed = now.duration_since(self.since);
        if elapsed < self.interval {
            return None;
        }
        self.samples.sort_unstable();
        let at = |p: usize| self.samples[(self.samples.len() - 1) * p / 100].as_secs_f64() * 1000.0;
        let per_player = (bytes_sent - self.bytes_before) as f64
            / elapsed.as_secs_f64()
            / players.max(1) as f64
            / 1000.0;
        let line = format!(
            "players={players} tick_p50={:.2}ms tick_p99={:.2}ms out_per_player={per_player:.1}kB/s",
            at(50),
            at(99)
        );
        self.samples.clear();
        self.since = now;
        self.bytes_before = bytes_sent;
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_once_per_interval() {
        let t = Instant::now();
        let mut s = Stats::new(Duration::from_secs(1), t);
        assert_eq!(s.record(Duration::from_millis(2), t, 2, 0), None);
        let line = s
            .record(Duration::from_millis(4), t + Duration::from_secs(1), 2, 20_000)
            .unwrap();
        assert!(line.contains("players=2") && line.contains("10.0kB/s"), "{line}");
    }

    #[test]
    fn zero_interval_disables() {
        let t = Instant::now();
        let mut s = Stats::new(Duration::ZERO, t);
        assert_eq!(s.record(Duration::ZERO, t + Duration::from_secs(9), 0, 0), None);
    }
}
