//! Per-IP handshake rate limit, so one address cannot make the server spend
//! its tick on key exchanges.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(1);
/// Tracked addresses before the table is reset (bounds memory under spoofing).
const MAX_TRACKED: usize = 4096;

#[derive(Debug, Default)]
pub(crate) struct HandshakeLimiter {
    windows: HashMap<IpAddr, (Instant, u32)>,
}

impl HandshakeLimiter {
    /// Counts one request from `ip`; `false` once it exceeds `per_second`.
    pub fn allow(&mut self, ip: IpAddr, per_second: u32, now: Instant) -> bool {
        if self.windows.len() >= MAX_TRACKED && !self.windows.contains_key(&ip) {
            self.windows.clear();
        }
        let entry = self.windows.entry(ip).or_insert((now, 0));
        if now.duration_since(entry.0) >= WINDOW {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
        entry.1 <= per_second
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_per_address_and_recovers_next_second() {
        let (mut l, t) = (HandshakeLimiter::default(), Instant::now());
        let (a, b) = (IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2]));
        assert!(l.allow(a, 2, t));
        assert!(l.allow(a, 2, t));
        assert!(!l.allow(a, 2, t));
        assert!(l.allow(b, 2, t), "other addresses unaffected");
        assert!(l.allow(a, 2, t + WINDOW));
    }
}
