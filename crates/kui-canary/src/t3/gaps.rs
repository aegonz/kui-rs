//! T3 present log, occlusion fail-fast and HOST-15 park detection.

use std::time::{Duration, Instant};

use kui::metrics::WindowTimings;
use kui_frame::timings::{FrameOutcome, FrameTimings};

/// Presented stamps of one window, read incrementally from its FrameTimings ring.
pub struct PresentLog {
    cursor: u64,
    presented_ns: Vec<u64>,
    occluded_since: Option<Instant>,
    scratch: Vec<FrameTimings>,
}

impl PresentLog {
    /// A log with nothing read (tests and the start of a run).
    pub const fn empty() -> Self {
        Self {
            cursor: 0,
            presented_ns: Vec::new(),
            occluded_since: None,
            scratch: Vec::new(),
        }
    }

    /// Start reading `timings` at its current end.
    pub fn start(timings: &WindowTimings) -> Self {
        Self {
            cursor: timings.ring().total_committed(),
            ..Self::empty()
        }
    }

    /// Read newly committed records.
    pub fn poll(&mut self, timings: &WindowTimings) {
        self.scratch.clear();
        let read = timings.ring().read_since(self.cursor, 0, &mut self.scratch);
        self.cursor = read.next_cursor;
        let records = std::mem::take(&mut self.scratch);
        for record in &records {
            self.observe(record.outcome, record.presented_ns);
        }
        self.scratch = records;
    }

    /// Account one record.
    pub fn observe(&mut self, outcome: FrameOutcome, presented_ns: u64) {
        match outcome {
            FrameOutcome::Submitted => {
                self.occluded_since = None;
                if presented_ns != 0 {
                    self.presented_ns.push(presented_ns);
                }
            }
            FrameOutcome::SkippedOccluded => {
                self.occluded_since.get_or_insert_with(Instant::now);
            }
            FrameOutcome::SkippedEmptyDamage => {
                // V1-D14: the frame's acquire succeeded (the window is
                // visible) and nothing changed, so nothing was presented.
                // It ends an occlusion run and adds no present stamp.
                self.occluded_since = None;
            }
            FrameOutcome::Pending | FrameOutcome::SkippedTransient | FrameOutcome::Overwritten => {}
        }
    }

    /// Only occluded frames for at least `limit` (MOD-14: 5 s fail-fast).
    pub fn occluded_for(&self, limit: Duration) -> bool {
        self.occluded_since
            .is_some_and(|since| since.elapsed() >= limit)
    }

    /// Presented stamps in commit order.
    pub fn presented_ns(&self) -> &[u64] {
        &self.presented_ns
    }
}

/// HOST-15 parks: present gaps of at least `threshold_ns` spanning `min_publishes` feed publishes.
pub fn count_parks(
    presented_ns: &[u64],
    publishes_ns: &[u64],
    threshold_ns: u64,
    min_publishes: usize,
) -> u64 {
    let mut presented = presented_ns.to_vec();
    presented.sort_unstable();
    let mut publishes = publishes_ns.to_vec();
    publishes.sort_unstable();
    presented
        .windows(2)
        .filter(|pair| {
            let (start, end) = (pair[0], pair[1]);
            if end - start < threshold_ns {
                return false;
            }
            let first = publishes.partition_point(|stamp| *stamp <= start);
            let last = publishes.partition_point(|stamp| *stamp < end);
            last.saturating_sub(first) >= min_publishes
        })
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn a_long_gap_with_publishes_inside_is_a_park() {
        let presented = [0, 33 * MS, 66 * MS, 400 * MS, 433 * MS];
        let publishes: Vec<u64> = (0..=13).map(|index| index * 33 * MS).collect();
        assert_eq!(count_parks(&presented, &publishes, 250 * MS, 5), 1);
    }

    #[test]
    fn a_long_gap_without_publishes_is_idle_not_a_park() {
        let presented = [0, 900 * MS];
        assert_eq!(count_parks(&presented, &[], 250 * MS, 5), 0);
    }

    #[test]
    fn the_log_keeps_presented_stamps_and_tracks_occlusion() {
        let mut log = PresentLog::empty();
        log.observe(FrameOutcome::Submitted, 42);
        log.observe(FrameOutcome::Overwritten, 0);
        assert_eq!(log.presented_ns(), &[42]);
        assert!(!log.occluded_for(Duration::ZERO));
        log.observe(FrameOutcome::SkippedOccluded, 0);
        assert!(log.occluded_for(Duration::ZERO));
        log.observe(FrameOutcome::Submitted, 50);
        assert!(!log.occluded_for(Duration::ZERO));
    }

    #[test]
    fn an_empty_damage_skip_ends_occlusion_without_a_present() {
        let mut log = PresentLog::empty();
        log.observe(FrameOutcome::SkippedOccluded, 0);
        assert!(log.occluded_for(Duration::ZERO));
        log.observe(FrameOutcome::SkippedEmptyDamage, 0);
        assert!(!log.occluded_for(Duration::ZERO));
        assert!(log.presented_ns().is_empty());
    }
}
