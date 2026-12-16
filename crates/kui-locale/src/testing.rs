//! Captured fixtures (feature `testing`), checked in as text so that the
//! formats derived from raw facts are checked against the OS anywhere.
//!
//! Each holds a locale's raw facts, the OS's own output for
//! the sample set (the goldens) and its answers to the capture's questions
//! (the probes). kui-host's `locale_capture` example writes them on macOS with
//! [`Fixture::to_text`]; [`fixture`] reads one back.
//! The data is Unicode CLDR's as the OS ships it, under the Unicode
//! License v3, whose text is `testing/CLDR-LICENSE.txt` beside the
//! fixtures; each fixture's header says so.
//!
//! **The text format.** `key = value` lines (`key =` for an empty value),
//! `#` comment lines, one key once. A list's items are joined by `|`.
//! Escaped as `\u{hex}`, in every value: a backslash, a `|`, a control
//! character, every space but U+0020, the invisible format characters (bidi
//! marks, joiners, the soft hyphen) and a U+0020 at either end of an item,
//! so what a value holds is what the line shows. An empty list and a list
//! of one empty item are both an empty value, read as an empty list: no
//! list of the OS's is either.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use crate::raw::{CurrencyFacts, NumberStyle, RawFacts, StyleFacts};
use crate::{CivilDateTime, DateText, Fallbacks, Locale};

/// The identifiers of the checked-in fixtures.
///
/// The design's eleven, then a minimum grouping of two (es_ES), French with
/// Swiss marks (fr_CH: `.` and `'`), a minus after the symbol (nl_NL), a
/// day period before the time (ko_KR), a time with a dot and U+2212 (fi_FI,
/// sv_SE), the time the design cites as `HH 'h' mm` (fr_CA; macOS 27.2
/// writes `HH:mm`) and a calendar that is not Gregorian (th_TH). Then
/// three the calendar ruling (2026-12-13) adds, identifiers kept verbatim:
/// an English (US) user with the region set to Germany
/// (`en_US@rg=dezzzz`: German marks, US ranges), a calendar keyword that
/// moves the templates and the day period (`ko_KR@calendar=iso8601`), and
/// a region whose own calendar changes the templates with no keyword
/// (ar_SA, Islamic). Their templates are the Gregorian ones, as every
/// read's.
pub const FIXTURE_IDS: [&str; 22] = [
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
];

/// The checked-in fixtures' text, in [`FIXTURE_IDS`]' order.
const TEXTS: [&str; 22] = [
    include_str!("../testing/en_US.facts"),
    include_str!("../testing/en_DE.facts"),
    include_str!("../testing/en_GB.facts"),
    include_str!("../testing/de_DE.facts"),
    include_str!("../testing/de_AT.facts"),
    include_str!("../testing/de_CH.facts"),
    include_str!("../testing/fr_FR.facts"),
    include_str!("../testing/en_IN.facts"),
    include_str!("../testing/ja_JP.facts"),
    include_str!("../testing/ar_EG.facts"),
    include_str!("../testing/ru_RU.facts"),
    include_str!("../testing/es_ES.facts"),
    include_str!("../testing/fr_CH.facts"),
    include_str!("../testing/nl_NL.facts"),
    include_str!("../testing/ko_KR.facts"),
    include_str!("../testing/fi_FI.facts"),
    include_str!("../testing/fr_CA.facts"),
    include_str!("../testing/sv_SE.facts"),
    include_str!("../testing/th_TH.facts"),
    include_str!("../testing/en_US@rg=dezzzz.facts"),
    include_str!("../testing/ko_KR@calendar=iso8601.facts"),
    include_str!("../testing/ar_SA.facts"),
];

/// The fallbacks `pattern` (the OS's syntax) takes in place for `loc`.
///
/// What the forms' compiler writes otherwise: a flexible day period as AM
/// or PM, a field KUI does not write. Empty when it compiles as it is, or
/// not at all. The self-check's rule for a form it leaves be.
#[must_use]
pub fn reported(pattern: &str, loc: &Locale) -> Fallbacks {
    crate::date::reported(pattern, loc)
}

/// `pattern` (the OS's syntax) compiled for `loc` and written for `at`.
///
/// The forms' own compiler and writer: how the templates no
/// [`DateForm`](crate::DateForm) reads are checked against their goldens.
/// `None` when it does not compile or fit.
#[must_use]
pub fn format_pattern(pattern: &str, at: CivilDateTime, loc: &Locale) -> Option<DateText> {
    crate::date::format_pattern(pattern, at, loc)
}

/// The checked-in fixture of `id`, one of [`FIXTURE_IDS`].
///
/// # Panics
///
/// When `id` is not one of them, or its text does not read: a fixture is
/// checked in, so either is a bug.
#[must_use]
pub fn fixture(id: &str) -> Fixture {
    let index = FIXTURE_IDS
        .iter()
        .position(|&known| known == id)
        .unwrap_or_else(|| panic!("no fixture is named {id}"));
    Fixture::parse(TEXTS[index]).unwrap_or_else(|e| panic!("fixture {id}: {e}"))
}

/// One locale's capture.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Fixture {
    /// The OS it was captured on (`macOS 27.2.0`).
    pub os: String,
    /// The locale's raw facts.
    pub raw: RawFacts,
    /// The OS's output for each sample, by golden key
    /// ([`samples`](crate::samples)), in key order.
    pub goldens: BTreeMap<String, String>,
    /// The OS's answers to the capture's questions, by name, in key order.
    pub probes: BTreeMap<String, String>,
}

/// Why a fixture's text does not read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FixtureError {
    /// A line that is not `key = value` or a comment, by line number.
    Line(usize),
    /// A key given twice.
    Twice(String),
    /// A key the format has no place for.
    Unknown(String),
    /// A key the facts need and the text lacks.
    Missing(String),
    /// A value that does not read for its key.
    Value(String),
}

impl fmt::Display for FixtureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Line(n) => write!(f, "line {n} is not `key = value`"),
            Self::Twice(key) => write!(f, "{key} is given twice"),
            Self::Unknown(key) => write!(f, "{key} is no fixture key"),
            Self::Missing(key) => write!(f, "{key} is missing"),
            Self::Value(key) => write!(f, "{key}'s value does not read"),
        }
    }
}

impl std::error::Error for FixtureError {}

/// The header every written fixture starts with.
const HEADER: &str = "\
# A kui-locale fixture: one locale's raw facts as the OS gives them, the
# OS's own output for kui-locale's sample set (golden.*) and its answers to
# the capture's questions (probe.*). Written by kui-host's locale_capture
# example; capture again rather than edit. `\\u{hex}` is an escaped
# character, `|` joins a list's items.
# The data is Unicode CLDR's, as the OS ships it: Copyright © 1991-2025
# Unicode, Inc., under the Unicode License v3 (CLDR-LICENSE.txt beside
# this file; https://www.unicode.org/license.txt).
";

impl Fixture {
    /// The fixture as text, in the format [`Self::parse`] reads.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::from(HEADER);
        // An empty value is `key =`: no line ends in a space.
        let mut line = |key: &str, value: &str| {
            // Keys are never escaped: they come from fixed names, codes and
            // sample keys, and this keeps them so.
            assert!(
                (key.bytes()).all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
                "a fixture key of letters, digits, `.`, `_` and `-`: {key:?}"
            );
            let _ = if value.is_empty() {
                writeln!(out, "{key} =")
            } else {
                writeln!(out, "{key} = {value}")
            };
        };
        line("os", &escape(&self.os));
        let raw = &self.raw;
        for (key, value) in scalars(raw) {
            line(key, &escape(value));
        }
        for (key, value) in numbers(raw) {
            line(key, &value.to_string());
        }
        line("digits", &list(&raw.digits));
        for (style, facts) in NumberStyle::ALL.iter().zip(&raw.styles) {
            for (field, value) in style_fields(facts) {
                line(&format!("style.{}.{field}", style.key()), &escape(value));
            }
            for (field, value) in style_numbers(facts) {
                line(
                    &format!("style.{}.{field}", style.key()),
                    &value.to_string(),
                );
            }
        }
        for c in &raw.currencies {
            let value = [
                escape(&c.symbol),
                escape(&c.name),
                c.digits.to_string(),
                if c.common { "common" } else { "rare" }.to_owned(),
                edges(c.symbol_edges),
            ]
            .join("|");
            line(&format!("currency.{}", c.code), &value);
        }
        for (form, pattern) in &raw.patterns {
            line(&format!("pattern.{form}"), &escape(pattern));
        }
        for (key, names) in name_lists(raw) {
            line(key, &list(names));
        }
        for (days, words) in &raw.relative_named {
            line(&format!("relative.named.{days}"), &escape(words));
        }
        for (days, words) in &raw.relative_numeric {
            line(&format!("relative.numeric.{days}"), &escape(words));
        }
        for (skeleton, outputs) in &raw.ranges {
            line(&format!("range.{skeleton}"), &list(outputs));
        }
        for (key, value) in &self.goldens {
            line(&format!("golden.{key}"), &escape(value));
        }
        for (key, value) in &self.probes {
            line(&format!("probe.{key}"), &escape(value));
        }
        out
    }

    /// Reads a fixture's text.
    pub fn parse(text: &str) -> Result<Self, FixtureError> {
        let mut map = BTreeMap::new();
        for (n, line) in text.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = (line.split_once(" = "))
                .or_else(|| Some((line.strip_suffix(" =")?, "")))
                .ok_or(FixtureError::Line(n + 1))?;
            if map.insert(key.to_owned(), value.to_owned()).is_some() {
                return Err(FixtureError::Twice(key.to_owned()));
            }
        }
        let mut take = |key: &str| {
            map.remove(key)
                .ok_or_else(|| FixtureError::Missing(key.to_owned()))
        };
        let mut fixture = Self {
            os: unescape("os", &take("os")?)?,
            ..Self::default()
        };
        let raw = &mut fixture.raw;
        for (key, value) in scalars_mut(raw) {
            *value = unescape(key, &take(key)?)?;
        }
        for (key, value) in numbers_mut(raw) {
            *value = number(key, &take(key)?)?;
        }
        let digits = unlist("digits", &take("digits")?)?;
        raw.digits = digits
            .try_into()
            .map_err(|_| FixtureError::Value("digits".to_owned()))?;
        for (style, facts) in NumberStyle::ALL.iter().zip(&mut raw.styles) {
            for (field, value) in style_fields_mut(facts) {
                let key = format!("style.{}.{field}", style.key());
                *value = unescape(&key, &take(&key)?)?;
            }
            for (field, value) in style_numbers_mut(facts) {
                let key = format!("style.{}.{field}", style.key());
                *value = number(&key, &take(&key)?)?;
            }
        }
        for (key, names) in name_lists_mut(raw) {
            *names = unlist(key, &take(key)?)?;
        }
        // The keyed families, in key order: what is left of the map.
        let mut goldens = BTreeMap::new();
        let mut probes = BTreeMap::new();
        for (key, value) in std::mem::take(&mut map) {
            if let Some(code) = key.strip_prefix("currency.") {
                raw.currencies.push(currency(&key, code, &value)?);
            } else if let Some(form) = key.strip_prefix("pattern.") {
                raw.patterns
                    .push((form.to_owned(), unescape(&key, &value)?));
            } else if let Some(days) = key.strip_prefix("relative.named.") {
                raw.relative_named
                    .push((days_of(&key, days)?, unescape(&key, &value)?));
            } else if let Some(days) = key.strip_prefix("relative.numeric.") {
                raw.relative_numeric
                    .push((days_of(&key, days)?, unescape(&key, &value)?));
            } else if let Some(skeleton) = key.strip_prefix("range.") {
                raw.ranges
                    .push((skeleton.to_owned(), unlist(&key, &value)?));
            } else if let Some(name) = key.strip_prefix("golden.") {
                goldens.insert(name.to_owned(), unescape(&key, &value)?);
            } else if let Some(name) = key.strip_prefix("probe.") {
                probes.insert(name.to_owned(), unescape(&key, &value)?);
            } else {
                return Err(FixtureError::Unknown(key));
            }
        }
        raw.relative_named.sort_unstable_by_key(|&(days, _)| days);
        raw.relative_numeric.sort_unstable_by_key(|&(days, _)| days);
        // An unknown form or skeleton sorts last, by name.
        raw.patterns
            .sort_by(|a, b| (form_rank(&a.0), &a.0).cmp(&(form_rank(&b.0), &b.0)));
        raw.ranges
            .sort_by(|a, b| (skeleton_rank(&a.0), &a.0).cmp(&(skeleton_rank(&b.0), &b.0)));
        fixture.goldens = goldens;
        fixture.probes = probes;
        Ok(fixture)
    }
}

/// Where a pattern's form sits in the sample set's order, styles first:
/// the order a capture writes them in. An unknown form sorts last.
fn form_rank(form: &str) -> usize {
    let styles = crate::samples::DATE_STYLES.iter().map(|&(name, ..)| name);
    let templates = crate::samples::TEMPLATES.iter().copied();
    styles
        .map(str::to_owned)
        .chain(templates.map(|t| format!("tpl.{t}")))
        .position(|known| known == form)
        .unwrap_or(usize::MAX)
}

/// Where a range's skeleton sits in [`crate::samples::RANGE_SKELETONS`].
fn skeleton_rank(skeleton: &str) -> usize {
    (crate::samples::RANGE_SKELETONS.iter())
        .position(|&known| known == skeleton)
        .unwrap_or(usize::MAX)
}

fn days_of(key: &str, days: &str) -> Result<i8, FixtureError> {
    let digits = days.strip_prefix('-').unwrap_or(days);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FixtureError::Value(key.to_owned()));
    }
    days.parse()
        .map_err(|_| FixtureError::Value(key.to_owned()))
}

/// A small count, in ASCII digits only (no sign).
fn number(key: &str, text: &str) -> Result<u8, FixtureError> {
    let bad = || FixtureError::Value(key.to_owned());
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    text.parse().map_err(|_| bad())
}

fn currency(key: &str, code: &str, value: &str) -> Result<CurrencyFacts, FixtureError> {
    let bad = || FixtureError::Value(key.to_owned());
    let fields: Vec<&str> = value.split('|').collect();
    let [symbol, name, digits, common, edges] = fields[..] else {
        return Err(bad());
    };
    let symbol_edges = match edges.as_bytes() {
        [first, last] => [edge(*first).ok_or_else(bad)?, edge(*last).ok_or_else(bad)?],
        _ => return Err(bad()),
    };
    Ok(CurrencyFacts {
        code: code.to_owned(),
        symbol: unescape(key, symbol)?,
        name: unescape(key, name)?,
        digits: number(key, digits)?,
        common: match common {
            "common" => true,
            "rare" => false,
            _ => return Err(bad()),
        },
        symbol_edges,
    })
}

/// A symbol's edges: `s` for a symbol or separator, `o` for anything else.
fn edges([first, last]: [bool; 2]) -> String {
    let one = |symbol: bool| if symbol { 's' } else { 'o' };
    [one(first), one(last)].iter().collect()
}

const fn edge(byte: u8) -> Option<bool> {
    match byte {
        b's' => Some(true),
        b'o' => Some(false),
        _ => None,
    }
}

/// The facts held as one string each, by key.
fn scalars(raw: &RawFacts) -> [(&'static str, &String); 14] {
    [
        ("id", &raw.id),
        ("language", &raw.language),
        ("region", &raw.region),
        ("calendar", &raw.calendar),
        ("decimal", &raw.decimal),
        ("grouping", &raw.grouping),
        ("currency_decimal", &raw.currency_decimal),
        ("currency_grouping", &raw.currency_grouping),
        ("minus", &raw.minus),
        ("plus", &raw.plus),
        ("percent", &raw.percent),
        ("currency", &raw.currency),
        ("am", &raw.am),
        ("pm", &raw.pm),
    ]
}

fn scalars_mut(raw: &mut RawFacts) -> [(&'static str, &mut String); 14] {
    [
        ("id", &mut raw.id),
        ("language", &mut raw.language),
        ("region", &mut raw.region),
        ("calendar", &mut raw.calendar),
        ("decimal", &mut raw.decimal),
        ("grouping", &mut raw.grouping),
        ("currency_decimal", &mut raw.currency_decimal),
        ("currency_grouping", &mut raw.currency_grouping),
        ("minus", &mut raw.minus),
        ("plus", &mut raw.plus),
        ("percent", &mut raw.percent),
        ("currency", &mut raw.currency),
        ("am", &mut raw.am),
        ("pm", &mut raw.pm),
    ]
}

/// The facts held as one small number each, by key.
fn numbers(raw: &RawFacts) -> [(&'static str, u8); 3] {
    [
        ("minimum_grouping_digits", raw.minimum_grouping_digits),
        ("first_weekday", raw.first_weekday),
        ("min_days_in_first_week", raw.min_days_in_first_week),
    ]
}

fn numbers_mut(raw: &mut RawFacts) -> [(&'static str, &mut u8); 3] {
    [
        ("minimum_grouping_digits", &mut raw.minimum_grouping_digits),
        ("first_weekday", &mut raw.first_weekday),
        ("min_days_in_first_week", &mut raw.min_days_in_first_week),
    ]
}

fn style_fields(s: &StyleFacts) -> [(&'static str, &String); 6] {
    [
        ("positive_prefix", &s.positive_prefix),
        ("positive_suffix", &s.positive_suffix),
        ("negative_prefix", &s.negative_prefix),
        ("negative_suffix", &s.negative_suffix),
        ("positive_format", &s.positive_format),
        ("negative_format", &s.negative_format),
    ]
}

fn style_fields_mut(s: &mut StyleFacts) -> [(&'static str, &mut String); 6] {
    [
        ("positive_prefix", &mut s.positive_prefix),
        ("positive_suffix", &mut s.positive_suffix),
        ("negative_prefix", &mut s.negative_prefix),
        ("negative_suffix", &mut s.negative_suffix),
        ("positive_format", &mut s.positive_format),
        ("negative_format", &mut s.negative_format),
    ]
}

fn style_numbers(s: &StyleFacts) -> [(&'static str, u8); 2] {
    [
        ("grouping_size", s.grouping_size),
        ("secondary_grouping_size", s.secondary_grouping_size),
    ]
}

fn style_numbers_mut(s: &mut StyleFacts) -> [(&'static str, &mut u8); 2] {
    [
        ("grouping_size", &mut s.grouping_size),
        ("secondary_grouping_size", &mut s.secondary_grouping_size),
    ]
}

/// The name lists, by key.
fn name_lists(raw: &RawFacts) -> [(&'static str, &Vec<String>); 13] {
    [
        ("months", &raw.months),
        ("months.short", &raw.months_short),
        ("months.standalone", &raw.months_standalone),
        ("months.standalone.short", &raw.months_standalone_short),
        ("months.standalone.narrow", &raw.months_standalone_narrow),
        ("weekdays", &raw.weekdays),
        ("weekdays.short", &raw.weekdays_short),
        ("weekdays.narrow", &raw.weekdays_narrow),
        ("weekdays.standalone", &raw.weekdays_standalone),
        ("weekdays.standalone.short", &raw.weekdays_standalone_short),
        (
            "weekdays.standalone.narrow",
            &raw.weekdays_standalone_narrow,
        ),
        ("eras", &raw.eras),
        ("eras.long", &raw.eras_long),
    ]
}

fn name_lists_mut(raw: &mut RawFacts) -> [(&'static str, &mut Vec<String>); 13] {
    [
        ("months", &mut raw.months),
        ("months.short", &mut raw.months_short),
        ("months.standalone", &mut raw.months_standalone),
        ("months.standalone.short", &mut raw.months_standalone_short),
        (
            "months.standalone.narrow",
            &mut raw.months_standalone_narrow,
        ),
        ("weekdays", &mut raw.weekdays),
        ("weekdays.short", &mut raw.weekdays_short),
        ("weekdays.narrow", &mut raw.weekdays_narrow),
        ("weekdays.standalone", &mut raw.weekdays_standalone),
        (
            "weekdays.standalone.short",
            &mut raw.weekdays_standalone_short,
        ),
        (
            "weekdays.standalone.narrow",
            &mut raw.weekdays_standalone_narrow,
        ),
        ("eras", &mut raw.eras),
        ("eras.long", &mut raw.eras_long),
    ]
}

/// Whether `c` is written escaped wherever it stands.
fn always_escaped(c: char) -> bool {
    c == '\\'
        || c == '|'
        || c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(
            c,
            '\u{ad}'
                | '\u{34f}'
                | '\u{600}'..='\u{605}'
                | '\u{61c}'
                | '\u{6dd}'
                | '\u{70f}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}'
                | '\u{e0100}'..='\u{e01ef}'
        )
}

/// One value or list item, escaped.
fn escape(value: &str) -> String {
    let last = value.chars().count().saturating_sub(1);
    let mut out = String::with_capacity(value.len());
    for (i, c) in value.chars().enumerate() {
        if always_escaped(c) || (c == ' ' && (i == 0 || i == last)) {
            let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// A list, each item escaped, joined by `|`.
fn list(items: &[String]) -> String {
    items
        .iter()
        .map(|item| escape(item))
        .collect::<Vec<_>>()
        .join("|")
}

/// A list's text read back: an empty value is an empty list.
fn unlist(key: &str, value: &str) -> Result<Vec<String>, FixtureError> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    value.split('|').map(|item| unescape(key, item)).collect()
}

/// One value or list item, its escapes read back.
fn unescape(key: &str, value: &str) -> Result<String, FixtureError> {
    let bad = || FixtureError::Value(key.to_owned());
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let tail = rest[at..].strip_prefix("\\u{").ok_or_else(bad)?;
        let end = tail.find('}').ok_or_else(bad)?;
        let hex = &tail[..end];
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let code = u32::from_str_radix(hex, 16).map_err(|_| bad())?;
        out.push(char::from_u32(code).ok_or_else(bad)?);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Fixture {
        let mut raw = RawFacts {
            id: "xx_YY".to_owned(),
            language: "xx".to_owned(),
            region: "YY".to_owned(),
            calendar: "gregorian".to_owned(),
            decimal: ",".to_owned(),
            grouping: "\u{202f}".to_owned(),
            currency_decimal: ",".to_owned(),
            currency_grouping: ".".to_owned(),
            minimum_grouping_digits: 2,
            digits: std::array::from_fn(|i| char::from_u32(0x660 + i as u32).unwrap().to_string()),
            minus: "\u{200e}-".to_owned(),
            plus: "+".to_owned(),
            percent: "\u{a0}%".to_owned(),
            currency: "EUR".to_owned(),
            am: "a.m.".to_owned(),
            pm: "p.m.".to_owned(),
            first_weekday: 2,
            min_days_in_first_week: 4,
            ..RawFacts::default()
        };
        raw.styles[2] = StyleFacts {
            positive_prefix: String::new(),
            positive_suffix: " ¤".to_owned(),
            negative_prefix: "-".to_owned(),
            negative_suffix: "\u{a0}¤ ".to_owned(),
            positive_format: "#,##0.00\u{a0}¤".to_owned(),
            negative_format: "back\\slash|pipe = eq".to_owned(),
            grouping_size: 3,
            secondary_grouping_size: 2,
        };
        raw.currencies = vec![
            CurrencyFacts {
                code: "CHF".to_owned(),
                symbol: "CHF".to_owned(),
                name: "Swiss Franc".to_owned(),
                digits: 2,
                common: true,
                symbol_edges: [false, false],
            },
            CurrencyFacts {
                code: "EUR".to_owned(),
                symbol: "€".to_owned(),
                name: String::new(),
                digits: 2,
                common: false,
                symbol_edges: [true, true],
            },
        ];
        raw.patterns = vec![
            ("date.short".to_owned(), "dd.MM.yy".to_owned()),
            ("tpl.jm".to_owned(), "h:mm\u{202f}a".to_owned()),
        ];
        raw.months = (1..=12).map(|m| format!("M{m}")).collect();
        raw.weekdays_standalone_narrow = vec!["S".to_owned(), " ".to_owned()];
        raw.eras = vec!["BC".to_owned(), "AD".to_owned()];
        raw.eras_long = vec!["Before|Christ".to_owned(), "\\".to_owned()];
        raw.relative_named = vec![(-1, "Yesterday".to_owned()), (2, "In 2 days".to_owned())];
        raw.relative_numeric = vec![(-30, "30 days ago".to_owned()), (1, "In 1 day".to_owned())];
        raw.ranges = vec![("yMMMd".to_owned(), vec!["Jan 15 – 20, 2026".to_owned(); 3])];
        Fixture {
            os: "macOS 0.0 (test)".to_owned(),
            raw,
            goldens: [("decimal.0".to_owned(), "1\u{a0}234,5".to_owned())].into(),
            probes: [("rounded_zero".to_owned(), "-0,00".to_owned())].into(),
        }
    }

    /// Every field survives the text, whatever its characters: invisible
    /// marks, spaces at an edge, a backslash, a `|`, ` = ` inside a value.
    #[test]
    fn a_fixture_reads_back_as_written() {
        let fixture = sample();
        let text = fixture.to_text();
        assert_eq!(Fixture::parse(&text), Ok(fixture));
        // What a value holds is what the line shows.
        assert!(text.contains("grouping = \\u{202f}\n"), "{text}");
        assert!(text.contains("minus = \\u{200e}-\n"));
        assert!(text.contains("style.currency.positive_suffix = \\u{20}¤\n"));
        assert!(
            text.contains("style.currency.negative_format = back\\u{5c}slash\\u{7c}pipe = eq\n")
        );
        assert!(text.contains("currency.CHF = CHF|Swiss Franc|2|common|oo\n"));
        assert!(text.contains("currency.EUR = €||2|rare|ss\n"));
        assert!(text.contains("weekdays.standalone.narrow = S|\\u{20}\n"));
        assert!(text.contains("eras.long = Before\\u{7c}Christ|\\u{5c}\n"));
        assert!(text.contains("style.currency.positive_prefix =\n"));
        assert!(text.contains("style.currency.secondary_grouping_size = 2\n"));
        assert!(
            text.lines().all(|l| !l.ends_with(' ')),
            "no line ends in a space"
        );
    }

    #[test]
    fn bad_text_is_named() {
        let text = sample().to_text();
        assert_eq!(
            Fixture::parse(&text.replace("region = YY\n", "")),
            Err(FixtureError::Missing("region".to_owned()))
        );
        assert_eq!(
            Fixture::parse(&format!("{text}region = ZZ\n")),
            Err(FixtureError::Twice("region".to_owned()))
        );
        assert_eq!(
            Fixture::parse(&format!("{text}colour = blue\n")),
            Err(FixtureError::Unknown("colour".to_owned()))
        );
        assert_eq!(
            Fixture::parse(&format!("{text}no equals here\n")),
            Err(FixtureError::Line(text.lines().count() + 1))
        );
        assert_eq!(
            Fixture::parse(&text.replace("minus = \\u{200e}-", "minus = \\u{zz}-")),
            Err(FixtureError::Value("minus".to_owned()))
        );
        assert_eq!(
            Fixture::parse(&text.replace("|common|oo", "|often|oo")),
            Err(FixtureError::Value("currency.CHF".to_owned()))
        );
        // Strict where `str::parse` is not: no sign in a hex escape or a count.
        assert_eq!(
            Fixture::parse(&text.replace("minus = \\u{200e}-", "minus = \\u{+200e}-")),
            Err(FixtureError::Value("minus".to_owned()))
        );
        assert_eq!(
            Fixture::parse(&text.replace("first_weekday = 2", "first_weekday = +2")),
            Err(FixtureError::Value("first_weekday".to_owned()))
        );
    }

    /// Every checked-in fixture reads, names its own identifier, and holds
    /// what every later reader of it needs: each style, the currencies, every
    /// pattern of the sample set, the name lists and each golden. Its text is
    /// the writer's own, byte for byte: a change to the format is a recapture.
    #[test]
    fn the_checked_in_fixtures_read_whole() {
        use crate::samples;
        for (id, text) in FIXTURE_IDS.into_iter().zip(TEXTS) {
            let f = fixture(id);
            let raw = &f.raw;
            assert_eq!(raw.id, id);
            assert!(!f.os.is_empty(), "{id}");
            assert!(raw.digits.iter().all(|d| !d.is_empty()), "{id}");
            assert!(raw.currencies.len() > 100, "{id}");
            assert!(
                raw.currencies.iter().any(|c| c.code == raw.currency),
                "{id}"
            );
            assert!(
                raw.currencies.windows(2).all(|w| w[0].code < w[1].code),
                "{id}"
            );
            assert_eq!(
                raw.patterns.len(),
                samples::DATE_STYLES.len() + samples::TEMPLATES.len(),
                "{id}"
            );
            assert_eq!(raw.months.len(), 12, "{id}");
            assert_eq!(raw.months_standalone_narrow.len(), 12, "{id}");
            assert_eq!(raw.weekdays.len(), 7, "{id}");
            assert_eq!(raw.weekdays_standalone_narrow.len(), 7, "{id}");
            assert_eq!(
                raw.relative_named.len(),
                samples::RELATIVE_NAMED.len(),
                "{id}"
            );
            assert_eq!(
                raw.relative_numeric.len(),
                samples::RELATIVE_DAYS.len(),
                "{id}"
            );
            assert_eq!(raw.ranges.len(), samples::RANGE_SKELETONS.len(), "{id}");
            for style in &raw.styles {
                assert!(!style.positive_format.is_empty(), "{id}");
            }
            let dates = samples::DATE_STYLES.len() + samples::TEMPLATES.len();
            // Money and accounting in each code and the locale's own.
            let codes = samples::MONEY_CODES.len()
                + usize::from(
                    !raw.currency.is_empty()
                        && !samples::MONEY_CODES.contains(&raw.currency.as_str()),
                );
            let want = samples::NUMBERS.len()
                + samples::PERCENTS.len()
                + 2 * codes * samples::MONEY.len()
                + dates * samples::DATES.len()
                + samples::RANGE_SKELETONS.len() * samples::HELD_OUT_RANGES.len();
            assert_eq!(f.goldens.len(), want, "{id}");
            assert!(f.goldens.values().all(|v| !v.is_empty()), "{id}");
            assert!(f.to_text() == text, "{id}: not the writer's text");
        }
    }

    /// The fixtures are Unicode CLDR's data as the OS ships it: each names
    /// its source and license in its header, and the license's text sits
    /// beside them.
    #[test]
    fn the_fixtures_name_their_source() {
        assert!(HEADER.contains("Unicode CLDR"), "{HEADER}");
        assert!(HEADER.contains("Unicode License v3"), "{HEADER}");
        assert!(HEADER.contains("CLDR-LICENSE.txt"), "{HEADER}");
        for (id, text) in FIXTURE_IDS.into_iter().zip(TEXTS) {
            assert!(text.starts_with(HEADER), "{id}");
        }
        let license = include_str!("../testing/CLDR-LICENSE.txt");
        assert!(license.starts_with("UNICODE LICENSE V3"));
        assert!(license.contains("Copyright © 1991-2025 Unicode, Inc."));
    }
}
