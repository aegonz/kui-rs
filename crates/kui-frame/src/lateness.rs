//! How late the frame loop takes each display-link tick: a fixed-size
//! summary per window.
//!
//! A tick's lateness is the loop's one clock sample for the iteration that
//! takes it minus the tick's vsync timestamp, V(k). It covers the link's
//! own delivery (a view link calls back right after V(k), a CVDisplayLink
//! half a period or more later), the wake of the window's loop and any
//! work the loop was still doing when the tick landed. The view link's
//! callback reads no clock, so the loop's sample is the first instant the
//! window knows after the tick, and taking it costs nothing new. A refresh
//! the link skipped while it ran counts as skipped, not as a sample.
//!
//! The summary is a coarse histogram: [`LATENESS_BUCKET_EDGES_US`] upper
//! edges plus one overflow bucket, the sample and skip counts and the
//! largest sample. Recording is a bucket search and three adds; nothing
//! allocates. A percentile reads as its bucket's upper edge (the largest
//! sample, in the overflow bucket), so p99 is exact to the bucket width:
//! 50 µs up to 0.3 ms, coarser above.

use std::time::Duration;

/// The histogram's bucket upper edges, in µs (inclusive). Samples above the
/// last edge, a 60 Hz period, land in the overflow bucket.
pub const LATENESS_BUCKET_EDGES_US: [u32; 23] = [
    50, 100, 150, 200, 250, 300, 400, 500, 600, 800, 1_000, 1_250, 1_500, 1_750, 2_000, 2_500,
    3_000, 4_000, 5_000, 6_500, 8_500, 12_500, 16_700,
];

/// Buckets: one per edge, then the overflow bucket.
pub const LATENESS_BUCKETS: usize = LATENESS_BUCKET_EDGES_US.len() + 1;

/// A window's display-link lateness: a histogram of how late its loop took
/// each tick, the refreshes the link skipped and the largest lateness seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkLateness {
    buckets: [u32; LATENESS_BUCKETS],
    samples: u64,
    skipped: u64,
    max_ns: u64,
}

impl LinkLateness {
    /// Count one tick taken `late` after its vsync.
    pub fn record(&mut self, late: Duration) {
        let ns = u64::try_from(late.as_nanos()).unwrap_or(u64::MAX);
        let bucket = Self::bucket_of(ns);
        self.buckets[bucket] = self.buckets[bucket].saturating_add(1);
        self.samples = self.samples.saturating_add(1);
        self.max_ns = self.max_ns.max(ns);
    }

    /// Count `refreshes` the running link skipped.
    pub const fn note_skipped(&mut self, refreshes: u64) {
        self.skipped = self.skipped.saturating_add(refreshes);
    }

    /// The bucket a lateness of `ns` falls in.
    pub fn bucket_of(ns: u64) -> usize {
        LATENESS_BUCKET_EDGES_US
            .iter()
            .position(|&edge| ns <= u64::from(edge) * 1_000)
            .unwrap_or(LATENESS_BUCKETS - 1)
    }

    /// A summary from its parts (a reader that keeps the buckets itself).
    pub const fn from_parts(
        buckets: [u32; LATENESS_BUCKETS],
        samples: u64,
        skipped: u64,
        max_ns: u64,
    ) -> Self {
        Self {
            buckets,
            samples,
            skipped,
            max_ns,
        }
    }

    /// Ticks taken.
    pub const fn samples(&self) -> u64 {
        self.samples
    }

    /// Refreshes the running link skipped.
    pub const fn skipped(&self) -> u64 {
        self.skipped
    }

    /// The largest lateness, `None` before the first sample.
    pub const fn max(&self) -> Option<Duration> {
        if self.samples == 0 {
            None
        } else {
            Some(Duration::from_nanos(self.max_ns))
        }
    }

    /// Ticks per bucket, overflow last.
    pub const fn buckets(&self) -> &[u32; LATENESS_BUCKETS] {
        &self.buckets
    }

    /// The `per_mille`-th per-mille lateness (990 for p99), nearest rank,
    /// as its bucket's upper edge, or the largest sample when that is
    /// lower or the rank falls in the overflow bucket. `None` before the
    /// first sample.
    pub fn percentile(&self, per_mille: u32) -> Option<Duration> {
        let total: u64 = self.buckets.iter().map(|&n| u64::from(n)).sum();
        if total == 0 {
            return None;
        }
        let rank = (total * u64::from(per_mille.min(1_000)))
            .div_ceil(1_000)
            .max(1);
        let mut seen = 0;
        for (bucket, &count) in self.buckets.iter().enumerate() {
            seen += u64::from(count);
            if seen >= rank {
                let max = Duration::from_nanos(self.max_ns);
                return Some(match LATENESS_BUCKET_EDGES_US.get(bucket) {
                    Some(&edge) => Duration::from_micros(u64::from(edge)).min(max),
                    None => max,
                });
            }
        }
        None
    }

    /// The ticks and skips since `earlier`, a summary this one grew from.
    /// Its largest lateness is an upper bound: the upper edge of the
    /// highest bucket that gained a tick, or the whole run's largest when
    /// that is the overflow bucket or lower.
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Self {
        let mut buckets = [0; LATENESS_BUCKETS];
        for (delta, (now, then)) in buckets
            .iter_mut()
            .zip(self.buckets.iter().zip(earlier.buckets.iter()))
        {
            *delta = now.saturating_sub(*then);
        }
        let max_ns = buckets
            .iter()
            .rposition(|&count| count > 0)
            .map_or(0, |bucket| match LATENESS_BUCKET_EDGES_US.get(bucket) {
                Some(&edge) => (u64::from(edge) * 1_000).min(self.max_ns),
                None => self.max_ns,
            });
        Self {
            buckets,
            samples: self.samples.saturating_sub(earlier.samples),
            skipped: self.skipped.saturating_sub(earlier.skipped),
            max_ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    #[test]
    fn an_empty_summary_has_no_percentile_or_max() {
        let lateness = LinkLateness::default();
        assert_eq!(lateness.percentile(990), None);
        assert_eq!(lateness.max(), None);
    }

    #[test]
    fn samples_land_in_their_buckets_and_the_overflow_holds_a_stall() {
        let mut lateness = LinkLateness::default();
        for late in [us(0), us(50), us(51), us(16_700), us(16_701), us(250_000)] {
            lateness.record(late);
        }
        let buckets = lateness.buckets();
        assert_eq!(buckets[0], 2, "0 and 50 µs: the first edge is inclusive");
        assert_eq!(buckets[1], 1);
        assert_eq!(buckets[LATENESS_BUCKETS - 2], 1);
        assert_eq!(buckets[LATENESS_BUCKETS - 1], 2);
        assert_eq!(lateness.samples(), 6);
        assert_eq!(lateness.max(), Some(us(250_000)));
        assert_eq!(lateness.percentile(1_000), Some(us(250_000)));
    }

    #[test]
    fn a_percentile_reads_its_buckets_upper_edge_capped_by_the_max() {
        let mut lateness = LinkLateness::default();
        for _ in 0..99 {
            lateness.record(us(120));
        }
        lateness.record(us(900));
        assert_eq!(lateness.percentile(500), Some(us(150)));
        assert_eq!(lateness.percentile(990), Some(us(150)));
        assert_eq!(
            lateness.percentile(1_000),
            Some(us(900)),
            "capped by the max"
        );
    }

    #[test]
    fn since_gives_the_interval_and_bounds_its_max() {
        let mut lateness = LinkLateness::default();
        lateness.record(us(3_000));
        lateness.note_skipped(2);
        let start = lateness;
        lateness.record(us(80));
        lateness.record(us(90));
        lateness.note_skipped(1);
        let interval = lateness.since(&start);
        assert_eq!(interval.samples(), 2);
        assert_eq!(interval.skipped(), 1);
        assert_eq!(interval.max(), Some(us(100)), "the 100 µs bucket's edge");
        assert_eq!(interval.percentile(990), Some(us(100)));
    }
}
