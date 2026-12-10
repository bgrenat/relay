//! Area of interest: each player only receives entities near them, and the
//! further or more crowded out an entity is, the less often.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{BuildHasherDefault, Hasher};

use crate::config::ServerConfig;

/// True if `a` and `b` are within `radius` horizontally. A radius of zero or
/// less means unlimited.
pub fn in_range(a: [f32; 3], b: [f32; 3], radius: f32) -> bool {
    radius <= 0.0 || (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) <= radius * radius
}

/// What one recipient must be told this tick.
#[derive(Debug, PartialEq)]
pub struct Update<K, T> {
    /// Entities that changed in range, or just came into range.
    pub send: Vec<T>,
    /// Entities that were visible and no longer are.
    pub left: Vec<K>,
}

/// How often an entity is refreshed, from its distance and its rank among the
/// recipient's neighbours (0 = closest).
#[derive(Debug, Clone, Copy)]
pub struct Rates {
    near_radius: f32,
    near_max: usize,
    mid_radius: f32,
    mid_max: usize,
    mid_period: u64,
    far_period: u64,
}

impl Rates {
    /// Builds the tiers from the config. Near entities are sent every tick.
    pub fn from_config(cfg: &ServerConfig) -> Self {
        let period = |hz: u32| u64::from((cfg.tick_rate_hz / hz.max(1)).max(1));
        Self {
            near_radius: cfg.near_radius,
            near_max: cfg.near_max_players,
            mid_radius: cfg.mid_radius,
            mid_max: cfg.mid_max_players,
            mid_period: period(cfg.mid_rate_hz),
            far_period: period(cfg.far_rate_hz),
        }
    }

    /// Orders `(distance², entity)` pairs enough for [`Rates::period`]: the
    /// near tier's candidates first, then the middle tier's, then the rest.
    pub fn rank<T>(&self, around: &mut [(f32, T)]) {
        let mid_end = self.near_max.saturating_add(self.mid_max);
        for (from, cut) in [(0, self.near_max), (self.near_max, mid_end)] {
            if from < cut && cut < around.len() {
                around[from..].select_nth_unstable_by(cut - from, |a, b| a.0.total_cmp(&b.0));
            }
        }
    }

    /// Ticks between two refreshes of the entity of this `rank` at
    /// `distance_sq` metres².
    pub fn period(&self, rank: usize, distance_sq: f32) -> u64 {
        if rank < self.near_max && distance_sq <= self.near_radius * self.near_radius {
            1
        } else if rank < self.near_max.saturating_add(self.mid_max)
            && distance_sq <= self.mid_radius * self.mid_radius
        {
            self.mid_period
        } else {
            self.far_period
        }
    }
}

/// Hasher for server-assigned ids: they cannot be chosen by an attacker, and
/// this map is touched for every pair of players at every tick.
#[derive(Debug, Default, Clone, Copy)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(u32::from(b));
        }
    }

    fn write_u32(&mut self, n: u32) {
        // Fibonacci hashing: spreads consecutive ids over all bits.
        self.0 = (self.0 ^ u64::from(n)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

#[derive(Debug, Clone, Copy)]
struct Seen {
    /// Changed since last sent.
    unsent: bool,
    /// Update that last found the entity in range.
    epoch: u64,
}

/// What one recipient currently sees.
#[derive(Debug, Default)]
pub struct Visible {
    entities: HashMap<u32, Seen, BuildHasherDefault<IdHasher>>,
    epoch: u64,
}

impl Visible {
    /// Whether a rate-limited change is still waiting for its sending tick.
    pub fn has_pending(&self) -> bool {
        self.entities.values().any(|seen| seen.unsent)
    }

    /// A view already holding `ids`, all up to date.
    pub fn knowing(ids: impl IntoIterator<Item = u32>) -> Self {
        let seen = Seen { unsent: false, epoch: 0 };
        Self { entities: ids.into_iter().map(|id| (id, seen)).collect(), epoch: 0 }
    }

    /// Records one tick. `inside` lists every entity currently in range as
    /// `(id, state, changed_this_tick, due_this_tick)`, each id once.
    /// Newcomers are sent at once; others when they are due and have changed
    /// since last sent.
    pub fn update<T>(
        &mut self,
        inside: impl IntoIterator<Item = (u32, T, bool, bool)>,
    ) -> Update<u32, T> {
        self.epoch += 1;
        let epoch = self.epoch;
        let mut send = Vec::new();
        let mut present = 0;
        for (id, state, changed, due) in inside {
            present += 1;
            match self.entities.entry(id) {
                Entry::Vacant(slot) => {
                    send.push(state);
                    slot.insert(Seen { unsent: false, epoch });
                }
                Entry::Occupied(mut slot) => {
                    let seen = slot.get_mut();
                    seen.epoch = epoch;
                    seen.unsent |= changed;
                    if seen.unsent && due {
                        seen.unsent = false;
                        send.push(state);
                    }
                }
            }
        }
        let mut left = Vec::new();
        if self.entities.len() > present {
            self.entities.retain(|id, seen| {
                let stays = seen.epoch == epoch;
                if !stays {
                    left.push(*id);
                }
                stays
            });
        }
        Update { send, left }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_is_horizontal_and_zero_means_unlimited() {
        assert!(in_range([0.0; 3], [3.0, 4.0, 900.0], 5.0));
        assert!(!in_range([0.0; 3], [3.0, 4.1, 0.0], 5.0));
        assert!(in_range([0.0; 3], [1e6, 0.0, 0.0], 0.0));
    }

    #[test]
    fn newcomers_are_sent_even_if_idle_and_leavers_reported() {
        let mut seen = Visible::default();
        let first = seen.update([(1, "a", false, false)]);
        assert_eq!(first, Update { send: vec!["a"], left: vec![] });
        let idle = seen.update([(1, "a", false, true)]);
        assert!(idle.send.is_empty());
        let gone = seen.update::<&str>([]);
        assert_eq!(gone.left, vec![1]);
    }

    #[test]
    fn change_between_two_due_ticks_is_not_lost() {
        let mut seen = Visible::default();
        seen.update([(1, "a", true, true)]);
        assert!(seen.update([(1, "b", true, false)]).send.is_empty());
        // Stopped moving before its turn: still sent when due, once.
        assert_eq!(seen.update([(1, "b", false, true)]).send, vec!["b"]);
        assert!(seen.update([(1, "b", false, true)]).send.is_empty());
    }

    #[test]
    fn rank_puts_the_closest_in_each_tier() {
        let rates = Rates::from_config(&ServerConfig {
            near_max_players: 2,
            mid_max_players: 3,
            ..ServerConfig::default()
        });
        let mut around: Vec<(f32, ())> = [9, 4, 7, 0, 8, 2, 6, 1, 5, 3].map(|d| (d as f32, ())).to_vec();
        rates.rank(&mut around);
        let tier = |r: std::ops::Range<usize>| {
            let mut d: Vec<f32> = around[r].iter().map(|a| a.0).collect();
            d.sort_by(f32::total_cmp);
            d
        };
        assert_eq!(tier(0..2), [0.0, 1.0]);
        assert_eq!(tier(2..5), [2.0, 3.0, 4.0]);
    }

    #[test]
    fn period_grows_with_distance_and_crowding() {
        let rates = Rates::from_config(&ServerConfig {
            near_radius: 50.0,
            near_max_players: 2,
            mid_radius: 100.0,
            mid_max_players: 3,
            ..ServerConfig::default()
        });
        assert_eq!(rates.period(0, 10.0 * 10.0), 1);
        assert_eq!(rates.period(0, 60.0 * 60.0), 3, "10 Hz at 30 Hz ticks");
        assert_eq!(rates.period(0, 120.0 * 120.0), 10, "3 Hz");
        assert_eq!(rates.period(2, 1.0), 3, "near tier is full");
        assert_eq!(rates.period(5, 1.0), 10, "mid tier is full");
    }
}
