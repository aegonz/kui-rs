//! Value and date ticks (the design's tests 1 to 6): exact steps, the tick
//! cap, degenerate ranges, civil months, the date-tick cap, the locale's
//! first weekday and the year at a crossing.

use kui_chart::labels::{self, Unit};
use kui_chart::locale::{CivilDate, Currency, DateForm, Fixed, Locale, Weekday};
use kui_chart::ticks::{
    DateLevel, LABEL_GAP, LevelWidths, MAX_TARGET, MAX_TICKS, MIN_TARGET, NiceTicks, dates, nice,
};
use kui_locale::testing::fixture;

fn locale(id: &str) -> Locale {
    Locale::from_raw(&fixture(id).raw).0
}

fn day(y: i32, m: u8, d: u8) -> CivilDate {
    CivilDate::new(y, m, d).expect("a real date")
}

fn fx(raw: i64, scale: u8) -> Fixed {
    Fixed::new(raw, scale)
}

/// The ticks as text, by `Fixed`'s exact `Display`.
fn shown(t: &NiceTicks) -> Vec<String> {
    t.iter().map(|f| f.to_string()).collect()
}

/// Every label of `t` in `unit`.
fn written(t: &NiceTicks, unit: Unit, loc: &Locale) -> Vec<String> {
    t.iter()
        .map(|v| labels::value(v, t, unit, loc).to_string())
        .collect()
}

const USD: Currency = Currency::code(*b"USD");
const EUR: Currency = Currency::code(*b"EUR");

/// Test 1: 0 to 1,234.56 at five intervals steps by 250, and every label is
/// exact; so are small decimal steps, which a float step would get wrong
/// (29 × 0.01 is 0.28999999999999998 as an `f64`).
#[test]
fn ticks_are_exact() {
    let us = locale("en_US");
    let t = nice(fx(0, 2), fx(123_456, 2), 5, true);
    assert_eq!(shown(&t), ["0", "250", "500", "750", "1000", "1250"]);
    assert_eq!(
        written(&t, Unit::Number, &us),
        ["0", "250", "500", "750", "1,000", "1,250"]
    );
    assert_eq!(
        written(&t, Unit::Money(USD), &us),
        ["$0", "$250", "$500", "$750", "$1,000", "$1,250"]
    );

    let cents = nice(fx(0, 2), fx(29, 2), 12, true);
    assert_eq!(cents.step, fx(5, 2));
    let pennies = nice(fx(0, 2), fx(11, 2), 12, true);
    assert_eq!(
        shown(&pennies),
        [
            "0.00", "0.01", "0.02", "0.03", "0.04", "0.05", "0.06", "0.07", "0.08", "0.09", "0.10",
            "0.11"
        ]
    );
    let late = nice(fx(17, 2), fx(29, 2), 12, false);
    assert_eq!(
        shown(&late),
        [
            "0.17", "0.18", "0.19", "0.20", "0.21", "0.22", "0.23", "0.24", "0.25", "0.26", "0.27",
            "0.28", "0.29"
        ]
    );
    let tenths = nice(fx(-7, 1), fx(4, 1), 12, false);
    assert_eq!(
        shown(&tenths),
        [
            "-0.7", "-0.6", "-0.5", "-0.4", "-0.3", "-0.2", "-0.1", "0.0", "0.1", "0.2", "0.3",
            "0.4"
        ]
    );
    // Every tick is first + i × step in integers.
    for t in [t, cents, pennies, late, tenths] {
        for (i, v) in t.iter().enumerate() {
            let exact = i128::from(t.first.raw) + i128::from(t.step.raw) * i as i128;
            assert_eq!((i128::from(v.raw), v.scale), (exact, t.decimals));
        }
    }
}

/// A step `lead × 10^j` at scale `d`, as the reference counts it.
fn is_nice(step: i64) -> bool {
    let mut m = step;
    while m % 10 == 0 {
        m /= 10;
    }
    matches!(m, 1 | 2 | 5 | 25)
}

/// The reference: the first step of 1, 2, 2.5, 5 × 10^k raw units at scale
/// `s` (2.5 only from 25 up) at least `⌈width / target⌉` whose outward
/// snapped domain has at most `target` intervals, found by walking the
/// steps in order. Returns (step, first, last) in raw units at `s`.
fn reference(a: i128, b: i128, target: i128) -> (i128, i128, i128) {
    let wanted = (b - a + target - 1) / target;
    let mut p = 1_i128;
    loop {
        for lead in [10, 20, 25, 50] {
            let step = p * lead / 10;
            if step == 0 || p * lead % 10 != 0 || step < wanted {
                continue;
            }
            let first = a.div_euclid(step) * step;
            let last = -(-b).div_euclid(step) * step;
            if (last - first) / step <= target {
                return (step, first, last);
            }
        }
        p *= 10;
    }
}

/// Test 2: over 10,000 seeded ranges, negative, mixed, zero-width and
/// zero-including among them, the ticks cover the data, number at least 2
/// and at most `target + 1` (never more than 13), step by a nice step with
/// no more decimals than the data, and equal the reference's.
#[test]
fn ticks_cover_the_data_within_the_cap() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let (mut negative, mut flat, mut wide) = (0, 0, 0);
    for case in 0..10_000 {
        let magnitude = 10_i64.pow((next() % 13) as u32);
        let signed = |r: u64| (r % (2 * magnitude as u64 + 1)) as i64 - magnitude;
        let lo_scale = (next() % 5) as u8;
        let lo_raw = signed(next());
        let (hi_raw, hi_scale) = if case % 10 == 0 {
            // A flat series: the same value, at the same or a larger scale.
            let more = (next() % 3) as u8;
            (lo_raw * 10_i64.pow(u32::from(more)), lo_scale + more)
        } else {
            (signed(next()), (next() % 5) as u8)
        };
        let target = (next() % 16) as u8;
        let zero = next() % 2 == 0;
        let (lo, hi) = (fx(lo_raw, lo_scale), fx(hi_raw, hi_scale));
        let t = nice(lo, hi, target, zero);

        let s = lo_scale.max(hi_scale);
        let up = |v: Fixed| i128::from(v.raw) * 10_i128.pow(u32::from(s - v.scale));
        let (mut a, mut b) = (up(lo).min(up(hi)), up(lo).max(up(hi)));
        if zero {
            a = a.min(0);
            b = b.max(0);
        }
        flat += usize::from(up(lo) == up(hi));
        if a == b {
            // A flat range: 0 to one raw unit past the value, so the value
            // is off the end tick.
            match a.cmp(&0) {
                std::cmp::Ordering::Greater => (a, b) = (0, b + 1),
                std::cmp::Ordering::Less => (a, b) = (a - 1, 0),
                std::cmp::Ordering::Equal => b = 10_i128.pow(u32::from(s)),
            }
        }
        negative += usize::from(a < 0);
        let at_s = |v: Fixed| i128::from(v.raw) * 10_i128.pow(u32::from(s - t.decimals));
        let (first, last, step) = (at_s(t.first), at_s(t.last()), at_s(t.step));
        let target = target.clamp(MIN_TARGET, MAX_TARGET);
        let why = format!("{lo:?}..{hi:?} target {target} zero {zero}: {t:?}");
        assert!(first <= a && last >= b, "covers the data: {why}");
        assert!(
            t.count >= 2 && t.count <= target + 1 && t.count <= 13,
            "count: {why}"
        );
        assert!(t.decimals <= s, "decimals: {why}");
        assert_eq!(
            (t.step.scale, t.first.scale),
            (t.decimals, t.decimals),
            "{why}"
        );
        assert!(is_nice(t.step.raw), "nice step: {why}");
        assert_eq!(t.first.raw % t.step.raw, 0, "first is whole steps: {why}");
        assert_eq!(
            reference(a, b, i128::from(target)),
            (step, first, last),
            "{why}"
        );
        wide += usize::from(t.count == target + 1);
    }
    assert!(
        negative > 3_000 && flat >= 1_000 && wide > 300,
        "the seeds reach each case: {negative} negative, {flat} flat, {wide} at the cap"
    );
}

/// Test 3: 0 to $2 at scale 2 and eight intervals steps by $0.25 and reads
/// to the cent; a 2.5 step needs one decimal more than its power of ten and
/// never more than the data's scale; money shows the currency's minor digits
/// unless every tick is whole.
#[test]
fn decimals_follow_the_step() {
    let us = locale("en_US");
    let t = nice(fx(0, 2), fx(200, 2), 8, true);
    assert_eq!((t.step, t.decimals), (fx(25, 2), 2));
    assert_eq!(
        written(&t, Unit::Money(USD), &us),
        [
            "$0.00", "$0.25", "$0.50", "$0.75", "$1.00", "$1.25", "$1.50", "$1.75", "$2.00"
        ]
    );
    // At scale 1 there is no 0.25 step: 0.5 instead.
    let t = nice(fx(0, 1), fx(20, 1), 8, true);
    assert_eq!((t.step, t.decimals), (fx(5, 1), 1));
    assert_eq!(
        written(&t, Unit::Money(USD), &us),
        ["$0.00", "$0.50", "$1.00", "$1.50", "$2.00"]
    );
    // A 25 step at scale 2 is whole: no decimals at all.
    let t = nice(fx(0, 2), fx(10_000, 2), 4, true);
    assert_eq!((t.step, t.decimals), (fx(25, 0), 0));
    assert_eq!(
        written(&t, Unit::Money(USD), &us),
        ["$0", "$25", "$50", "$75", "$100"]
    );
    assert_eq!(
        written(&t, Unit::Number, &us),
        ["0", "25", "50", "75", "100"]
    );
    // Ratios: 0 to 0.3 by 0.05 is 0% to 30% by 5%; by 0.025, one decimal.
    let t = nice(fx(0, 3), fx(300, 3), 6, true);
    assert_eq!(
        written(&t, Unit::Percent, &us),
        ["0%", "5%", "10%", "15%", "20%", "25%", "30%"]
    );
    let t = nice(fx(0, 3), fx(100, 3), 4, true);
    assert_eq!(
        written(&t, Unit::Percent, &us),
        ["0.0%", "2.5%", "5.0%", "7.5%", "10.0%"]
    );
}

/// Locales write the same ticks their way, at the same decimals: German
/// and French money, compact values where the locale has them and the
/// full number where it does not.
#[test]
fn labels_follow_the_locale() {
    let (us, de, fr) = (locale("en_US"), locale("de_DE"), locale("fr_FR"));
    let t = nice(fx(0, 2), fx(250_000, 2), 5, true);
    assert_eq!(
        written(&t, Unit::Money(EUR), &de),
        [
            "0\u{a0}€",
            "500\u{a0}€",
            "1.000\u{a0}€",
            "1.500\u{a0}€",
            "2.000\u{a0}€",
            "2.500\u{a0}€"
        ]
    );
    assert_eq!(
        written(&t, Unit::Money(EUR), &fr),
        [
            "0\u{a0}€",
            "500\u{a0}€",
            "1\u{202f}000\u{a0}€",
            "1\u{202f}500\u{a0}€",
            "2\u{202f}000\u{a0}€",
            "2\u{202f}500\u{a0}€"
        ]
    );
    let t = nice(fx(0, 2), fx(50, 2), 2, true);
    assert_eq!(
        written(&t, Unit::Money(EUR), &de),
        ["0,00\u{a0}€", "0,25\u{a0}€", "0,50\u{a0}€"]
    );

    let t = nice(fx(0, 0), fx(1_234_567, 0), 5, true);
    assert_eq!(
        shown(&t),
        ["0", "250000", "500000", "750000", "1000000", "1250000"]
    );
    assert_eq!(
        written(&t, Unit::Compact, &us),
        ["0", "250K", "500K", "750K", "1.00M", "1.25M"]
    );
    let t = nice(fx(0, 0), fx(2_000, 0), 4, true);
    assert_eq!(
        written(&t, Unit::Compact, &us),
        ["0", "500", "1.0K", "1.5K", "2.0K"]
    );
    assert!(
        de.compact_suffixes().is_none(),
        "control: de_DE writes no compact form"
    );
    assert_eq!(
        written(&t, Unit::Compact, &de),
        ["0", "500", "1.000", "1.500", "2.000"]
    );
}

/// Test 3b: no data, one value, a flat series and all zeros each give a
/// finite domain with at least two ticks.
#[test]
fn degenerate_ranges_have_a_domain() {
    // No data (0 and 0), at scale 2: 0 to one whole unit.
    let none = nice(fx(0, 2), fx(0, 2), 5, true);
    assert_eq!(shown(&none), ["0.0", "0.2", "0.4", "0.6", "0.8", "1.0"]);
    let whole = nice(Fixed::ZERO, Fixed::ZERO, 5, false);
    assert_eq!(shown(&whole), ["0", "1"]);
    // One value, as a line (no zero asked for): 0 to past the value.
    let one = nice(fx(4_200, 2), fx(4_200, 2), 4, false);
    assert_eq!(shown(&one), ["0", "20", "40", "60"]);
    // A flat series below zero: past the value to 0.
    let flat = nice(fx(-35, 0), fx(-35, 0), 4, false);
    assert_eq!(shown(&flat), ["-40", "-30", "-20", "-10", "0"]);
    // A round value is not left on the end tick: 100 reads below 150, and
    // -40 above -60.
    let round = nice(fx(100, 0), fx(100, 0), 4, false);
    assert_eq!(shown(&round), ["0", "50", "100", "150"]);
    let below = nice(fx(-40, 0), fx(-40, 0), 4, false);
    assert_eq!(shown(&below), ["-60", "-40", "-20", "0"]);
    for t in [none, whole, one, flat, round, below] {
        assert!(t.count >= 2 && t.step.raw > 0, "{t:?}");
    }
}

/// Widths in px for en-US-like labels: the medium date is the widest.
const WIDTHS: LevelWidths = LevelWidths {
    month_day: 45.0,
    medium: 90.0,
    year_month: 60.0,
    year: 32.0,
};

/// Test 4: month ticks land on the 1st of each month through the leap
/// years 2024 and 2028, so February's gap is 29 days there.
#[test]
fn month_ticks_land_on_the_first() {
    for year in [2023, 2024, 2027, 2028] {
        let (from, to) = (day(year, 1, 1), day(year, 12, 31));
        let t = dates(from, to, 3.0, &WIDTHS, Weekday::Sunday);
        assert_eq!(t.level, DateLevel::Month(1), "{year}");
        assert_eq!(t.count, 12);
        let firsts: Vec<_> = t.iter().map(|d| (d.month(), d.day())).collect();
        assert_eq!(
            firsts,
            (1..=12).map(|m| (m, 1)).collect::<Vec<_>>(),
            "{year}"
        );
        let feb = t.days[2] - t.days[1];
        let leap = year % 4 == 0;
        assert_eq!(feb, if leap { 29 } else { 28 }, "{year}");
    }
    // Quarters over two years start on January, April, July, October.
    let t = dates(
        day(2024, 2, 10),
        day(2026, 1, 31),
        1.0,
        &WIDTHS,
        Weekday::Sunday,
    );
    assert_eq!(t.level, DateLevel::Month(3));
    let quarters: Vec<_> = t.iter().map(|d| (d.year(), d.month(), d.day())).collect();
    assert_eq!(
        quarters,
        [
            (2024, 4, 1),
            (2024, 7, 1),
            (2024, 10, 1),
            (2025, 1, 1),
            (2025, 4, 1),
            (2025, 7, 1),
            (2025, 10, 1),
            (2026, 1, 1)
        ]
    );
}

/// Test 4b: 30 days on a 5,120 px axis has room for a label a day, but 31
/// ticks pass [`MAX_TICKS`], so the level is two days; and a level is
/// judged by the widest form it prints (the medium date), not the month
/// and day alone.
#[test]
fn date_ticks_stay_under_the_cap() {
    let (from, to) = (day(2026, 3, 1), day(2026, 3, 31));
    let t = dates(from, to, 5_120.0 / 30.0, &WIDTHS, Weekday::Sunday);
    assert_eq!(t.level, DateLevel::Day(2));
    assert!(usize::from(t.count) <= MAX_TICKS, "{t:?}");
    assert!(
        t.day(0).unwrap().days() - from.days() < 2,
        "starts at the range"
    );
    assert!(
        to.days() - t.day(usize::from(t.count) - 1).unwrap().days() < 2,
        "ends at it"
    );

    // 100 px a day: room for "Mar 14" (45 + 16) but not "Mar 14, 2026"
    // (90 + 16), which the first label prints.
    let t = dates(from, day(2026, 3, 10), 100.0, &WIDTHS, Weekday::Sunday);
    assert_eq!(t.level, DateLevel::Day(2));
    let gap = f64::from(t.level.min_gap_days()) * 100.0;
    assert!(gap >= f64::from(WIDTHS.medium) + LABEL_GAP);

    // Ten years of days on 2,000 px: halves (181 days is 99 px, room for
    // "Sep 2026"), 20 of them.
    let t = dates(
        day(2016, 6, 1),
        day(2026, 5, 31),
        2_000.0 / 3_652.0,
        &WIDTHS,
        Weekday::Sunday,
    );
    assert_eq!((t.level, t.count), (DateLevel::Month(6), 20));

    // Every width and length keeps the count within the room.
    for days in [1, 7, 30, 365, 3_650, 36_500, 3_650_000] {
        for px in [0.0, 10.0, 300.0, 2_000.0, 5_120.0, 50_000.0] {
            let to = CivilDate::from_days(from.days() + days).unwrap();
            let t = dates(from, to, px / days as f64, &WIDTHS, Weekday::Monday);
            assert!(
                usize::from(t.count) <= MAX_TICKS,
                "{days} days, {px} px: {t:?}"
            );
            assert!(
                t.iter().all(|d| d >= from && d <= to),
                "{days} days, {px} px"
            );
        }
    }
}

/// Test 5: weeks start on the locale's first weekday: Sunday in en-US,
/// Monday in de-DE.
#[test]
fn weeks_start_on_the_locales_first_weekday() {
    let (us, de) = (locale("en_US"), locale("de_DE"));
    assert_eq!(us.first_weekday(), Weekday::Sunday);
    assert_eq!(de.first_weekday(), Weekday::Monday);
    for loc in [&us, &de] {
        let t = dates(
            day(2026, 1, 1),
            day(2026, 3, 31),
            20.0,
            &WIDTHS,
            loc.first_weekday(),
        );
        assert_eq!(t.level, DateLevel::Week(1));
        assert!(t.count >= 12, "{t:?}");
        assert!(
            t.iter().all(|d| d.weekday() == loc.first_weekday()),
            "{t:?}"
        );
        assert!(t.day(0).unwrap().days() - day(2026, 1, 1).days() < 7);
    }
}

/// Test 6: a day axis that crosses a year shows the year on its first label
/// and where the year changes, and nowhere else.
#[test]
fn a_label_crossing_a_year_shows_the_year() {
    let us = locale("en_US");
    let t = dates(
        day(2025, 12, 20),
        day(2026, 1, 12),
        80.0,
        &WIDTHS,
        Weekday::Sunday,
    );
    assert_eq!(t.level, DateLevel::Day(2));
    let shown: Vec<String> = (0..usize::from(t.count))
        .map(|i| labels::date_tick(&t, i, &us).unwrap().to_string())
        .collect();
    assert_eq!(
        shown,
        [
            "Dec 20, 2025",
            "Dec 22",
            "Dec 24",
            "Dec 26",
            "Dec 28",
            "Dec 30",
            "Jan 1, 2026",
            "Jan 3",
            "Jan 5",
            "Jan 7",
            "Jan 9",
            "Jan 11"
        ]
    );
    assert_eq!(t.form(6), DateForm::Medium);
    assert_eq!(t.form(7), DateForm::MonthDay);
    assert!(labels::date_tick(&t, usize::from(t.count), &us).is_none());
    // Months and years print their own forms throughout.
    let months = dates(
        day(2025, 10, 1),
        day(2026, 3, 1),
        3.0,
        &WIDTHS,
        Weekday::Sunday,
    );
    assert_eq!(months.level, DateLevel::Month(1));
    assert_eq!(
        labels::date_tick(&months, 0, &us).unwrap().as_str(),
        "Oct 2025"
    );
    assert_eq!(
        labels::date_tick(&months, 3, &us).unwrap().as_str(),
        "Jan 2026"
    );
}

/// Money in a currency with no minor digits and one with three: whole
/// ticks show none, a fractional step shows the larger of its decimals and
/// the currency's.
#[test]
fn money_decimals_follow_the_currency() {
    let us = locale("en_US");
    let (jpy, kwd) = (Currency::code(*b"JPY"), Currency::code(*b"KWD"));
    assert_eq!((us.currency_digits(jpy), us.currency_digits(kwd)), (0, 3));
    let quarters = nice(fx(0, 2), fx(50, 2), 2, true);
    let whole = nice(fx(0, 0), fx(100, 0), 4, true);
    for label in written(&quarters, Unit::Money(jpy), &us) {
        assert!(label.contains("0.") && !label.contains(".000"), "{label}");
    }
    assert!(written(&quarters, Unit::Money(jpy), &us)[1].contains("0.25"));
    let kw = written(&quarters, Unit::Money(kwd), &us);
    assert!(kw[1].contains("0.250") && kw[2].contains("0.500"), "{kw:?}");
    for unit in [Unit::Money(jpy), Unit::Money(kwd)] {
        let w = written(&whole, unit, &us);
        assert!(w.iter().all(|l| !l.contains('.')), "{w:?}");
        assert!(w[1].contains("25"), "{w:?}");
    }
}

/// The order of the bounds does not matter.
#[test]
fn date_bounds_may_come_in_either_order() {
    let (a, b) = (day(2025, 11, 3), day(2026, 4, 20));
    for px in [0.5, 3.0, 40.0] {
        assert_eq!(
            dates(a, b, px, &WIDTHS, Weekday::Monday),
            dates(b, a, px, &WIDTHS, Weekday::Monday)
        );
    }
}

/// A week axis shows the year on its first label and where the year
/// changes, as a day axis does.
#[test]
fn a_week_label_crossing_a_year_shows_the_year() {
    let us = locale("en_US");
    let t = dates(
        day(2025, 12, 1),
        day(2026, 1, 31),
        20.0,
        &WIDTHS,
        Weekday::Sunday,
    );
    assert_eq!(t.level, DateLevel::Week(1));
    let forms: Vec<_> = (0..usize::from(t.count)).map(|i| t.form(i)).collect();
    let crossing = t.iter().position(|d| d.year() == 2026).unwrap();
    for (i, form) in forms.iter().enumerate() {
        let medium = i == 0 || i == crossing;
        assert_eq!(*form == DateForm::Medium, medium, "{i}: {forms:?}");
    }
    assert_eq!(
        labels::date_tick(&t, crossing, &us).unwrap().as_str(),
        "Jan 4, 2026"
    );
}

/// Year levels land on January 1st of the years that are multiples of the
/// step, in the year form.
#[test]
fn year_ticks_land_on_round_years() {
    let us = locale("en_US");
    let t = dates(
        day(2003, 7, 1),
        day(2026, 6, 30),
        0.05,
        &WIDTHS,
        Weekday::Sunday,
    );
    assert_eq!(t.level, DateLevel::Year(5));
    let years: Vec<_> = t.iter().map(|d| (d.year(), d.month(), d.day())).collect();
    assert_eq!(
        years,
        [
            (2005, 1, 1),
            (2010, 1, 1),
            (2015, 1, 1),
            (2020, 1, 1),
            (2025, 1, 1)
        ]
    );
    assert_eq!(labels::date_tick(&t, 0, &us).unwrap().as_str(), "2005");
    let t = dates(
        day(2016, 1, 1),
        day(2026, 1, 1),
        0.2,
        &WIDTHS,
        Weekday::Sunday,
    );
    assert_eq!((t.level, t.count), (DateLevel::Year(1), 11));
}

/// An axis always has a label: three weeks on an axis with room only for
/// months, none starting inside them, get one tick at the start, written as
/// the full date; so does an axis with no room at all.
#[test]
fn an_axis_with_no_tick_of_its_level_labels_its_start() {
    let us = locale("en_US");
    let (from, to) = (day(2026, 3, 5), day(2026, 3, 25));
    let t = dates(from, to, 5.0, &WIDTHS, Weekday::Sunday);
    assert_eq!((t.level, t.count), (DateLevel::Day(1), 1));
    assert_eq!(t.day(0), Some(from));
    assert_eq!(
        labels::date_tick(&t, 0, &us).unwrap().as_str(),
        "Mar 5, 2026"
    );
    let none = dates(from, to, 0.0, &WIDTHS, Weekday::Sunday);
    assert_eq!(
        (none.level, none.count, none.day(0)),
        (DateLevel::Day(1), 1, Some(from))
    );
    // Control: with room for days, the level is a day level with many ticks.
    let days = dates(from, to, 150.0, &WIDTHS, Weekday::Sunday);
    assert!(days.count > 1, "{days:?}");
}
