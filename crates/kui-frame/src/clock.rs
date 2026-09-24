//! Time sources. The FrameScheduler itself never reads a clock: the host
//! samples one `Instant` per loop iteration from its injected [`Clock`] and
//! passes it to `FrameScheduler::step`.

use std::time::Instant;

/// A source of `Instant`s. Hosts and vsync sources take `Arc<dyn Clock>` so
/// tests can substitute a `ManualClock` (`testing` feature).
pub trait Clock: Send + Sync {
    /// The current instant.
    fn now(&self) -> Instant;
}

/// The process clock (`Instant::now`).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[cfg(feature = "testing")]
pub use manual::ManualClock;

#[cfg(feature = "testing")]
mod manual {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use super::Clock;

    /// A clock that moves only when a test moves it. Lock-free, so it is
    /// `Send + Sync` and can be shared with a vsync source.
    #[derive(Debug)]
    pub struct ManualClock {
        origin: Instant,
        offset_ns: AtomicU64,
    }

    impl ManualClock {
        /// A clock reading `origin`.
        pub const fn new(origin: Instant) -> Self {
            Self {
                origin,
                offset_ns: AtomicU64::new(0),
            }
        }

        /// The instant the clock started at.
        pub const fn origin(&self) -> Instant {
            self.origin
        }

        /// Move the clock forward by `by`.
        pub fn advance(&self, by: Duration) {
            let by_ns = u64::try_from(by.as_nanos()).unwrap_or(u64::MAX);
            self.offset_ns.fetch_add(by_ns, Ordering::SeqCst);
        }

        /// Move the clock to `at`.
        ///
        /// # Panics
        ///
        /// If `at` is earlier than the current reading: a manual clock never
        /// goes backwards.
        pub fn set(&self, at: Instant) {
            let now = self.now();
            assert!(at >= now, "ManualClock::set moved backwards");
            let offset = at.duration_since(self.origin).as_nanos();
            self.offset_ns
                .store(u64::try_from(offset).unwrap_or(u64::MAX), Ordering::SeqCst);
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> Instant {
            self.origin + Duration::from_nanos(self.offset_ns.load(Ordering::SeqCst))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Clock, ManualClock, SystemClock};

    #[test]
    fn system_clock_is_monotonic() {
        let clock = SystemClock;
        let a = clock.now();
        let b = clock.now();
        assert!(b >= a);
    }

    #[test]
    fn manual_clock_moves_only_when_told() {
        let origin = Instant::now();
        let clock = ManualClock::new(origin);
        assert_eq!(clock.now(), origin);
        clock.advance(Duration::from_micros(8_333));
        assert_eq!(clock.now(), origin + Duration::from_micros(8_333));
        clock.set(origin + Duration::from_millis(20));
        assert_eq!(clock.now(), origin + Duration::from_millis(20));
        assert_eq!(clock.origin(), origin);
    }

    #[test]
    #[should_panic(expected = "moved backwards")]
    fn manual_clock_refuses_to_go_backwards() {
        let origin = Instant::now();
        let clock = ManualClock::new(origin);
        clock.advance(Duration::from_millis(5));
        clock.set(origin + Duration::from_millis(1));
    }
}
