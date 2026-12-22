//! The OS's side of the locale route (macOS).
//!
//! Today's date, when it ends and the system time zone ([`read_today`]),
//! the notice that the clock was set ([`ClockSetObserver`]), and the reads
//! the route's thread makes ([`OsReads`]).

use std::ptr::NonNull;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use block2_06::RcBlock;
use kui_locale::{CivilDate, Locale};
use objc2_06::rc::{Retained, autoreleasepool};
use objc2_06::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation_03::{
    NSCalendar, NSCalendarIdentifierGregorian, NSCalendarOptions, NSCalendarUnit, NSDate,
    NSNotification, NSNotificationCenter, NSSystemClockDidChangeNotification, NSTimeZone,
};

use super::locale_route::{LocaleKinds, LocaleReads, LocaleRoute, ZoneKey};
use super::locale_source::read_locale;
use super::wall_timer::WallTimer;
use crate::ns_string::utf8_of;

/// Observes the OS's notice that the system clock was set, by hand or by
/// the time service (`NSSystemClockDidChangeNotification`).
///
/// It calls `on_set` on the thread that posted the notice (`queue: nil`:
/// the call only wakes the route's reader). Dropping it removes it.
pub struct ClockSetObserver {
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl ClockSetObserver {
    /// Start observing (type doc).
    #[must_use]
    pub fn new(on_set: impl Fn() + Send + Sync + 'static) -> Self {
        let center = NSNotificationCenter::defaultCenter();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| on_set());
        // SAFETY: the name is an immutable Foundation static; the block
        // captures only a `Send + Sync` closure, may run on any thread (no
        // queue), and the center copies it.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSSystemClockDidChangeNotification),
                None,
                None,
                &block,
            )
        };
        Self { center, token }
    }
}

impl Drop for ClockSetObserver {
    fn drop(&mut self) {
        // SAFETY: `token` is one `self.center` returned.
        unsafe { self.center.removeObserver(self.token.as_ref()) };
    }
}

/// The Gregorian calendar in `zone`.
fn gregorian(zone: &NSTimeZone) -> Retained<NSCalendar> {
    // SAFETY: `NSCalendarIdentifierGregorian` is an immutable Foundation
    // static.
    let gregorian = unsafe { NSCalendarIdentifierGregorian };
    let calendar = NSCalendar::calendarWithIdentifier(gregorian)
        .expect("Foundation has the Gregorian calendar");
    calendar.setTimeZone(zone);
    calendar
}

/// What [`read_today`] read, all of it at one instant and in one zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TodayRead {
    /// Today in the system time zone.
    pub date: CivilDate,
    /// When that day ends there, by the OS's calendar: a day a clock change
    /// makes 23 or 25 hours long ends when it ends. `None` if the OS gives
    /// no next day.
    pub ends: Option<SystemTime>,
    /// The zone's key.
    pub zone: ZoneKey,
}

/// Today in the system time zone, when it ends, and that zone.
///
/// The zone is keyed by its name's hash and its rules' hash ([`ZoneKey`]):
/// the zone's time zone data as the OS holds it, or, if the OS gives none,
/// its offset from UTC now. The OS's cached system zone is reset first, so
/// a zone changed since the last read is the one read. The route's thread
/// calls it.
#[must_use]
pub fn read_today() -> TodayRead {
    read_today_at(SystemTime::now())
}

/// [`read_today`] as if the clock read `now`.
fn read_today_at(now: SystemTime) -> TodayRead {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    autoreleasepool(|_| {
        NSTimeZone::resetSystemTimeZone();
        let zone = NSTimeZone::systemTimeZone();
        let now = NSDate::dateWithTimeIntervalSince1970(since.as_secs_f64());
        let (date, ends) = day_at(&zone, &now);
        let name = utf8_of(&zone.name(), |text| fnv1a(text.as_bytes())).unwrap_or(0);
        let tz_rules = zone.data();
        let rules = if tz_rules.is_empty() {
            let offset_s = zone.secondsFromGMTForDate(&now);
            fnv1a(&offset_s.to_le_bytes())
        } else {
            fnv1a(&tz_rules.to_vec())
        };
        TodayRead {
            date,
            ends,
            zone: ZoneKey { name, rules },
        }
    })
}

/// The day `now` falls on in `zone`, and when it ends.
fn day_at(zone: &NSTimeZone, now: &NSDate) -> (CivilDate, Option<SystemTime>) {
    let calendar = gregorian(zone);
    let part = |unit| calendar.component_fromDate(unit, now);
    let date = CivilDate::new(
        i32::try_from(part(NSCalendarUnit::Year)).unwrap_or(1970),
        u8::try_from(part(NSCalendarUnit::Month)).unwrap_or(1),
        u8::try_from(part(NSCalendarUnit::Day)).unwrap_or(1),
    )
    .unwrap_or(CivilDate::EPOCH);
    (date, next_day(&calendar, now))
}

/// When the day after `now`'s starts in `calendar`'s zone.
fn next_day(calendar: &NSCalendar, now: &NSDate) -> Option<SystemTime> {
    let next = calendar.dateByAddingUnit_value_toDate_options(
        NSCalendarUnit::Day,
        1,
        &calendar.startOfDayForDate(now),
        NSCalendarOptions::empty(),
    )?;
    let start_s = calendar.startOfDayForDate(&next).timeIntervalSince1970();
    Some(UNIX_EPOCH + Duration::try_from_secs_f64(start_s).ok()?)
}

/// FNV-1a over `bytes`: a zone name's key, or its rules'.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The OS's answers to the locale route.
///
/// [`read_locale`]'s locale (the current one, with the user's overrides),
/// [`read_today`]'s date and zone, a wall-clock timer at the day's end, and
/// `on_zone` when the zone moved (the runner's clock refresh).
pub struct OsReads {
    on_zone: Box<dyn FnMut() + Send>,
    /// Made at the first read of today.
    day_timer: Option<WallTimer>,
    /// When the day last read ends: from that read, as a midnight between
    /// it and a second look at the clock would set the timer a day late.
    day_ends: Option<SystemTime>,
    /// The clock, looked at once for each read of today.
    now: Box<dyn FnMut() -> SystemTime + Send>,
}

impl OsReads {
    /// The OS's answers, calling `on_zone` when the system zone moved.
    #[must_use]
    pub fn new(on_zone: impl FnMut() + Send + 'static) -> Self {
        Self {
            on_zone: Box::new(on_zone),
            day_timer: None,
            day_ends: None,
            now: Box::new(SystemTime::now),
        }
    }
}

impl LocaleReads for OsReads {
    fn locale(&mut self) -> Locale {
        read_locale(None).locale
    }

    fn today(&mut self) -> (CivilDate, ZoneKey) {
        let read = read_today_at((self.now)());
        self.day_ends = read.ends;
        (read.date, read.zone)
    }

    fn watch_day_end(&mut self, route: &LocaleRoute) {
        if self.day_timer.is_none() {
            let route = route.clone();
            self.day_timer = WallTimer::new(move || {
                tracing::info!("the day's end: reading today again");
                route.kick(LocaleKinds::DAY);
            });
        }
        if let (Some(timer), Some(at)) = (&self.day_timer, self.day_ends) {
            timer.set(at);
        } else {
            tracing::warn!(
                "no timer for the day's end: today changes only when a window shows again"
            );
        }
    }

    fn zone_moved(&mut self) {
        (self.on_zone)();
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use objc2_foundation_03::NSString;

    use super::*;

    /// Today reads a real date in the system zone, and two reads in a row
    /// key the same zone, both halves: an unchanged zone moves nothing.
    #[test]
    fn today_reads_a_date_and_a_steady_zone() {
        let read = read_today();
        assert!(read.date.year() >= 2026, "{read:?}");
        assert_eq!(read_today().zone, read.zone);
        assert_ne!(
            read.zone.rules,
            fnv1a(&[]),
            "the zone has data or an offset"
        );
        let ends = read.ends.expect("today ends");
        assert!(
            ends <= SystemTime::now() + Duration::from_hours(26),
            "{ends:?}"
        );
    }

    #[test]
    fn a_zone_name_keys_by_its_text() {
        assert_eq!(fnv1a(b"Europe/Berlin"), fnv1a(b"Europe/Berlin"));
        assert_ne!(fnv1a(b"Europe/Berlin"), fnv1a(b"Asia/Tokyo"));
    }

    /// A day ends at the zone's own midnight, on the days a clock change
    /// makes short and long too: a second before it the day is still the
    /// one read, and at it another. The instants are UTC seconds; the
    /// zone's rules are the OS's.
    #[test]
    fn a_day_ends_at_the_zones_midnight() {
        const HOUR: u64 = 3600;
        for (zone, utc_s, left_s) in [
            // 2026-07-04 22:30 in Berlin (UTC+2).
            ("Europe/Berlin", 1_783_197_000.0, HOUR + HOUR / 2),
            // 2026-03-29 00:00 in Berlin: the clocks go forward at 02:00.
            ("Europe/Berlin", 1_774_738_800.0, 23 * HOUR),
            // 2026-10-25 00:00 in Berlin: the clocks go back at 03:00.
            ("Europe/Berlin", 1_792_879_200.0, 25 * HOUR),
            // 2026-07-04 23:59:59 in Tokyo (UTC+9).
            ("Asia/Tokyo", 1_783_177_199.0, 1),
        ] {
            let name = NSString::from_str(zone);
            let zone = NSTimeZone::timeZoneWithName(&name).expect("a zone the OS has");
            let now = NSDate::dateWithTimeIntervalSince1970(utc_s);
            let end = Duration::from_secs_f64(utc_s) + Duration::from_secs(left_s);
            let (date, ends) = day_at(&zone, &now);
            assert_eq!(ends, Some(UNIX_EPOCH + end), "{name} at {utc_s}");
            let midnight_s = end.as_secs_f64();
            let on = |s| day_at(&zone, &NSDate::dateWithTimeIntervalSince1970(s)).0;
            assert_eq!(
                on(midnight_s - 1.0),
                date,
                "{name}: a second before its end"
            );
            assert_ne!(on(midnight_s), date, "{name}: at its end");
        }
    }

    /// The end kept for the timer is that of the day read, on a clock that
    /// passes midnight right after the read: taken from a second look, it
    /// would be the next midnight, and the day just begun would show as
    /// yesterday until then.
    #[test]
    fn a_midnight_right_after_the_read_is_the_end_it_keeps() {
        let midnight = read_today().ends.expect("today ends");
        let mut looks = [
            midnight - Duration::from_millis(500),
            midnight + Duration::from_millis(500),
        ]
        .into_iter();
        let mut reads = OsReads::new(|| {});
        reads.now = Box::new(move || looks.next().expect("one look for each read"));
        let (before, _) = reads.today();
        assert_eq!(reads.day_ends, Some(midnight));
        let (after, _) = reads.today();
        assert_ne!(after, before);
        assert!(reads.day_ends > Some(midnight), "{:?}", reads.day_ends);
    }

    /// A clock set kicks once for each notice, and none after the drop. The
    /// notice is posted by hand: the test sets no clock.
    #[test]
    fn a_clock_set_reaches_the_observer_until_it_drops() {
        let (sent, got) = std::sync::mpsc::channel();
        let observer = ClockSetObserver::new(move || {
            let _ = sent.send(());
        });
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: a name the OS posts; no object, no user info.
        let post = || unsafe {
            center.postNotificationName_object(NSSystemClockDidChangeNotification, None);
        };
        post();
        assert_eq!(got.try_iter().count(), 1);
        drop(observer);
        post();
        assert_eq!(got.try_iter().count(), 0, "a notice after the drop");
    }
}
