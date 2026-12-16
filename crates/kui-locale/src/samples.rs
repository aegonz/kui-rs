//! The sample set: the values the OS formats for a fixture's goldens, so
//! the formats derived from [`RawFacts`] can be checked
//! against the OS's own output on any platform.
//!
//! **The sample rule.** The OS formats doubles, KUI exact decimals. Every
//! number here has at most 15 significant digits (the OS reads a double as
//! a decimal of about that many), and every rounding tie in it is exact in
//! binary (x.5, x.25, x.125), so the OS's double arithmetic and exact
//! arithmetic give the same digits. No number rounds to zero (KUI's sign
//! rule for a rounded zero is its own).
//!
//! **Golden keys.** A fixture names the OS's output for each sample by a
//! key: `golden.decimal.<i>` ([`NUMBERS`]), `golden.percent.<i>`
//! ([`PERCENTS`]), `golden.money.<code>.<i>` and
//! `golden.accounting.<code>.<i>` ([`MONEY`] in each of [`MONEY_CODES`] and
//! the locale's own currency, at the currency's own decimals), and
//! `golden.<form>.<i>` ([`DATES`] in each form of [`DATE_STYLES`] and
//! `tpl.<template>` of [`TEMPLATES`]) and `golden.range.<skeleton>.<i>`
//! ([`HELD_OUT_RANGES`] in each of [`RANGE_SKELETONS`]), `<i>` counting
//! from 0. A later sample is added at a list's end, so the keys before it
//! keep their meaning.

use crate::{
    CivilDate, CivilDateTime, Currency, DateForm, Fallbacks, Fixed, Fmt, Locale, RawFacts, date,
};

/// A number and the decimals it is shown with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NumberSample {
    /// The number.
    pub value: Fixed,
    /// The decimals shown, fewest and most alike.
    pub decimals: u8,
}

const fn n(raw: i64, scale: u8, decimals: u8) -> NumberSample {
    NumberSample {
        value: Fixed::new(raw, scale),
        decimals,
    }
}

/// The decimal style's samples.
///
/// Zero, signs, the grouping cases (four digits, where a minimum grouping
/// of two leaves them ungrouped, five, seven), half-even ties both ways, 15
/// significant digits, then rounding off a tie (2.1251, 2.126 and 2.124 at
/// two decimals) and a carry into a new group (999.5 and -99.5 at none).
pub const NUMBERS: [NumberSample; 20] = [
    n(0, 0, 0),
    n(7, 0, 0),
    n(-7, 0, 0),
    n(1_234, 0, 0),
    n(12_345, 0, 0),
    n(1_234_567, 0, 0),
    n(-123_456_789, 2, 2),
    n(5, 1, 2),
    n(12_345, 1, 1),
    n(2_125, 3, 2),
    n(-2_375, 3, 2),
    n(125, 1, 0),
    n(135, 1, 0),
    n(123_456_789_012_345, 3, 3),
    n(999_999_999_999_999, 0, 0),
    n(21_251, 4, 2),
    n(2_126, 3, 2),
    n(2_124, 3, 2),
    n(9_995, 1, 0),
    n(-995, 1, 0),
];

/// The percent style's samples, as ratios (0.125 shows as 12.5 %), with
/// the decimals of the percentage shown.
///
/// The last two round (12.346 % at one decimal, and 123,456.78 %, grouped
/// twice where a secondary group size differs). No ties: the OS multiplies
/// a double by 100 first.
pub const PERCENTS: [NumberSample; 8] = [
    n(0, 0, 0),
    n(125, 3, 1),
    n(-5, 1, 0),
    n(1, 0, 0),
    n(12_345, 3, 1),
    n(525, 4, 2),
    n(12_346, 5, 1),
    n(12_345_678, 4, 1),
];

/// The money styles' samples, each shown at its currency's own decimals:
/// 1234.5 is a tie at none (the yen), 1.126 rounds at two and none, and
/// the last has 15 significant digits (1,234,567,890,123.45).
pub const MONEY: [Fixed; 7] = [
    Fixed::new(0, 0),
    Fixed::new(12_345, 1),
    Fixed::new(-12_345, 1),
    Fixed::new(1_000_000, 0),
    Fixed::new(-75, 2),
    Fixed::new(1_126, 3),
    Fixed::new(123_456_789_012_345, 2),
];

/// The currencies the money samples are shown in, besides the locale's
/// own: two decimals, none (JPY) and three (KWD), a symbol of letters
/// (CHF) and the Indian grouping's own (INR).
pub const MONEY_CODES: [&str; 7] = ["USD", "EUR", "GBP", "JPY", "CHF", "INR", "KWD"];

/// A proleptic Gregorian date and time of day, read in UTC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Civil {
    /// The year.
    pub year: i32,
    /// The month, 1 to 12.
    pub month: u8,
    /// The day of the month, from 1.
    pub day: u8,
    /// The hour, 0 to 23.
    pub hour: u8,
    /// The minute.
    pub minute: u8,
    /// The second.
    pub second: u8,
}

impl Civil {
    /// Seconds since 1970-01-01 00:00:00 UTC.
    #[must_use]
    pub const fn unix_seconds(self) -> i64 {
        // Days from civil (H. Hinnant): years from March, so a leap day
        // ends its year.
        let year = self.year as i64 - (self.month <= 2) as i64;
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let month = self.month as i64;
        let day_of_year =
            (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + self.day as i64 - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era * 146_097 + day_of_era - 719_468;
        days * 86_400 + self.hour as i64 * 3_600 + self.minute as i64 * 60 + self.second as i64
    }
}

const fn at(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Civil {
    Civil {
        year,
        month,
        day,
        hour,
        minute,
        second,
    }
}

/// The dates every date and time form is sampled at.
///
/// Every month, every weekday, one- and two-digit days and months,
/// mornings and evenings, and a year whose last two digits start with a
/// zero (2005), so a two-digit year shows its padding.
pub const DATES: [Civil; 13] = [
    at(2026, 1, 15, 9, 5, 7),
    at(2026, 2, 1, 21, 45, 30),
    at(2026, 3, 9, 0, 0, 0),
    at(2026, 4, 21, 12, 0, 59),
    at(2026, 5, 6, 23, 59, 1),
    at(2026, 6, 19, 1, 2, 3),
    at(2026, 7, 4, 13, 14, 15),
    at(2026, 8, 31, 11, 59, 59),
    at(2026, 9, 10, 18, 30, 0),
    at(2026, 10, 3, 6, 7, 8),
    at(2026, 11, 24, 15, 16, 17),
    at(2026, 12, 27, 10, 20, 40),
    at(2005, 8, 6, 7, 3, 9),
];

/// A date or time style of the OS's formatters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    /// Not shown.
    None,
    /// The short style.
    Short,
    /// The medium style.
    Medium,
    /// The long style.
    Long,
    /// The full style.
    Full,
}

/// The date and time styles sampled, by form name.
///
/// The date in each style with no time, the time in two with no date, and a
/// date and a time together in two, whose join (`{1}, {0}`,
/// `{1} 'um' {0}`) is the locale's.
pub const DATE_STYLES: [(&str, Style, Style); 8] = [
    ("date.short", Style::Short, Style::None),
    ("date.medium", Style::Medium, Style::None),
    ("date.long", Style::Long, Style::None),
    ("date.full", Style::Full, Style::None),
    ("time.short", Style::None, Style::Short),
    ("time.medium", Style::None, Style::Medium),
    ("datetime.short", Style::Short, Style::Short),
    ("datetime.medium", Style::Medium, Style::Short),
];

/// The templates whose patterns the OS chooses for the locale (`j` is the
/// locale's own hour, 12- or 24-hour), one for each date form a later
/// reader needs. Their form name is `tpl.<template>`.
pub const TEMPLATES: [&str; 12] = [
    "yMd", "yMMMd", "MMMd", "MMMMd", "yMMM", "yMMMM", "y", "EEE", "EEEMMMd", "EEEE", "jm", "jms",
];

/// The days from today read as named words where the locale has a name.
pub const RELATIVE_NAMED: [i8; 5] = [-2, -1, 0, 1, 2];

/// The days from today read as numeric words: 1 to 30 back and forward,
/// ascending (-30 to -1, then 1 to 30), the order a fixture keeps them in.
pub const RELATIVE_DAYS: [i8; 60] = {
    let mut out = [0_i8; 60];
    let mut i = 0;
    while i < 30 {
        out[i] = i as i8 - 30;
        out[30 + i] = i as i8 + 1;
        i += 1;
    }
    out
};

/// The interval skeletons whose OS output is read for [`RANGES`] and
/// [`HELD_OUT_RANGES`].
pub const RANGE_SKELETONS: [&str; 3] = ["yMMMd", "yMd", "MMMd"];

/// The date ranges whose OS output the raw facts keep: the ones interval
/// patterns are recovered from.
///
/// Within one month, one year, and across years, the last from just after
/// midnight to just before (UTC), so a range read in any other zone shows
/// another day. Every day and month is one digit, and within a pair the
/// days differ from each other and from the months, so the output shows
/// whether each is padded and which is which. Each pair has a month whose
/// Russian short forms differ between a date and a name alone (`марта`,
/// `март`: March, May, June, July), so it shows which form a pattern
/// takes, and the last ends in February, which Russian and German shorten
/// (`февр.`, `Feb.`), so it shows the month's width.
pub const RANGES: [(Civil, Civil); 3] = [
    (at(2026, 3, 2, 12, 0, 0), at(2026, 3, 9, 12, 0, 0)),
    (at(2026, 5, 4, 12, 0, 0), at(2026, 7, 8, 12, 0, 0)),
    (at(2025, 7, 3, 0, 30, 0), at(2026, 2, 8, 23, 30, 0)),
];

/// Date ranges the raw facts do not keep, whose OS output is a golden
/// (`golden.range.<skeleton>.<i>`).
///
/// What patterns recovered from [`RANGES`] are checked against. Two-digit
/// days and months, the three
/// kinds of [`RANGES`] again (the last across midnight in UTC), one day
/// (the OS shows a single date), one-digit months with two-digit days, and
/// years in the 2000s.
pub const HELD_OUT_RANGES: [(Civil, Civil); 7] = [
    (at(2026, 1, 15, 12, 0, 0), at(2026, 1, 20, 12, 0, 0)),
    (at(2026, 1, 15, 12, 0, 0), at(2026, 3, 9, 12, 0, 0)),
    (at(2025, 12, 27, 0, 30, 0), at(2026, 1, 15, 23, 30, 0)),
    (at(2026, 6, 5, 9, 0, 0), at(2026, 6, 5, 17, 0, 0)),
    (at(2026, 3, 21, 12, 0, 0), at(2026, 5, 30, 12, 0, 0)),
    (at(2026, 10, 1, 12, 0, 0), at(2026, 11, 30, 12, 0, 0)),
    (at(2008, 9, 1, 12, 0, 0), at(2009, 2, 3, 12, 0, 0)),
];

/// The self-check (design note §3.3): the fallbacks a host forces with
/// [`Locale::from_raw_with`].
///
/// They are the number styles and the date and time forms whose output
/// from `locale` differs from the OS's `golden` (by golden key, without the
/// `golden.` prefix) for any sample.
///
/// `locale` is `raw`'s, derived with `taken`. What a named fallback
/// already explains is left be: a style or form that fell back; every
/// number style when the digits fell back, the money styles when the
/// marks did, and the decimal and percent styles too unless their own
/// pair of marks derived; every form when the digits fell back; and a
/// form whose pattern took a fallback in place (a flexible day period as
/// AM or PM, a dropped field), which a second fault in that form would
/// hide. A key with no golden is not compared. Ranges and relative words
/// are not checked here.
///
/// The clocks agree: a forced form with a clock (the time, the time with
/// seconds, the date and time) forces the others with it, so the app
/// never writes one time in the 12-hour clock and another in ISO 8601's.
#[must_use]
pub fn check<'g>(
    raw: &RawFacts,
    locale: &Locale,
    taken: Fallbacks,
    golden: &dyn Fn(&str) -> Option<&'g str>,
) -> Fallbacks {
    let mut differ = Fallbacks::NONE;
    let same = |key: String, out: &dyn std::fmt::Display| {
        golden(&key).is_none_or(|want| out.to_string() == want)
    };
    // The numbers' own marks derived even when the money pair did not (a
    // money decimal mark a figure cannot hold takes the numbers' marks).
    let numbers_marks = raw.decimal.chars().eq([locale.decimal()])
        && (raw.grouping.chars().eq([locale.grouping()])
            || (raw.grouping.is_empty() && locale.grouping() == '\0'));
    if !taken.contains(Fallbacks::DIGITS) && (!taken.contains(Fallbacks::MARKS) || numbers_marks) {
        for (key, list, fallback, percent) in [
            ("decimal", &NUMBERS[..], Fallbacks::DECIMAL, false),
            ("percent", &PERCENTS[..], Fallbacks::PERCENT, true),
        ] {
            let differs = !taken.contains(fallback)
                && list.iter().enumerate().any(|(i, s)| {
                    let fmt = if percent {
                        Fmt::percent(s.value)
                    } else {
                        Fmt::number(s.value)
                    };
                    let fmt = fmt.decimals(s.decimals, s.decimals);
                    !same(format!("{key}.{i}"), &fmt.figure(locale))
                });
            if differs {
                differ |= fallback;
            }
        }
    }
    if !taken.intersects(Fallbacks::DIGITS.union(Fallbacks::MARKS)) {
        let own = raw.currency.as_str();
        let codes = MONEY_CODES
            .iter()
            .copied()
            .chain((!own.is_empty() && !MONEY_CODES.contains(&own)).then_some(own));
        for code in codes {
            let Some(currency) = Currency::parse(code) else {
                continue;
            };
            for (i, &value) in MONEY.iter().enumerate() {
                let money = Fmt::money(value, currency);
                if !taken.contains(Fallbacks::CURRENCY)
                    && !same(format!("money.{code}.{i}"), &money.figure(locale))
                {
                    differ |= Fallbacks::CURRENCY;
                }
                if !taken.contains(Fallbacks::ACCOUNTING)
                    && !same(
                        format!("accounting.{code}.{i}"),
                        &money.accounting().figure(locale),
                    )
                {
                    differ |= Fallbacks::ACCOUNTING;
                }
            }
        }
    }
    if !taken.contains(Fallbacks::DIGITS) {
        for form in DateForm::ALL {
            let fallback = Fallbacks::date(form);
            let pattern = (raw.patterns.iter())
                .find(|(key, _)| key == form.key())
                .map_or("", |(_, p)| p.as_str());
            if taken.contains(fallback) || !crate::date::reported(pattern, locale).is_empty() {
                continue;
            }
            let differs = DATES.iter().enumerate().any(|(i, &c)| {
                let at = CivilDate::new(c.year, c.month, c.day)
                    .and_then(|day| CivilDateTime::new(day, c.hour, c.minute, c.second, 0));
                at.is_some_and(|at| {
                    !same(
                        format!("{}.{i}", form.key()),
                        &date(at, form, locale).as_str(),
                    )
                })
            });
            if differs {
                differ |= fallback;
            }
        }
    }
    let clocks = [DateForm::Time, DateForm::TimeSeconds, DateForm::DateTime];
    if clocks
        .iter()
        .any(|&form| differ.contains(Fallbacks::date(form)))
    {
        for form in clocks {
            if !taken.contains(Fallbacks::date(form)) {
                differ |= Fallbacks::date(form);
            }
        }
    }
    differ
}

/// `raw` derived, checked and derived again with what the check forced.
///
/// [`check`] compares the first derivation with the OS's `golden` output
/// for the sample set; the fallbacks it names are derived again. Returns
/// the locale, every fallback it took, and the ones the check forced
/// (empty when the first derivation writes what the OS writes).
#[must_use]
pub fn derive_checked<'g>(
    raw: &RawFacts,
    golden: &dyn Fn(&str) -> Option<&'g str>,
) -> (Locale, Fallbacks, Fallbacks) {
    let (derived, taken) = Locale::from_raw(raw);
    let forced = check(raw, &derived, taken, golden);
    if forced.is_empty() {
        return (derived, taken, forced);
    }
    let (locale, fallbacks) = Locale::from_raw_with(raw, forced);
    (locale, fallbacks, forced)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sample rule: at most 15 significant digits, a tie only where it
    /// is exact in binary, and no percent tie at all.
    #[test]
    fn numbers_keep_the_sample_rule() {
        let values = NUMBERS.iter().chain(&PERCENTS).map(|s| s.value);
        for value in values.chain(MONEY) {
            let digits = value.raw.unsigned_abs().to_string().len();
            assert!(digits <= 15, "{value:?}");
        }
        // The largest number and money samples have 15 digits.
        let most = |list: &mut dyn Iterator<Item = Fixed>| {
            list.map(|v| v.raw.unsigned_abs().to_string().len()).max()
        };
        assert_eq!(most(&mut NUMBERS.iter().map(|s| s.value)), Some(15));
        assert_eq!(most(&mut MONEY.iter().copied()), Some(15));
        // Money at none, two and three decimals: the currencies sampled.
        let money = [0, 2, 3].into_iter().flat_map(|decimals| {
            MONEY
                .iter()
                .map(move |&value| NumberSample { value, decimals })
        });
        // A percentage's decimals count from the ratio's scale less two.
        let percents = PERCENTS.iter().map(|&s| NumberSample {
            decimals: s.decimals + 2,
            ..s
        });
        for s in percents.clone() {
            let dropped = s.value.scale.saturating_sub(s.decimals);
            let unit = 10_u64.pow(u32::from(dropped));
            assert!(
                dropped == 0 || (s.value.raw.unsigned_abs() % unit) * 2 != unit,
                "{s:?} is a percent tie"
            );
        }
        for s in NUMBERS.iter().copied().chain(money).chain(percents) {
            let dropped = s.value.scale.saturating_sub(s.decimals);
            if dropped == 0 {
                continue;
            }
            let unit = 10_u64.pow(u32::from(dropped));
            let rest = s.value.raw.unsigned_abs() % unit;
            if rest * 2 == unit {
                // A tie: the number itself is exact in binary, a whole
                // number over a power of two, when 5^scale divides it.
                let five = 5_u64.pow(u32::from(s.value.scale));
                assert_eq!(s.value.raw.unsigned_abs() % five, 0, "{s:?}");
            }
            assert!(
                s.value.raw.unsigned_abs() * 2 > unit || s.value.raw == 0,
                "{s:?} rounds to zero"
            );
        }
    }

    #[test]
    fn unix_seconds_match_known_days() {
        assert_eq!(at(1970, 1, 1, 0, 0, 0).unix_seconds(), 0);
        assert_eq!(at(2000, 3, 1, 0, 0, 0).unix_seconds(), 951_868_800);
        assert_eq!(at(2026, 1, 15, 0, 0, 0).unix_seconds(), 1_768_435_200);
        assert_eq!(at(1969, 12, 31, 23, 59, 59).unix_seconds(), -1);
        assert_eq!(at(2024, 2, 29, 0, 0, 1).unix_seconds(), 1_709_164_801);
        // The dates cover every weekday (1970-01-01 was a Thursday).
        let mut weekdays: Vec<i64> = DATES
            .iter()
            .map(|d| (d.unix_seconds().div_euclid(86_400) + 4).rem_euclid(7))
            .collect();
        weekdays.sort_unstable();
        weekdays.dedup();
        assert_eq!(weekdays, [0, 1, 2, 3, 4, 5, 6]);
    }

    /// The kept ranges show each field's width and which field it is: one
    /// digit at both ends, days that differ from each other and from the
    /// months, two months when the pair spans months, in each pair a month
    /// whose Russian date and name forms differ (3, 5, 6 or 7), a month
    /// German and Russian shorten (outside those four), and an end in
    /// another day for any zone but UTC. A date in the 2000s pads its
    /// short year.
    #[test]
    fn ranges_show_widths_and_forms() {
        // The months whose Russian short forms differ.
        const FORMS: [u8; 4] = [3, 5, 6, 7];
        for (a, b) in RANGES {
            let fields = [a.day, a.month, b.day, b.month];
            assert!(fields.iter().all(|&f| f < 10), "{a:?} {b:?}");
            assert_ne!(a.day, b.day, "{a:?} {b:?}");
            for day in [a.day, b.day] {
                assert!(![a.month, b.month].contains(&day), "{a:?} {b:?}");
            }
            assert!(
                [a.month, b.month].iter().any(|m| FORMS.contains(m)),
                "{a:?} {b:?}"
            );
            assert!(a.unix_seconds() < b.unix_seconds());
        }
        let months = RANGES.iter().flat_map(|(a, b)| [a.month, b.month]);
        assert!(
            months.clone().any(|m| !FORMS.contains(&m)),
            "a shortened month"
        );
        assert!(
            months.clone().all(|m| m != 4),
            "April's Russian forms agree"
        );
        assert_eq!(RANGES[0].0.month, RANGES[0].1.month, "within one month");
        for (a, b) in &RANGES[1..] {
            assert_ne!(a.month, b.month, "{a:?} {b:?}");
        }
        let across = RANGES[2];
        assert!(across.0.year < across.1.year);
        assert_eq!((across.0.hour, across.1.hour), (0, 23));
        // The held-out pairs are other pairs.
        assert!(HELD_OUT_RANGES.iter().all(|pair| !RANGES.contains(pair)));
        assert!((DATES.iter()).any(|d| (2000..2010).contains(&d.year)));
    }

    #[test]
    fn relative_days_run_one_to_thirty_both_ways() {
        assert_eq!((RELATIVE_DAYS[0], RELATIVE_DAYS[29]), (-30, -1));
        assert_eq!((RELATIVE_DAYS[30], RELATIVE_DAYS[59]), (1, 30));
        assert!(RELATIVE_DAYS.windows(2).all(|w| w[0] < w[1]), "ascending");
    }
}
