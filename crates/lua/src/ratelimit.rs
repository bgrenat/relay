//! Token-bucket rate limit per (player, event name).

use std::collections::HashMap;
use std::time::Instant;

/// Allows `rate` events per second per key, with bursts up to `rate`.
#[derive(Debug)]
pub struct RateLimiter {
    rate: f64,
    buckets: HashMap<(u32, String), Bucket>,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl RateLimiter {
    /// Limiter allowing `per_second` events per key. `0` blocks everything.
    pub fn new(per_second: u32) -> Self {
        Self {
            rate: f64::from(per_second),
            buckets: HashMap::new(),
        }
    }

    /// Consumes one token for `(player, event)`. Returns `false` if over the limit.
    pub fn allow(&mut self, player: u32, event: &str, now: Instant) -> bool {
        let rate = self.rate;
        let b = self
            .buckets
            .entry((player, event.to_string()))
            .or_insert(Bucket { tokens: rate, updated: now });
        let refill = now.saturating_duration_since(b.updated).as_secs_f64() * rate;
        b.tokens = (b.tokens + refill).min(rate);
        b.updated = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Forgets a player's buckets (call on disconnect).
    pub fn forget(&mut self, player: u32) {
        self.buckets.retain(|(p, _), _| *p != player);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn burst_then_refill() {
        let mut r = RateLimiter::new(5);
        let t = Instant::now();
        assert_eq!((0..10).filter(|_| r.allow(1, "chat", t)).count(), 5);
        assert!(!r.allow(1, "chat", t));
        assert!(r.allow(1, "chat", t + Duration::from_millis(200)));
    }

    #[test]
    fn keys_are_independent() {
        let mut r = RateLimiter::new(1);
        let t = Instant::now();
        assert!(r.allow(1, "a", t));
        assert!(r.allow(1, "b", t));
        assert!(r.allow(2, "a", t));
        assert!(!r.allow(1, "a", t));
        r.forget(1);
        assert!(r.allow(1, "a", t));
    }
}
