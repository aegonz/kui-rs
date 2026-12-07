//! Slot arithmetic: the phase anchor the scheduler keeps from the latest
//! link tick, and extrapolation from it when a tick is late, skipped, or
//! the link is stopped.

use std::time::{Duration, Instant};

/// One slot: `[begin, begin + period)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    pub(crate) index: u64,
    pub(crate) begin: Instant,
    pub(crate) period: Duration,
}

impl Slot {
    pub(crate) fn target(self) -> Instant {
        self.begin + self.period
    }

    pub(crate) fn next(self) -> Self {
        Self {
            index: self.index + 1,
            begin: self.target(),
            period: self.period,
        }
    }
}

/// The latest known slot boundary: the most recent tick; before any tick,
/// the synthetic slot 0 at the first step or the first input's receipt,
/// whichever comes first; after a period change, the last produced slot
/// when that is later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Anchor(pub(crate) Slot);

fn periods(span: Duration, period: Duration) -> u64 {
    u64::try_from(span.as_nanos() / period.as_nanos()).unwrap_or(u64::MAX)
}

fn times(period: Duration, count: u64) -> Duration {
    Duration::from_nanos(u64::try_from(period.as_nanos() * u128::from(count)).unwrap_or(u64::MAX))
}

impl Anchor {
    /// The slot containing `at`, extrapolated by whole periods.
    pub(crate) fn slot_containing(self, at: Instant) -> Slot {
        let Slot {
            index,
            begin,
            period,
        } = self.0;
        if at >= begin {
            let n = periods(at - begin, period);
            Slot {
                index: index.saturating_add(n),
                begin: begin + times(period, n),
                period,
            }
        } else {
            let n = (begin - at).as_nanos().div_ceil(period.as_nanos());
            let n = u64::try_from(n).unwrap_or(u64::MAX).min(index);
            Slot {
                index: index - n,
                begin: begin - times(period, n),
                period,
            }
        }
    }

    /// The anchor moved forward along its own grid to slot `index`, or
    /// unchanged for an index at or before its own.
    pub(crate) fn advanced_to(self, index: u64) -> Self {
        let Slot {
            index: from,
            begin,
            period,
        } = self.0;
        if index <= from {
            return self;
        }
        Self(Slot {
            index,
            begin: begin + times(period, index - from),
            period,
        })
    }

    /// How far `at` lies from the nearest boundary of this anchor's grid
    /// (`begin + n·period` for any whole `n`, before the anchor too): zero on
    /// the grid, at most half a period. In `u64` nanoseconds (584 years),
    /// one remainder: a 128-bit one would be a library call on every tick.
    pub(crate) fn off_grid(self, at: Instant) -> Duration {
        let Slot { begin, period, .. } = self.0;
        let span = at
            .checked_duration_since(begin)
            .unwrap_or_else(|| begin.duration_since(at));
        let nanos = |span: Duration| u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        let period = nanos(period).max(1);
        let phase = nanos(span) % period;
        Duration::from_nanos(phase.min(period - phase))
    }

    /// The index a tick at `timestamp` gets: the anchor's index plus the
    /// rounded number of periods since the anchor (so timestamp jitter
    /// below T/2 cannot shift it). `None` for a stale tick.
    pub(crate) fn index_of_tick(self, timestamp: Instant) -> Option<u64> {
        let Slot {
            index,
            begin,
            period,
        } = self.0;
        let half = period / 2;
        if timestamp + half < begin {
            return None;
        }
        let ahead = timestamp.saturating_duration_since(begin);
        let n = periods(ahead + half, period);
        Some(index.saturating_add(n))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Anchor, Slot};

    const T: Duration = Duration::from_nanos(8_333_333);

    fn anchor(v: Instant, index: u64) -> Anchor {
        Anchor(Slot {
            index,
            begin: v,
            period: T,
        })
    }

    #[test]
    fn extrapolates_forward_by_whole_periods() {
        let v = Instant::now();
        let slot = anchor(v, 10).slot_containing(v + T * 3 + Duration::from_micros(1));
        assert_eq!(slot.index, 13);
        assert_eq!(slot.begin, v + T * 3);
        assert_eq!(slot.target(), v + T * 4);
        assert_eq!(slot.next().index, 14);
        let moved = anchor(v, 10).advanced_to(13);
        assert_eq!(moved, Anchor(slot));
        assert_eq!(moved.advanced_to(12), moved);
    }

    #[test]
    fn extrapolates_backward_for_instants_before_the_anchor() {
        let v = Instant::now() + T * 10;
        let slot = anchor(v, 10).slot_containing(v - Duration::from_micros(1));
        assert_eq!(slot.index, 9);
        assert_eq!(slot.begin, v - T);
        let exact = anchor(v, 10).slot_containing(v - T);
        assert_eq!(exact.index, 9);
    }

    #[test]
    fn tick_indices_round_away_jitter_and_count_skips() {
        let v = Instant::now();
        let a = anchor(v, 4);
        assert_eq!(a.index_of_tick(v + T - Duration::from_micros(50)), Some(5));
        assert_eq!(a.index_of_tick(v + T + Duration::from_micros(50)), Some(5));
        assert_eq!(a.index_of_tick(v + T * 3), Some(7));
        assert_eq!(a.index_of_tick(v + Duration::from_micros(10)), Some(4));
        assert_eq!(a.index_of_tick(v - T), None);
    }

    /// F-650: the distance to the nearest boundary of the grid, on either
    /// side of the anchor and on either side of a boundary, many periods
    /// out (a stopped link's extrapolation).
    #[test]
    fn off_grid_is_the_distance_to_the_nearest_boundary() {
        let v = Instant::now() + T * 1_000;
        let a = anchor(v, 1_000);
        let us = Duration::from_micros;
        assert_eq!(a.off_grid(v), Duration::ZERO);
        assert_eq!(a.off_grid(v + T * 120), Duration::ZERO);
        assert_eq!(a.off_grid(v + T * 120 + us(300)), us(300));
        assert_eq!(a.off_grid(v + T * 121 - us(300)), us(300));
        assert_eq!(a.off_grid(v - T * 7 + us(40)), us(40));
        assert_eq!(a.off_grid(v - T * 7 - us(40)), us(40));
        // Half a period is the farthest a point can lie.
        assert_eq!(a.off_grid(v + T * 3 + T / 2), T / 2);
    }
}
