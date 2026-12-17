//! A locale's facts read from macOS's formatters (roadmap 1.9).
//!
//! [`read_locale`] reads the locale KUI formats with: its raw facts,
//! derived and checked against the OS's own output. [`read_raw`] fills
//! kui-locale's [`RawFacts`] from Foundation's formatters with nothing
//! derived, [`read_goldens`] has the OS format kui-locale's sample set,
//! and [`read_probes`] asks the OS the questions the capture answers once
//! (whether the affix getters return the currency's `¤` slot, the sign of
//! a rounded zero, whether a decimal number formats exactly). [`os_fold`]
//! folds a text as the OS's search does, which kui-locale's fold table is
//! generated from and checked against.
//!
//! Each call is blocking and makes its formatters on the calling thread,
//! inside an autorelease pool, and uses them there only: a reader thread or
//! a tool calls it, never the main thread or a frame. Dates are read in the
//! Gregorian calendar in UTC, so a sample's civil date is what the OS
//! formats, and the templates in the locale with its calendar keyword
//! forced to Gregorian, so a user of another calendar gets the Gregorian
//! patterns KUI writes (no era, no cyclic year). kui-host's
//! `locale_capture` example writes kui-locale's fixtures from these; its
//! `locale_probe` example prints what the current locale's notifications
//! change; its `fold_table` example writes kui-locale's fold table from
//! [`os_fold`].

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use kui_locale::samples::{self, Civil, Style};
use kui_locale::{
    CurrencyFacts, DateForm, Fallbacks, Fixed, Locale, NumberStyle, RawFacts, StyleFacts,
};
use objc2_06::Message;
use objc2_06::rc::{Retained, autoreleasepool};
use objc2_06::runtime::NSObjectProtocol;
use objc2_06::sel;
use objc2_core_foundation_03::{
    CFMutableString, CFNumberFormatter, CFString, CFStringCompareFlags,
};
use objc2_foundation_03::{
    NSArray, NSCalendar, NSCalendarIdentifierGregorian, NSCharacterSet, NSDate, NSDateComponents,
    NSDateFormatter, NSDateFormatterBehavior, NSDateFormatterStyle, NSDateIntervalFormatter,
    NSDecimalNumber, NSDictionary, NSFormattingContext, NSLocale, NSNumber, NSNumberFormatter,
    NSNumberFormatterBehavior, NSNumberFormatterRoundingMode, NSNumberFormatterStyle,
    NSProcessInfo, NSRelativeDateTimeFormatter, NSRelativeDateTimeFormatterStyle,
    NSRelativeDateTimeFormatterUnitsStyle, NSString, NSTimeZone,
};

use crate::ns_string::utf8_of;

/// `id`'s raw facts (`de_DE`), or the current locale's with the user's
/// overrides when `id` is `None`. Blocking.
#[must_use]
pub fn read_raw(id: Option<&str>) -> RawFacts {
    autoreleasepool(|_| Reader::new(id).raw())
}

/// The OS's output for kui-locale's sample set in `id`'s locale (the
/// current one when `None`), by golden key (`decimal.3`, see
/// `kui_locale::samples`). Blocking.
#[must_use]
pub fn read_goldens(id: Option<&str>) -> Vec<(String, String)> {
    autoreleasepool(|_| Reader::new(id).goldens(Goldens::All))
}

/// Which goldens a [`Reader`] formats.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Goldens {
    /// Every sample: a fixture's capture and the tests.
    All,
    /// Only those [`samples::check`] compares: the number styles, money,
    /// and the date and time forms; not the ranges, nor the styles and
    /// templates no form reads.
    Checked,
}

/// The OS's answers to the capture's questions in `id`'s locale (the
/// current one when `None`), by name. Blocking.
///
/// - `currency_default.*`, `accounting_default.*`: the money styles'
///   affixes read with the locale's own symbol, beside the raw facts' `¤`
///   reads: whether the getters return the symbol's slot.
/// - `rounded_zero.decimal`, `rounded_zero.currency`: -0.001 at two
///   decimals: the OS's sign on a rounded zero.
/// - `rounding_mode`: the number formatter's default rounding mode.
/// - `rounding_increments`: the currencies the OS gives a rounding
///   increment (`CHF:0.05`), space-separated; KUI keeps none.
/// - `double.<v>`, `decimal_number.<v>`: values at two decimals, half-even,
///   from a double and from a decimal number: whether the OS rounds a
///   double's decimal form or its binary value (2.675 and 2.665 tell them
///   apart), and whether a decimal number keeps and rounds digits past a
///   double's 17 (a tie at 19 digits, and a value a hair above a tie).
/// - `template_api.<t>`: `dateFormatFromTemplate:options:locale:`'s pattern
///   for each template, beside the raw facts' formatter-chosen ones.
/// - `relative.middle.<n>`: the named relative days in the middle of a
///   sentence, beside the raw facts' sentence starts.
#[must_use]
pub fn read_probes(id: Option<&str>) -> Vec<(String, String)> {
    autoreleasepool(|_| Reader::new(id).probes())
}

/// A locale read, derived and checked: what a reader thread hands the app.
#[derive(Debug)]
#[non_exhaustive]
pub struct LocaleRead {
    /// The locale KUI formats with.
    pub locale: Locale,
    /// Every fallback it took: the raw facts' own and the self-check's.
    pub fallbacks: Fallbacks,
    /// The ones the self-check forced: the styles and forms the OS writes
    /// otherwise than the derivation does.
    pub forced: Fallbacks,
    /// The locale's calendar (`gregorian`, `buddhist`). KUI's dates are
    /// Gregorian whatever it is.
    pub calendar: String,
}

/// `id`'s locale, derived from its raw facts and checked against the OS
/// (design note §3.3).
///
/// `None` reads the current locale with the user's overrides. Blocking: a
/// reader thread calls it, never the main thread or a frame.
///
/// One read of the raw facts and of the OS's output for the samples the
/// check compares, from the same locale; then [`samples::derive_checked`]:
/// [`Locale::from_raw`], and [`samples::check`] names the styles and forms
/// the OS writes otherwise, which are derived again as their fallbacks. A
/// read that took a fallback is logged once per identifier and set of
/// fallbacks (a warning when the check forced one, else information: a
/// fallback the design names, such as a flexible day period written as AM
/// or PM), and a calendar that is not Gregorian once per calendar, for the
/// process.
#[must_use]
pub fn read_locale(id: Option<&str>) -> LocaleRead {
    autoreleasepool(|_| {
        let reader = Reader::new(id);
        let raw = reader.raw();
        let goldens: HashMap<String, String> =
            reader.goldens(Goldens::Checked).into_iter().collect();
        let (locale, fallbacks, forced) =
            samples::derive_checked(&raw, &|key| goldens.get(key).map(String::as_str));
        if !fallbacks.is_empty() {
            let names: Vec<&str> = fallbacks.names().collect();
            let names = names.join(", ");
            if first_time(&FALLBACKS_LOGGED, &format!("{} {names}", raw.id)) {
                let forced_names: Vec<&str> = forced.names().collect();
                let forced_names = forced_names.join(", ");
                if forced.is_empty() {
                    tracing::info!(
                        id = raw.id,
                        fallbacks = names,
                        "the locale's formats take the fallbacks the design names"
                    );
                } else {
                    tracing::warn!(
                        id = raw.id,
                        fallbacks = names,
                        forced = forced_names,
                        "the OS writes some of the locale's formats otherwise: they fall back"
                    );
                }
            }
        }
        if raw.calendar != "gregorian" && first_time(&CALENDARS_LOGGED, &raw.calendar) {
            tracing::info!(
                calendar = raw.calendar,
                "the user's calendar is not Gregorian: dates are written in the Gregorian one"
            );
        }
        LocaleRead {
            locale,
            fallbacks,
            forced,
            calendar: raw.calendar,
        }
    })
}

/// The identifiers and fallbacks [`read_locale`] logged.
static FALLBACKS_LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The calendars other than the Gregorian [`read_locale`] logged.
static CALENDARS_LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The OS's name and version, from its numbers (`macOS 27.2.0`), never
/// from the localized version string.
#[must_use]
pub fn os_version() -> String {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    format!(
        "macOS {}.{}.{}",
        v.majorVersion, v.minorVersion, v.patchVersion
    )
}

/// `text` folded as the OS's search folds it.
///
/// `CFStringFold`, insensitive to case, diacritics and width, with no
/// locale (the system's). A tool or a test calls it, never a frame.
#[must_use]
pub fn os_fold(text: &str) -> String {
    // UTF-16 in, so a leading U+FEFF is a character, not a byte-order mark
    // the UTF-8 decoder would drop.
    let units: Vec<u16> = text.encode_utf16().collect();
    let folded = CFMutableString::new(None, 0).expect("CoreFoundation makes a string");
    // SAFETY: `units` holds `units.len()` UTF-16 code units and outlives the
    // call, which copies them.
    unsafe {
        CFMutableString::append_characters(Some(&folded), units.as_ptr(), units.len() as _);
    }
    CFMutableString::fold(
        Some(&folded),
        CFStringCompareFlags::CompareCaseInsensitive
            | CFStringCompareFlags::CompareDiacriticInsensitive
            | CFStringCompareFlags::CompareWidthInsensitive,
        None,
    );
    folded.to_string()
}

/// One locale's formatters' common parts: the locale, the Gregorian
/// calendar in it and UTC, and the locale the templates are read in.
struct Reader {
    locale: Retained<NSLocale>,
    calendar: Retained<NSCalendar>,
    /// `locale` with its calendar forced to Gregorian and its clock kept
    /// ([`gregorian_templates`]): the templates' locale.
    templates: Retained<NSLocale>,
    /// The Gregorian calendar in `templates`.
    template_calendar: Retained<NSCalendar>,
    utc: Retained<NSTimeZone>,
}

impl Reader {
    fn new(id: Option<&str>) -> Self {
        let locale = id.map_or_else(NSLocale::currentLocale, |id| {
            NSLocale::localeWithLocaleIdentifier(&NSString::from_str(id))
        });
        let utc = NSTimeZone::timeZoneForSecondsFromGMT(0);
        let calendar = gregorian_in(&locale, &utc);
        let templates = gregorian_templates(&locale, &calendar, &utc);
        let template_calendar = gregorian_in(&templates, &utc);
        Self {
            locale,
            calendar,
            templates,
            template_calendar,
            utc,
        }
    }

    /// A number formatter in the locale and `style`.
    fn numbers(&self, style: NumberStyle) -> Retained<NSNumberFormatter> {
        let f = NSNumberFormatter::new();
        f.setFormatterBehavior(NSNumberFormatterBehavior::Behavior10_4);
        f.setLocale(Some(&self.locale));
        f.setNumberStyle(match style {
            NumberStyle::Decimal => NSNumberFormatterStyle::DecimalStyle,
            NumberStyle::Percent => NSNumberFormatterStyle::PercentStyle,
            NumberStyle::Currency => NSNumberFormatterStyle::CurrencyStyle,
            NumberStyle::Accounting => NSNumberFormatterStyle::CurrencyAccountingStyle,
        });
        f
    }

    /// A date formatter in the locale, the Gregorian calendar and UTC.
    fn dates(&self) -> Retained<NSDateFormatter> {
        date_formatter(&self.locale, &self.calendar, &self.utc)
    }

    /// A date formatter for `template`, in the templates' locale, the
    /// Gregorian calendar and UTC.
    fn template(&self, template: &str) -> Retained<NSDateFormatter> {
        let f = date_formatter(&self.templates, &self.template_calendar, &self.utc);
        f.setLocalizedDateFormatFromTemplate(&NSString::from_str(template));
        f
    }

    fn raw(&self) -> RawFacts {
        let decimal = self.numbers(NumberStyle::Decimal);
        let currency = self.numbers(NumberStyle::Currency);
        let plain = self.numbers(NumberStyle::Decimal);
        plain.setUsesGroupingSeparator(false);
        let names = self.dates();
        RawFacts {
            id: text_of(&self.locale.localeIdentifier()),
            language: text_of(&self.locale.languageCode()),
            region: (self.locale.regionCode()).map_or_else(String::new, |r| text_of(&r)),
            calendar: text_of(&self.locale.calendarIdentifier()),
            decimal: text_of(&decimal.decimalSeparator()),
            grouping: text_of(&decimal.groupingSeparator()),
            currency_decimal: text_of(&currency.currencyDecimalSeparator()),
            currency_grouping: text_of(&currency.currencyGroupingSeparator()),
            minimum_grouping_digits: minimum_grouping_digits(&decimal),
            digits: std::array::from_fn(|digit| {
                let number = NSNumber::new_u64(digit as u64);
                (plain.stringFromNumber(&number)).map_or_else(String::new, |s| text_of(&s))
            }),
            minus: text_of(&decimal.minusSign()),
            plus: text_of(&decimal.plusSign()),
            percent: text_of(&decimal.percentSymbol()),
            styles: NumberStyle::ALL.map(|style| {
                let f = self.numbers(style);
                if matches!(style, NumberStyle::Currency | NumberStyle::Accounting) {
                    f.setCurrencySymbol(Some(&NSString::from_str("¤")));
                }
                style_facts(&f)
            }),
            currency: (self.locale.currencyCode()).map_or_else(String::new, |c| text_of(&c)),
            currencies: self.currencies(),
            patterns: self.patterns(),
            months: strings(&names.monthSymbols()),
            months_short: strings(&names.shortMonthSymbols()),
            months_standalone: strings(&names.standaloneMonthSymbols()),
            months_standalone_short: strings(&names.shortStandaloneMonthSymbols()),
            months_standalone_narrow: strings(&names.veryShortStandaloneMonthSymbols()),
            weekdays: strings(&names.weekdaySymbols()),
            weekdays_short: strings(&names.shortWeekdaySymbols()),
            weekdays_narrow: strings(&names.veryShortWeekdaySymbols()),
            weekdays_standalone: strings(&names.standaloneWeekdaySymbols()),
            weekdays_standalone_short: strings(&names.shortStandaloneWeekdaySymbols()),
            weekdays_standalone_narrow: strings(&names.veryShortStandaloneWeekdaySymbols()),
            am: text_of(&names.AMSymbol()),
            pm: text_of(&names.PMSymbol()),
            eras: strings(&names.eraSymbols()),
            eras_long: strings(&names.longEraSymbols()),
            first_weekday: small(self.calendar.firstWeekday()),
            min_days_in_first_week: small(self.calendar.minimumDaysInFirstWeek()),
            relative_named: self.relative(
                NSRelativeDateTimeFormatterStyle::Named,
                NSFormattingContext::BeginningOfSentence,
                &samples::RELATIVE_NAMED,
            ),
            relative_numeric: self.relative(
                NSRelativeDateTimeFormatterStyle::Numeric,
                NSFormattingContext::BeginningOfSentence,
                &samples::RELATIVE_DAYS,
            ),
            ranges: self.ranges(),
        }
    }

    /// Every currency the OS knows, sorted by code.
    fn currencies(&self) -> Vec<CurrencyFacts> {
        let common: BTreeSet<String> = (NSLocale::commonISOCurrencyCodes().iter())
            .map(|code| text_of(&code))
            .collect();
        let symbols = NSCharacterSet::symbolCharacterSet();
        let spaces = NSCharacterSet::whitespaceCharacterSet();
        let edge = |c: Option<char>| {
            c.is_some_and(|c| {
                symbols.longCharacterIsMember(u32::from(c))
                    || spaces.longCharacterIsMember(u32::from(c))
            })
        };
        let f = self.numbers(NumberStyle::Currency);
        let mut out: Vec<CurrencyFacts> = (NSLocale::ISOCurrencyCodes().iter())
            .map(|code| {
                f.setCurrencyCode(Some(&code));
                let symbol = text_of(&f.currencySymbol());
                let name = self.locale.localizedStringForCurrencyCode(&code);
                let code = text_of(&code);
                CurrencyFacts {
                    digits: currency_digits(&code)
                        .unwrap_or_else(|| small(f.maximumFractionDigits())),
                    common: common.contains(&code),
                    symbol_edges: [edge(symbol.chars().next()), edge(symbol.chars().last())],
                    name: name.map_or_else(String::new, |n| text_of(&n)),
                    symbol,
                    code,
                }
            })
            .collect();
        out.sort_by(|a, b| a.code.cmp(&b.code));
        out.dedup_by(|a, b| a.code == b.code);
        out
    }

    /// The sample set's date and time patterns, styles then templates, as
    /// the formatter chooses them in the Gregorian calendar: the styles in
    /// the locale, the templates in the templates' locale.
    fn patterns(&self) -> Vec<(String, String)> {
        let styles = samples::DATE_STYLES.iter().map(|&(form, date, time)| {
            let f = self.dates();
            f.setDateStyle(date_style(date));
            f.setTimeStyle(date_style(time));
            (form.to_owned(), text_of(&f.dateFormat()))
        });
        let templates = samples::TEMPLATES.iter().map(|&template| {
            let f = self.template(template);
            (format!("tpl.{template}"), text_of(&f.dateFormat()))
        });
        styles.chain(templates).collect()
    }

    /// Days from today as words, in `style` and `context`.
    fn relative(
        &self,
        style: NSRelativeDateTimeFormatterStyle,
        context: NSFormattingContext,
        days: &[i8],
    ) -> Vec<(i8, String)> {
        let f = NSRelativeDateTimeFormatter::new();
        f.setLocale(Some(&self.locale));
        f.setCalendar(Some(&self.calendar));
        f.setDateTimeStyle(style);
        f.setUnitsStyle(NSRelativeDateTimeFormatterUnitsStyle::Full);
        f.setFormattingContext(context);
        (days.iter())
            .map(|&n| {
                let components = NSDateComponents::new();
                components.setDay(n.into());
                (
                    n,
                    text_of(&f.localizedStringFromDateComponents(&components)),
                )
            })
            .collect()
    }

    /// The OS's output for each range sample, by skeleton.
    fn ranges(&self) -> Vec<(String, Vec<String>)> {
        let f = self.intervals();
        (samples::RANGE_SKELETONS.iter())
            .map(|&skeleton| {
                f.setDateTemplate(Some(&NSString::from_str(skeleton)));
                let outputs = (samples::RANGES.iter())
                    .map(|&(a, b)| text_of(&f.stringFromDate_toDate(&date(a), &date(b))))
                    .collect();
                (skeleton.to_owned(), outputs)
            })
            .collect()
    }

    /// An interval formatter in the locale, its Gregorian calendar and UTC.
    fn intervals(&self) -> Retained<NSDateIntervalFormatter> {
        let f = NSDateIntervalFormatter::new();
        f.setLocale(Some(&self.locale));
        f.setCalendar(Some(&self.calendar));
        f.setTimeZone(Some(&self.utc));
        f
    }

    fn goldens(&self, which: Goldens) -> Vec<(String, String)> {
        // A date style or template some form reads (`date.short`,
        // `tpl.MMMd`).
        let read = |key: &str| DateForm::ALL.iter().any(|form| form.key() == key);
        let mut out = Vec::new();
        for (style, list) in [
            (NumberStyle::Decimal, &samples::NUMBERS[..]),
            (NumberStyle::Percent, &samples::PERCENTS[..]),
        ] {
            let f = self.numbers(style);
            for (i, s) in list.iter().enumerate() {
                out.push((
                    format!("{}.{i}", style.key()),
                    format_fixed(&f, s.value, s.decimals),
                ));
            }
        }
        // A locale with no region has no currency of its own: the listed
        // codes only.
        let own = self
            .locale
            .currencyCode()
            .map_or_else(String::new, |c| text_of(&c));
        let mut codes: Vec<&str> = samples::MONEY_CODES.to_vec();
        if !own.is_empty() && !codes.contains(&own.as_str()) {
            codes.push(&own);
        }
        for style in [NumberStyle::Currency, NumberStyle::Accounting] {
            let name = if style == NumberStyle::Currency {
                "money"
            } else {
                "accounting"
            };
            for code in &codes {
                let f = self.numbers(style);
                f.setCurrencyCode(Some(&NSString::from_str(code)));
                let digits =
                    currency_digits(code).unwrap_or_else(|| small(f.maximumFractionDigits()));
                for (i, &value) in samples::MONEY.iter().enumerate() {
                    out.push((
                        format!("{name}.{code}.{i}"),
                        format_fixed(&f, value, digits),
                    ));
                }
            }
        }
        for &(form, date_form, time_form) in &samples::DATE_STYLES {
            if which == Goldens::Checked && !read(form) {
                continue;
            }
            let f = self.dates();
            f.setDateStyle(date_style(date_form));
            f.setTimeStyle(date_style(time_form));
            push_dates(&mut out, form, &f);
        }
        for template in samples::TEMPLATES {
            let key = format!("tpl.{template}");
            if which == Goldens::Checked && !read(&key) {
                continue;
            }
            let f = self.template(template);
            push_dates(&mut out, &key, &f);
        }
        if which == Goldens::Checked {
            return out;
        }
        let f = self.intervals();
        for skeleton in samples::RANGE_SKELETONS {
            f.setDateTemplate(Some(&NSString::from_str(skeleton)));
            for (i, &(a, b)) in samples::HELD_OUT_RANGES.iter().enumerate() {
                out.push((
                    format!("range.{skeleton}.{i}"),
                    text_of(&f.stringFromDate_toDate(&date(a), &date(b))),
                ));
            }
        }
        out
    }

    fn probes(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for style in [NumberStyle::Currency, NumberStyle::Accounting] {
            let facts = style_facts(&self.numbers(style));
            for (field, value) in [
                ("positive_prefix", facts.positive_prefix),
                ("positive_suffix", facts.positive_suffix),
                ("negative_prefix", facts.negative_prefix),
                ("negative_suffix", facts.negative_suffix),
            ] {
                out.push((format!("{}_default.{field}", style.key()), value));
            }
        }
        let rounded_zero = Fixed::new(-1, 3);
        let decimal = self.numbers(NumberStyle::Decimal);
        out.push((
            "rounded_zero.decimal".to_owned(),
            format_fixed(&decimal, rounded_zero, 2),
        ));
        let currency = self.numbers(NumberStyle::Currency);
        out.push((
            "rounded_zero.currency".to_owned(),
            format_fixed(&currency, rounded_zero, 2),
        ));
        let fresh = self.numbers(NumberStyle::Decimal);
        out.push((
            "rounding_mode".to_owned(),
            fresh.roundingMode().0.to_string(),
        ));
        let increments: Vec<String> = (NSLocale::ISOCurrencyCodes().iter())
            .filter_map(|code| {
                let code = text_of(&code);
                let (_, increment) = currency_info(&code)?;
                (increment != 0.0).then(|| format!("{code}:{increment}"))
            })
            .collect();
        out.push(("rounding_increments".to_owned(), increments.join(" ")));
        for text in [
            "2.675",
            "2.665",
            "1.115",
            "12345678901234567.89",
            "1234567890123456789.125",
            "0.12500000000000000001",
        ] {
            decimal.setMinimumFractionDigits(2);
            decimal.setMaximumFractionDigits(2);
            decimal.setRoundingMode(NSNumberFormatterRoundingMode::RoundHalfEven);
            let double: f64 = text.parse().expect("a sample number");
            let from_double = decimal.stringFromNumber(&NSNumber::new_f64(double));
            let exact = NSDecimalNumber::decimalNumberWithString(Some(&NSString::from_str(text)));
            let from_decimal = decimal.stringFromNumber(&exact);
            let shown = |s: Option<Retained<NSString>>| s.map_or_else(String::new, |s| text_of(&s));
            out.push((format!("double.{text}"), shown(from_double)));
            out.push((format!("decimal_number.{text}"), shown(from_decimal)));
        }
        for template in samples::TEMPLATES {
            let pattern = NSDateFormatter::dateFormatFromTemplate_options_locale(
                &NSString::from_str(template),
                0,
                Some(&self.templates),
            );
            let pattern = pattern.map_or_else(String::new, |p| text_of(&p));
            out.push((format!("template_api.{template}"), pattern));
        }
        let middle = self.relative(
            NSRelativeDateTimeFormatterStyle::Named,
            NSFormattingContext::MiddleOfSentence,
            &samples::RELATIVE_NAMED,
        );
        for (days, words) in middle {
            out.push((format!("relative.middle.{days}"), words));
        }
        out
    }
}

/// The Gregorian calendar in `locale` and `zone`.
fn gregorian_in(locale: &NSLocale, zone: &NSTimeZone) -> Retained<NSCalendar> {
    // SAFETY: `NSCalendarIdentifierGregorian` is an immutable Foundation
    // static.
    let gregorian = unsafe { NSCalendarIdentifierGregorian };
    let calendar = NSCalendar::calendarWithIdentifier(gregorian)
        .expect("Foundation has the Gregorian calendar");
    calendar.setLocale(Some(locale));
    calendar.setTimeZone(zone);
    calendar
}

/// A date formatter in `locale`, `calendar` and `zone`.
fn date_formatter(
    locale: &NSLocale,
    calendar: &NSCalendar,
    zone: &NSTimeZone,
) -> Retained<NSDateFormatter> {
    let f = NSDateFormatter::new();
    f.setFormatterBehavior(NSDateFormatterBehavior::Behavior10_4);
    f.setLocale(Some(locale));
    f.setCalendar(Some(calendar));
    f.setTimeZone(Some(zone));
    f
}

/// The locale the templates are read in: `locale` with its calendar
/// forced to Gregorian and its clock kept (design note §3.1, the calendar
/// ruling of 2026-12-13).
///
/// A calendar keyword changes the templates even with the Gregorian
/// calendar set on the formatter (Buddhist adds an era, Japanese and
/// Chinese replace the year and reorder the month and day, ISO 8601 moves
/// the day period), and some regions change them with none (`ar_SA`,
/// `fa_AF`). So every read forces it, whatever the calendar: under the
/// Gregorian calendar the forced read is the plain one. The identifier
/// carries no 24-hour setting, so the hours are set from the cycle the
/// locale's own `jm` writes. A forced locale that would not be Gregorian,
/// would read another region or would write another clock is not used:
/// `locale` is, logged once per identifier.
///
/// One OS data limit: `fa_AF`'s Gregorian templates are in the US order
/// (`M/d/y`, `MMM d, y`) beside its day-first styles (`d MMM y`), so its
/// month-day and medium date differ in order. The rule that forces only
/// templates carrying an era or a cyclic or related year was measured
/// against this one (design note, amendments of 2026-12-16) and left two
/// other locales unforced; a test pins `fa_AF`'s output.
fn gregorian_templates(
    locale: &NSLocale,
    calendar: &NSCalendar,
    zone: &NSTimeZone,
) -> Retained<NSLocale> {
    let own = jm_pattern(locale, calendar, zone);
    let id = forced_id(&locale.localeIdentifier(), &own);
    let forced = NSLocale::localeWithLocaleIdentifier(&id);
    if forced_holds(locale, &forced, &own, &jm_pattern(&forced, calendar, zone)) {
        return forced;
    }
    let id = text_of(&locale.localeIdentifier());
    if first_time(&FORCING_REFUSED, &id) {
        tracing::warn!(
            id,
            forced = text_of(&forced.localeIdentifier()),
            "the locale's templates are read with its own calendar"
        );
    }
    Message::retain(locale)
}

/// The pattern `locale` writes a time in, hours and minutes (`jm`).
fn jm_pattern(locale: &NSLocale, calendar: &NSCalendar, zone: &NSTimeZone) -> String {
    let f = date_formatter(locale, calendar, zone);
    f.setLocalizedDateFormatFromTemplate(&NSString::from_str("jm"));
    text_of(&f.dateFormat())
}

/// `id` with its `calendar` keyword set to `gregorian` and its `hours` to
/// the cycle `jm` writes, rebuilt as the OS writes an identifier
/// (`en_US@calendar=gregorian;hours=h23;rg=dezzzz`).
///
/// The identifier's own components, parsed and overwritten: an
/// `NSLocaleCalendar` component added beside a `calendar` keyword does
/// not replace it. `hours` is left as it is when `jm` has no hour.
fn forced_id(id: &NSString, jm: &str) -> Retained<NSString> {
    match hour_cycle(jm) {
        Some(cycle) => with_keywords(id, &[("calendar", "gregorian"), ("hours", cycle)]),
        None => with_keywords(id, &[("calendar", "gregorian")]),
    }
}

/// `id` with each keyword in `keywords` set, parsed into its components
/// and rebuilt by the OS.
fn with_keywords(id: &NSString, keywords: &[(&str, &str)]) -> Retained<NSString> {
    let (mut keys, mut values) = NSLocale::componentsFromLocaleIdentifier(id).to_vecs();
    for &(key, value) in keywords {
        let value = NSString::from_str(value);
        match keys.iter().position(|k| text_of(k) == key) {
            Some(at) => values[at] = value,
            None => {
                keys.push(NSString::from_str(key));
                values.push(value);
            }
        }
    }
    let keys: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&NSString> = values.iter().map(|v| &**v).collect();
    NSLocale::localeIdentifierFromComponents(&NSDictionary::from_slices(&keys, &values))
}

/// The `hours` keyword's value for the first hour field of `pattern`
/// outside quotes: `h` is `h12`, `H` `h23`, `K` `h11`, `k` `h24`.
fn hour_cycle(pattern: &str) -> Option<&'static str> {
    let mut quoted = false;
    for c in pattern.chars() {
        match c {
            '\'' => quoted = !quoted,
            _ if quoted => {}
            'h' => return Some("h12"),
            'H' => return Some("h23"),
            'K' => return Some("h11"),
            'k' => return Some("h24"),
            _ => {}
        }
    }
    None
}

/// Whether `forced` is what the templates need of `locale`: Gregorian,
/// with `locale`'s region override (`rg=`) and region code, and the clock
/// its time pattern (`forced_jm`) writes the one `locale`'s (`own_jm`)
/// does.
fn forced_holds(locale: &NSLocale, forced: &NSLocale, own_jm: &str, forced_jm: &str) -> bool {
    let id = text_of(&forced.localeIdentifier());
    let region_override = |id: &str| {
        let keywords = id.split_once('@').map_or("", |(_, k)| k);
        keywords
            .split(';')
            .find(|k| k.starts_with("rg="))
            .map(str::to_owned)
    };
    let region = |l: &NSLocale| l.regionCode().map(|r| text_of(&r));
    id.split_once('@')
        .is_some_and(|(_, k)| k.split(';').any(|k| k == "calendar=gregorian"))
        && region_override(&id) == region_override(&text_of(&locale.localeIdentifier()))
        && region(forced) == region(locale)
        && hour_cycle(forced_jm) == hour_cycle(own_jm)
}

/// The identifiers whose forced template locale was refused.
static FORCING_REFUSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether `value` is new to `seen`, which then holds it: a log line once
/// per distinct value, for the process.
fn first_time(seen: &Mutex<Vec<String>>, value: &str) -> bool {
    let mut seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.iter().any(|s| s == value) {
        return false;
    }
    seen.push(value.to_owned());
    true
}

/// A number style's affixes, grouping sizes and patterns as the formatter
/// has them now.
fn style_facts(f: &NSNumberFormatter) -> StyleFacts {
    StyleFacts {
        positive_prefix: text_of(&f.positivePrefix()),
        positive_suffix: text_of(&f.positiveSuffix()),
        negative_prefix: text_of(&f.negativePrefix()),
        negative_suffix: text_of(&f.negativeSuffix()),
        positive_format: text_of(&f.positiveFormat()),
        negative_format: text_of(&f.negativeFormat()),
        grouping_size: small(f.groupingSize()),
        secondary_grouping_size: small(f.secondaryGroupingSize()),
    }
}

/// `value` shown with exactly `decimals` decimals, half-even, through a
/// double: under kui-locale's sample rule the nearest double gives the
/// exact digits.
fn format_fixed(f: &NSNumberFormatter, value: Fixed, decimals: u8) -> String {
    f.setMinimumFractionDigits(decimals.into());
    f.setMaximumFractionDigits(decimals.into());
    f.setRoundingMode(NSNumberFormatterRoundingMode::RoundHalfEven);
    #[expect(
        clippy::cast_precision_loss,
        reason = "the sample rule: at most 15 significant digits, exact in a double"
    )]
    let double = value.raw as f64 / 10_f64.powi(i32::from(value.scale));
    (f.stringFromNumber(&NSNumber::new_f64(double))).map_or_else(String::new, |s| text_of(&s))
}

/// Each sample date shown by `f`, keyed `<form>.<i>`.
fn push_dates(out: &mut Vec<(String, String)>, form: &str, f: &NSDateFormatter) {
    for (i, &at) in samples::DATES.iter().enumerate() {
        out.push((format!("{form}.{i}"), text_of(&f.stringFromDate(&date(at)))));
    }
}

/// The instant of a civil date and time in UTC.
fn date(at: Civil) -> Retained<NSDate> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "sample instants are whole seconds far inside a double's exact range"
    )]
    let seconds = at.unix_seconds() as f64;
    NSDate::dateWithTimeIntervalSince1970(seconds)
}

const fn date_style(style: Style) -> NSDateFormatterStyle {
    match style {
        Style::None => NSDateFormatterStyle::NoStyle,
        Style::Short => NSDateFormatterStyle::ShortStyle,
        Style::Medium => NSDateFormatterStyle::MediumStyle,
        Style::Long => NSDateFormatterStyle::LongStyle,
        Style::Full => NSDateFormatterStyle::FullStyle,
    }
}

/// A currency's default decimals by the OS's (CLDR's) data, `None` for a
/// code it does not know.
fn currency_digits(code: &str) -> Option<u8> {
    currency_info(code).map(|(digits, _)| digits)
}

/// A currency's default decimals and rounding increment by the OS's data.
/// The increment is 0 for every code on macOS 27.2; the capture's
/// `rounding_increments` probe lists any that is not.
fn currency_info(code: &str) -> Option<(u8, f64)> {
    let code = CFString::from_str(code);
    let mut digits = 0_i32;
    let mut increment = 0.0_f64;
    // SAFETY: both out-pointers are live locals the call writes once, and
    // `code` is a live string.
    let known = unsafe {
        CFNumberFormatter::decimal_info_for_currency_code(
            Some(&code),
            &raw mut digits,
            &raw mut increment,
        )
    };
    known.then(|| (u8::try_from(digits).unwrap_or(0), increment))
}

/// How many digits a number's first group needs before the locale groups
/// at all: 2 in Spanish, which writes 1234 and 12.345.
///
/// The formatter says it since macOS 15. On macOS 14, KUI's floor, the
/// message would end the process, so it is read from what the formatter
/// writes.
fn minimum_grouping_digits(decimal: &NSNumberFormatter) -> u8 {
    if decimal.respondsToSelector(sel!(minimumGroupingDigits)) {
        small(decimal.minimumGroupingDigits().max(0).cast_unsigned())
    } else {
        written_minimum_grouping(decimal)
    }
}

/// [`minimum_grouping_digits`] from the texts of 1000, 10000 and 100000
/// (for groups of three): the first that has a separator. 1 when none has.
fn written_minimum_grouping(decimal: &NSNumberFormatter) -> u8 {
    let separator = text_of(&decimal.groupingSeparator());
    let size = u32::from(small(decimal.groupingSize())).min(9);
    let grouped = |minimum: &u8| {
        let number = NSNumber::new_u64(10_u64.pow(size + u32::from(*minimum) - 1));
        (decimal.stringFromNumber(&number)).is_some_and(|s| text_of(&s).contains(&separator))
    };
    (1..=3).find(grouped).unwrap_or(1)
}

/// A count the OS gives as a word, held in a byte (they are below 10).
fn small(n: usize) -> u8 {
    u8::try_from(n).unwrap_or(u8::MAX)
}

/// `string`'s text, read checked ([`utf8_of`], F-767): one with no UTF-8
/// form (a lone surrogate) reads as empty, as an absent string does.
fn text_of(string: &NSString) -> String {
    utf8_of(string, str::to_owned).unwrap_or_default()
}

fn strings(list: &NSArray<NSString>) -> Vec<String> {
    list.iter().map(|s| text_of(&s)).collect()
}

#[cfg(test)]
mod parity;

#[cfg(test)]
mod tests {
    use super::*;

    /// On macOS 14 the minimum grouping is read from what the formatter
    /// writes: the same as its own answer, where it has one, in the
    /// fixtures' locales and others that group from five digits.
    #[test]
    fn the_minimum_grouping_is_the_one_written() {
        let read = |id: &str| {
            autoreleasepool(|_| {
                let decimal = Reader::new(Some(id)).numbers(NumberStyle::Decimal);
                (
                    minimum_grouping_digits(&decimal),
                    written_minimum_grouping(&decimal),
                )
            })
        };
        let ids = "ar_EG de_AT de_CH de_DE en_DE en_GB en_IN en_US es_ES fi_FI fr_CA fr_FR it_IT \
                   ja_JP pl_PL pt_BR pt_PT sv_SE th_TH tr_TR zh_CN";
        for id in ids.split_whitespace() {
            let (own, written) = read(id);
            assert_eq!(written, own, "{id}");
        }
        assert_eq!(read("es_ES").1, 2, "1234 and 12.345");
        assert_eq!(read("en_US").1, 1, "1,234");
    }

    /// A spot check of the read on known locales: the marks, the grouping
    /// sizes, the currency and its digits, a name, a pattern, the first
    /// weekday and a golden. The full comparison is the fixtures'.
    #[test]
    fn known_locales_read_their_facts() {
        let us = read_raw(Some("en_US"));
        assert_eq!((us.decimal.as_str(), us.grouping.as_str()), (".", ","));
        assert_eq!(
            (us.styles[0].grouping_size, us.currency.as_str()),
            (3, "USD")
        );
        assert_eq!(us.months[0], "January");
        assert_eq!(us.first_weekday, 1, "Sunday");
        let jpy = us.currencies.iter().find(|c| c.code == "JPY").expect("JPY");
        let kwd = us.currencies.iter().find(|c| c.code == "KWD").expect("KWD");
        assert_eq!((jpy.digits, kwd.digits), (0, 3));
        // Whether each end of a symbol is a symbol or space: `CA$`, `€`, `CHF`.
        let edges = |code: &str| {
            let c = us.currencies.iter().find(|c| c.code == code);
            c.expect(code).symbol_edges
        };
        assert_eq!(edges("CAD"), [false, true]);
        assert_eq!((edges("EUR"), edges("CHF")), ([true, true], [false, false]));
        // The money styles' affixes are read with the symbol's slot.
        assert_eq!(us.styles[2].positive_prefix, "¤", "{:?}", us.styles[2]);
        assert_eq!(us.styles[3].negative_prefix, "(¤", "{:?}", us.styles[3]);

        let de = read_raw(Some("de_DE"));
        assert_eq!((de.decimal.as_str(), de.grouping.as_str()), (",", "."));
        assert_eq!((de.currency.as_str(), de.first_weekday), ("EUR", 2));
        // Grouping sizes are each style's own: en_IN's money is in lakhs,
        // its accounting in thousands.
        let india = read_raw(Some("en_IN"));
        let sizes = |s: &StyleFacts| (s.grouping_size, s.secondary_grouping_size);
        assert_eq!(
            (sizes(&india.styles[0]), sizes(&india.styles[2])),
            ((3, 2), (3, 2))
        );
        assert_eq!(sizes(&india.styles[3]), (3, 0));
        // A calendar that is not Gregorian is named, and not used.
        let thai = read_raw(Some("th_TH"));
        assert_eq!(thai.calendar, "buddhist");
        let thai_dates: std::collections::BTreeMap<_, _> =
            read_goldens(Some("th_TH")).into_iter().collect();
        assert!(
            thai_dates["tpl.y.0"].contains("2026"),
            "{}",
            thai_dates["tpl.y.0"]
        );

        let goldens: std::collections::BTreeMap<_, _> =
            read_goldens(Some("de_DE")).into_iter().collect();
        assert_eq!(goldens["decimal.5"], "1.234.567");
        assert_eq!(goldens["decimal.9"], "2,12", "half-even");
        assert!(
            goldens["money.EUR.1"].contains("1.234,50"),
            "{}",
            goldens["money.EUR.1"]
        );
        // Dates are read in UTC: 2026-01-15 09:05:07 and 2026-03-09 00:00.
        assert_eq!(goldens["time.short.0"], "09:05");
        assert_eq!(goldens["date.short.2"], "09.03.26");
    }

    /// The calendar keywords the calendar tests read: every calendar the
    /// OS names by a keyword, the Gregorian one first.
    const CALENDARS: [&str; 17] = [
        "gregorian",
        "buddhist",
        "japanese",
        "chinese",
        "dangi",
        "islamic",
        "islamic-civil",
        "islamic-tbla",
        "islamic-umalqura",
        "hebrew",
        "persian",
        "iso8601",
        "roc",
        "indian",
        "coptic",
        "ethiopic",
        "ethioaa",
    ];

    /// `id` with its `calendar` keyword set to `calendar`.
    fn in_calendar(id: &str, calendar: &str) -> String {
        text_of(&with_keywords(
            &NSString::from_str(id),
            &[("calendar", calendar)],
        ))
    }

    /// The forced identifier says Gregorian, keeps the region override and
    /// sets the hours to the cycle the locale's own `jm` writes; an hour
    /// letter in quotes is text.
    #[test]
    fn the_templates_locale_is_gregorian_with_the_clock_kept() {
        assert_eq!(hour_cycle("h:mm\u{202f}a"), Some("h12"));
        assert_eq!(hour_cycle("a h:mm"), Some("h12"));
        assert_eq!(hour_cycle("HH:mm"), Some("h23"));
        assert_eq!(hour_cycle("K:mm a"), Some("h11"));
        assert_eq!(hour_cycle("k:mm"), Some("h24"));
        assert_eq!(hour_cycle("'h' HH:mm"), Some("h23"));
        assert_eq!(hour_cycle("y"), None);
        autoreleasepool(|_| {
            let forced = |id: &str, jm: &str| text_of(&forced_id(&NSString::from_str(id), jm));
            assert_eq!(
                forced("en_US@calendar=buddhist;rg=dezzzz", "HH:mm"),
                "en_US@calendar=gregorian;hours=h23;rg=dezzzz"
            );
            assert_eq!(
                forced("th_TH", "HH:mm"),
                "th_TH@calendar=gregorian;hours=h23"
            );
            assert_eq!(forced("en_US", "y"), "en_US@calendar=gregorian");
            for id in [
                "en_US@rg=dezzzz",
                "en_US@calendar=buddhist;rg=dezzzz",
                "ja_JP_TRADITIONAL",
                "ko_KR@calendar=iso8601",
                "ar_SA",
            ] {
                let locale = NSLocale::localeWithLocaleIdentifier(&NSString::from_str(id));
                let id_made = NSLocale::localeWithLocaleIdentifier(&forced_id(
                    &locale.localeIdentifier(),
                    "h:mm a",
                ));
                assert!(forced_holds(&locale, &id_made, "h:mm a", "h:mm a"), "{id}");
                // Another clock is refused.
                assert!(!forced_holds(&locale, &id_made, "HH:mm", "h:mm a"), "{id}");
            }
            // Another region is refused, and so is a dropped override.
            let us = NSLocale::localeWithLocaleIdentifier(&NSString::from_str("en_US@rg=dezzzz"));
            let other = NSLocale::localeWithLocaleIdentifier(&NSString::from_str(
                "en_US@calendar=gregorian",
            ));
            assert!(!forced_holds(&us, &other, "HH:mm", "HH:mm"));
            let plain = NSLocale::localeWithLocaleIdentifier(&NSString::from_str("en_US"));
            assert!(
                !forced_holds(&plain, &plain, "h:mm a", "h:mm a"),
                "not Gregorian by keyword"
            );
        });
    }

    /// The user's clock is kept: the identifier names no 24-hour setting,
    /// so `hours` carries it from the locale's own `jm` to the templates.
    #[test]
    fn the_hours_carry_the_clock_to_the_templates() {
        autoreleasepool(|_| {
            let jm = |id: &Retained<NSString>| {
                let locale = NSLocale::localeWithLocaleIdentifier(id);
                let utc = NSTimeZone::timeZoneForSecondsFromGMT(0);
                let f = date_formatter(&locale, &gregorian_in(&locale, &utc), &utc);
                f.setLocalizedDateFormatFromTemplate(&NSString::from_str("jm"));
                text_of(&f.dateFormat())
            };
            let us = NSString::from_str("en_US");
            let de = NSString::from_str("de_DE");
            assert_eq!(jm(&us), "h:mm\u{202f}a");
            assert_eq!(jm(&forced_id(&us, "HH:mm")), "HH:mm", "24-hour kept");
            assert_eq!(jm(&de), "HH:mm");
            assert_eq!(
                jm(&forced_id(&de, "h:mm a")),
                "h:mm\u{202f}a",
                "12-hour kept"
            );
        });
    }

    /// The facts with the calendar's own parts blanked: the identifier,
    /// the calendar and the week.
    fn beside_the_calendar(mut raw: RawFacts) -> RawFacts {
        raw.id.clear();
        raw.calendar.clear();
        raw.first_weekday = 0;
        raw.min_days_in_first_week = 0;
        raw
    }

    /// The calendar ruling's test: under every calendar keyword each
    /// fixture's templates, names, style patterns, ranges, relative words
    /// (every raw fact but the identifier, the calendar and the week)
    /// equal the `calendar=gregorian` read. The week follows what macOS
    /// gives for the calendar: ISO 8601's Monday and four days, the
    /// region's otherwise.
    #[test]
    fn a_calendar_keyword_moves_only_the_week() {
        use kui_locale::testing::FIXTURE_IDS;
        let mut reads = 0;
        for id in FIXTURE_IDS {
            let gregorian = read_raw(Some(&in_calendar(id, "gregorian")));
            let week = (gregorian.first_weekday, gregorian.min_days_in_first_week);
            let gregorian = beside_the_calendar(gregorian);
            // The identifier as it is, whatever calendar its region has
            // (ar_SA's is Islamic, th_TH's Buddhist): the same facts.
            assert_eq!(
                beside_the_calendar(read_raw(Some(id))),
                gregorian,
                "{id} as it is"
            );
            for calendar in &CALENDARS[1..] {
                let raw = read_raw(Some(&in_calendar(id, calendar)));
                // The keyword took (`ethioaa` reads as
                // `ethiopic-amete-alem`).
                assert_ne!(raw.calendar, "gregorian", "{id} {calendar}");
                let want = if *calendar == "iso8601" { (2, 4) } else { week };
                assert_eq!(
                    (raw.first_weekday, raw.min_days_in_first_week),
                    want,
                    "{id} {calendar}: the week"
                );
                let raw = beside_the_calendar(raw);
                if raw != gregorian {
                    let was = format!("{gregorian:?}");
                    let now = format!("{raw:?}");
                    let at = was.bytes().zip(now.bytes()).position(|(a, b)| a != b);
                    let at = at.unwrap_or(0).saturating_sub(80);
                    panic!(
                        "{id} {calendar}: {} | {}",
                        &was[at..(at + 200).min(was.len())],
                        &now[at..(at + 200).min(now.len())]
                    );
                }
                reads += 1;
            }
        }
        assert_eq!(reads, FIXTURE_IDS.len() * 16);
    }

    /// The sweep, 238 reads (17 calendars × 14 base locales, and each base
    /// as it is): every forced template locale holds (Gregorian, the
    /// region kept), and its templates are the Gregorian read's, so none
    /// carries an era or a cyclic year the Gregorian read has not; and each
    /// checked read forces nothing, so the goldens under a keyword are the
    /// derivation's too.
    #[test]
    fn every_calendar_reads_the_gregorian_templates() {
        let bases = [
            "en_US",
            "en_US@rg=dezzzz",
            "de_DE",
            "ja_JP",
            "ko_KR",
            "th_TH",
            "ar_SA",
            "fa_IR",
            // An OS data limit, forced all the same (design note,
            // amendments of 2026-12-16): its Gregorian templates are in
            // the US order.
            "fa_AF",
            "he_IL",
            "zh_CN",
            "zh_TW",
            "hi_IN",
            "ru_RU",
        ];
        let templates = |reader: &Reader| -> Vec<(String, String)> {
            (reader.patterns().into_iter())
                .filter(|(key, _)| key.starts_with("tpl."))
                .collect()
        };
        let mut reads = 0;
        for base in bases {
            autoreleasepool(|_| {
                let gregorian = templates(&Reader::new(Some(&in_calendar(base, "gregorian"))));
                assert_eq!(
                    templates(&Reader::new(Some(base))),
                    gregorian,
                    "{base} as it is"
                );
                for calendar in CALENDARS {
                    let reader = Reader::new(Some(&in_calendar(base, calendar)));
                    let own = jm_pattern(&reader.locale, &reader.calendar, &reader.utc);
                    let forced =
                        jm_pattern(&reader.templates, &reader.template_calendar, &reader.utc);
                    assert!(
                        forced_holds(&reader.locale, &reader.templates, &own, &forced),
                        "{base} {calendar}: {} ({own} | {forced})",
                        text_of(&reader.templates.localeIdentifier())
                    );
                    assert_eq!(templates(&reader), gregorian, "{base} {calendar}");
                    let read = read_locale(Some(&in_calendar(base, calendar)));
                    assert_eq!(read.forced, Fallbacks::NONE, "{base} {calendar}");
                    reads += 1;
                }
            });
        }
        assert_eq!(reads, 238);
    }

    /// An OS data limit, pinned (design note, amendments of 2026-12-16):
    /// `fa_AF` (Persian by its region) has Gregorian templates in the US
    /// order beside its day-first styles, so its month-day and medium date
    /// differ in order. Should this fail, the OS changed: measure the rule
    /// that forces only templates with an era or a cyclic or related year
    /// again.
    #[test]
    fn fa_af_has_us_ordered_gregorian_templates() {
        let raw = read_raw(Some("fa_AF"));
        let pattern = |key: &str| {
            (raw.patterns.iter())
                .find(|(k, _)| k == key)
                .map(|(_, p)| p.as_str())
        };
        assert_eq!(raw.calendar, "persian");
        assert_eq!(pattern("date.medium"), Some("d MMM y"));
        assert_eq!(pattern("tpl.yMd"), Some("M/d/y"));
        assert_eq!(pattern("tpl.yMMMd"), Some("MMM d, y"));
        assert_eq!(pattern("tpl.MMMd"), Some("MMM d"));
    }

    /// Under the current locale, with the user's settings: the forced
    /// templates keep the user's clock (the hour fields of `jm` and `jms`
    /// as the current locale writes them), and under the Gregorian
    /// calendar they are the current locale's own.
    #[test]
    fn the_current_locale_reads_its_own_templates_forced() {
        autoreleasepool(|_| {
            let reader = Reader::new(None);
            let forced: Vec<String> = (samples::TEMPLATES.iter())
                .map(|t| text_of(&reader.template(t).dateFormat()))
                .collect();
            let plain: Vec<String> = (samples::TEMPLATES.iter())
                .map(|t| {
                    let f = reader.dates();
                    f.setLocalizedDateFormatFromTemplate(&NSString::from_str(t));
                    text_of(&f.dateFormat())
                })
                .collect();
            for (i, t) in samples::TEMPLATES.iter().enumerate() {
                if t.starts_with('j') {
                    assert_eq!(hour_cycle(&forced[i]), hour_cycle(&plain[i]), "{t}");
                }
            }
            let calendar = text_of(&reader.locale.calendarIdentifier());
            if calendar == "gregorian" {
                assert_eq!(forced, plain);
            } else {
                println!("the current calendar is {calendar}: templates {forced:?}, own {plain:?}");
            }
        });
    }

    /// The read KUI formats with: derived, checked and logged once.
    #[test]
    fn a_locale_read_is_derived_and_checked() {
        let us = read_locale(Some("en_US"));
        assert_eq!(us.fallbacks, Fallbacks::NONE);
        assert_eq!(us.forced, Fallbacks::NONE);
        assert_eq!(
            (us.locale.id(), us.calendar.as_str()),
            ("en_US", "gregorian")
        );
        // A Buddhist locale is formatted in its Gregorian patterns.
        let thai = read_locale(Some("th_TH"));
        assert_eq!(thai.calendar, "buddhist");
        assert_eq!(thai.fallbacks, Fallbacks::NONE);
        // The flexible day period (`B`) takes its named fallback, AM and
        // PM, and the self-check leaves the time be.
        let taiwan = read_locale(Some("zh_TW"));
        assert!(
            taiwan.fallbacks.contains(Fallbacks::DAY_PERIOD),
            "{:?}",
            taiwan.fallbacks
        );
        assert_eq!(taiwan.forced, Fallbacks::NONE);
        assert!(taiwan.locale.hour12());
        // Saudi Arabia's own calendar is Islamic: Gregorian dates still.
        let saudi = read_locale(Some("ar_SA"));
        assert_ne!(saudi.calendar, "gregorian");
        assert_eq!(saudi.forced, Fallbacks::NONE);
    }

    /// Every key the self-check asks for is in a checked read: the check
    /// compares no key with no golden, so a key the read leaves out or
    /// spells otherwise would turn a check off unseen. In each fixture
    /// locale and the current one: a failure with `None` names the
    /// machine's own locale and settings.
    #[test]
    fn a_checked_read_holds_every_key_the_check_asks_for() {
        use kui_locale::testing::FIXTURE_IDS;
        use std::cell::RefCell;
        use std::collections::BTreeSet;
        let ids = FIXTURE_IDS.iter().map(|id| Some(*id)).chain([None]);
        for id in ids {
            autoreleasepool(|_| {
                let reader = Reader::new(id);
                let raw = reader.raw();
                let goldens: HashMap<String, String> =
                    reader.goldens(Goldens::Checked).into_iter().collect();
                let asked = RefCell::new(BTreeSet::new());
                let _ = samples::derive_checked(&raw, &|key| {
                    asked.borrow_mut().insert(key.to_owned());
                    goldens.get(key).map(String::as_str)
                });
                let asked = asked.into_inner();
                assert!(!asked.is_empty(), "{id:?}: the check asked for nothing");
                let missing: Vec<&String> = (asked.iter())
                    .filter(|key| !goldens.contains_key(*key))
                    .collect();
                assert!(missing.is_empty(), "{id:?}: {missing:?}");
            });
        }
    }

    /// A style the OS writes otherwise is derived again as its fallback:
    /// the fixture's decimal golden edited, the read writes the decimal
    /// style's fallback (ASCII digits, primary grouping) and says so.
    #[test]
    fn the_check_derives_a_differing_style_again() {
        use kui_locale::testing::fixture;
        use kui_locale::{Fixed, Fmt};
        let mut india = fixture("en_IN");
        let (_, _, forced) = samples::derive_checked(&india.raw, &|key| {
            india.goldens.get(key).map(String::as_str)
        });
        assert_eq!(forced, Fallbacks::NONE);
        india
            .goldens
            .insert("decimal.5".to_owned(), "not what KUI writes".to_owned());
        let (locale, fallbacks, forced) = samples::derive_checked(&india.raw, &|key| {
            india.goldens.get(key).map(String::as_str)
        });
        assert_eq!(forced, Fallbacks::DECIMAL);
        assert!(fallbacks.contains(Fallbacks::DECIMAL), "{fallbacks:?}");
        let lakhs = Fmt::number(Fixed::new(1_234_567, 0)).figure(&locale);
        assert_eq!(lakhs.to_string(), "1,234,567", "primary grouping only");
    }

    /// A log line once per distinct value, for the process.
    #[test]
    fn a_value_is_logged_once() {
        let seen = Mutex::new(Vec::new());
        assert!(first_time(&seen, "buddhist"));
        assert!(!first_time(&seen, "buddhist"));
        assert!(first_time(&seen, "japanese"));
        assert!(!first_time(&seen, "japanese"));
    }

    /// An [`os_version`] up to its minor number (`macOS 27.2`): the release
    /// whose locale data a fixture holds. A patch update (27.2.1) keeps it.
    fn release(os: &str) -> &str {
        os.match_indices('.').nth(1).map_or(os, |(at, _)| &os[..at])
    }

    #[test]
    fn a_patch_update_keeps_the_release() {
        assert_eq!(release("macOS 27.2.1"), release("macOS 27.2.0"));
        assert_eq!(release("macOS 27.2.0"), "macOS 27.2");
        assert_ne!(release("macOS 27.3.0"), release("macOS 27.2.0"));
        assert_ne!(release("macOS 28.2.0"), release("macOS 27.2.0"));
        assert_eq!(release(&os_version()).matches('.').count(), 1);
    }

    /// Each checked-in fixture against what this OS reads now. On the OS
    /// release that captured it (major and minor: a patch update keeps it),
    /// any difference fails: a stale or hand-edited fixture. On another
    /// release the differences are drift, printed by fixture (`cargo test
    /// -- --nocapture` shows them; the `locale_capture` example and a diff
    /// are the full report).
    #[test]
    fn the_fixtures_are_this_os_read_again() {
        use kui_locale::testing::{FIXTURE_IDS, Fixture, fixture};
        let os = os_version();
        for id in FIXTURE_IDS {
            let was = fixture(id);
            let same_os = release(&was.os) == release(&os);
            let now = Fixture {
                os: was.os.clone(),
                raw: read_raw(Some(id)),
                goldens: read_goldens(Some(id)).into_iter().collect(),
                probes: read_probes(Some(id)).into_iter().collect(),
            };
            let (was, now) = (was.to_text(), now.to_text());
            let differ: Vec<_> = (was.lines().zip(now.lines()))
                .filter(|(a, b)| a != b)
                .collect();
            if same_os {
                let first = &differ[..differ.len().min(3)];
                assert!(was == now, "{id}: the fixture says, the OS says: {first:?}");
            } else if was != now {
                println!("{id}: {} lines drift on {os}", differ.len().max(1));
            }
        }
    }
}
