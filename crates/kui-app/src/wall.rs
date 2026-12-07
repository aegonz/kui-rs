//! System wall-time source ([`SystemWall`], MT-D4 §2.1): brackets
//! [`SystemTime::now`] with two readings of the window's monotonic [`Clock`]
//! and pairs UTC nanoseconds with the midpoint.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kui_core::time::{FrameInstant, WallAnchor, WallSource};
use kui_frame::Clock;

/// Bracket width at or below which a single reading is accepted without
/// re-reading (MT-D4 §2.1).
const MAX_BRACKET: Duration = Duration::from_micros(20);

/// Initial read plus up to two re-reads while the bracket exceeds
/// [`MAX_BRACKET`] (MT-D4 §2.1: 3 clock reads normally, at most 9).
const MAX_ATTEMPTS: usize = 3;

/// Wall-time source pairing the window's [`Clock`] with [`SystemTime::now`].
///
/// Reads `clock.now()`, `SystemTime::now()`, `clock.now()`; pairs the UTC
/// reading with the bracket's midpoint; re-reads up to twice while the
/// bracket exceeds 20 µs, keeping the narrowest pair.
pub struct SystemWall {
    clock: Arc<dyn Clock>,
    /// Pairs where all three attempts exceeded 20 µs (preemption on every
    /// read; MT-D4 §4).
    wide_brackets: u64,
}

impl fmt::Debug for SystemWall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemWall")
            .field("wide_brackets", &self.wide_brackets)
            .finish_non_exhaustive()
    }
}

impl SystemWall {
    /// A wall-time source bracketing [`SystemTime::now`] against `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            wide_brackets: 0,
        }
    }

    /// Number of [`WallSource::pair`] calls where all three attempts had a
    /// bracket wider than 20 µs (MT-D4 §4).
    #[must_use]
    pub const fn wide_brackets(&self) -> u64 {
        self.wide_brackets
    }

    fn pair_with(&mut self, mut read_wall: impl FnMut() -> SystemTime) -> WallAnchor {
        let mut best: Option<(Duration, WallAnchor)> = None;
        for _ in 0..MAX_ATTEMPTS {
            let before = self.clock.now();
            let utc_ns = system_time_ns(read_wall());
            let after = self.clock.now();
            let width = after.saturating_duration_since(before);
            let mid = before + width / 2;
            let anchor = WallAnchor {
                at: FrameInstant::from_input(mid),
                utc_ns,
            };
            if width <= MAX_BRACKET {
                return anchor;
            }
            if best.is_none_or(|(best_width, _)| width < best_width) {
                best = Some((width, anchor));
            }
        }
        self.wide_brackets += 1;
        best.expect("MAX_ATTEMPTS >= 1").1
    }
}

impl WallSource for SystemWall {
    fn pair(&mut self) -> WallAnchor {
        self.pair_with(SystemTime::now)
    }
}

/// Convert `time` to signed nanoseconds since [`UNIX_EPOCH`], saturating at
/// `i64::MIN..=i64::MAX`.
fn system_time_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
        Err(err) => i64::try_from(err.duration().as_nanos()).map_or(i64::MIN, |ns| -ns),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;

    struct ScriptedClock {
        origin: Instant,
        offsets_us: Vec<u64>,
        cursor: AtomicUsize,
    }

    impl ScriptedClock {
        fn new(origin: Instant, offsets_us: Vec<u64>) -> Self {
            Self {
                origin,
                offsets_us,
                cursor: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.cursor.load(Ordering::Relaxed)
        }
    }

    impl Clock for ScriptedClock {
        fn now(&self) -> Instant {
            let idx = self.cursor.fetch_add(1, Ordering::Relaxed);
            let us = self.offsets_us[idx];
            self.origin + Duration::from_micros(us)
        }
    }

    #[test]
    fn narrow_bracket_returns_on_first_attempt_with_midpoint() {
        let origin = Instant::now();
        let clock = Arc::new(ScriptedClock::new(origin, vec![100, 112]));
        let mut wall = SystemWall::new(Arc::clone(&clock) as Arc<dyn Clock>);
        let expected_wall = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let anchor = wall.pair_with(|| expected_wall);
        assert_eq!(clock.calls(), 2, "single attempt reads clock twice");
        assert_eq!(
            anchor.at,
            FrameInstant::from_input(origin + Duration::from_micros(106))
        );
        assert_eq!(anchor.utc_ns, 1_700_000_000_000_000_000);
        assert_eq!(wall.wide_brackets(), 0);
    }

    #[test]
    fn wide_first_bracket_retries_until_within_20_us() {
        let origin = Instant::now();
        // Attempt 1: 50 us (> 20 us), Attempt 2: 10 us (<= 20 us) -> stops.
        let clock = Arc::new(ScriptedClock::new(origin, vec![0, 50, 60, 70]));
        let mut wall = SystemWall::new(Arc::clone(&clock) as Arc<dyn Clock>);
        let mut n = 0u64;
        let anchor = wall.pair_with(|| {
            n += 1;
            UNIX_EPOCH + Duration::from_secs(100 + n)
        });
        assert_eq!(clock.calls(), 4, "two attempts");
        assert_eq!(
            anchor.at,
            FrameInstant::from_input(origin + Duration::from_micros(65))
        );
        assert_eq!(anchor.utc_ns, 102_000_000_000);
        assert_eq!(wall.wide_brackets(), 0);
    }

    #[test]
    fn three_wide_brackets_keep_narrowest_and_count_failure() {
        let origin = Instant::now();
        // Attempt 1: 100 us, Attempt 2: 40 us (narrowest), Attempt 3: 80 us.
        let clock = Arc::new(ScriptedClock::new(origin, vec![0, 100, 200, 240, 300, 380]));
        let mut wall = SystemWall::new(Arc::clone(&clock) as Arc<dyn Clock>);
        let mut n = 0u64;
        let anchor = wall.pair_with(|| {
            n += 1;
            UNIX_EPOCH + Duration::from_secs(10 + n)
        });
        assert_eq!(clock.calls(), 6, "at most three attempts (6 clock reads)");
        assert_eq!(
            anchor.at,
            FrameInstant::from_input(origin + Duration::from_micros(220)),
            "midpoint of narrowest attempt (2)"
        );
        assert_eq!(anchor.utc_ns, 12_000_000_000);
        assert_eq!(wall.wide_brackets(), 1);
    }

    #[test]
    fn pre_epoch_system_time_is_signed_negative_nanoseconds() {
        let before = UNIX_EPOCH - Duration::from_millis(250);
        assert_eq!(system_time_ns(before), -250_000_000);
    }
}
