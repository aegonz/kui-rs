//! The self-check (design note §3.3, test 11's host half, any platform):
//! [`check`] names each number style and date or time form whose output
//! differs from the OS's goldens, a host derives those again as their
//! fallbacks, and what a named fallback already explains is left be.

use kui_locale::samples::{check, derive_checked};
use kui_locale::testing::{FIXTURE_IDS, Fixture, fixture};
use kui_locale::{CivilDate, CivilDateTime, Currency, DateForm, Fallbacks, Fmt, Locale, date};

/// What the self-check forces for `f`'s raw facts and goldens.
fn checked(f: &Fixture) -> Fallbacks {
    let (locale, taken) = Locale::from_raw(&f.raw);
    check(&f.raw, &locale, taken, &|key| {
        f.goldens.get(key).map(String::as_str)
    })
}

/// `f` with the golden `key` set to `value`.
fn with_golden(mut f: Fixture, key: &str, value: &str) -> Fixture {
    let slot = f.goldens.get_mut(key).unwrap_or_else(|| panic!("no {key}"));
    *slot = value.to_owned();
    f
}

/// `f` with the pattern `key` set to `pattern`.
fn with_pattern(mut f: Fixture, key: &str, pattern: &str) -> Fixture {
    let slot = (f.raw.patterns.iter_mut())
        .find(|(k, _)| k == key)
        .unwrap_or_else(|| panic!("no pattern {key}"));
    slot.1 = pattern.to_owned();
    f
}

/// The forms with a clock, which the self-check forces together.
const CLOCKS: Fallbacks = Fallbacks::date(DateForm::Time)
    .union(Fallbacks::date(DateForm::TimeSeconds))
    .union(Fallbacks::date(DateForm::DateTime));

fn at(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> CivilDateTime {
    CivilDateTime::new(
        CivilDate::new(year, month, day).unwrap(),
        hour,
        minute,
        0,
        0,
    )
    .unwrap()
}

/// Every fixture's derivation writes the OS's goldens: the self-check
/// forces nothing.
#[test]
fn every_fixture_passes_its_own_check() {
    for id in FIXTURE_IDS {
        assert_eq!(checked(&fixture(id)), Fallbacks::NONE, "{id}");
    }
}

/// One golden that differs forces its own style or form and no other; the
/// locale derived with it writes the fallback, and a second check of that
/// locale forces nothing more.
#[test]
fn a_differing_golden_forces_its_fallback() {
    let cases = [
        ("en_US", "decimal.3", Fallbacks::DECIMAL),
        ("en_US", "percent.1", Fallbacks::PERCENT),
        ("en_US", "money.EUR.1", Fallbacks::CURRENCY),
        ("en_US", "accounting.USD.2", Fallbacks::ACCOUNTING),
        // The locale's own currency, past the seven sampled codes.
        ("ko_KR", "money.KRW.2", Fallbacks::CURRENCY),
        ("de_DE", "date.long.4", Fallbacks::date(DateForm::Long)),
        // A form with a clock forces the others with it.
        ("de_DE", "time.short.0", CLOCKS),
        ("fr_FR", "tpl.MMMd.3", Fallbacks::date(DateForm::MonthDay)),
        ("ja_JP", "datetime.medium.5", CLOCKS),
        ("en_US", "time.medium.2", CLOCKS),
    ];
    for (id, key, want) in cases {
        let f = with_golden(fixture(id), key, "not what KUI writes");
        let forced = checked(&f);
        assert_eq!(forced, want, "{id} {key}");
        let (locale, taken) = Locale::from_raw_with(&f.raw, forced);
        assert!(taken.contains(want), "{id} {key}: {taken:?}");
        let again = check(&f.raw, &locale, taken, &|k| {
            f.goldens.get(k).map(String::as_str)
        });
        assert_eq!(again, Fallbacks::NONE, "{id} {key}: checked again");
    }

    // What the fallbacks write: accounting as the currency style, the
    // decimal style with ASCII digits and primary grouping, a date form
    // as the medium date, the time as ISO 8601's.
    let en = fixture("en_US").raw;
    let usd = Currency::parse("USD").unwrap();
    let value = kui_locale::Fixed::new(-123_450, 2);
    let (forced, _) = Locale::from_raw_with(&en, Fallbacks::ACCOUNTING);
    assert_eq!(
        Fmt::money(value, usd)
            .accounting()
            .figure(&forced)
            .to_string(),
        "-$1,234.50"
    );
    let de = fixture("de_DE").raw;
    let (forced, _) = Locale::from_raw_with(&de, Fallbacks::date(DateForm::Long));
    let day = at(2026, 1, 15, 15, 4);
    assert_eq!(date(day, DateForm::Long, &forced).as_str(), "15.01.2026");
    let (forced, _) = Locale::from_raw_with(&de, Fallbacks::date(DateForm::Time));
    assert_eq!(date(day, DateForm::Time, &forced).as_str(), "15:04");
}

/// The clocks agree: one differing time in a 12-hour locale forces the
/// time, the time with seconds and the date and time together, so no
/// form keeps the 12-hour clock beside another in ISO 8601's, and the
/// locale says so.
#[test]
fn the_clocks_fall_back_together() {
    let f = with_golden(fixture("en_US"), "time.short.0", "not what KUI writes");
    let (locale, fallbacks, forced) =
        derive_checked(&f.raw, &|key| f.goldens.get(key).map(String::as_str));
    assert_eq!(forced, CLOCKS);
    assert!(fallbacks.contains(CLOCKS), "{fallbacks:?}");
    assert!(!locale.hour12(), "the locale reads its forced time");
    let day = at(2026, 1, 15, 15, 4);
    for form in [DateForm::Time, DateForm::TimeSeconds, DateForm::DateTime] {
        let text = date(day, form, &locale);
        assert!(
            !text.as_str().contains("PM") && text.as_str().contains("15:04"),
            "{form:?}: {}",
            text.as_str()
        );
    }
    // A clean read forces nothing and keeps the 12-hour clock.
    let f = fixture("en_US");
    let (locale, _, forced) = derive_checked(&f.raw, &|key| f.goldens.get(key).map(String::as_str));
    assert_eq!(forced, Fallbacks::NONE);
    assert!(locale.hour12());
}

/// A money pair of marks a figure cannot hold falls back to the numbers'
/// marks; the numbers' own pair still derived, so the decimal and percent
/// styles are still checked.
#[test]
fn a_money_mark_fallback_still_checks_the_numbers() {
    let mut f = fixture("en_US");
    f.raw.currency_decimal = "$".to_owned();
    let (_, taken) = Locale::from_raw(&f.raw);
    assert!(taken.contains(Fallbacks::MARKS), "{taken:?}");
    let f = with_golden(f, "decimal.3", "not what KUI writes");
    let forced = checked(&f);
    assert!(forced.contains(Fallbacks::DECIMAL), "{forced:?}");
    assert!(!forced.contains(Fallbacks::CURRENCY), "{forced:?}");
}

/// A golden the OS did not give is not compared, and a style that fell
/// back already is not forced again.
#[test]
fn a_missing_golden_or_a_fallen_style_is_not_checked() {
    let mut f = fixture("en_US");
    f.goldens.remove("decimal.3");
    assert_eq!(checked(&f), Fallbacks::NONE);

    let f = with_golden(fixture("en_US"), "percent.1", "not what KUI writes");
    let (locale, taken) = Locale::from_raw_with(&f.raw, Fallbacks::PERCENT);
    let forced = check(&f.raw, &locale, taken, &|k| {
        f.goldens.get(k).map(String::as_str)
    });
    assert_eq!(forced, Fallbacks::NONE);
}

/// What a named fallback explains is left be: a flexible day period
/// written as AM or PM, a dropped field, and digits that fell back to
/// ASCII. Each differs from the OS's output, and none is forced further.
#[test]
fn a_named_fallback_is_not_forced_further() {
    // A flexible day period (`B`, zh_TW's and hi_IN's time): KUI writes AM
    // or PM, the OS `in the afternoon`. The time keeps its 12-hour clock
    // rather than falling back to ISO 8601's.
    let mut f = with_pattern(fixture("en_US"), "time.short", "h:mm\u{202f}B");
    for i in 0..13 {
        let key = format!("time.short.{i}");
        let golden = f.goldens[&key].replace("AM", "in the morning");
        f.goldens
            .insert(key, golden.replace("PM", "in the afternoon"));
    }
    let (locale, taken) = Locale::from_raw(&f.raw);
    assert!(taken.contains(Fallbacks::DAY_PERIOD), "{taken:?}");
    assert_eq!(checked(&f), Fallbacks::NONE);
    assert!(locale.hour12(), "the 12-hour clock kept");
    assert_eq!(
        date(at(2026, 1, 15, 15, 4), DateForm::Time, &locale).as_str(),
        "3:04\u{202f}PM"
    );

    // A quarter (a field KUI does not write) dropped with its literal.
    let mut f = with_pattern(fixture("en_US"), "date.full", "EEEE, MMMM d, y QQQQ");
    for i in 0..13 {
        let key = format!("date.full.{i}");
        let golden = format!("{} 1st quarter", f.goldens[&key]);
        f.goldens.insert(key, golden);
    }
    let (_, taken) = Locale::from_raw(&f.raw);
    assert!(taken.contains(Fallbacks::FIELD), "{taken:?}");
    assert_eq!(checked(&f), Fallbacks::NONE);

    // Digits that are not ten consecutive code points: every style and
    // form writes ASCII digits, which differ from the OS's Arabic-Indic
    // ones, and that is the digits' fallback alone.
    let mut f = fixture("ar_EG");
    f.raw.digits.swap(1, 2);
    let (_, taken) = Locale::from_raw(&f.raw);
    assert!(taken.contains(Fallbacks::DIGITS), "{taken:?}");
    assert_eq!(checked(&f), Fallbacks::NONE);
}
