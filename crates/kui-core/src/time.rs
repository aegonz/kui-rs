//! Frame time: [`FrameInstant`], when a frame is expected on the glass.
//!
//! Paint reads it ([`crate::phase::PaintCx::sample_time`]) and asks to
//! paint again at one ([`crate::phase::PaintCx::repaint_at`]).
//!
//! It is the host's [`Instant`] inside for now; the frame clock's own time
//! (a presentation's host time) replaces it later without changing this
//! type's public face. Input stamps and deadlines stay [`Instant`]s: one
//! comes into frame time through [`FrameInstant::from_input`], the one
//! conversion.

use std::ops::{Add, Sub};
use std::time::{Duration, Instant};

use crate::anim::MotionMode;

/// An instant on the frame clock: when a frame is expected on the glass.
///
/// Ordered; a [`Duration`] added moves it later, at most 292 years (an
/// instant whose wake never comes due); one minus another is the time
/// between them, zero when the other is later (saturating).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FrameInstant(Instant);

impl FrameInstant {
    /// The frame instant at input-clock instant `at` (an input's stamp, a
    /// deadline, a test clock's reading): the one conversion into frame
    /// time.
    #[must_use]
    pub const fn from_input(at: Instant) -> Self {
        Self(at)
    }

    /// The host's instant (the window's wake, a test's comparison).
    pub(crate) const fn instant(self) -> Instant {
        self.0
    }
}

/// A paired reading of the frame clock and UTC wall time, in nanoseconds
/// since the Unix epoch (signed; negative before 1970-01-01).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WallAnchor {
    /// The frame-clock instant paired with [`Self::utc_ns`].
    pub at: FrameInstant,
    /// UTC wall time at [`Self::at`], in signed nanoseconds since the Unix epoch.
    pub utc_ns: i64,
}

impl WallAnchor {
    /// UTC nanoseconds at `sample` under this anchor (MT-D4 A5):
    /// `self.utc_ns + (sample - self.at)`, signed, clamped to `i64`.
    #[must_use]
    pub(crate) fn wall_ns_at(self, sample: FrameInstant) -> i64 {
        let delta_ns: i128 = if sample >= self.at {
            i128::try_from((sample - self.at).as_nanos()).unwrap_or(i128::MAX)
        } else {
            -i128::try_from((self.at - sample).as_nanos()).unwrap_or(i128::MAX)
        };
        let sum = i128::from(self.utc_ns).saturating_add(delta_ns);
        i64::try_from(sum.clamp(i128::from(i64::MIN), i128::from(i64::MAX))).unwrap_or(i64::MAX)
    }

    /// Whether the mapping moved past MT-D4 A4's rate-aware bar relative to
    /// `old`: `|(new.utc_ns - old.utc_ns) - (new.at - old.at)| > WALL_JUMP + (new.at - old.at) / 2000`
    /// (500 ppm of the anchor's age).
    #[must_use]
    pub(crate) fn moved_from(self, old: Self) -> bool {
        let dt_ns: i128 = if self.at >= old.at {
            i128::try_from((self.at - old.at).as_nanos()).unwrap_or(i128::MAX)
        } else {
            -i128::try_from((old.at - self.at).as_nanos()).unwrap_or(i128::MAX)
        };
        let wall_diff_ns = i128::from(self.utc_ns) - i128::from(old.utc_ns);
        let drift_ns = (wall_diff_ns - dt_ns).unsigned_abs();
        let age_ns = dt_ns.max(0).unsigned_abs();
        let bar_ns = WALL_JUMP.as_nanos().saturating_add(age_ns / 2_000);
        drift_ns > bar_ns
    }
}

/// Source of [`WallAnchor`] readings injected by the host or test harness.
/// `kui-core` never reads the system wall clock itself.
pub trait WallSource: Send {
    /// Take one paired reading of the frame clock and UTC wall time.
    fn pair(&mut self) -> WallAnchor;
}

/// Cadence at which a window with mounted [`crate::node::NodeFlags::WALL`]
/// readers refreshes its wall anchor on the frame path (MT-D4 A2).
pub const WALL_REANCHOR: Duration = Duration::from_secs(1);

/// Fixed floor of the wall-jump threshold (MT-D4 A4); A4 adds 500 ppm of the
/// anchor's age (`(new.at - old.at) / 2000`).
pub const WALL_JUMP: Duration = Duration::from_millis(1);

/// No Paint wake: the largest time.
pub(crate) const NO_WAKE: i64 = i64::MAX;

/// The most a [`Duration`] added to a [`FrameInstant`] moves it:
/// [`NO_WAKE`] nanoseconds (292 years), so [`PaintTime::ns`] of the sum
/// from a base at or before the instant is `NO_WAKE - 1`, a wake that
/// never comes due.
#[allow(clippy::cast_sign_loss)]
const FAR: Duration = Duration::from_nanos(NO_WAKE as u64);

/// What Paint reads of the frame's time (held in the painter's scratch,
/// which every `PaintCx` already points at): the window's base instant,
/// which Paint wakes count from in nanoseconds, signed (a test clock may
/// sample before it), and the frame's sample. A frame with no sample time
/// keeps the last sampled frame's (the base before any). Only a wake makes
/// nanoseconds of it, once per sample: a frame with no wake pending
/// converts nothing. It also keeps the last dispatch's clock sample, which
/// a Build reads ([`crate::phase::BuildCx::dispatched_at`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct PaintTime {
    pub(crate) base: Instant,
    pub(crate) sample: Instant,
    /// The clock sample of the last dispatch (`Phases::dispatch` stores it
    /// first, a dispatch with nothing pending too): the base before any.
    /// No dispatch runs inside a frame, so a frame's Builds all read one
    /// value.
    pub(crate) dispatched: Instant,
    /// The last sample made into nanoseconds, and its nanoseconds.
    made: (Instant, i64),
    /// UTC nanoseconds at this sampled frame's sample, derived from the
    /// window's wall anchor at the Place→Paint boundary (A5); `None` when
    /// unsampled, with no anchor, or with no mounted `WALL` readers (A1, Am-1).
    pub(crate) wall_ns: Option<i64>,
    /// Bumped by each zone-changed fact ([`crate::phase::Phases::zone_changed`]).
    pub(crate) zone_epoch: u32,
    /// The window's effective motion mode
    /// ([`crate::phase::PaintCx::motion_mode`]).
    pub(crate) motion: MotionMode,
}

impl PaintTime {
    /// The base is `base`, and the sample and the dispatch's too.
    pub(crate) const fn new(base: Instant) -> Self {
        Self {
            base,
            sample: base,
            dispatched: base,
            made: (base, 0),
            wall_ns: None,
            zone_epoch: 0,
            motion: MotionMode::Full,
        }
    }

    /// Map `utc_ns` to its [`FrameInstant`] under this frame's wall mapping;
    /// `Some` whenever [`Self::wall_ns`] is, saturating past targets to the
    /// frame's sample (MT-D4 §2.1).
    pub(crate) fn at_wall(&self, utc_ns: i64) -> Option<FrameInstant> {
        let wall_ns = self.wall_ns?;
        let sample = FrameInstant::from_input(self.sample);
        if utc_ns <= wall_ns {
            return Some(sample);
        }
        let ahead = i128::from(utc_ns) - i128::from(wall_ns);
        let dur = Duration::from_nanos(u64::try_from(ahead).unwrap_or(u64::MAX));
        Some(sample + dur)
    }

    /// The sample in nanoseconds from the base, made once per sample (a
    /// conversion costs some tens of instructions; a frame's asks and its
    /// boundary share one).
    pub(crate) fn sample_ns(&mut self) -> i64 {
        if self.made.0 != self.sample {
            self.make();
        }
        self.made.1
    }

    /// Make the sample into nanoseconds: out of line, so a Paint that asks
    /// carries one compare.
    #[inline(never)]
    fn make(&mut self) {
        self.made = (self.sample, self.ns(self.sample));
    }

    /// `at` in nanoseconds from the base, signed, short of [`NO_WAKE`].
    pub(crate) fn ns(&self, at: Instant) -> i64 {
        match at.checked_duration_since(self.base) {
            Some(after) => {
                i64::try_from(after.as_nanos()).map_or(NO_WAKE - 1, |ns| ns.min(NO_WAKE - 1))
            }
            None => {
                i64::try_from(self.base.duration_since(at).as_nanos()).map_or(i64::MIN, |ns| -ns)
            }
        }
    }

    /// The instant `ns` nanoseconds from the base.
    pub(crate) fn at(&self, ns: i64) -> Instant {
        if ns >= 0 {
            self.base + Duration::from_nanos(ns.unsigned_abs())
        } else {
            self.base
                .checked_sub(Duration::from_nanos(ns.unsigned_abs()))
                .unwrap_or(self.base)
        }
    }
}

impl Add<Duration> for FrameInstant {
    type Output = Self;

    /// `by` later, at most 292 years: a longer `by` (a good-till-cancelled
    /// ticket's `Duration::MAX`) gives an instant whose wake never comes
    /// due, never a panic (an abort in release). A Paint wake asked there
    /// stays pending and armed: it builds no frame, and the window parks on
    /// a deadline about 292 years out (a floor that asserts idle reads it as
    /// a wake pending). Only a clock within 292 years of its own end could
    /// fail the add (std's `Instant` holds 2^63 seconds on every platform):
    /// a debug build stops there, and a release build keeps `self`, a wake
    /// due now (the next frame), the busy side.
    fn add(self, by: Duration) -> Self {
        Self(self.0.checked_add(by.min(FAR)).unwrap_or_else(|| {
            debug_assert!(false, "{self:?} + {by:?}: the clock's range ends");
            self.0
        }))
    }
}

impl Sub for FrameInstant {
    type Output = Duration;

    /// The time from `earlier` to `self`; zero when `earlier` is later.
    fn sub(self, earlier: Self) -> Duration {
        self.0.saturating_duration_since(earlier.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_orders_and_saturates() {
        let t = FrameInstant::from_input(Instant::now());
        let later = t + Duration::from_millis(5);
        assert!(later > t);
        assert_eq!(later - t, Duration::from_millis(5));
        assert_eq!(t - later, Duration::ZERO, "saturating");
        assert_eq!(later.instant() - t.instant(), Duration::from_millis(5));
    }

    /// A sum past the clock's range saturates at a far instant: a wake
    /// asked there is pending, never due (not none). No panic (an abort in
    /// release).
    #[test]
    fn an_add_past_the_clock_saturates_to_a_wake_never_due() {
        let base = Instant::now();
        let t = FrameInstant::from_input(base);
        let far = t + Duration::MAX;
        assert_eq!(far, t + FAR);
        assert!(far > t + Duration::from_hours(100 * 365 * 24));
        assert!(far + Duration::MAX > far, "still later");
        assert_eq!(PaintTime::new(base).ns(far.instant()), NO_WAKE - 1);
    }

    #[test]
    fn paint_time_is_signed_about_the_base() {
        let base = Instant::now() + Duration::from_secs(10);
        let mut time = PaintTime::new(base);
        let before = base - Duration::from_millis(3);
        assert_eq!(time.ns(before), -3_000_000);
        assert_eq!(time.at(-3_000_000), before);
        assert_eq!(time.ns(base + Duration::from_nanos(7)), 7);
        assert_eq!((time.sample, time.sample_ns()), (base, 0));
        time.sample = before;
        assert_eq!(time.sample_ns(), -3_000_000, "made again for a new sample");
    }

    #[test]
    fn wall_anchor_maps_signed_and_checks_rate_aware_jump_bar() {
        let base = Instant::now() + Duration::from_secs(10);
        let t0 = FrameInstant::from_input(base);
        let a0 = WallAnchor {
            at: t0,
            utc_ns: 1_700_000_000_000_000_000,
        };
        // A5: signed mapping before, at, and after anchor.at.
        assert_eq!(a0.wall_ns_at(t0), a0.utc_ns);
        assert_eq!(
            a0.wall_ns_at(t0 + Duration::from_millis(25)),
            a0.utc_ns + 25_000_000
        );
        assert_eq!(
            a0.wall_ns_at(FrameInstant::from_input(base - Duration::from_millis(5))),
            a0.utc_ns - 5_000_000
        );
        // Pre-1970 negative UTC timestamp.
        let pre = WallAnchor {
            at: t0,
            utc_ns: -500_000_000,
        };
        assert_eq!(
            pre.wall_ns_at(t0 + Duration::from_millis(200)),
            -300_000_000
        );

        // A4: at age 0, bar is WALL_JUMP (1 ms) exact (strict >).
        let at_bar = WallAnchor {
            at: t0,
            utc_ns: a0.utc_ns + 1_000_000,
        };
        let over_bar = WallAnchor {
            at: t0,
            utc_ns: a0.utc_ns + 1_000_001,
        };
        let neg_over = WallAnchor {
            at: t0,
            utc_ns: a0.utc_ns - 1_000_001,
        };
        assert!(!at_bar.moved_from(a0), "at bar is not a jump");
        assert!(over_bar.moved_from(a0), "1 ns past bar is a jump");
        assert!(neg_over.moved_from(a0), "negative 1 ns past bar is a jump");

        // A4: at age 60 s, bar is 1 ms + 60 s / 2000 = 31 ms (500 ppm).
        // 400 ppm slew (24 ms) is under the bar; 600 ppm (36 ms) is over.
        let t60 = t0 + Duration::from_mins(1);
        let slew_400 = WallAnchor {
            at: t60,
            utc_ns: a0.utc_ns + 60_024_000_000,
        };
        let at_60_bar = WallAnchor {
            at: t60,
            utc_ns: a0.utc_ns + 60_031_000_000,
        };
        let over_60_bar = WallAnchor {
            at: t60,
            utc_ns: a0.utc_ns + 60_031_000_001,
        };
        assert!(!slew_400.moved_from(a0), "400 ppm over 60 s under bar");
        assert!(!at_60_bar.moved_from(a0), "exact 31 ms bar not a jump");
        assert!(over_60_bar.moved_from(a0), "1 ns past 31 ms bar is a jump");
    }

    #[test]
    fn paint_time_at_wall_maps_future_and_saturates_past() {
        let base = Instant::now();
        let mut time = PaintTime::new(base);
        assert_eq!(time.at_wall(1_000), None, "None without wall_ns");

        time.sample = base + Duration::from_millis(50);
        time.wall_ns = Some(10_000_000_000);
        let sample = FrameInstant::from_input(time.sample);
        assert_eq!(time.at_wall(10_000_000_000), Some(sample));
        assert_eq!(
            time.at_wall(9_000_000_000),
            Some(sample),
            "past saturates to sample"
        );
        assert_eq!(
            time.at_wall(10_250_000_000),
            Some(sample + Duration::from_millis(250))
        );
        assert!(
            time.at_wall(i64::MAX).is_some(),
            "far target saturates without panic"
        );
    }
}
