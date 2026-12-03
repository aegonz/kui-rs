//! [`OffsetCache`]: a zone's UTC offset, held for the span between two of
//! its transitions.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::{NS_PER_S, Zone};

/// A zone's UTC offset, cached for the span between two of the zone's
/// transitions, so a clock reads it per frame with two compares and runs
/// Jiff only when an instant leaves the span.
///
/// Instants are Unix-epoch nanoseconds (UTC, leap seconds not counted). An
/// instant is floored (Euclidean) to the second before Jiff is asked, so one
/// nanosecond before a transition reads the offset before it, also before
/// 1970.
#[derive(Clone, Debug)]
pub struct OffsetCache {
    tz: TimeZone,
    /// The offset over the span, in seconds east of UTC.
    offset_s: i32,
    /// The span's first nanosecond: its transition (or `i64::MIN`).
    first_ns: i64,
    /// The span's last nanosecond: one before the next transition (or
    /// `i64::MAX`). Below `first_ns` until the first lookup: an empty span.
    last_ns: i64,
    /// Times this cache ran Jiff.
    lookups: u32,
}

impl OffsetCache {
    /// A cache of `zone`'s offsets. It resolves the zone (Jiff parses the
    /// zone's data unless [`crate::prewarm`] did) and holds no span yet: the
    /// first [`Self::offset_at`] looks one up.
    #[must_use]
    pub fn new(zone: Zone) -> Self {
        Self {
            tz: zone.resolve(),
            offset_s: 0,
            first_ns: 0,
            last_ns: -1,
            lookups: 0,
        }
    }

    /// The zone's offset at `utc_ns`, in seconds east of UTC: from the
    /// cache inside its span, else from Jiff, which also sets the span
    /// around `utc_ns`.
    #[inline]
    pub fn offset_at(&mut self, utc_ns: i64) -> i32 {
        if self.first_ns <= utc_ns && utc_ns <= self.last_ns {
            return self.offset_s;
        }
        self.look_up(utc_ns)
    }

    /// `utc_ns` as the zone's local time: `utc_ns` plus its offset,
    /// saturating at the `i64` range.
    #[inline]
    pub fn local_ns(&mut self, utc_ns: i64) -> i64 {
        let offset = i64::from(self.offset_at(utc_ns));
        utc_ns.saturating_add(offset * NS_PER_S)
    }

    /// The next transition after the span the last [`Self::offset_at`]
    /// landed in, in UTC nanoseconds: when a clock showing this zone must
    /// look again. `i64::MAX` when the zone has none in the `i64` range.
    /// Before the first lookup, `0`.
    #[must_use]
    pub const fn next_change(&self) -> i64 {
        self.last_ns.saturating_add(1)
    }

    /// The zone's IANA name, when it has one (a `TZ` rule or an unnamed
    /// file has none).
    #[must_use]
    pub fn iana_name(&self) -> Option<&str> {
        self.tz.iana_name()
    }

    /// How many times this cache ran Jiff: once per span entered.
    #[must_use]
    pub const fn lookups(&self) -> u32 {
        self.lookups
    }

    /// Ask Jiff for the offset at `utc_ns` and the span around it.
    #[cold]
    #[inline(never)]
    fn look_up(&mut self, utc_ns: i64) -> i32 {
        self.lookups = self.lookups.wrapping_add(1);
        let second = utc_ns.div_euclid(NS_PER_S);
        let at = timestamp(second);
        self.offset_s = self.tz.to_offset(at).seconds();
        // The last transition at or before `second` (`preceding` gives those
        // strictly before its argument; transitions fall on whole seconds),
        // or the `i64` range's start when it lies before it.
        self.first_ns = self
            .tz
            .preceding(timestamp(second + 1))
            .next()
            .and_then(|t| t.timestamp().as_second().checked_mul(NS_PER_S))
            .unwrap_or(i64::MIN);
        // One before the first transition after `second`, or the range's
        // end when it lies past it.
        self.last_ns = self
            .tz
            .following(at)
            .next()
            .and_then(|t| t.timestamp().as_second().checked_mul(NS_PER_S))
            .map_or(i64::MAX, |ns| ns - 1);
        self.offset_s
    }
}

/// `second` as a Jiff timestamp: every second an `i64` of nanoseconds
/// reaches, plus one, is inside Jiff's range (years -9999 to 9999).
fn timestamp(second: i64) -> Timestamp {
    Timestamp::from_second(second).expect("an i64 of nanoseconds is inside Jiff's range")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: i64 = NS_PER_S;
    /// 2026-03-08T07:00:00Z: New York springs forward (02:00 EST to 03:00
    /// EDT).
    const SPRING_2026: i64 = 1_772_953_200;
    /// 2026-11-01T06:00:00Z: New York falls back (02:00 EDT to 01:00 EST).
    const FALL_2026: i64 = 1_793_512_800;
    /// 1883-11-18T17:00:00Z: New York leaves local mean time (-4:56:02) for
    /// EST.
    const LMT_END: i64 = -2_717_650_800;
    const EST: i32 = -5 * 3600;
    const EDT: i32 = -4 * 3600;
    const LMT: i32 = -(4 * 3600 + 56 * 60 + 2);

    #[test]
    fn dst_both_ways_in_new_york() {
        let mut ny = OffsetCache::new(Zone::NewYork);
        assert_eq!(ny.iana_name(), Some("America/New_York"));
        assert_eq!(ny.offset_at(SPRING_2026 * NS - 1), EST);
        assert_eq!(ny.next_change(), SPRING_2026 * NS);
        assert_eq!(ny.offset_at(SPRING_2026 * NS), EDT);
        assert_eq!(ny.next_change(), FALL_2026 * NS);
        assert_eq!(ny.offset_at(FALL_2026 * NS - 1), EDT);
        assert_eq!(ny.offset_at(FALL_2026 * NS), EST);
        // Back across both, as a clock stepped back would.
        assert_eq!(ny.offset_at(SPRING_2026 * NS - 1), EST);
        assert_eq!(ny.offset_at(SPRING_2026 * NS + NS / 2), EDT);
    }

    /// The Euclidean floor, before 1970: one nanosecond before New York's
    /// 1883 transition floors to the second before it (local mean time),
    /// where a lookup truncating towards zero lands on the transition itself
    /// (EST). The offset is not a whole number of minutes either.
    #[test]
    fn a_fractional_instant_before_1970_floors() {
        let mut ny = OffsetCache::new(Zone::NewYork);
        assert_eq!(ny.offset_at(LMT_END * NS - 1), LMT);
        assert_eq!(ny.next_change(), LMT_END * NS);
        assert_eq!(ny.offset_at(LMT_END * NS), EST);
        assert_eq!(ny.offset_at(LMT_END * NS - NS), LMT);
        assert_eq!(ny.offset_at(LMT_END * NS + 1), EST);
    }

    /// Jiff runs once per span entered: none over a steady hour, one more at
    /// a transition.
    #[test]
    fn jiff_runs_once_per_span() {
        let mut ny = OffsetCache::new(Zone::NewYork);
        let start = (SPRING_2026 - 3600) * NS;
        assert_eq!(ny.lookups(), 0);
        let mut at = start;
        while at < SPRING_2026 * NS {
            assert_eq!(ny.offset_at(at), EST);
            at += NS / 4;
        }
        assert_eq!(ny.lookups(), 1, "a steady hour: the first read only");
        for k in 0..3600 * 4 {
            assert_eq!(ny.offset_at(SPRING_2026 * NS + k * NS / 4), EDT);
        }
        assert_eq!(ny.lookups(), 2, "one more at the transition");
    }

    /// The `i64` ends: a span with no transition inside the `i64` range
    /// runs to its end, and both ends read without overflow.
    #[test]
    fn the_i64_ends_read_and_hold() {
        let mut ny = OffsetCache::new(Zone::NewYork);
        assert_eq!(ny.offset_at(i64::MIN), LMT);
        assert_eq!(ny.next_change(), LMT_END * NS);
        let late = ny.offset_at(i64::MAX);
        assert!(late == EST || late == EDT, "{late}");
        let lookups = ny.lookups();
        assert_eq!(ny.offset_at(i64::MAX), late);
        assert_eq!(ny.lookups(), lookups, "i64::MAX sits inside its span");
        assert_eq!(ny.local_ns(i64::MIN), i64::MIN, "saturates");
    }
}
