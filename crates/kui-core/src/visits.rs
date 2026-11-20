//! Visit counts: how much work a frame did, as plain integers (the
//! headless harness's visit floor).
//!
//! A window keeps one [`Visits`] beside its node table, on its UI thread.
//! The phases count each node they visit under the lane they visit it
//! for, each memo they run and each ingest call they make; the headless
//! harness reads the counts between frames and holds a bound per tick.
//! A count is one integer add: no atomic, no allocation, always on.

#![forbid(unsafe_code)]

use crate::node::LaneBits;

/// Lanes counted: one per bit of [`LaneBits`].
pub const LANES: usize = 8;

/// A window's visit counts since it was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Visits {
    lanes: [u64; LANES],
    memo_runs: u64,
    ingests: u64,
}

impl Visits {
    /// No visit.
    pub const ZERO: Self = Self {
        lanes: [0; LANES],
        memo_runs: 0,
        ingests: 0,
    };

    /// One node visited for lane `lane`: bit `lane` of [`LaneBits`]. A
    /// lane past [`LANES`] is a bug a debug build stops at; a release build
    /// counts it modulo [`LANES`], with no branch.
    #[inline]
    pub const fn node(&mut self, lane: u8) {
        debug_assert!((lane as usize) < LANES, "a lane past the lane bits");
        self.lanes[lane as usize % LANES] += 1;
    }

    /// One node visited for each lane set in `lanes`.
    #[inline]
    pub const fn nodes(&mut self, lanes: LaneBits) {
        let mut bits = lanes.bits();
        while bits != 0 {
            self.lanes[bits.trailing_zeros() as usize] += 1;
            bits &= bits - 1;
        }
    }

    /// One memo run.
    #[inline]
    pub const fn memo_run(&mut self) {
        self.memo_runs += 1;
    }

    /// One ingest call.
    #[inline]
    pub const fn ingest(&mut self) {
        self.ingests += 1;
    }

    /// Nodes visited for lane `lane` (modulo [`LANES`]).
    pub const fn lane(&self, lane: u8) -> u64 {
        self.lanes[lane as usize % LANES]
    }

    /// Nodes visited, every lane together.
    pub fn nodes_visited(&self) -> u64 {
        self.lanes.iter().sum()
    }

    /// Memo runs.
    pub const fn memo_runs(&self) -> u64 {
        self.memo_runs
    }

    /// Ingest calls.
    pub const fn ingests(&self) -> u64 {
        self.ingests
    }

    /// Every count together: node visits, memo runs and ingest calls.
    pub fn total(&self) -> u64 {
        self.nodes_visited() + self.memo_runs + self.ingests
    }

    /// The counts made between `before` and `self`.
    #[must_use]
    pub fn since(self, before: Self) -> Self {
        Self {
            lanes: std::array::from_fn(|k| self.lanes[k] - before.lanes[k]),
            memo_runs: self.memo_runs - before.memo_runs,
            ingests: self.ingests - before.ingests,
        }
    }

    /// `self` and `other` together.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            lanes: std::array::from_fn(|k| self.lanes[k] + other.lanes[k]),
            memo_runs: self.memo_runs + other.memo_runs,
            ingests: self.ingests + other.ingests,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_count_lands_in_its_own_integer() {
        let mut visits = Visits::ZERO;
        visits.node(0);
        visits.node(7);
        visits.node(7);
        visits.nodes(LaneBits::from_bits(0b1000_0001));
        visits.memo_run();
        visits.ingest();
        visits.ingest();
        assert_eq!((visits.lane(0), visits.lane(7), visits.lane(3)), (2, 3, 0));
        assert_eq!(visits.nodes_visited(), 5);
        assert_eq!((visits.memo_runs(), visits.ingests()), (1, 2));
        assert_eq!(visits.total(), 8);
        let before = visits;
        visits.node(3);
        let step = visits.since(before);
        assert_eq!((step.lane(3), step.total()), (1, 1));
        assert_eq!(before.plus(step), visits);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "a lane past the lane bits")]
    fn a_lane_past_the_bits_stops_a_debug_build() {
        let mut visits = Visits::ZERO;
        visits.node(8);
    }
}
