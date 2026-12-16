//! Test 9, `os_parity` (design note §9, macOS only): 40 locales read
//! fresh from the OS, each derived as KUI derives it, then every number
//! style, money in the locale's own currency and ten common ones, and
//! every date and time form, written by KUI and by the OS's formatters
//! for many values, byte for byte.
//!
//! The values keep kui-locale's sample rule (the OS formats doubles): at
//! most 15 significant digits (13 for a ratio the OS multiplies by 100),
//! a rounding tie only at no decimals (x.5, exact in binary) and none in
//! a percentage, and no value that rounds to zero (KUI's sign rule for a
//! rounded zero is its own). What a named fallback explains is not
//! compared, as in the self-check: a style or form that fell back, every
//! style when the digits or marks did, every form when the digits did,
//! and a form whose pattern has a flexible day period or a field KUI does
//! not write.

use std::fmt::Write as _;

use kui_locale::samples;
use kui_locale::{
    CivilDate, CivilDateTime, Currency, DateForm, Fallbacks, Fixed, Fmt, Locale, NumberStyle, date,
};
use objc2_06::rc::{Retained, autoreleasepool};
use objc2_foundation_03::{NSDate, NSDateFormatter, NSNumberFormatter, NSString};

use super::{Reader, currency_digits, date_style, format_fixed, text_of};

/// The locales read: the fixtures' 22, then other marks, digits, scripts
/// and clocks (Bengali and Devanagari digits, a flexible day period in
/// zh_TW and hi_IN, Persian digits and calendar, Hebrew, Greek).
const IDS: [&str; 40] = [
    "en_US",
    "en_DE",
    "en_GB",
    "de_DE",
    "de_AT",
    "de_CH",
    "fr_FR",
    "en_IN",
    "ja_JP",
    "ar_EG",
    "ru_RU",
    "es_ES",
    "fr_CH",
    "nl_NL",
    "ko_KR",
    "fi_FI",
    "fr_CA",
    "sv_SE",
    "th_TH",
    "en_US@rg=dezzzz",
    "ko_KR@calendar=iso8601",
    "ar_SA",
    "it_IT",
    "pt_BR",
    "pl_PL",
    "tr_TR",
    "zh_CN",
    "zh_TW",
    "hi_IN",
    "fa_IR",
    "he_IL",
    "cs_CZ",
    "da_DK",
    "nb_NO",
    "el_GR",
    "uk_UA",
    "es_MX",
    "en_AU",
    "bn_BD",
    "mr_IN",
];

/// The common currencies every locale writes money in, besides its own:
/// no decimals (JPY), three (KWD), letters (CHF), the Indian grouping's
/// own (INR).
const COMMON: [&str; 10] = [
    "USD", "EUR", "GBP", "JPY", "CHF", "CNY", "INR", "KWD", "CAD", "AUD",
];

/// Values per number style, and per money style and currency.
const VALUES: usize = 2_000;
/// The locales that write every currency the OS knows, and the values per
/// currency and money style there.
const EVERY_CURRENCY: [&str; 3] = ["en_US", "de_DE", "fr_FR"];
const VALUES_EVERY_CURRENCY: usize = 40;
/// Instants per date and time form.
const DATES: usize = 500;

/// A small, fixed random source.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// A value under the sample rule, of at most `digits` significant
/// digits, to be shown at `decimals`: its scale is the decimals (shown as
/// it is) or one more (rounded, never at a tie but x.5 at none, and never
/// to zero). `percent` takes a ratio whose percentage is shown at
/// `decimals`, its scale two more, with no tie at all.
fn value(rng: &mut Rng, digits: u32, decimals: u8, percent: bool) -> Fixed {
    loop {
        let digits = 1 + rng.below(u64::from(digits)) as u32;
        let magnitude = rng.below(10_u64.pow(digits)) as i64;
        let raw = if rng.below(2) == 0 {
            magnitude
        } else {
            -magnitude
        };
        let rounded = rng.below(3) == 0;
        let shown = if percent { decimals + 2 } else { decimals };
        if rounded {
            let tie_allowed = !percent && decimals == 0;
            if (magnitude % 10 == 5 && !tie_allowed) || magnitude < 10 {
                continue;
            }
        }
        return Fixed::new(raw, shown + u8::from(rounded));
    }
}

/// Whether `pattern` has a field KUI writes otherwise than the OS (a
/// flexible day period) or not at all, outside quotes.
fn has_named_fallback(pattern: &str) -> bool {
    let mut quoted = false;
    pattern.chars().any(|c| {
        if c == '\'' {
            quoted = !quoted;
            return false;
        }
        !quoted && c.is_ascii_alphabetic() && !"GyMLdEcahHKkmsS".contains(c)
    })
}

/// The mismatches of one locale, the first few written out.
#[derive(Default)]
struct Report {
    compared: usize,
    differ: usize,
    first: String,
}

impl Report {
    fn compare(&mut self, what: impl FnOnce() -> String, kui: &str, os: &str) {
        self.compared += 1;
        if kui != os {
            self.differ += 1;
            if self.differ <= 5 {
                let _ = writeln!(self.first, "  {}: KUI {kui:?}, OS {os:?}", what());
            }
        }
    }
}

/// One locale's decimal and percent styles at [`VALUES`] values each.
fn styles(reader: &Reader, locale: &Locale, rng: &mut Rng, report: &mut Report) {
    for (style, percent) in [(NumberStyle::Decimal, false), (NumberStyle::Percent, true)] {
        let f = reader.numbers(style);
        for _ in 0..VALUES {
            let decimals = rng.below(5) as u8;
            let v = value(rng, if percent { 13 } else { 15 }, decimals, percent);
            let fmt = if percent {
                Fmt::percent(v)
            } else {
                Fmt::number(v)
            };
            let kui = fmt.decimals(decimals, decimals).figure(locale).to_string();
            let os = format_fixed(&f, v, decimals);
            report.compare(|| format!("{style:?} {v:?} at {decimals}"), &kui, &os);
        }
    }
}

/// One locale's money in each of `codes`, both money styles, at `count`
/// values each, shown at the currency's own decimals.
fn money(
    reader: &Reader,
    locale: &Locale,
    codes: &[String],
    count: usize,
    rng: &mut Rng,
    report: &mut Report,
) {
    for code in codes {
        let (Some(currency), Some(digits)) = (Currency::parse(code), currency_digits(code)) else {
            continue;
        };
        for style in [NumberStyle::Currency, NumberStyle::Accounting] {
            let f: Retained<NSNumberFormatter> = reader.numbers(style);
            f.setCurrencyCode(Some(&NSString::from_str(code)));
            for _ in 0..count {
                let v = value(rng, 15 - u32::from(digits.min(3)), digits, false);
                let money = Fmt::money(v, currency);
                let money = if style == NumberStyle::Accounting {
                    money.accounting()
                } else {
                    money
                };
                let kui = money.figure(locale).to_string();
                let os = format_fixed(&f, v, digits);
                report.compare(|| format!("{style:?} {code} {v:?}"), &kui, &os);
            }
        }
    }
}

/// The OS's formatter for `form`: its style, or its template in the
/// templates' locale.
fn form_formatter(reader: &Reader, form: DateForm) -> Retained<NSDateFormatter> {
    let key = form.key();
    if let Some(template) = key.strip_prefix("tpl.") {
        return reader.template(template);
    }
    let &(_, date, time) = (samples::DATE_STYLES.iter())
        .find(|(k, _, _)| *k == key)
        .expect("every form's style is sampled");
    let f = reader.dates();
    f.setDateStyle(date_style(date));
    f.setTimeStyle(date_style(time));
    f
}

/// One locale's date and time forms at [`DATES`] instants each.
fn dates(reader: &Reader, locale: &Locale, taken: Fallbacks, rng: &mut Rng, report: &mut Report) {
    for form in DateForm::ALL {
        let f = form_formatter(reader, form);
        let pattern = text_of(&f.dateFormat());
        if taken.contains(Fallbacks::date(form)) || has_named_fallback(&pattern) {
            continue;
        }
        for _ in 0..DATES {
            let year = 1700 + rng.below(601) as i32;
            let month = 1 + rng.below(12) as u8;
            let day = 1 + rng.below(28) as u8;
            let (hour, minute, second) = (
                rng.below(24) as u8,
                rng.below(60) as u8,
                rng.below(60) as u8,
            );
            let civil = samples::Civil {
                year,
                month,
                day,
                hour,
                minute,
                second,
            };
            let at = CivilDateTime::new(
                CivilDate::new(year, month, day).expect("a day in every month"),
                hour,
                minute,
                second,
                0,
            )
            .expect("a time of day");
            let kui = date(at, form, locale);
            #[expect(
                clippy::cast_precision_loss,
                reason = "whole seconds far inside a double's exact range"
            )]
            let instant = NSDate::dateWithTimeIntervalSince1970(civil.unix_seconds() as f64);
            let os = text_of(&f.stringFromDate(&instant));
            report.compare(|| format!("{form:?} {civil:?}"), kui.as_str(), &os);
        }
    }
}

/// Test 9: KUI and the OS write the same text for every value compared,
/// in 40 locales read fresh.
#[test]
fn os_parity() {
    let mut failed = String::new();
    let mut compared = 0;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for id in IDS {
        let report = autoreleasepool(|_| {
            let reader = Reader::new(Some(id));
            let raw = reader.raw();
            let (locale, taken) = Locale::from_raw(&raw);
            let mut report = Report::default();
            if !taken.intersects(Fallbacks::DIGITS | Fallbacks::MARKS) {
                let mut codes: Vec<String> = COMMON.iter().map(|&c| c.to_owned()).collect();
                if !raw.currency.is_empty() && !codes.contains(&raw.currency) {
                    codes.push(raw.currency.clone());
                }
                styles(&reader, &locale, &mut rng, &mut report);
                money(&reader, &locale, &codes, VALUES, &mut rng, &mut report);
                if EVERY_CURRENCY.contains(&id) {
                    let every: Vec<String> =
                        raw.currencies.iter().map(|c| c.code.clone()).collect();
                    let count = VALUES_EVERY_CURRENCY;
                    money(&reader, &locale, &every, count, &mut rng, &mut report);
                }
            }
            if !taken.contains(Fallbacks::DIGITS) {
                dates(&reader, &locale, taken, &mut rng, &mut report);
            }
            report
        });
        println!(
            "{id}: {} compared, {} differ",
            report.compared, report.differ
        );
        compared += report.compared;
        if report.differ > 0 {
            let _ = writeln!(
                failed,
                "{id}: {} of {} differ\n{}",
                report.differ, report.compared, report.first
            );
        }
    }
    assert!(failed.is_empty(), "{failed}");
    println!(
        "os_parity: {compared} values compared in {} locales",
        IDS.len()
    );
    assert!(compared > IDS.len() * 4 * VALUES, "{compared}");
}
