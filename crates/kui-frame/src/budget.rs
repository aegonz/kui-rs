//! Per-step work budgets (ADR-047 rule 5; FW1').

use std::fmt;
use std::time::{Duration, Instant};

use crate::clock::{Clock, SystemClock};

/// The clock an unbounded budget holds and never reads.
static UNREAD: SystemClock = SystemClock;

/// What a frame step may still spend on optional work, read against the
/// window loop's clock (ADR-047 rule 5).
///
/// A step opens one at its start: its deadline is the start plus the
/// stage budget u(T) (`Produce::budget`, rule R1), or the transition
/// maximum u_tr(T) for a window's first frame (rule R2,
/// [`crate::StageBudgets::transition_maxima`]). Work that does not fit is
/// deferred to a later frame, and each deferral re-arms demand (rule 2).
/// Outside a step a budget is unbounded and reads no clock.
///
/// Each [`Self::has`] and [`Self::remaining`] call reads the clock once; a
/// caller that checks per item of a loop pays one read per item.
#[derive(Clone, Copy)]
pub struct WorkBudget<'a> {
    deadline: Option<Instant>,
    clock: &'a dyn Clock,
}

impl WorkBudget<'static> {
    /// A budget with no deadline: every cost fits, and no clock is read.
    pub const fn unbounded() -> Self {
        Self {
            deadline: None,
            clock: &UNREAD,
        }
    }
}

impl<'a> WorkBudget<'a> {
    /// A budget that ends at `deadline` on `clock`.
    pub const fn until(deadline: Instant, clock: &'a dyn Clock) -> Self {
        Self {
            deadline: Some(deadline),
            clock,
        }
    }

    /// The deadline, or `None` when unbounded.
    pub const fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Whether the budget has no deadline.
    pub const fn is_unbounded(&self) -> bool {
        self.deadline.is_none()
    }

    /// Whether `cost` more fits: now + `cost` ≤ the deadline. One clock
    /// read; none when unbounded. A cost that overflows `Instant` never
    /// fits.
    pub fn has(&self, cost: Duration) -> bool {
        let Some(deadline) = self.deadline else {
            return true;
        };
        self.clock
            .now()
            .checked_add(cost)
            .is_some_and(|end| end <= deadline)
    }

    /// The time left before the deadline, zero once it passed;
    /// `Duration::MAX` when unbounded. One clock read; none when unbounded.
    pub fn remaining(&self) -> Duration {
        let Some(deadline) = self.deadline else {
            return Duration::MAX;
        };
        deadline.saturating_duration_since(self.clock.now())
    }
}

impl fmt::Debug for WorkBudget<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkBudget")
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use super::WorkBudget;
    use crate::clock::Clock;

    /// A clock the test moves, which counts its reads.
    struct CountingClock {
        now: Mutex<Instant>,
        reads: AtomicU32,
    }

    impl CountingClock {
        fn new() -> Self {
            Self {
                now: Mutex::new(Instant::now()),
                reads: AtomicU32::new(0),
            }
        }

        fn advance(&self, by: Duration) {
            *self.now.lock().expect("clock") += by;
        }

        fn reads(&self) -> u32 {
            self.reads.load(Ordering::Relaxed)
        }
    }

    impl Clock for CountingClock {
        fn now(&self) -> Instant {
            self.reads.fetch_add(1, Ordering::Relaxed);
            *self.now.lock().expect("clock")
        }
    }

    const MS: Duration = Duration::from_millis(1);
    const NS: Duration = Duration::from_nanos(1);

    #[test]
    fn an_unbounded_budget_has_room_for_anything_and_reads_no_clock() {
        let budget = WorkBudget::unbounded();
        assert!(budget.is_unbounded());
        assert!(budget.has(Duration::MAX));
        assert_eq!(budget.remaining(), Duration::MAX);
        assert_eq!(budget.deadline(), None);
        // `unbounded()` holds a clock no test can count: the same budget
        // over a counting clock shows that no deadline means no read.
        let clock = CountingClock::new();
        let counted = WorkBudget {
            deadline: budget.deadline,
            clock: &clock,
        };
        assert!(counted.has(Duration::MAX));
        assert_eq!(counted.remaining(), Duration::MAX);
        assert_eq!(clock.reads(), 0, "an unbounded budget reads no clock");
    }

    #[test]
    fn has_compares_now_plus_cost_with_the_deadline() {
        let clock = CountingClock::new();
        let start = clock.now();
        let budget = WorkBudget::until(start + 2 * MS, &clock);
        assert!(!budget.is_unbounded());
        assert_eq!(budget.deadline(), Some(start + 2 * MS));
        let before = clock.reads();
        assert!(budget.has(2 * MS));
        assert!(!budget.has(2 * MS + NS));
        assert_eq!(clock.reads() - before, 2, "one clock read per call");
        clock.advance(MS);
        assert!(budget.has(MS));
        assert!(!budget.has(MS + NS));
        assert_eq!(budget.remaining(), MS);
    }

    #[test]
    fn a_spent_budget_has_room_for_nothing() {
        let clock = CountingClock::new();
        let start = clock.now();
        let budget = WorkBudget::until(start, &clock);
        assert!(
            budget.has(Duration::ZERO),
            "at the deadline, free work fits"
        );
        assert!(!budget.has(NS));
        assert_eq!(budget.remaining(), Duration::ZERO);
        clock.advance(NS);
        assert!(!budget.has(Duration::ZERO));
        assert_eq!(
            budget.remaining(),
            Duration::ZERO,
            "saturates past the deadline"
        );
    }

    #[test]
    fn a_cost_past_the_end_of_time_never_fits() {
        let clock = CountingClock::new();
        let budget = WorkBudget::until(clock.now() + MS, &clock);
        assert!(!budget.has(Duration::MAX));
    }
}
