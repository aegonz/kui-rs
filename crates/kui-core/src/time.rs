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
/// converts nothing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PaintTime {
    pub(crate) base: Instant,
    pub(crate) sample: Instant,
    /// The last sample made into nanoseconds, and its nanoseconds.
    made: (Instant, i64),
}

impl PaintTime {
    /// The base is `base`, and the sample too.
    pub(crate) const fn new(base: Instant) -> Self {
        Self {
            base,
            sample: base,
            made: (base, 0),
        }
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
}
