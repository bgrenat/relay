//! Wrapping 16-bit sequence windows: duplicate detection and ack bitfields.

/// True if `a` is newer than `b` under 16-bit wraparound.
pub fn seq_newer(a: u16, b: u16) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000
}

/// Remembers which of the last `capacity` sequence numbers were received.
///
/// Ids older than `capacity` behind the newest are reported as already seen
/// (callers keep fewer than `capacity` messages in flight, so they are stale).
#[derive(Debug, Clone)]
pub struct SeqWindow {
    latest: Option<u16>,
    seen: Vec<bool>,
}

impl SeqWindow {
    /// Creates a window remembering `capacity` ids. `capacity` must be in `1..=32768`.
    pub fn new(capacity: usize) -> Self {
        assert!((1..=0x8000).contains(&capacity), "capacity out of range");
        Self {
            latest: None,
            seen: vec![false; capacity],
        }
    }

    /// Newest id recorded, if any.
    pub fn latest(&self) -> Option<u16> {
        self.latest
    }

    /// Records `id`. Returns `true` if it was new, `false` if duplicate or stale.
    pub fn record(&mut self, id: u16) -> bool {
        let Some(latest) = self.latest else {
            self.latest = Some(id);
            self.mark(id, true);
            return true;
        };
        if seq_newer(id, latest) {
            let gap = id.wrapping_sub(latest) as usize;
            if gap >= self.seen.len() {
                self.seen.iter_mut().for_each(|s| *s = false);
            } else {
                for step in 1..gap {
                    self.mark(latest.wrapping_add(step as u16), false);
                }
            }
            self.latest = Some(id);
            self.mark(id, true);
            return true;
        }
        if !self.contains_range(latest, id) || self.is_seen(id) {
            return false;
        }
        self.mark(id, true);
        true
    }

    /// Whether `id` is inside the window and was recorded.
    pub fn is_seen(&self, id: u16) -> bool {
        match self.latest {
            Some(latest) if self.contains_range(latest, id) => self.seen[self.slot(id)],
            _ => false,
        }
    }

    /// `(ack, ack_bits)` describing the newest id and the 32 before it.
    /// Returns `(0, 0)` before anything was received.
    pub fn ack_fields(&self) -> (u16, u32) {
        let Some(latest) = self.latest else {
            return (0, 0);
        };
        let mut bits = 0u32;
        for i in 0..32u16 {
            if self.is_seen(latest.wrapping_sub(i + 1)) {
                bits |= 1 << i;
            }
        }
        (latest, bits)
    }

    fn contains_range(&self, latest: u16, id: u16) -> bool {
        !seq_newer(id, latest) && (latest.wrapping_sub(id) as usize) < self.seen.len()
    }

    fn slot(&self, id: u16) -> usize {
        id as usize % self.seen.len()
    }

    fn mark(&mut self, id: u16, v: bool) {
        let s = self.slot(id);
        self.seen[s] = v;
    }
}

/// Sequence numbers acknowledged by an `(ack, ack_bits)` pair.
pub fn acked_seqs(ack: u16, ack_bits: u32) -> impl Iterator<Item = u16> {
    std::iter::once(ack).chain(
        (0..32u16)
            .filter(move |i| ack_bits & (1 << i) != 0)
            .map(move |i| ack.wrapping_sub(i + 1)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_handles_wraparound() {
        assert!(seq_newer(1, 0));
        assert!(seq_newer(0, 65_535));
        assert!(!seq_newer(65_535, 0));
        assert!(!seq_newer(5, 5));
    }

    #[test]
    fn detects_duplicates_and_out_of_order() {
        let mut w = SeqWindow::new(64);
        assert!(w.record(10));
        assert!(w.record(12));
        assert!(w.record(11)); // late but new
        assert!(!w.record(11)); // duplicate
        assert!(!w.record(12));
    }

    #[test]
    fn stale_ids_are_rejected() {
        let mut w = SeqWindow::new(8);
        w.record(100);
        assert!(!w.record(90));
        assert!(w.record(95));
    }

    #[test]
    fn window_survives_wraparound() {
        let mut w = SeqWindow::new(64);
        for id in (65_500..=65_535).chain(0..40) {
            assert!(w.record(id), "{id}");
        }
        assert!(!w.record(65_530));
        assert_eq!(w.latest(), Some(39));
    }

    #[test]
    fn large_gap_clears_history() {
        let mut w = SeqWindow::new(16);
        w.record(1);
        w.record(1000);
        assert!(!w.is_seen(1));
        assert!(w.record(999));
    }

    #[test]
    fn ack_fields_match_received() {
        let mut w = SeqWindow::new(64);
        for id in [5, 7, 8] {
            w.record(id);
        }
        let (ack, bits) = w.ack_fields();
        assert_eq!(ack, 8);
        let mut got: Vec<u16> = acked_seqs(ack, bits).collect();
        got.sort_unstable();
        assert_eq!(got, vec![5, 7, 8]);
    }
}
