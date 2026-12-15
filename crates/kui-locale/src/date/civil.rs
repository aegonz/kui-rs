//! Civil dates and times in the proleptic Gregorian calendar, from a
//! count of days or a local instant, with integer arithmetic only.

use std::fmt;

/// Nanoseconds in a day.
const NS_PER_DAY: i64 = 86_400 * 1_000_000_000;

/// Days from 0000-03-01 to 1970-01-01: the days-to-civil algorithm counts
/// years from March, so a leap day ends its year.
const EPOCH_SHIFT: i64 = 719_468;

/// Days in a 400-year era.
const DAYS_PER_ERA: i64 = 146_097;

/// The latest year a [`CivilDate`] holds; the earliest is its negative.
/// Wide enough for any instant (an `i64` of nanoseconds spans 1677 to
/// 2262), narrow enough that a day count never overflows.
pub const MAX_YEAR: i32 = 999_999;

/// A day of the week, Sunday first: the order the OS's name lists keep.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Weekday {
    /// Sunday.
    Sunday,
    /// Monday.
    Monday,
    /// Tuesday.
    Tuesday,
    /// Wednesday.
    Wednesday,
    /// Thursday.
    Thursday,
    /// Friday.
    Friday,
    /// Saturday.
    Saturday,
}

impl Weekday {
    /// Every day, Sunday first.
    pub const ALL: [Self; 7] = [
        Self::Sunday,
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
    ];

    /// The day at `index` from Sunday, counted round the week.
    #[must_use]
    pub const fn from_sunday(index: i64) -> Self {
        Self::ALL[index.rem_euclid(7) as usize]
    }
}

/// A day of the proleptic Gregorian calendar: a year from
/// `-MAX_YEAR` to [`MAX_YEAR`] (year 0 is 1 BC), a month from 1 and a day
/// of that month from 1.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CivilDate {
    year: i32,
    month: u8,
    day: u8,
}

impl CivilDate {
    /// 1970-01-01, day 0.
    pub const EPOCH: Self = Self {
        year: 1970,
        month: 1,
        day: 1,
    };

    /// The date, if the month has that day and the year is in range.
    #[must_use]
    pub const fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        if year.unsigned_abs() > MAX_YEAR.unsigned_abs()
            || month == 0
            || month > 12
            || day == 0
            || day > days_in_month(year, month)
        {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// The date `days` after 1970-01-01 (before it when negative), if its
    /// year is in range.
    #[must_use]
    pub const fn from_days(days: i64) -> Option<Self> {
        // Past the range the year is out of it; checked first, so the
        // arithmetic below never overflows.
        if days.unsigned_abs() > 366 * MAX_YEAR.unsigned_abs() as u64 {
            return None;
        }
        let date = civil_from_days(days);
        if date.year.unsigned_abs() > MAX_YEAR.unsigned_abs() {
            return None;
        }
        Some(date)
    }

    /// Days from 1970-01-01 to this date: negative before it.
    #[must_use]
    pub const fn days(self) -> i64 {
        // H. Hinnant's days-from-civil.
        let year = self.year as i64 - (self.month <= 2) as i64;
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let month = self.month as i64;
        let day_of_year =
            (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + self.day as i64 - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * DAYS_PER_ERA + day_of_era - EPOCH_SHIFT
    }

    /// The year: 0 is 1 BC, -1 is 2 BC.
    #[must_use]
    pub const fn year(self) -> i32 {
        self.year
    }

    /// The month, 1 to 12.
    #[must_use]
    pub const fn month(self) -> u8 {
        self.month
    }

    /// The day of the month, from 1.
    #[must_use]
    pub const fn day(self) -> u8 {
        self.day
    }

    /// The day of the week (1970-01-01 was a Thursday).
    #[must_use]
    pub const fn weekday(self) -> Weekday {
        Weekday::from_sunday(self.days() + 4)
    }
}

impl fmt::Debug for CivilDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// A date and a time of day, with no zone: what a clock on the wall shows.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CivilDateTime {
    date: CivilDate,
    hour: u8,
    minute: u8,
    second: u8,
    nanos: u32,
}

impl CivilDateTime {
    /// The date at the time of day, if each field is in range (a second of
    /// 60 is not: a leap second shows as 59).
    #[must_use]
    pub const fn new(
        date: CivilDate,
        hour: u8,
        minute: u8,
        second: u8,
        nanos: u32,
    ) -> Option<Self> {
        if hour > 23 || minute > 59 || second > 59 || nanos > 999_999_999 {
            return None;
        }
        Some(Self {
            date,
            hour,
            minute,
            second,
            nanos,
        })
    }

    /// The civil time `local_ns` nanoseconds after local midnight of
    /// 1970-01-01: an instant already moved into the zone, as kui-time's
    /// `OffsetCache::local_ns` gives it.
    #[must_use]
    pub const fn from_local_ns(local_ns: i64) -> Self {
        let days = local_ns.div_euclid(NS_PER_DAY);
        let of_day = local_ns.rem_euclid(NS_PER_DAY);
        let seconds = of_day / 1_000_000_000;
        Self {
            // An `i64` of nanoseconds is within 300 years of 1970.
            date: civil_from_days(days),
            hour: (seconds / 3_600) as u8,
            minute: (seconds / 60 % 60) as u8,
            second: (seconds % 60) as u8,
            nanos: (of_day % 1_000_000_000) as u32,
        }
    }

    /// The civil time at `unix_ns` (nanoseconds since 1970-01-01 UTC) in a
    /// zone `offset_s` seconds east of UTC; saturating at the `i64` range,
    /// as kui-time's `local_ns` does.
    #[must_use]
    pub const fn from_unix_ns(unix_ns: i64, offset_s: i32) -> Self {
        Self::from_local_ns(unix_ns.saturating_add(offset_s as i64 * 1_000_000_000))
    }

    /// The date.
    #[must_use]
    pub const fn date(self) -> CivilDate {
        self.date
    }

    /// The hour, 0 to 23.
    #[must_use]
    pub const fn hour(self) -> u8 {
        self.hour
    }

    /// The minute, 0 to 59.
    #[must_use]
    pub const fn minute(self) -> u8 {
        self.minute
    }

    /// The second, 0 to 59.
    #[must_use]
    pub const fn second(self) -> u8 {
        self.second
    }

    /// The nanoseconds past the second.
    #[must_use]
    pub const fn nanos(self) -> u32 {
        self.nanos
    }
}

impl fmt::Debug for CivilDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?}T{:02}:{:02}:{:02}.{:09}",
            self.date, self.hour, self.minute, self.second, self.nanos
        )
    }
}

/// Whether `year` has a 29 February.
const fn is_leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// The days in `month` (1 to 12) of `year`.
pub(crate) const fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// H. Hinnant's civil-from-days: the date `days` after 1970-01-01, for a
/// count whose year fits an `i32`.
const fn civil_from_days(days: i64) -> CivilDate {
    let z = days + EPOCH_SHIFT;
    let era = z.div_euclid(DAYS_PER_ERA);
    let day_of_era = z - era * DAYS_PER_ERA;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    };
    let year = year_of_era + era * 400 + (month <= 2) as i64;
    CivilDate {
        year: year as i32,
        month: month as u8,
        day: day as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_round_trip_across_eras_and_leap_days() {
        // Every day of 1600-2400 and the range's ends, both ways.
        let first = CivilDate::new(1600, 1, 1).unwrap().days();
        let last = CivilDate::new(2400, 12, 31).unwrap().days();
        let mut previous: Option<CivilDate> = None;
        for days in first..=last {
            let date = CivilDate::from_days(days).unwrap();
            assert_eq!(date.days(), days, "{date:?}");
            assert_eq!(
                CivilDate::new(date.year(), date.month(), date.day()),
                Some(date)
            );
            if let Some(p) = previous {
                assert!(p < date, "{p:?} {date:?}");
            }
            previous = Some(date);
        }
        assert_eq!(CivilDate::from_days(0), Some(CivilDate::EPOCH));
        assert_eq!(CivilDate::new(2000, 3, 1).unwrap().days(), 11_017);
        assert_eq!(CivilDate::new(2024, 2, 29).unwrap().days(), 19_782);
        assert_eq!(CivilDate::new(1900, 2, 29), None);
        assert_eq!(CivilDate::new(2000, 2, 30), None);
        assert_eq!(CivilDate::new(2026, 4, 31), None);
        assert_eq!(CivilDate::new(2026, 13, 1), None);
        for year in [MAX_YEAR, -MAX_YEAR] {
            for (month, day) in [(1, 1), (12, 31)] {
                let date = CivilDate::new(year, month, day).unwrap();
                assert_eq!(CivilDate::from_days(date.days()), Some(date));
            }
        }
        assert_eq!(CivilDate::new(MAX_YEAR + 1, 1, 1), None);
        let past = CivilDate::new(MAX_YEAR, 12, 31).unwrap().days() + 1;
        let before = CivilDate::new(-MAX_YEAR, 1, 1).unwrap().days() - 1;
        assert_eq!(CivilDate::from_days(past), None);
        assert_eq!(CivilDate::from_days(before), None);
        assert_eq!(CivilDate::from_days(i64::MAX), None);
        assert_eq!(CivilDate::from_days(i64::MIN), None);
    }

    /// Before Christ the count goes on: year 0 is 1 BC and leap, as are −4
    /// and −400 (not −1 or −100), and 1 BC's last day is the day before
    /// AD 1's first, a Monday.
    #[test]
    fn years_before_christ_continue_the_count() {
        for (year, leap) in [
            (0, true),
            (-4, true),
            (-400, true),
            (-1, false),
            (-100, false),
        ] {
            assert_eq!(CivilDate::new(year, 2, 29).is_some(), leap, "{year}");
        }
        let last_bc = CivilDate::new(0, 12, 31).unwrap();
        let first_ad = CivilDate::new(1, 1, 1).unwrap();
        assert_eq!(first_ad.days() - last_bc.days(), 1);
        assert_eq!(first_ad.weekday(), Weekday::Monday);
        assert_eq!(last_bc.weekday(), Weekday::Sunday);
        // Every day from 401 BC to AD 1, both ways and in order.
        let first = CivilDate::new(-400, 1, 1).unwrap().days();
        let mut previous: Option<CivilDate> = None;
        for days in first..=first_ad.days() {
            let date = CivilDate::from_days(days).unwrap();
            assert_eq!(date.days(), days, "{date:?}");
            assert_eq!(
                CivilDate::new(date.year(), date.month(), date.day()),
                Some(date)
            );
            if let Some(p) = previous {
                assert!(p < date, "{p:?} {date:?}");
                assert_eq!(date.weekday(), Weekday::from_sunday(p.weekday() as i64 + 1));
            }
            previous = Some(date);
        }
    }

    #[test]
    fn weekdays_and_times_of_day() {
        assert_eq!(CivilDate::EPOCH.weekday(), Weekday::Thursday);
        assert_eq!(
            CivilDate::new(2026, 12, 15).unwrap().weekday(),
            Weekday::Tuesday
        );
        assert_eq!(
            CivilDate::new(1969, 12, 28).unwrap().weekday(),
            Weekday::Sunday
        );
        let at = CivilDateTime::from_local_ns(-1);
        assert_eq!(at.date(), CivilDate::new(1969, 12, 31).unwrap());
        assert_eq!(
            (at.hour(), at.minute(), at.second(), at.nanos()),
            (23, 59, 59, 999_999_999)
        );
        // 2026-03-09 04:30 UTC is 23:30 the day before five hours west.
        let utc = CivilDate::new(2026, 3, 9).unwrap().days() * NS_PER_DAY + 16_200 * 1_000_000_000;
        let west = CivilDateTime::from_unix_ns(utc, -5 * 3_600);
        assert_eq!(west.date(), CivilDate::new(2026, 3, 8).unwrap());
        assert_eq!((west.hour(), west.minute()), (23, 30));
        assert_eq!(CivilDateTime::from_unix_ns(utc, 0).date().day(), 9);
        // The `i64` range's ends.
        assert_eq!(CivilDateTime::from_local_ns(i64::MAX).date().year(), 2262);
        assert_eq!(CivilDateTime::from_local_ns(i64::MIN).date().year(), 1677);
        assert_eq!(
            CivilDateTime::from_unix_ns(i64::MAX, 3_600).date().year(),
            2262
        );
        let date = CivilDate::EPOCH;
        assert_eq!(CivilDateTime::new(date, 24, 0, 0, 0), None);
        assert_eq!(CivilDateTime::new(date, 0, 0, 60, 0), None);
        assert_eq!(CivilDateTime::new(date, 0, 0, 0, 1_000_000_000), None);
    }
}
