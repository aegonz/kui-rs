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
/// 1970. A transition between two whole seconds takes effect at the next
/// whole second, as the floor reads it. Jiff makes one from a `TZ` rule
/// whose date runs past the year's end: it clamps the end to the UTC
/// year's last nanosecond. For the rule that starts daylight time on
/// January 1 at 00:00 and ends it on December 31 at 24:00 plus the saving
/// (`EST5EDT,0/0,J365/25`), that is Jiff's reading, not the standard's:
/// tzcode and RFC 8536 (section 3.3.1) read it as daylight time all year,
/// with no transition, where Jiff gives each new year a standard-time
/// window (00:00 to 05:00Z for that rule). The cache follows Jiff.
///
/// Hold one cache per source whose instants move one way: a clock, or a
/// column sorted by time. Reads that alternate across a transition (rows
/// from both sides of a DST change in one unsorted column) leave the span
/// at each alternation and run Jiff each time; the cache is `Clone`.
#[derive(Clone, Debug)]
pub struct OffsetCache {
    tz: TimeZone,
    /// The offset over the span, in seconds east of UTC.
    offset_s: i32,
    /// The span's first nanosecond: the first whole second at or after its
    /// transition (or `i64::MIN`).
    first_ns: i64,
    /// The span's last nanosecond: one before the first whole second at or
    /// after the next transition (or `i64::MAX`). Below `first_ns` until
    /// the first lookup: an empty span.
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
        Self::of(zone.resolve())
    }

    /// A cache of `tz`'s offsets, with no span yet.
    fn of(tz: TimeZone) -> Self {
        Self {
            tz,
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
    /// saturating at the `i64` range. Within an offset of either end (the
    /// years 1677 and 2262) the sum is the end itself, so a time of day
    /// written from it there is fixed and wrong; no clock or fill comes
    /// near, and the format path stays on `i64`.
    #[inline]
    pub fn local_ns(&mut self, utc_ns: i64) -> i64 {
        let offset = i64::from(self.offset_at(utc_ns));
        utc_ns.saturating_add(offset * NS_PER_S)
    }

    /// The first whole second at or after the next transition after the
    /// span the last [`Self::offset_at`] landed in, in UTC nanoseconds:
    /// when a clock showing this zone must look again. `i64::MAX` when the
    /// zone has none in the `i64` range. Before the first lookup, `0`.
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

    /// Whether the zone is Jiff's unknown zone (`Etc/Unknown`), which reads
    /// as UTC: what [`Zone::Local`] resolves to when Jiff cannot read the
    /// system's zone (a `TZ` it cannot resolve, say). An app can flag such
    /// a clock; [`Self::iana_name`] alone cannot tell it from a `TZ` rule.
    #[must_use]
    pub fn is_unknown(&self) -> bool {
        self.tz.is_unknown()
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
        let at = timestamp(second, 0);
        self.offset_s = self.tz.to_offset(at).seconds();
        // Every whole second in the span reads `offset_s`: it runs from the
        // first whole second at or after the last transition at or before
        // `second` (`preceding` gives those strictly before its argument,
        // here one nanosecond past `second`), or from the `i64` range's
        // start when there is none inside it...
        self.first_ns = (self.tz.preceding(timestamp(second, 1)).next())
            .and_then(|t| ceil_second(t.timestamp()).checked_mul(NS_PER_S))
            .unwrap_or(i64::MIN);
        // ...to one before the first whole second at or after the first
        // transition after `second`, or to the range's end. A file with no
        // `TZ` footer breaks `following`'s contract past its last
        // transition: it gives that transition again, forever (so no
        // `find`), and the zone keeps that transition's offset for good.
        self.last_ns = (self.tz.following(at).next())
            .filter(|t| t.timestamp() > at)
            .and_then(|t| ceil_second(t.timestamp()).checked_mul(NS_PER_S))
            .map_or(i64::MAX, |ns| ns - 1);
        self.offset_s
    }
}

/// `second` and `nanos` as a Jiff timestamp: every second an `i64` of
/// nanoseconds reaches, plus one, is inside Jiff's range (years -9999 to
/// 9999).
fn timestamp(second: i64, nanos: i32) -> Timestamp {
    Timestamp::new(second, nanos).expect("an i64 of nanoseconds is inside Jiff's range")
}

/// The first whole second at or after `t`: when a transition at `t` shows,
/// since an instant is floored to its second before its offset is read.
fn ceil_second(t: Timestamp) -> i64 {
    t.as_second() + i64::from(t.subsec_nanosecond() > 0)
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
    /// 2027-01-01T00:00:00Z.
    const NEW_YEAR_2027: i64 = 1_798_761_600;
    /// 1960-01-01T00:00:00Z.
    const NEW_YEAR_1960: i64 = -315_619_200;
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
        assert_eq!(ny.next_change(), i64::MAX, "no transition follows");
        let lookups = ny.lookups();
        assert_eq!(ny.offset_at(i64::MAX), late);
        assert_eq!(ny.lookups(), lookups, "i64::MAX sits inside its span");
        assert_eq!(ny.local_ns(i64::MIN), i64::MIN, "saturates");
    }

    /// A `TZ` rule whose date runs past the year's end (here daylight time
    /// all year, a common idiom) ends at the year's last nanosecond, as
    /// Jiff clamps it. The cache shows the change from the next whole
    /// second, as the floor reads it, whichever side it reads first, and
    /// holds the second before it inside the year's span; before 1970 as
    /// after, where Jiff keeps the instant as a second rounded towards zero
    /// and a negative fraction. The control: Jiff's transition does fall
    /// one nanosecond before the new year.
    ///
    /// The `EST` it reads from the new year on is Jiff's divergence, not
    /// the right offset: tzcode and RFC 8536 (section 3.3.1) read this rule
    /// as daylight time all year, with no transition, where Jiff gives the
    /// new year's first five hours (00:00 to 05:00Z) standard time. The
    /// test pins where the cache puts a transition that falls between two
    /// seconds (from the next whole second on, both sides), through this
    /// rule because Jiff's clamp makes such a transition; if Jiff takes the
    /// standard's reading, the `EST` reads and the control change, and the
    /// rounding asserts need another way to make that transition.
    #[test]
    fn a_transition_between_two_seconds_shows_from_the_next() {
        let tz = TimeZone::posix("EST5EDT,0/0,J365/25").expect("a valid TZ rule");
        for new_year in [NEW_YEAR_2027, NEW_YEAR_1960] {
            across_the_year_end(&tz, new_year);
        }
    }

    /// [`a_transition_between_two_seconds_shows_from_the_next`] at the year
    /// that ends at `new_year` (in seconds).
    fn across_the_year_end(tz: &TimeZone, new_year: i64) {
        let end = (tz.preceding(timestamp(new_year, 0)).next())
            .expect("the year's end")
            .timestamp();
        assert_eq!(end, timestamp(new_year, -1), "control");
        // 400 ms into the year's last second.
        let last = (new_year - 1) * NS + 400_000_000;

        let mut new_year_first = OffsetCache::of(tz.clone());
        assert_eq!(new_year_first.offset_at(new_year * NS), EST);
        assert_eq!(
            new_year_first.offset_at(last),
            EDT,
            "outside the new year's span ({new_year})"
        );
        assert_eq!(new_year_first.next_change(), new_year * NS);
        assert_eq!(new_year_first.offset_at(new_year * NS), EST);
        assert_eq!(new_year_first.first_ns, new_year * NS);

        let mut last_second_first = OffsetCache::of(tz.clone());
        assert_eq!(last_second_first.offset_at(last), EDT);
        assert_eq!(last_second_first.next_change(), new_year * NS);
        let lookups = last_second_first.lookups();
        assert_eq!(last_second_first.offset_at(last + 500_000_000), EDT);
        assert_eq!(last_second_first.lookups(), lookups, "inside its span");
        assert_eq!(last_second_first.offset_at(new_year * NS), EST);
    }

    /// A minimal version-1 TZif file: types +01:00 (`AAA`) and +02:00
    /// (`BBB`), one transition at the epoch from the first to the second
    /// when `transition` (else none: `AAA` for good), and no `TZ` footer.
    fn v1_tzif(transition: bool) -> Vec<u8> {
        let mut file = b"TZif\0".to_vec();
        file.extend_from_slice(&[0; 15]);
        // isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt.
        for count in [0_u32, 0, 0, u32::from(transition), 2, 8] {
            file.extend_from_slice(&count.to_be_bytes());
        }
        if transition {
            file.extend_from_slice(&0_i32.to_be_bytes());
            file.push(1);
        }
        for (utoff, designation) in [(3600_i32, 0_u8), (7200, 4)] {
            file.extend_from_slice(&utoff.to_be_bytes());
            file.extend_from_slice(&[0, designation]);
        }
        file.extend_from_slice(b"AAA\0BBB\0");
        file
    }

    /// Past the last transition of a file with no `TZ` footer, the span
    /// runs to the range's end: Jiff runs once for it, and `next_change`
    /// says nothing follows (not the past transition). The control: Jiff's
    /// `following` gives that past transition there, again at each step
    /// (so a `find` past it would never end).
    #[test]
    fn a_file_with_no_footer_keeps_its_last_offset() {
        let tz = TimeZone::tzif("Test/NoFooter", &v1_tzif(true)).expect("a valid TZif file");
        let past = timestamp(1_000, 0);
        let given: Vec<Timestamp> = (tz.following(past).take(3))
            .map(|t| t.timestamp())
            .collect();
        assert_eq!(given, [timestamp(0, 0); 3], "control");

        let mut cache = OffsetCache::of(tz);
        assert_eq!(cache.offset_at(-NS), 3600);
        assert_eq!(cache.next_change(), 0);
        assert_eq!(cache.offset_at(1_000 * NS), 7200);
        assert_eq!(cache.next_change(), i64::MAX);
        assert_eq!(cache.offset_at(SPRING_2026 * NS), 7200);
        assert_eq!(cache.offset_at(i64::MAX), 7200);
        assert_eq!(cache.lookups(), 2, "one lookup a span");
    }

    /// A zone with no transition (UTC, a fixed offset, a footerless file
    /// with none) holds one span over the whole range: one lookup, and no
    /// change follows.
    #[test]
    fn a_zone_with_no_transition_holds_one_span() {
        let none = TimeZone::tzif("Test/NoTransition", &v1_tzif(false)).expect("a valid file");
        for (tz, offset) in [
            (TimeZone::UTC, 0),
            (TimeZone::fixed(jiff::tz::offset(-3)), -3 * 3600),
            (none, 3600),
        ] {
            let mut cache = OffsetCache::of(tz);
            for at in [i64::MIN, -NS, 0, SPRING_2026 * NS, i64::MAX] {
                assert_eq!(cache.offset_at(at), offset);
            }
            assert_eq!(cache.lookups(), 1);
            assert_eq!((cache.first_ns, cache.next_change()), (i64::MIN, i64::MAX));
        }
    }

    /// Jiff's unknown zone says so; a `TZ` rule, which has no name either,
    /// does not.
    #[test]
    fn the_unknown_zone_says_so() {
        let unknown = OffsetCache::of(TimeZone::unknown());
        assert!(unknown.is_unknown());
        let rule = OffsetCache::of(TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").expect("a rule"));
        assert_eq!((rule.iana_name(), rule.is_unknown()), (None, false));
        assert!(!OffsetCache::new(Zone::NewYork).is_unknown());
    }
}
