use std::time::{Duration, Instant};

/// Source of animation time.
///
/// `Send + Sync` because the binding holds the clock behind an `Arc<dyn>`
/// and the scheduler binding is itself shared across threads via
/// `Arc<SchedulerBinding>`. Both built-in impls
/// ([`SystemAnimationClock`], [`FakeAnimationClock`]) trivially satisfy
/// this.
pub trait AnimationClock: Send + Sync {
    /// Return the current animation timestamp.
    fn now(&self) -> Instant;
}

/// Clock backed by [`Instant::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAnimationClock;

impl AnimationClock for SystemAnimationClock {
    #[inline]
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Deterministic test clock for animation unit tests.
#[derive(Debug, Clone)]
pub struct FakeAnimationClock {
    now: Instant,
}

impl FakeAnimationClock {
    /// Create a fake clock at `now`.
    #[inline]
    pub fn new(now: Instant) -> Self {
        Self { now }
    }

    /// Advance the clock by `duration`.
    #[inline]
    pub fn advance(&mut self, duration: Duration) {
        self.now += duration;
    }

    /// Set the clock to an exact timestamp.
    #[inline]
    pub fn set(&mut self, now: Instant) {
        self.now = now;
    }
}

impl AnimationClock for FakeAnimationClock {
    #[inline]
    fn now(&self) -> Instant {
        self.now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_clock_advances_deterministically() {
        let start = Instant::now();
        let mut clock = FakeAnimationClock::new(start);

        clock.advance(Duration::from_millis(25));

        assert_eq!(clock.now(), start + Duration::from_millis(25));
    }
}
