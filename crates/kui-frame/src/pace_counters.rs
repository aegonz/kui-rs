//! The pace wait's and the link thread's timing counts (`metrics` only).
//!
//! A pacing A/B reads how late the present call goes, how long the frame
//! thread spins for it, how long the link thread spins toward a due
//! instant and how late it fires a paced frame's start. These are those
//! counts, kept in process-wide relaxed atomics and read with
//! [`pace_counters`]; kui-host's `metrics` hub re-exports the read. Without
//! `metrics` this module does not exist, and neither the frame thread's
//! wait nor the link thread's pass counts anything: no field, no atomic, no
//! clock read.
//!
//! Where each is taken ([`PaceCounters`]; every duration in ns, each
//! sample from clock reads the code already makes):
//!
//! - `pace_late`: each return of kui-host's `PaceWait::until`, the frame
//!   thread's wait for its present call's instant: the clock read it
//!   returns on less that instant. It returns on its first read at or past
//!   the instant: its first, the one after waking held wakes, a sleep's
//!   wake, or, after a spin, the spin loop's last read. Recorded after the
//!   present call the wait was for (kui-host's `PaceWait::count`), which
//!   it would delay; the wait itself only keeps its clock reads.
//! - `pace_spun`: the same returns: from the wait's last clock read before
//!   its spin (its first, the one after waking held wakes, or its last
//!   sleep's wake) to the spin's last read; 0 for a wait that returned
//!   without spinning.
//! - `link_spin`: each spin of the link thread's park (the spin tail,
//!   [`crate::link_thread::SPIN_TAIL`]): from the park's clock read that
//!   chose to spin to the spin loop's last read.
//! - `link_late_marked`: each fire of a deadline armed as a paced frame's
//!   start ([`crate::link_thread::LinkControl::arm_frame_start`] on a
//!   `LinkHandle`): the clock read of the link thread's pass that fired it
//!   less the armed instant. Deadlines armed with `arm_deadline` are not
//!   counted.
//! - `link_nospin_marked`: those fires whose pass did not follow a spin:
//!   the thread's last park before that pass ended in a timed wait, an
//!   untimed one or a command's wake, so the start fired from a timed wake
//!   or was already due when it was armed.
//! - `link_park_over`: each timed wait of the link thread's park that timed
//!   out (one a command woke is not counted), the short ones its stretch
//!   estimate leaves out included: the clock read of the next pass less the
//!   instant the wait was asked to end. That read comes a lock and a few
//!   checks after the wake. A pass that first drops a removed registration
//!   counts no overshoot.
//!
//! Each duration is a [`DurationStats`]: its count, its exact total and
//! maximum, and a fixed histogram of [`BUCKETS`] buckets: one below 128 ns,
//! eight for each power of two from 128 ns to 2^24 ns (16.78 ms), and one
//! above. A bucket is an eighth of its power of two wide: at most 12.5 % of
//! the least value in it. A percentile is reported as the upper bound of
//! the bucket its rank falls in, capped at the exact maximum: never below
//! the true value, and at most one bucket width above it (in the top
//! bucket, past 16.78 ms, it is the maximum). The count is the
//! buckets' sum, so a sample costs three relaxed read-modify-writes: the
//! total, the maximum and its bucket.
//!
//! With `metrics` on, a paced frame records about 17 such read-modify-writes
//! and runs about 500 instructions more, read from the release build's
//! disassembly at one pace wait, one frame start fired after a spin, one
//! spin and 1.7 timed-out parks a frame: the pace wait's two samples (about
//! 160 instructions, the two subtractions they need included, on the frame
//! thread after its present call; only plain stores sit between the spin's
//! exit read and the present call) and the link thread's fire, spin and park
//! overshoots (about 80 each, recorded under the registry lock before its
//! next park, after the pass's fires and hook, or at removal or shutdown).
//! Between a wait and the work it gates, only plain stores keep raw instants
//! (two fire slots per link-thread entry; only a rare third fire of the same
//! entry before a park records its oldest kept fire inline). About 200 of
//! the 500 are std's `Instant` subtraction.
//!
//! The counts only rise, from the process's start; a window is the
//! difference of two reads ([`PaceCounters::since`]). A read is not one
//! atomic snapshot: taken while a sample is being recorded, it may show the
//! sample in some of a series' cells and not yet in others.

use std::cmp::Ordering;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use serde::{Serialize, Serializer};

/// Sub-buckets per power of two, as a shift: eight.
const SUB_BITS: u32 = 3;

/// Sub-buckets per power of two.
const SUBS: usize = 1 << SUB_BITS;

/// The lowest power of two with buckets of its own: 2^7 ns (128 ns). Every
/// shorter duration shares bucket 0.
const LOW_EXP: u32 = 7;

/// The highest: up to 2^24 - 1 ns (16.78 ms). Every longer duration shares
/// the last bucket.
const HIGH_EXP: u32 = 23;

/// Buckets in a [`DurationStats`]: one below 128 ns, eight per power of two
/// from 2^7 to 2^23 ns, and one from 2^24 ns (16.78 ms) up.
pub const BUCKETS: usize = 2 + (HIGH_EXP - LOW_EXP + 1) as usize * SUBS;

/// The last bucket: 2^24 ns and longer.
const OVERFLOW: usize = BUCKETS - 1;

/// The bucket a duration of `ns` falls in.
#[must_use]
#[inline]
pub const fn bucket_of(ns: u64) -> usize {
    if ns < 1 << LOW_EXP {
        return 0;
    }
    let exp = u64::BITS - 1 - ns.leading_zeros();
    if exp > HIGH_EXP {
        return OVERFLOW;
    }
    // The three bits below the leading one: below 8, so the cast is exact.
    let sub = (ns >> (exp - SUB_BITS)) as usize & (SUBS - 1);
    1 + (exp - LOW_EXP) as usize * SUBS + sub
}

/// The longest duration, in ns, bucket `index` holds: `u64::MAX` for the
/// last bucket (and any index past it).
#[must_use]
pub const fn bucket_upper_ns(index: usize) -> u64 {
    if index == 0 {
        return (1 << LOW_EXP) - 1;
    }
    if index >= OVERFLOW {
        return u64::MAX;
    }
    // Below HIGH_EXP - LOW_EXP + 1 and below SUBS: the casts are exact.
    let exp = LOW_EXP + ((index - 1) / SUBS) as u32;
    let sub = ((index - 1) % SUBS) as u64;
    (1 << exp) + ((sub + 1) << (exp - SUB_BITS)) - 1
}

/// `value` in ns, `u64::MAX` past it (584 years).
#[inline]
fn nanos(value: Duration) -> u64 {
    u64::try_from(value.as_nanos()).unwrap_or(u64::MAX)
}

/// One duration series as it is recorded: relaxed atomics, any thread may
/// record.
///
/// Aligned to 128 bytes (Apple silicon's cache line), so the frame thread's
/// series and the link thread's share no line.
#[derive(Debug)]
#[repr(align(128))]
pub struct DurationCells {
    total_ns: AtomicU64,
    max_ns: AtomicU64,
    buckets: [AtomicU64; BUCKETS],
}

impl DurationCells {
    /// No sample yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            total_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
            buckets: [const { AtomicU64::new(0) }; BUCKETS],
        }
    }

    /// Record one sample: three relaxed read-modify-writes (the total, the
    /// maximum, the sample's bucket); no lock, no allocation, no clock read.
    #[inline]
    pub fn record(&self, value: Duration) {
        let ns = nanos(value);
        self.total_ns.fetch_add(ns, Relaxed);
        self.max_ns.fetch_max(ns, Relaxed);
        self.buckets[bucket_of(ns)].fetch_add(1, Relaxed);
    }

    /// What the series holds now.
    #[must_use]
    pub fn read(&self) -> DurationStats {
        let buckets = std::array::from_fn(|index| self.buckets[index].load(Relaxed));
        DurationStats {
            count: count_of(&buckets),
            total_ns: self.total_ns.load(Relaxed),
            max_ns: self.max_ns.load(Relaxed),
            buckets,
        }
    }
}

impl Default for DurationCells {
    fn default() -> Self {
        Self::new()
    }
}

/// A read of one duration series ([`DurationCells::read`]), in ns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DurationStats {
    /// The samples: the sum of `buckets`.
    pub count: u64,
    /// Their sum.
    pub total_ns: u64,
    /// The longest; 0 with none.
    pub max_ns: u64,
    /// The samples in each bucket ([`bucket_of`], [`bucket_upper_ns`]),
    /// serialized as a list.
    #[serde(serialize_with = "as_list")]
    pub buckets: [u64; BUCKETS],
}

/// The buckets as a list: serde's arrays stop at 32.
fn as_list<S: Serializer>(buckets: &[u64; BUCKETS], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(buckets)
}

impl Default for DurationStats {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl DurationStats {
    /// No sample.
    pub const EMPTY: Self = Self {
        count: 0,
        total_ns: 0,
        max_ns: 0,
        buckets: [0; BUCKETS],
    };

    /// The mean, rounded down; 0 with no sample. Exact: from the total and
    /// the count, not the buckets.
    #[must_use]
    pub fn mean_ns(&self) -> u64 {
        self.total_ns.checked_div(self.count).unwrap_or(0)
    }

    /// An upper bound of the `numerator / denominator` quantile.
    ///
    /// The sample of rank `ceil(count × numerator / denominator)` (at least
    /// the first), as the upper bound of its bucket, capped at the maximum.
    /// 0 with no sample, or a quantile outside (0, 1].
    #[must_use]
    pub fn quantile_upper_ns(&self, numerator: u64, denominator: u64) -> u64 {
        if self.count == 0 || numerator == 0 || denominator == 0 || numerator > denominator {
            return 0;
        }
        let rank = (u128::from(self.count) * u128::from(numerator))
            .div_ceil(u128::from(denominator))
            .max(1);
        let mut seen = 0u128;
        for (index, &samples) in self.buckets.iter().enumerate() {
            seen += u128::from(samples);
            if seen >= rank {
                return bucket_upper_ns(index).min(self.max_ns);
            }
        }
        self.max_ns
    }

    /// The median's upper bound ([`Self::quantile_upper_ns`]).
    #[must_use]
    pub fn p50_ns(&self) -> u64 {
        self.quantile_upper_ns(50, 100)
    }

    /// The 90th percentile's upper bound ([`Self::quantile_upper_ns`]).
    #[must_use]
    pub fn p90_ns(&self) -> u64 {
        self.quantile_upper_ns(90, 100)
    }

    /// The 99th percentile's upper bound ([`Self::quantile_upper_ns`]).
    #[must_use]
    pub fn p99_ns(&self) -> u64 {
        self.quantile_upper_ns(99, 100)
    }

    /// The samples recorded after `earlier`, a read of the same series.
    ///
    /// Counts, buckets and total subtract. The maximum is exact when the
    /// window raised it; otherwise it is the upper bound of the window's
    /// top bucket, capped at the earlier maximum. `None` when `earlier` is
    /// not an earlier read of this series (a count, the total or the
    /// maximum went down).
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Option<Self> {
        let mut buckets = [0; BUCKETS];
        for ((window, &now), &before) in buckets.iter_mut().zip(&self.buckets).zip(&earlier.buckets)
        {
            *window = now.checked_sub(before)?;
        }
        let total_ns = self.total_ns.checked_sub(earlier.total_ns)?;
        let max_ns = match self.max_ns.cmp(&earlier.max_ns) {
            Ordering::Greater => self.max_ns,
            Ordering::Equal => buckets
                .iter()
                .rposition(|&samples| samples != 0)
                .map_or(0, |top| bucket_upper_ns(top).min(earlier.max_ns)),
            Ordering::Less => return None,
        };
        Some(Self {
            count: count_of(&buckets),
            total_ns,
            max_ns,
            buckets,
        })
    }
}

/// The samples in `buckets`.
fn count_of(buckets: &[u64; BUCKETS]) -> u64 {
    buckets.iter().copied().fold(0, u64::saturating_add)
}

/// The frame thread's wait's series ([`PaceCounters::pace_late`],
/// [`PaceCounters::pace_spun`]), recorded by kui-host's `PaceWait::count`
/// for each return of `PaceWait::until`, after its present call.
#[derive(Debug, Default)]
pub struct PaceWaitCells {
    /// How late each wait returned.
    pub late: DurationCells,
    /// How long each wait spun.
    pub spun: DurationCells,
}

impl PaceWaitCells {
    /// No sample yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            late: DurationCells::new(),
            spun: DurationCells::new(),
        }
    }

    /// Record one wait's return: `late` past its instant, after spinning
    /// `spun`.
    #[inline]
    pub fn record(&self, late: Duration, spun: Duration) {
        self.late.record(late);
        self.spun.record(spun);
    }
}

/// The link thread's series and count ([`PaceCounters`]'s `link_*`).
#[derive(Debug, Default)]
pub(crate) struct LinkCells {
    pub(crate) spin: DurationCells,
    pub(crate) late_marked: DurationCells,
    pub(crate) park_over: DurationCells,
    pub(crate) nospin_marked: AtomicU64,
}

// The statics' footprint, both series sets: about 6 KB, not the probe's
// rings of 64 KB each.
const _: () = assert!(
    size_of::<PaceWaitCells>() + size_of::<LinkCells>() <= 6 * 1024,
    "the pace counters' statics stay within 6 KB"
);
const _: () = assert!(
    align_of::<DurationCells>() == 128
        && align_of::<PaceWaitCells>() == 128
        && align_of::<LinkCells>() == 128,
    "the pace counters' statics stay aligned to a 128-byte cache line"
);

impl LinkCells {
    pub(crate) const fn new() -> Self {
        Self {
            spin: DurationCells::new(),
            late_marked: DurationCells::new(),
            park_over: DurationCells::new(),
            nospin_marked: AtomicU64::new(0),
        }
    }

    /// Record a frame start's fire, `late` past its instant, by a pass
    /// that followed a spin when `spun`.
    #[inline]
    pub(crate) fn fire_marked(&self, late: Duration, spun: bool) {
        self.late_marked.record(late);
        if !spun {
            self.nospin_marked.fetch_add(1, Relaxed);
        }
    }
}

static PACE_WAIT: PaceWaitCells = PaceWaitCells::new();
static LINK: LinkCells = LinkCells::new();

/// The process-wide series every frame thread's pace wait records into
/// (kui-host's `PaceWait::count`).
#[must_use]
pub fn pace_wait_cells() -> &'static PaceWaitCells {
    &PACE_WAIT
}

/// The process-wide cells the link thread records into: the process has
/// one link thread ([`crate::link_thread::LinkThread::global`]).
pub(crate) fn link_cells() -> &'static LinkCells {
    &LINK
}

/// The pace wait's and the link thread's counts, as the module docs say
/// where each is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PaceCounters {
    /// How late each present call's wait returned (probe name `PACE_LATE`).
    pub pace_late: DurationStats,
    /// How long each present call's wait spun (`PACE_SPUN`).
    pub pace_spun: DurationStats,
    /// How long each spin of the link thread's park lasted (`LINK_SPIN`).
    pub link_spin: DurationStats,
    /// How late the link thread fired each paced frame's start
    /// (`LINK_LATE_MARKED`).
    pub link_late_marked: DurationStats,
    /// Those fires whose pass did not follow a spin (`LINK_NOSPIN_MARKED`).
    pub link_nospin_marked: u64,
    /// How far past its end each timed-out wait of the link thread's park
    /// woke (`LINK_PARK_OVER`).
    pub link_park_over: DurationStats,
}

impl PaceCounters {
    /// A read of `pace` and `link`.
    pub(crate) fn read(pace: &PaceWaitCells, link: &LinkCells) -> Self {
        Self {
            pace_late: pace.late.read(),
            pace_spun: pace.spun.read(),
            link_spin: link.spin.read(),
            link_late_marked: link.late_marked.read(),
            link_nospin_marked: link.nospin_marked.load(Relaxed),
            link_park_over: link.park_over.read(),
        }
    }

    /// What was counted after `earlier`, an earlier read
    /// ([`DurationStats::since`] for each series); `None` when any series
    /// or the count went down.
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Option<Self> {
        Some(Self {
            pace_late: self.pace_late.since(&earlier.pace_late)?,
            pace_spun: self.pace_spun.since(&earlier.pace_spun)?,
            link_spin: self.link_spin.since(&earlier.link_spin)?,
            link_late_marked: self.link_late_marked.since(&earlier.link_late_marked)?,
            link_nospin_marked: self
                .link_nospin_marked
                .checked_sub(earlier.link_nospin_marked)?,
            link_park_over: self.link_park_over.since(&earlier.link_park_over)?,
        })
    }
}

/// The counts so far: every frame thread's pace waits and the process's
/// link thread, since the process started.
#[must_use]
pub fn pace_counters() -> PaceCounters {
    PaceCounters::read(&PACE_WAIT, &LINK)
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: u64 = 1_000;

    fn us(value: u64) -> Duration {
        Duration::from_micros(value)
    }

    /// Below 128 ns is bucket 0; each power of two from there has eight
    /// buckets an eighth of it wide; 2^24 ns and up is the last. Each
    /// bucket's upper bound is in it and the next value is in the next.
    #[test]
    fn buckets_split_each_power_of_two_in_eight() {
        assert_eq!(BUCKETS, 138);
        for (ns, bucket) in [
            (0, 0),
            (127, 0),
            (128, 1),
            (143, 1),
            (144, 2),
            (255, 8),
            (256, 9),
            ((1 << 24) - 1, OVERFLOW - 1),
            (1 << 24, OVERFLOW),
            (u64::MAX, OVERFLOW),
        ] {
            assert_eq!(bucket_of(ns), bucket, "{ns} ns");
        }
        assert_eq!(bucket_upper_ns(0), 127);
        assert_eq!(bucket_upper_ns(1), 143);
        assert_eq!(bucket_upper_ns(OVERFLOW - 1), (1 << 24) - 1);
        assert_eq!(bucket_upper_ns(OVERFLOW), u64::MAX);
        for index in 0..OVERFLOW {
            let upper = bucket_upper_ns(index);
            assert_eq!(bucket_of(upper), index, "bucket {index}'s bound");
            assert_eq!(bucket_of(upper + 1), index + 1, "past bucket {index}");
            if index > 0 {
                let lower = bucket_upper_ns(index - 1) + 1;
                assert!(
                    (upper + 1 - lower) * 8 <= lower,
                    "bucket {index} is at most an eighth of its least value wide"
                );
            }
        }
    }

    /// A series of 1 to 100 µs: the count, total, mean and maximum are
    /// exact; each percentile is the upper bound of its rank's bucket, at
    /// or above the true value and within an eighth of it.
    #[test]
    fn a_reads_percentiles_are_its_ranks_bucket_bounds() {
        let cells = DurationCells::new();
        assert_eq!(cells.read(), DurationStats::EMPTY);
        assert_eq!(cells.read().p50_ns(), 0);
        for value in 1..=100 {
            cells.record(us(value));
        }
        let read = cells.read();
        assert_eq!((read.count, read.total_ns), (100, 5_050 * US));
        assert_eq!((read.mean_ns(), read.max_ns), (50_500, 100 * US));
        for (quantile, rank) in [
            (read.p50_ns(), 50),
            (read.p90_ns(), 90),
            (read.p99_ns(), 99),
        ] {
            let bound = bucket_upper_ns(bucket_of(rank * US)).min(read.max_ns);
            assert_eq!(quantile, bound, "p{rank}");
            assert!(quantile >= rank * US && quantile <= rank * US * 9 / 8);
        }
        // 99 µs's bucket reaches 106,495 ns: capped at the maximum.
        assert_eq!(read.p99_ns(), 100 * US);
        // 50 µs's bucket is 49,152 to 53,247 ns.
        assert_eq!(read.p50_ns(), 53_247);
        assert_eq!(read.quantile_upper_ns(1, 1), 100 * US, "capped at the max");
        assert_eq!(
            read.quantile_upper_ns(1, 100),
            bucket_upper_ns(bucket_of(US))
        );
        assert_eq!(read.quantile_upper_ns(0, 100), 0);
        assert_eq!(read.quantile_upper_ns(2, 1), 0);
    }

    /// A sample past the top lands in the last bucket and reads as the
    /// exact maximum, not `u64::MAX`.
    #[test]
    fn a_sample_past_the_top_reads_as_the_maximum() {
        let cells = DurationCells::new();
        cells.record(us(10));
        cells.record(Duration::from_millis(20));
        let read = cells.read();
        assert_eq!(read.buckets[OVERFLOW], 1);
        assert_eq!(read.p99_ns(), 20_000 * US);
        assert_eq!(read.max_ns, 20_000 * US);
    }

    /// A window between two reads: counts, buckets and total subtract; the
    /// maximum is exact when the window raised it and its top bucket's
    /// bound, capped at the old maximum, when it did not. Reads of another
    /// series, or in the wrong order, give none.
    #[test]
    fn a_window_is_the_difference_of_two_reads() {
        let cells = DurationCells::new();
        cells.record(us(40));
        cells.record(us(2));
        let first = cells.read();
        cells.record(us(3));
        cells.record(us(5));
        let second = cells.read();
        let window = second.since(&first).expect("a later read");
        assert_eq!((window.count, window.total_ns), (2, 8 * US));
        assert_eq!(window.max_ns, bucket_upper_ns(bucket_of(5 * US)));
        assert_eq!(window.p50_ns(), bucket_upper_ns(bucket_of(3 * US)));
        cells.record(us(70));
        let third = cells.read();
        let window = third.since(&second).expect("a later read");
        assert_eq!((window.count, window.max_ns), (1, 70 * US));
        assert_eq!(first.since(&second), None, "the wrong order");
        let other = DurationCells::new();
        other.record(us(1));
        assert_eq!(other.read().since(&first), None, "another series");
        assert_eq!(
            first.since(&first).map(|w| (w.count, w.max_ns)),
            Some((0, 0))
        );
    }

    /// A window of a whole read is each series' difference, the plain
    /// count's too; reads in the wrong order give none.
    #[test]
    fn a_counters_window_needs_its_reads_in_order() {
        let (wait, link) = (PaceWaitCells::new(), LinkCells::new());
        let record = || {
            wait.record(us(3), us(1));
            link.spin.record(us(2));
            link.fire_marked(us(4), false);
        };
        // Samples before the first read too, so each series' window
        // differs from the second read.
        record();
        link.park_over.record(us(5));
        let first = PaceCounters::read(&wait, &link);
        record();
        let second = PaceCounters::read(&wait, &link);
        let window = second.since(&first).expect("reads in order");
        assert_eq!(
            (
                window.pace_late.count,
                window.pace_spun.count,
                window.link_spin.count,
                window.link_late_marked.count,
                window.link_nospin_marked,
                window.link_park_over.count,
            ),
            (1, 1, 1, 1, 1, 0)
        );
        assert_eq!(first.since(&second), None, "the wrong order");
    }

    /// A frame start's fire counts its lateness, and counts as unspun only
    /// when its pass did not follow a spin.
    #[test]
    fn a_marked_fire_counts_its_lateness_and_whether_it_spun() {
        let cells = LinkCells::new();
        cells.fire_marked(us(3), true);
        cells.fire_marked(us(5), true);
        cells.fire_marked(us(9), false);
        let read = PaceCounters::read(&PaceWaitCells::new(), &cells);
        assert_eq!(read.link_late_marked.count, 3);
        assert_eq!(read.link_late_marked.total_ns, 17 * US);
        assert_eq!(read.link_nospin_marked, 1, "one of three unspun");
    }

    /// What a pace wait records reaches the process-wide read. Nothing
    /// else in this crate records pace waits, so the window holds exactly
    /// these.
    #[test]
    fn the_process_wide_read_holds_the_pace_waits() {
        let before = pace_counters();
        pace_wait_cells().record(us(4), us(120));
        pace_wait_cells().record(Duration::ZERO, Duration::ZERO);
        let window = pace_counters().since(&before).expect("a later read");
        assert_eq!(
            (window.pace_late.count, window.pace_late.total_ns),
            (2, 4 * US)
        );
        assert_eq!(window.pace_spun.total_ns, 120 * US);
        assert_eq!(window.pace_spun.buckets[0], 1, "the unspun wait");
    }

    /// Both process-wide statics stay aligned to 128-byte cache lines and
    /// share no line with each other.
    #[test]
    fn the_statics_sit_on_distinct_128_byte_cache_lines() {
        let wait_addr = (&raw const PACE_WAIT).addr();
        let link_addr = (&raw const LINK).addr();
        assert_eq!(align_of::<DurationCells>(), 128);
        assert_eq!(align_of::<PaceWaitCells>(), 128);
        assert_eq!(align_of::<LinkCells>(), 128);
        assert_eq!(wait_addr % 128, 0, "PACE_WAIT is 128-byte aligned");
        assert_eq!(link_addr % 128, 0, "LINK is 128-byte aligned");
        assert_ne!(wait_addr / 128, link_addr / 128, "distinct cache lines");
    }
}
