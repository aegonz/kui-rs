//! How late a window's frame loop wakes and takes its display-link ticks:
//! fixed-size summaries the loop keeps from its one clock sample per
//! iteration.
//!
//! [`LinkLateness`] holds six [`LatenessHistogram`]s and the link's skip
//! counts. The frame-start three are the ones a reader of the latch's
//! reserve reads; the other three are diagnostics:
//!
//! - `frame start`, keyed by what started the frame ([`FrameStart`]): an
//!   iteration whose wait blocked went on to produce a frame the
//!   scheduler had planned to start at an instant: L(k) (`latch`), the
//!   slot's tick (`tick`) or the slot's backup deadline when its tick did
//!   not come (`backup`). A sample is the clock sample minus that
//!   instant: the deadline for `latch` and `backup`, the tick's V(k) for
//!   `tick` (the link's delivery included, as in `tick` below). Retry
//!   deadlines, registration waits and frames an event started never
//!   enter it.
//! - `timed`: the loop parked with a deadline and woke for it. A sample is
//!   the iteration's clock sample minus the deadline.
//! - `tick`: the loop parked and woke for a tick. A sample is the clock
//!   sample minus the oldest untaken tick's refresh time V(k). The tick
//!   carries no callback time, so the sample includes the link's own
//!   delivery: [`LinkLateness::tick_arrival`] says which kind of link it
//!   is (a view link calls back just after V(k), a CVDisplayLink half a
//!   period or more later).
//! - `busy`: the loop was running when the tick landed, so it took the tick
//!   when its work ended. A sample is the clock sample minus the oldest
//!   untaken tick's V(k). It is a diagnostic: it measures the loop's work,
//!   not its wake.
//!
//! A tick or deadline that landed after the iteration's clock sample, while
//! the loop was working (an event batch, mostly), gives no sample, since
//! the sample precedes it: it counts in [`LinkLateness::landed_while_busy`],
//! the stalls `busy` cannot time. Read the two together. Between two taken ticks the link's
//! delivery count tells ticks the link delivered that a newer one
//! overwrote before the loop took it ([`LinkLateness::coalesced`]) from
//! refreshes the link never delivered ([`LinkLateness::undelivered`]):
//! only those are link skips.
//!
//! The tracker reads no clock and allocates nothing. Its owner calls
//! [`LinkLatenessTracker::on_tick`] for each tick it takes and
//! [`LinkLatenessTracker::on_deadline`] for each deadline it woke for; a
//! bucket is computed, not searched.

use std::time::{Duration, Instant};

use crate::vsync::{LinkTick, TickArrival};

/// Buckets per histogram: 25 µs steps to 0.5 ms (20), 50 µs steps to 1 ms
/// (10), 100 µs steps to 3 ms (20), 1 ms steps to 17 ms (14), then one
/// overflow bucket.
pub const LATENESS_BUCKETS: usize = 65;

/// The overflow bucket: above 17 ms.
const OVERFLOW: usize = LATENESS_BUCKETS - 1;

const US: u64 = 1_000;
const MS: u64 = 1_000_000;

/// The bucket a lateness of `ns` falls in. Each bucket's upper edge is
/// inclusive, so 25 µs lands in bucket 0 and 25.001 µs in bucket 1.
#[must_use]
pub const fn lateness_bucket(ns: u64) -> usize {
    // Each arm's quotient is below its bucket count, so the casts are
    // exact.
    if ns <= 500 * US {
        (ns.saturating_sub(1) / (25 * US)) as usize
    } else if ns <= MS {
        20 + ((ns - 500 * US - 1) / (50 * US)) as usize
    } else if ns <= 3 * MS {
        30 + ((ns - MS - 1) / (100 * US)) as usize
    } else if ns <= 17 * MS {
        50 + ((ns - 3 * MS - 1) / MS) as usize
    } else {
        OVERFLOW
    }
}

/// Bucket `bucket`'s inclusive upper edge, `None` for the overflow bucket
/// (and past it).
#[must_use]
pub const fn lateness_bucket_edge(bucket: usize) -> Option<Duration> {
    let b = bucket as u64;
    let ns = if bucket < 20 {
        (b + 1) * 25 * US
    } else if bucket < 30 {
        500 * US + (b - 19) * 50 * US
    } else if bucket < 50 {
        MS + (b - 29) * 100 * US
    } else if bucket < OVERFLOW {
        3 * MS + (b - 49) * MS
    } else {
        return None;
    };
    Some(Duration::from_nanos(ns))
}

/// One histogram of lateness samples: the count per bucket, the sample
/// count and the largest sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatenessHistogram {
    buckets: [u32; LATENESS_BUCKETS],
    samples: u64,
    max_ns: u64,
}

impl Default for LatenessHistogram {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl LatenessHistogram {
    /// No samples.
    pub const EMPTY: Self = Self {
        buckets: [0; LATENESS_BUCKETS],
        samples: 0,
        max_ns: 0,
    };

    /// Count one sample `late`; returns its bucket.
    pub fn record(&mut self, late: Duration) -> usize {
        let ns = u64::try_from(late.as_nanos()).unwrap_or(u64::MAX);
        let bucket = lateness_bucket(ns);
        self.buckets[bucket] = self.buckets[bucket].saturating_add(1);
        self.samples = self.samples.saturating_add(1);
        self.max_ns = self.max_ns.max(ns);
        bucket
    }

    /// A histogram from its parts (a reader that keeps them itself).
    #[must_use]
    pub const fn from_parts(buckets: [u32; LATENESS_BUCKETS], samples: u64, max_ns: u64) -> Self {
        Self {
            buckets,
            samples,
            max_ns,
        }
    }

    /// Samples counted.
    #[must_use]
    pub const fn samples(&self) -> u64 {
        self.samples
    }

    /// The largest sample, `None` before the first.
    #[must_use]
    pub const fn max(&self) -> Option<Duration> {
        if self.samples == 0 {
            None
        } else {
            Some(Duration::from_nanos(self.max_ns))
        }
    }

    /// The largest sample in ns, 0 before the first.
    #[must_use]
    pub const fn max_ns(&self) -> u64 {
        self.max_ns
    }

    /// Samples per bucket, overflow last.
    #[must_use]
    pub const fn buckets(&self) -> &[u32; LATENESS_BUCKETS] {
        &self.buckets
    }

    /// The `per_mille`-th per-mille sample (990 for p99), nearest rank, as
    /// its bucket's upper edge, or the largest sample when that is lower or
    /// the rank falls in the overflow bucket. `None` before the first
    /// sample.
    #[must_use]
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
                return Some(lateness_bucket_edge(bucket).map_or(max, |edge| edge.min(max)));
            }
        }
        None
    }

    /// The samples since `earlier`, a histogram this one grew from. Its
    /// largest sample is an upper bound: the upper edge of the highest
    /// bucket that gained a sample, or the whole run's largest when that
    /// is the overflow bucket or lower.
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
            .map_or(0, |bucket| match lateness_bucket_edge(bucket) {
                Some(edge) => u64::try_from(edge.as_nanos())
                    .unwrap_or(u64::MAX)
                    .min(self.max_ns),
                None => self.max_ns,
            });
        Self {
            buckets,
            samples: self.samples.saturating_sub(earlier.samples),
            max_ns,
        }
    }
}

/// Which of [`LinkLateness`]'s histograms a sample went to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatenessSummary {
    /// The loop parked with a deadline and woke for it.
    Timed,
    /// The loop parked and woke for a tick.
    Tick,
    /// The loop was running when the tick landed.
    Busy,
    /// A parked loop's wake started a planned frame ([`FrameStart`]).
    FrameStart(FrameStart),
}

/// How many histograms [`LinkLateness`] keeps.
pub const LATENESS_SUMMARIES: usize = 6;

impl LatenessSummary {
    /// Every summary, in index order.
    pub const ALL: [Self; LATENESS_SUMMARIES] = [
        Self::Timed,
        Self::Tick,
        Self::Busy,
        Self::FrameStart(FrameStart::Latch),
        Self::FrameStart(FrameStart::Tick),
        Self::FrameStart(FrameStart::Backup),
    ];

    /// This summary's index in [`Self::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Timed => 0,
            Self::Tick => 1,
            Self::Busy => 2,
            Self::FrameStart(FrameStart::Latch) => 3,
            Self::FrameStart(FrameStart::Tick) => 4,
            Self::FrameStart(FrameStart::Backup) => 5,
        }
    }
}

/// What started a frame the scheduler had planned to start at an instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameStart {
    /// The timed wake at L(k), the latch deadline.
    Latch,
    /// The slot's tick, for a frame due at the slot's start.
    Tick,
    /// The slot's backup deadline, its start plus the entry delay, when its
    /// tick had not come.
    Backup,
}

/// The one bucket a sample changed: a reader that mirrors the summary
/// copies that bucket and the scalars, not every bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatenessChange {
    /// The histogram the sample went to.
    pub summary: LatenessSummary,
    /// The bucket it went to.
    pub bucket: usize,
}

/// How the loop took a tick, from the reason bits it saw at its clock
/// sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickTaken {
    /// The loop parked, and the tick had landed at its clock sample.
    Parked,
    /// The loop was running, and the tick had landed at its clock sample.
    Busy,
    /// The tick landed after the clock sample, while the loop was working:
    /// no sample, counted in [`LinkLateness::landed_while_busy`].
    AfterSample,
}

/// A window's link lateness: the six histograms, the skip counts and the
/// link's tick arrival kind. See the module docs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkLateness {
    histograms: [LatenessHistogram; LATENESS_SUMMARIES],
    coalesced: u64,
    undelivered: u64,
    landed_while_busy: u64,
    tick_arrival: TickArrival,
}

impl LinkLateness {
    /// A summary from its parts (a reader that keeps them itself): the
    /// histograms in [`LatenessSummary::ALL`]'s order, then the counts in
    /// the order of the accessors.
    #[must_use]
    pub const fn from_parts(
        histograms: [LatenessHistogram; LATENESS_SUMMARIES],
        coalesced: u64,
        undelivered: u64,
        landed_while_busy: u64,
        tick_arrival: TickArrival,
    ) -> Self {
        Self {
            histograms,
            coalesced,
            undelivered,
            landed_while_busy,
            tick_arrival,
        }
    }

    /// Deadlines the parked loop woke for: clock sample minus deadline.
    #[must_use]
    pub const fn timed(&self) -> &LatenessHistogram {
        self.histogram(LatenessSummary::Timed)
    }

    /// Ticks the parked loop woke for: clock sample minus the oldest
    /// untaken tick's V(k), the link's delivery included.
    #[must_use]
    pub const fn tick(&self) -> &LatenessHistogram {
        self.histogram(LatenessSummary::Tick)
    }

    /// Ticks that landed while the loop ran: clock sample minus the oldest
    /// untaken tick's V(k).
    #[must_use]
    pub const fn busy(&self) -> &LatenessHistogram {
        self.histogram(LatenessSummary::Busy)
    }

    /// Frames a parked loop's wake started at their planned instant, keyed
    /// by what started them: clock sample minus that instant. The figure a
    /// reader of the latch's reserve reads.
    #[must_use]
    pub const fn frame_start(&self, start: FrameStart) -> &LatenessHistogram {
        self.histogram(LatenessSummary::FrameStart(start))
    }

    /// The histogram `summary` names.
    #[must_use]
    pub const fn histogram(&self, summary: LatenessSummary) -> &LatenessHistogram {
        &self.histograms[summary.index()]
    }

    /// Ticks the link delivered that a newer tick overwrote before the loop
    /// took them.
    #[must_use]
    pub const fn coalesced(&self) -> u64 {
        self.coalesced
    }

    /// Refreshes between two taken ticks that the link never delivered:
    /// the link's own skips.
    #[must_use]
    pub const fn undelivered(&self) -> u64 {
        self.undelivered
    }

    /// Ticks and deadlines that landed after an iteration's clock sample,
    /// while the loop was working: no sample. These are stalls the `busy`
    /// histogram cannot time (an event batch's, mostly); read them beside
    /// it.
    #[must_use]
    pub const fn landed_while_busy(&self) -> u64 {
        self.landed_while_busy
    }

    /// When the window's link calls back after V(k): what the `tick`
    /// histogram includes beside the loop's wake.
    #[must_use]
    pub const fn tick_arrival(&self) -> TickArrival {
        self.tick_arrival
    }

    /// The samples and counts since `earlier`, a summary this one grew
    /// from ([`LatenessHistogram::since`]).
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Self {
        Self {
            histograms: std::array::from_fn(|index| {
                self.histograms[index].since(&earlier.histograms[index])
            }),
            coalesced: self.coalesced.saturating_sub(earlier.coalesced),
            undelivered: self.undelivered.saturating_sub(earlier.undelivered),
            landed_while_busy: self
                .landed_while_busy
                .saturating_sub(earlier.landed_while_busy),
            tick_arrival: self.tick_arrival,
        }
    }
}

/// The tick the tracker took last.
#[derive(Clone, Copy, Debug)]
struct TakenTick {
    /// The link's delivery count with it.
    delivered: u64,
    /// Its V(k).
    timestamp: Instant,
}

/// Keeps a window's [`LinkLateness`] from the ticks and deadlines its loop
/// takes. See the module docs.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkLatenessTracker {
    summary: LinkLateness,
    last: Option<TakenTick>,
}

impl LinkLatenessTracker {
    /// The summary so far.
    #[must_use]
    pub const fn summary(&self) -> &LinkLateness {
        &self.summary
    }

    /// Record the link's tick arrival kind beside the summary.
    pub const fn set_tick_arrival(&mut self, arrival: TickArrival) {
        self.summary.tick_arrival = arrival;
    }

    /// The link (re)started: the gap to its next tick is not a skip.
    pub const fn restart(&mut self) {
        self.last = None;
    }

    /// The loop took `tick`, the newest of `delivered` ticks the link has
    /// delivered so far, at its clock sample `now`. The ticks delivered
    /// since the last take, all but the newest, were coalesced; refreshes
    /// in the gap beyond those were never delivered. The oldest untaken
    /// tick's V(k) is the newest's less a period per coalesced tick (exact
    /// on a link that skipped none of them).
    pub fn on_tick(
        &mut self,
        tick: &LinkTick,
        delivered: u64,
        taken: TickTaken,
        now: Instant,
    ) -> Option<LatenessChange> {
        let period = tick.period.max(Duration::from_nanos(1));
        let mut since_last = 1;
        if let Some(last) = self.last {
            // Two sources storing at once can store counts out of order;
            // a count that does not grow reads as one delivery.
            since_last = delivered
                .checked_sub(last.delivered)
                .filter(|&n| n > 0)
                .unwrap_or(1);
            self.summary.coalesced = self.summary.coalesced.saturating_add(since_last - 1);
            let gap = tick.timestamp.saturating_duration_since(last.timestamp);
            let refreshes = (gap + period / 2).as_nanos() / period.as_nanos();
            let refreshes = u64::try_from(refreshes).unwrap_or(u64::MAX);
            self.summary.undelivered = self
                .summary
                .undelivered
                .saturating_add(refreshes.saturating_sub(since_last));
        }
        self.last = Some(TakenTick {
            delivered,
            timestamp: tick.timestamp,
        });
        let summary = match taken {
            TickTaken::Parked => LatenessSummary::Tick,
            TickTaken::Busy => LatenessSummary::Busy,
            TickTaken::AfterSample => {
                self.summary.landed_while_busy = self.summary.landed_while_busy.saturating_add(1);
                return None;
            }
        };
        let coalesced = u32::try_from(since_last - 1).unwrap_or(u32::MAX);
        let oldest = tick
            .timestamp
            .checked_sub(period.saturating_mul(coalesced))
            .unwrap_or(tick.timestamp);
        Some(self.record(summary, now.saturating_duration_since(oldest)))
    }

    /// The parked loop woke for its deadline `at`, at its clock sample
    /// `now`. A deadline later than the sample landed while the loop was
    /// working: it is counted in [`LinkLateness::landed_while_busy`], not
    /// recorded as a timed wake of zero.
    pub fn on_deadline(&mut self, at: Instant, now: Instant) -> Option<LatenessChange> {
        if at > now {
            self.on_landed_while_busy();
            return None;
        }
        Some(self.record(LatenessSummary::Timed, now - at))
    }

    /// A deadline landed after the iteration's clock sample, while the
    /// loop was working.
    pub const fn on_landed_while_busy(&mut self) {
        self.summary.landed_while_busy = self.summary.landed_while_busy.saturating_add(1);
    }

    /// A parked loop's wake started a frame planned for `due` (`start`
    /// says what started it), at its clock sample `now`.
    pub fn on_frame_start(
        &mut self,
        start: FrameStart,
        due: Instant,
        now: Instant,
    ) -> LatenessChange {
        self.record(
            LatenessSummary::FrameStart(start),
            now.saturating_duration_since(due),
        )
    }

    fn record(&mut self, summary: LatenessSummary, late: Duration) -> LatenessChange {
        LatenessChange {
            summary,
            bucket: self.summary.histograms[summary.index()].record(late),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    const T: Duration = Duration::from_nanos(8_333_333);

    fn tick_at(timestamp: Instant) -> LinkTick {
        LinkTick {
            timestamp,
            target: timestamp + T,
            period: T,
            native_period: T,
        }
    }

    #[test]
    fn buckets_step_25_then_50_then_100_us_then_1_ms() {
        let ns = |n: u64| lateness_bucket(n);
        assert_eq!(ns(0), 0);
        assert_eq!(ns(25_000), 0, "edges are inclusive");
        assert_eq!(ns(25_001), 1);
        assert_eq!(ns(300_000), 11, "(275, 300] µs");
        assert_eq!(ns(500_000), 19);
        assert_eq!(ns(500_001), 20);
        assert_eq!(ns(1_000_000), 29);
        assert_eq!(ns(1_000_001), 30);
        assert_eq!(ns(3_000_000), 49);
        assert_eq!(ns(3_000_001), 50);
        assert_eq!(ns(17_000_000), 63);
        assert_eq!(ns(17_000_001), OVERFLOW);
        assert_eq!(ns(u64::MAX), OVERFLOW);
        // Every bucket's edge lands in that bucket and the next nanosecond
        // in the next one.
        for bucket in 0..OVERFLOW {
            let edge = lateness_bucket_edge(bucket).expect("a bounded bucket");
            let edge = u64::try_from(edge.as_nanos()).expect("small");
            assert_eq!(lateness_bucket(edge), bucket, "edge of {bucket}");
            assert_eq!(lateness_bucket(edge + 1), bucket + 1, "past {bucket}");
        }
        assert_eq!(lateness_bucket_edge(OVERFLOW), None);
    }

    #[test]
    fn a_percentile_reads_its_buckets_upper_edge_capped_by_the_max() {
        let mut histogram = LatenessHistogram::EMPTY;
        assert_eq!(histogram.percentile(990), None);
        assert_eq!(histogram.max(), None);
        for _ in 0..99 {
            histogram.record(us(120));
        }
        histogram.record(us(900));
        assert_eq!(histogram.percentile(500), Some(us(125)));
        assert_eq!(histogram.percentile(990), Some(us(125)));
        assert_eq!(histogram.percentile(1_000), Some(us(900)), "the max");
        histogram.record(Duration::from_millis(30));
        assert_eq!(
            histogram.percentile(1_000),
            Some(Duration::from_millis(30)),
            "an overflow reads as the max"
        );
    }

    #[test]
    fn since_gives_the_interval_and_bounds_its_max() {
        let mut histogram = LatenessHistogram::EMPTY;
        histogram.record(us(3_000));
        let start = histogram;
        histogram.record(us(80));
        histogram.record(us(90));
        let interval = histogram.since(&start);
        assert_eq!(interval.samples(), 2);
        assert_eq!(interval.max(), Some(us(100)), "the (75, 100] µs edge");
    }

    #[test]
    fn coalesced_and_undelivered_ticks_are_told_apart() {
        let v0 = Instant::now();
        let mut tracker = LinkLatenessTracker::default();
        let take = |tracker: &mut LinkLatenessTracker, k: u32, delivered, late| {
            let at = v0 + T * k;
            tracker.on_tick(&tick_at(at), delivered, TickTaken::Parked, at + late)
        };
        let first = take(&mut tracker, 0, 1, us(40));
        assert_eq!(
            first,
            Some(LatenessChange {
                summary: LatenessSummary::Tick,
                bucket: 1
            })
        );
        // Refresh 1 is never delivered.
        take(&mut tracker, 2, 2, us(40));
        assert_eq!(tracker.summary().undelivered(), 1);
        assert_eq!(tracker.summary().coalesced(), 0);
        // Refreshes 3 and 4 are delivered, and 4 overwrites 3 untaken.
        let busy = tracker.on_tick(&tick_at(v0 + T * 4), 4, TickTaken::Busy, v0 + T * 4);
        assert_eq!(tracker.summary().coalesced(), 1);
        assert_eq!(tracker.summary().undelivered(), 1);
        assert_eq!(busy.map(|c| c.summary), Some(LatenessSummary::Busy));
        assert_eq!(
            tracker.summary().busy().max(),
            Some(T),
            "measured from the oldest untaken tick, refresh 3"
        );
        // A restart forgets the gap.
        tracker.restart();
        take(&mut tracker, 40, 5, us(40));
        assert_eq!(tracker.summary().undelivered(), 1);
        // A tick that landed after the sample gives no sample.
        let none = tracker.on_tick(&tick_at(v0 + T * 41), 6, TickTaken::AfterSample, v0);
        assert_eq!(none, None);
        assert_eq!(tracker.summary().landed_while_busy(), 1);
        assert_eq!(tracker.summary().tick().samples(), 3);
    }

    #[test]
    fn a_frame_start_lands_in_its_keys_histogram_only() {
        let due = Instant::now();
        let mut tracker = LinkLatenessTracker::default();
        let change = tracker.on_frame_start(FrameStart::Tick, due, due + us(300));
        assert_eq!(
            change,
            LatenessChange {
                summary: LatenessSummary::FrameStart(FrameStart::Tick),
                bucket: 11
            }
        );
        let summary = tracker.summary();
        assert_eq!(summary.frame_start(FrameStart::Tick).samples(), 1);
        assert_eq!(summary.frame_start(FrameStart::Latch).samples(), 0);
        assert_eq!(summary.frame_start(FrameStart::Backup).samples(), 0);
        assert_eq!(summary.tick().samples(), 0);
        for (index, summary) in LatenessSummary::ALL.into_iter().enumerate() {
            assert_eq!(summary.index(), index);
        }
    }

    #[test]
    fn a_deadline_lands_in_the_timed_histogram() {
        let at = Instant::now();
        let mut tracker = LinkLatenessTracker::default();
        let change = tracker.on_deadline(at, at + us(300)).expect("a sample");
        assert_eq!(change.summary, LatenessSummary::Timed);
        assert_eq!(change.bucket, 11);
        assert_eq!(tracker.summary().timed().buckets()[11], 1);
        assert_eq!(tracker.summary().tick().samples(), 0);
        // A deadline later than the sample landed while the loop worked.
        assert_eq!(tracker.on_deadline(at + us(10), at), None);
        assert_eq!(tracker.summary().timed().samples(), 1);
        assert_eq!(tracker.summary().landed_while_busy(), 1);
    }
}
