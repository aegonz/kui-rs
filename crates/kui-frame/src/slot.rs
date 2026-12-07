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

    /// The index a tick at `timestamp` gets: the anchor's index plus the
    /// rounded number of periods since the anchor (so timestamp jitter
    /// below T/2 cannot shift it). With it, how far the tick lies from that
    /// boundary of the anchor's grid, the nearest one, in nanoseconds: zero
    /// on the grid, at most half a period, from the remainder of the same
    /// division (F-650). `None` for a stale tick, over half a period before
    /// the anchor.
    ///
    /// In `u64` nanoseconds (584 years): the division is one instruction,
    /// where a 128-bit one is a library call, and it runs on every tick.
    pub(crate) fn index_of_tick(self, timestamp: Instant) -> Option<(u64, u64)> {
        let Slot {
            index,
            begin,
            period,
        } = self.0;
        let period = nanos(period).max(1);
        let half = period / 2;
        let Some(ahead) = timestamp.checked_duration_since(begin) else {
            // Under half a period before the anchor: the anchor's own slot.
            let back = nanos(begin.duration_since(timestamp));
            return (back <= half).then_some((index, back));
        };
        let span = nanos(ahead).saturating_add(half);
        let n = span / period;
        let off = (span - n * period).abs_diff(half);
        Some((index.saturating_add(n), off))
    }
}

/// `span` in whole nanoseconds, saturating at `u64::MAX` (584 years).
fn nanos(span: Duration) -> u64 {
    u64::try_from(span.as_nanos()).unwrap_or(u64::MAX)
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
        let index = |at: Instant| a.index_of_tick(at).map(|(index, _)| index);
        assert_eq!(index(v + T - Duration::from_micros(50)), Some(5));
        assert_eq!(index(v + T + Duration::from_micros(50)), Some(5));
        assert_eq!(index(v + T * 3), Some(7));
        assert_eq!(index(v + Duration::from_micros(10)), Some(4));
        assert_eq!(index(v - T), None);
    }

    /// F-650: with its index, a tick's distance to the nearest boundary of
    /// the grid, on either side of a boundary, many periods out (a stopped
    /// link's extrapolation) and just before the anchor.
    #[test]
    fn a_ticks_index_comes_with_its_distance_to_the_nearest_boundary() {
        let v = Instant::now() + T * 1_000;
        let a = anchor(v, 1_000);
        let us = |n: u64| Duration::from_micros(n);
        let off = |at: Instant| a.index_of_tick(at).expect("not stale");
        let ns = |d: Duration| u64::try_from(d.as_nanos()).expect("ns");
        assert_eq!(off(v), (1_000, 0));
        assert_eq!(off(v + T * 120), (1_120, 0));
        assert_eq!(off(v + T * 120 + us(300)), (1_120, 300_000));
        assert_eq!(off(v + T * 121 - us(300)), (1_121, 300_000));
        // Under half a period before the anchor: its slot, that far off;
        // exactly half a period is the anchor's slot, a nanosecond more is
        // stale.
        assert_eq!(off(v - us(40)), (1_000, 40_000));
        assert_eq!(off(v - T / 2), (1_000, ns(T / 2)));
        assert_eq!(a.index_of_tick(v - T / 2 - Duration::from_nanos(1)), None);
        // Half a period is the farthest a tick can lie.
        assert_eq!(off(v + T * 3 + T / 2), (1_003, ns(T / 2)));
        assert_eq!(off(v + T * 3 + T / 2 - us(1)), (1_003, ns(T / 2 - us(1))));
        assert_eq!(
            off(v + T * 3 + T / 2 + us(1)),
            (1_004, ns(T - T / 2 - us(1)))
        );
        assert_eq!(a.index_of_tick(v - T), None, "stale");
    }
}
