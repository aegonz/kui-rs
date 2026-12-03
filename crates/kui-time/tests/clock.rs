//! A clock's read, end to end: a UTC instant through a zone's
//! [`OffsetCache`] and [`TimeFmt`], byte-exact, on main's floor cases (New
//! York's 1883 transition, one nanosecond before it and at it) and across
//! both 2026 DST changes.

use kui_time::{Meridiem, OffsetCache, TIME_BYTES, TimeFmt, Zone};

const NS: i64 = 1_000_000_000;

fn shown(cache: &mut OffsetCache, f: TimeFmt, utc_ns: i64) -> (String, Meridiem) {
    let mut out = [0; TIME_BYTES];
    let (len, meridiem) = f.write(cache.local_ns(utc_ns), &mut out);
    (
        std::str::from_utf8(&out[..len]).expect("ASCII").to_owned(),
        meridiem,
    )
}

/// Main's case (`7a1aa154a`): one nanosecond before New York's 1883
/// transition reads local mean time, -4:56:02, at 12:03:57.999999999; the
/// transition itself reads EST at noon. A lookup that truncated the
/// instant towards zero would read EST for both and show 11:59:59.999.
#[test]
fn new_york_1883_floors_both_sides() {
    let transition = -2_717_650_800 * NS;
    let mut ny = OffsetCache::new(Zone::NewYork);
    let f = TimeFmt::COLUMN;
    assert_eq!(shown(&mut ny, f, transition - 1).0, "12:03:57.999");
    assert_eq!(shown(&mut ny, f, transition).0, "12:00:00.000");
    assert_eq!(
        shown(&mut ny, TimeFmt { hour12: true, ..f }, transition),
        ("12:00:00.000".to_owned(), Meridiem::Pm)
    );
}

/// Spring forward skips 02:00-02:59; fall back shows 01:00-01:59 twice.
#[test]
fn new_york_2026_both_ways() {
    let spring = 1_772_953_200 * NS;
    let fall = 1_793_512_800 * NS;
    let mut ny = OffsetCache::new(Zone::NewYork);
    let f = TimeFmt::COLUMN;
    assert_eq!(shown(&mut ny, f, spring - 1).0, "01:59:59.999");
    assert_eq!(shown(&mut ny, f, spring).0, "03:00:00.000");
    assert_eq!(shown(&mut ny, f, fall - 1).0, "01:59:59.999");
    assert_eq!(shown(&mut ny, f, fall).0, "01:00:00.000");
    assert_eq!(ny.next_change(), 1_805_007_600 * NS, "2027-03-14T07:00Z");
}
