//! Where tick time goes. Accumulated by the server, reported with the stats.

use std::time::Duration;

/// Time spent per phase since the last report.
#[derive(Debug, Default, Clone, Copy)]
pub struct Profile {
    /// Ticks accumulated.
    pub ticks: u32,
    /// Reading the socket: receive, decrypt, acks, resends.
    pub receive: Duration,
    /// Handling messages and routing script events (without encode/send).
    pub handle: Duration,
    /// Choosing what each player must receive (area of interest, batching).
    pub select: Duration,
    /// Serialising messages.
    pub encode: Duration,
    /// Framing and encrypting outgoing datagrams.
    pub seal: Duration,
    /// Inside the operating system's `send_to`.
    pub socket: Duration,
    /// Datagrams handed to the socket.
    pub datagrams: u64,
}

impl Profile {
    /// One line of averages per tick, with each phase's share of the total.
    pub fn summary(&self) -> String {
        let phases = [
            ("receive", self.receive),
            ("handle", self.handle),
            ("select", self.select),
            ("encode", self.encode),
            ("seal", self.seal),
            ("socket", self.socket),
        ];
        let total: Duration = phases.iter().map(|(_, d)| *d).sum();
        let ticks = f64::from(self.ticks.max(1));
        let mut out = format!("profile: datagrams/tick={:.0}", self.datagrams as f64 / ticks);
        for (name, d) in phases {
            let share = 100.0 * d.as_secs_f64() / total.as_secs_f64().max(f64::EPSILON);
            out += &format!(" {name}={:.2}ms({share:.0}%)", d.as_secs_f64() * 1000.0 / ticks);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_averages_per_tick_and_gives_shares() {
        let p = Profile {
            ticks: 2,
            socket: Duration::from_millis(6),
            seal: Duration::from_millis(2),
            datagrams: 10,
            ..Profile::default()
        };
        let line = p.summary();
        assert!(line.contains("datagrams/tick=5"), "{line}");
        assert!(line.contains("socket=3.00ms(75%)"), "{line}");
        assert!(line.contains("seal=1.00ms(25%)"), "{line}");
    }
}
