//! Pairing presented readings with frames, and the display depth they
//! show.
//!
//! A drawable's presented reading arrives one to three refreshes after its
//! frame's present call, through the [`crate::PresentedRing`]. The render
//! thread notes each presented frame's drawable in a [`PresentedJoin`] when
//! the present returns, and looks the reading's drawable up there when it
//! drains the ring. [`DisplayDepth`] reads the window's depth from the
//! joined frames: how many refreshes after the one a frame aimed at it
//! usually reached the glass. Both are plain values the render thread
//! owns; neither reads a clock or allocates.

/// Frames a [`PresentedJoin`] remembers before it gives up the oldest.
///
/// Several times the drawables a layer has in flight (at most three), so a
/// reading that arrives a few refreshes late still finds its frame.
pub const PRESENTED_JOIN_CAPACITY: usize = 16;

/// A presented frame waiting for its drawable's reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingPresent {
    /// The window's frame id.
    pub frame_id: u64,
    /// The drawable the frame was presented in.
    pub drawable_id: u64,
    /// The refresh the frame aimed at, V(k+1), as a stamp (0 = none).
    pub target_ns: u64,
    /// The display's native refresh period T, in ns (0 = none): the depth
    /// counts the display's refreshes, not the link's slots.
    pub period_ns: u64,
    /// The frame's deadline V(k+1) − m, with the m it was scheduled with,
    /// as a stamp (0 = none): the learned reserve compares the present
    /// call's return with it ([`crate::ReserveController`]).
    pub deadline_ns: u64,
    /// When the frame's present call returned, as a stamp (0 = none).
    pub present_returned_ns: u64,
}

/// Presented frames by drawable, in the order they were presented.
#[derive(Debug, Default)]
pub struct PresentedJoin {
    entries: [Option<PendingPresent>; PRESENTED_JOIN_CAPACITY],
    /// Where the next frame goes: the oldest entry, or an empty one.
    next: usize,
    /// Entries held: [`Self::is_empty`] reads it rather than the table
    /// (F-340), and a take with none held scans nothing.
    held: usize,
}

impl PresentedJoin {
    /// An empty table.
    pub const fn new() -> Self {
        Self {
            entries: [None; PRESENTED_JOIN_CAPACITY],
            next: 0,
            held: 0,
        }
    }

    /// Remember a presented frame. When the table is full, the frame noted
    /// [`PRESENTED_JOIN_CAPACITY`] frames ago is given up and returned: its
    /// reading never came, or will find nothing.
    pub const fn note(&mut self, pending: PendingPresent) -> Option<PendingPresent> {
        let given_up = self.entries[self.next].replace(pending);
        self.next = (self.next + 1) % PRESENTED_JOIN_CAPACITY;
        if given_up.is_none() {
            self.held += 1;
        }
        given_up
    }

    /// The frame presented in `drawable_id`, removed from the table, or
    /// `None` for a drawable no remembered frame was presented in.
    pub fn take(&mut self, drawable_id: u64) -> Option<PendingPresent> {
        if self.held == 0 {
            return None;
        }
        let taken = self
            .entries
            .iter_mut()
            .find(|entry| entry.is_some_and(|pending| pending.drawable_id == drawable_id))
            .and_then(Option::take);
        self.held -= usize::from(taken.is_some());
        taken
    }

    /// Whether no presented frame is waiting for its reading.
    pub const fn is_empty(&self) -> bool {
        self.held == 0
    }
}

/// Recent frames the depth is read over: about one second at 120 Hz.
pub const DEPTH_WINDOW: usize = 120;
/// Frames the window must hold before it reads a depth.
pub const MIN_DEPTH_SAMPLES: usize = 30;
/// The shallowest depth counted: a frame shown this many refreshes before
/// the one it aimed at.
pub const MIN_DEPTH: i8 = -8;
/// The deepest depth counted.
pub const MAX_DEPTH: i8 = 23;
const DEPTH_SPAN: usize = (MAX_DEPTH as i16 - MIN_DEPTH as i16 + 1) as usize;

/// How many refreshes after the one it aimed at a frame reached the glass.
///
/// `round((presented - target) / period)`, halves away from zero. `None`
/// when any of the three is 0 (no reading, no target or no period), or
/// when the count does not fit an `i64`.
///
/// One `u64` division on the distance's magnitude: its quotient, plus one
/// when the remainder is half the period or more (`r >= period - r`, which
/// cannot overflow), then the sign. Exact for every input; the paced path
/// reads it once per presented reading (F-340).
pub fn refreshes_after_target(presented_ns: u64, target_ns: u64, period_ns: u64) -> Option<i64> {
    if presented_ns == 0 || target_ns == 0 || period_ns == 0 {
        return None;
    }
    let (distance, early) = if presented_ns >= target_ns {
        (presented_ns - target_ns, false)
    } else {
        (target_ns - presented_ns, true)
    };
    let (whole, rest) = (distance / period_ns, distance % period_ns);
    let rounded = whole + u64::from(rest >= period_ns - rest);
    if early {
        0_i64.checked_sub_unsigned(rounded)
    } else {
        i64::try_from(rounded).ok()
    }
}

/// The most common [`refreshes_after_target`] over the last
/// [`DEPTH_WINDOW`] joined frames: the window's display depth, a reading
/// for the PRs that compare presented times with targets.
///
/// Reset it when the window changes display or present mode: the depth is
/// a property of that pair. A tie reads the shallower depth. A frame
/// outside [`MIN_DEPTH`]..=[`MAX_DEPTH`] is not counted.
#[derive(Clone, Debug)]
pub struct DisplayDepth {
    recent: [i8; DEPTH_WINDOW],
    /// Frames held, up to [`DEPTH_WINDOW`].
    len: usize,
    /// Where the next frame goes once the window is full: the oldest.
    next: usize,
    counts: [u16; DEPTH_SPAN],
}

impl Default for DisplayDepth {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayDepth {
    /// No frame yet.
    pub const fn new() -> Self {
        Self {
            recent: [0; DEPTH_WINDOW],
            len: 0,
            next: 0,
            counts: [0; DEPTH_SPAN],
        }
    }

    /// Forget every frame.
    pub const fn reset(&mut self) {
        *self = Self::new();
    }

    /// Frames held.
    pub const fn samples(&self) -> usize {
        self.len
    }

    /// Count one frame that reached the glass `refreshes` refreshes after
    /// its target. Returns whether it was counted.
    pub fn sample(&mut self, refreshes: i64) -> bool {
        let Ok(value) = i8::try_from(refreshes) else {
            return false;
        };
        if !(MIN_DEPTH..=MAX_DEPTH).contains(&value) {
            return false;
        }
        if self.len == DEPTH_WINDOW {
            let oldest = self.recent[self.next];
            self.counts[Self::bucket(oldest)] -= 1;
        } else {
            self.len += 1;
        }
        self.recent[self.next] = value;
        self.next = (self.next + 1) % DEPTH_WINDOW;
        self.counts[Self::bucket(value)] += 1;
        true
    }

    /// The most common value, once [`MIN_DEPTH_SAMPLES`] frames are held.
    pub fn estimate(&self) -> Option<i64> {
        if self.len < MIN_DEPTH_SAMPLES {
            return None;
        }
        let mut best = 0;
        for bucket in 1..DEPTH_SPAN {
            // Strictly more: a tie keeps the shallower bucket.
            if self.counts[bucket] > self.counts[best] {
                best = bucket;
            }
        }
        Some(i64::from(MIN_DEPTH) + best as i64)
    }

    fn bucket(value: i8) -> usize {
        (i16::from(value) - i16::from(MIN_DEPTH)) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 8_333_333;

    fn pending(frame_id: u64) -> PendingPresent {
        PendingPresent {
            frame_id,
            drawable_id: frame_id + 100,
            target_ns: 1_000_000_000 + frame_id * T,
            period_ns: T,
            deadline_ns: 1_000_000_000 + frame_id * T - 1_500_000,
            present_returned_ns: 1_000_000_000 + frame_id * T - 3_000_000,
        }
    }

    /// The held count agrees with the table after every note and take
    /// (F-340): notes into empty and given-up slots, takes of held, taken
    /// and never-noted drawables.
    #[test]
    fn the_held_count_follows_the_table() {
        let mut join = PresentedJoin::new();
        let mut x: u64 = 0x5851_f42d_4c95_7f2d;
        let mut next = move |bound: u64| {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (x >> 33) % bound
        };
        let mut frame_id = 0;
        let (mut given_up, mut found, mut missed, mut empty) = (0, 0, 0, 0);
        for step in 0..20_000 {
            if next(3) == 0 {
                frame_id += 1;
                given_up += usize::from(join.note(pending(frame_id)).is_some());
            } else {
                let drawable = 100 + frame_id.saturating_sub(next(24));
                if join.take(drawable).is_some() {
                    found += 1;
                } else {
                    missed += 1;
                }
            }
            let held = join.entries.iter().filter(|entry| entry.is_some()).count();
            assert_eq!(join.held, held, "step {step}");
            assert_eq!(join.is_empty(), held == 0, "step {step}");
            empty += usize::from(held == 0);
        }
        assert!(
            given_up > 0 && found > 0 && missed > 0 && empty > 0,
            "{given_up} {found} {missed} {empty}"
        );
    }

    #[test]
    fn a_reading_finds_its_frame_once() {
        let mut join = PresentedJoin::new();
        for frame_id in 1..=3 {
            assert_eq!(join.note(pending(frame_id)), None);
        }
        // Readings arrive out of order, and only once each.
        assert_eq!(join.take(102), Some(pending(2)));
        assert_eq!(join.take(101), Some(pending(1)));
        assert_eq!(join.take(102), None, "a drawable joins one frame once");
        assert_eq!(join.take(103), Some(pending(3)));
    }

    #[test]
    fn the_table_is_empty_once_every_frame_joined() {
        let mut join = PresentedJoin::new();
        assert!(join.is_empty());
        join.note(pending(1));
        join.note(pending(2));
        assert!(!join.is_empty());
        join.take(101);
        assert!(!join.is_empty(), "frame 2 still waits");
        join.take(102);
        assert!(join.is_empty());
    }

    #[test]
    fn an_unknown_drawable_joins_nothing() {
        let mut join = PresentedJoin::new();
        join.note(pending(1));
        assert_eq!(join.take(999), None);
        assert_eq!(
            join.take(101),
            Some(pending(1)),
            "the known one still joins"
        );
    }

    #[test]
    fn a_full_table_gives_up_its_oldest_frame() {
        let mut join = PresentedJoin::new();
        let capacity = PRESENTED_JOIN_CAPACITY as u64;
        for frame_id in 1..=capacity {
            assert_eq!(join.note(pending(frame_id)), None);
        }
        assert_eq!(join.note(pending(capacity + 1)), Some(pending(1)));
        assert_eq!(join.take(101), None, "the oldest frame was given up");
        assert_eq!(join.take(100 + capacity + 1), Some(pending(capacity + 1)));
        assert_eq!(join.take(102), Some(pending(2)));
    }

    #[test]
    fn refreshes_after_target_rounds_to_the_nearest_refresh() {
        let target: u64 = 1_000_000_000;
        let after =
            |offset: i64| refreshes_after_target(target.saturating_add_signed(offset), target, T);
        assert_eq!(after(0), Some(0));
        assert_eq!(after(2_900_000), Some(0), "+2.9 ms at 120 Hz");
        assert_eq!(after(-1_100_000), Some(0), "-1.1 ms");
        assert_eq!(after(25_010_000), Some(3), "+25.0 ms is three refreshes");
        assert_eq!(after(-(T as i64)), Some(-1), "a refresh early");
        let half = (T as i64 + 1) / 2;
        assert_eq!(after(half), Some(1), "half rounds away from zero");
        assert_eq!(after(-half), Some(-1));
        assert_eq!(after(half - 1), Some(0), "under half rounds down");
        assert_eq!(refreshes_after_target(target, 0, T), None, "no target");
        assert_eq!(refreshes_after_target(target, target, 0), None, "no period");
        assert_eq!(refreshes_after_target(0, target, T), None, "no time");
    }

    /// The `u64` reading against the `i128` formula it replaced (F-340),
    /// on the half-period edges, the extremes and a spread of values.
    #[test]
    fn refreshes_after_target_matches_the_wide_formula() {
        fn wide(presented_ns: u64, target_ns: u64, period_ns: u64) -> Option<i64> {
            if presented_ns == 0 || target_ns == 0 || period_ns == 0 {
                return None;
            }
            let after = i128::from(presented_ns) - i128::from(target_ns);
            let period = i128::from(period_ns);
            i64::try_from((2 * after + after.signum() * period) / (2 * period)).ok()
        }
        let mut cases = Vec::new();
        for period in [
            1,
            2,
            3,
            T,
            T + 1,
            6_060_606,
            13_333_333,
            u64::MAX / 3,
            u64::MAX,
        ] {
            let half = period / 2;
            for target in [1, 1_000_000_000, u64::MAX / 2, u64::MAX] {
                for distance in [
                    0,
                    1,
                    half,
                    half + 1,
                    half.saturating_sub(1),
                    period,
                    period - 1,
                    period.saturating_mul(3) / 2,
                ] {
                    cases.push((target.saturating_add(distance), target, period));
                    cases.push((target.saturating_sub(distance), target, period));
                }
                cases.push((u64::MAX, target, period));
                cases.push((1, target, period));
            }
        }
        // A fixed linear congruential spread, so a failure reproduces.
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            x
        };
        for _ in 0..20_000 {
            let target = next() >> (next() % 64);
            let presented = next() >> (next() % 64);
            let period = (next() >> (next() % 64)).max(1);
            cases.push((presented, target, period));
            cases.push((target.saturating_add(period / 2), target, period));
            cases.push((target.saturating_sub(period / 2), target, period));
        }
        for (presented, target, period) in cases {
            assert_eq!(
                refreshes_after_target(presented, target, period),
                wide(presented, target, period),
                "presented {presented}, target {target}, period {period}"
            );
        }
    }

    #[test]
    fn the_depth_is_unknown_until_enough_frames_agree() {
        let mut depth = DisplayDepth::new();
        for _ in 1..MIN_DEPTH_SAMPLES {
            depth.sample(3);
        }
        assert_eq!(depth.estimate(), None);
        depth.sample(3);
        assert_eq!(depth.estimate(), Some(3));
    }

    #[test]
    fn the_depth_is_the_most_common_value() {
        let mut depth = DisplayDepth::new();
        for n in 0..DEPTH_WINDOW {
            // 1 in 4 frames lands one refresh late.
            depth.sample(if n % 4 == 0 { 3 } else { 2 });
        }
        assert_eq!(depth.estimate(), Some(2));
    }

    #[test]
    fn the_depth_follows_the_recent_window() {
        let mut depth = DisplayDepth::new();
        for _ in 0..DEPTH_WINDOW {
            depth.sample(3);
        }
        for _ in 0..=DEPTH_WINDOW / 2 {
            depth.sample(1);
        }
        assert_eq!(depth.estimate(), Some(1), "older frames left the window");
    }

    #[test]
    fn a_tie_reads_the_shallower_depth() {
        let mut depth = DisplayDepth::new();
        for n in 0..MIN_DEPTH_SAMPLES * 2 {
            depth.sample(i64::from(n % 2 == 0));
        }
        assert_eq!(depth.estimate(), Some(0));
    }

    #[test]
    fn a_reset_forgets_every_frame() {
        let mut depth = DisplayDepth::new();
        for _ in 0..DEPTH_WINDOW {
            depth.sample(3);
        }
        depth.reset();
        assert_eq!(depth.estimate(), None);
        for _ in 0..MIN_DEPTH_SAMPLES {
            depth.sample(1);
        }
        assert_eq!(depth.estimate(), Some(1), "no frame from before the reset");
    }

    #[test]
    fn a_value_outside_the_range_is_not_counted() {
        let mut depth = DisplayDepth::new();
        assert!(!depth.sample(i64::from(MAX_DEPTH) + 1));
        assert!(!depth.sample(i64::from(MIN_DEPTH) - 1));
        assert!(depth.sample(i64::from(MAX_DEPTH)));
        assert!(depth.sample(i64::from(MIN_DEPTH)));
        assert_eq!(depth.samples(), 2);
    }
}
