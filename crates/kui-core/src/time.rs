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
/// Ordered; a [`Duration`] added moves it later; one minus another is the
/// time between them, zero when the other is later (saturating).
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

impl Add<Duration> for FrameInstant {
    type Output = Self;

    /// `by` later.
    ///
    /// # Panics
    ///
    /// As [`Instant`]'s addition does, past the clock's range.
    fn add(self, by: Duration) -> Self {
        Self(self.0 + by)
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
}
