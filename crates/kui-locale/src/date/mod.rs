//! Dates and times in the user's locale (design note §3.6): civil
//! arithmetic, the locale's patterns compiled once, the forms written into
//! [`DateText`] or, for the digit forms, into a [`Figure`], and relative days.
//!
//! Gregorian only: a locale whose calendar is another is formatted in its
//! Gregorian patterns. Nothing here allocates once the locale is made.

mod civil;
mod forms;
mod parse;
mod parts;
mod pattern;
mod range;

pub use civil::{CivilDate, CivilDateTime, MAX_YEAR, Weekday};
pub use forms::{DATE_TEXT_MAX, DateText};
pub use parse::{
    DATE_TOKENS_MAX, DATE_WORD_MAX, DateError, DateOrder, DateParse, ParsedDate, detect_order,
    parse_date,
};
pub use parts::{DATE_PARTS_MAX, DateNameKind, DateNames, DatePart, DateParts, date_parts};
pub use range::date_range;

use crate::facts::{Fallbacks, Locale, Span};
use crate::figure::{DigitSystem, Figure};
use crate::raw::RawFacts;
use crate::samples::{RELATIVE_DAYS, RELATIVE_NAMED};
use pattern::{Cycle, Names, Op, Width, month_list, weekday_list};
use range::Ranges;

/// A date or time form, each read from one of the locale's patterns.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DateForm {
    /// The date in digits, as the user's short date format writes it
    /// (`1/15/26`, `15.01.26`).
    Numeric,
    /// The medium date (`Jan 15, 2026`).
    Medium,
    /// The long date (`January 15, 2026`).
    Long,
    /// The full date, with the weekday (`Thursday, January 15, 2026`).
    Full,
    /// The month and the day (`Jan 15`).
    MonthDay,
    /// The month and the year (`Jan 2026`).
    YearMonth,
    /// The year (`2026`).
    Year,
    /// The weekday, short (`Thu`).
    WeekdayShort,
    /// The weekday in full (`Thursday`).
    WeekdayLong,
    /// The time to the minute, in the user's 12- or 24-hour clock
    /// (`9:05 AM`, `09:05`).
    Time,
    /// The time to the second.
    TimeSeconds,
    /// The medium date and the time, joined as the locale joins them
    /// (`Jan 15, 2026 at 9:05 AM`).
    DateTime,
}

impl DateForm {
    /// Every form.
    pub const ALL: [Self; 12] = [
        Self::Numeric,
        Self::Medium,
        Self::Long,
        Self::Full,
        Self::MonthDay,
        Self::YearMonth,
        Self::Year,
        Self::WeekdayShort,
        Self::WeekdayLong,
        Self::Time,
        Self::TimeSeconds,
        Self::DateTime,
    ];

    /// The name of the raw facts' pattern the form is read from: a style
    /// where the user's date format applies (`date.short`), a template
    /// otherwise (`tpl.MMMd`).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Numeric => "date.short",
            Self::Medium => "date.medium",
            Self::Long => "date.long",
            Self::Full => "date.full",
            Self::MonthDay => "tpl.MMMd",
            Self::YearMonth => "tpl.yMMM",
            Self::Year => "tpl.y",
            Self::WeekdayShort => "tpl.EEE",
            Self::WeekdayLong => "tpl.EEEE",
            Self::Time => "time.short",
            Self::TimeSeconds => "time.medium",
            Self::DateTime => "datetime.medium",
        }
    }

    /// Whether the form is a date alone, whose fallback is the medium
    /// date.
    const fn is_date(self) -> bool {
        !matches!(self, Self::Time | Self::TimeSeconds | Self::DateTime)
    }
}

/// A locale's dates, derived: what §6.1's memory row counts, kept
/// small (spans of four bytes, each name placed once, the ops of the
/// twelve forms in one slice, the numeric words as templates).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Dates {
    /// Every form's ops, one after the other.
    ops: Box<[Op]>,
    /// Each form's first op in `ops` and how many it has.
    forms: [(u16, u8); 12],
    names: Names,
    /// Months: format wide, format short, standalone wide, standalone
    /// short, standalone narrow.
    pub(crate) months: [[Span; 12]; 5],
    /// Weekdays, Sunday first: format wide, short, narrow, then
    /// standalone wide, short, narrow.
    pub(crate) weekdays: [[Span; 7]; 6],
    /// AM and PM.
    pub(crate) periods: [Span; 2],
    /// The eras before and after Christ: short, then long.
    pub(crate) eras: [[Span; 2]; 2],
    /// Days −2 to +2 as named words; empty where the OS gave none.
    named: [Span; 5],
    /// Days −30 to −1, then 1 to 30, in numbers: the text before the
    /// count and after it, or the whole text in `before` where the words
    /// hold no count (`قبل يومين`, two days ago, in Arabic's dual).
    numeric: [[Span; 2]; 60],
    /// Bit `i`: `numeric[i]` holds the count, written in `zero`'s digits.
    counted: u64,
    /// The zero of the counts' digits.
    zero: char,
    first_weekday: Weekday,
    min_days: u8,
    /// Recovered date-range interval patterns (`yMMMd`, `yMd`, `MMMd`).
    pub(super) ranges: Ranges,
}

impl Dates {
    pub(super) fn ops(&self, form: DateForm) -> &[Op] {
        let (start, len) = self.forms[form as usize];
        let start = usize::from(start);
        self.ops
            .get(start..start + usize::from(len))
            .unwrap_or_default()
    }

    pub(super) fn range_single_ops(&self, slot: usize) -> &[Op] {
        let (start, len) = self.ranges.single(slot);
        let start = usize::from(start);
        self.ops
            .get(start..start + usize::from(len))
            .unwrap_or_default()
    }

    /// Drops recovered interval patterns (when a later fallback forces ASCII
    /// digits on a non-Latin locale).
    pub(crate) fn drop_ranges(&mut self) {
        self.ranges = Ranges::default();
    }
}

/// The dates of `raw`, their text placed with `push`, and the fallbacks
/// they took, the forms in `force` among them.
pub(crate) fn derive<'r>(
    raw: &'r RawFacts,
    digits: DigitSystem,
    digits_fallback: bool,
    force: Fallbacks,
    push: &mut impl FnMut(&str) -> Span,
) -> (Dates, Fallbacks) {
    // Names and words, each text placed once; `None` for text the locale
    // could not keep (past its 64 KB).
    let mut placed: Vec<(&'r str, Span)> = Vec::with_capacity(256);
    let mut put = |text: &'r str| -> Option<Span> {
        if let Some(&(_, span)) = placed.iter().find(|&&(t, _)| t == text) {
            return Some(span);
        }
        let span = push(text);
        if usize::from(span.len) != text.len() {
            return None;
        }
        placed.push((text, span));
        Some(span)
    };
    let (months, months_ok) = name_lists::<12, 5>(
        [
            &raw.months,
            &raw.months_short,
            &raw.months_standalone,
            &raw.months_standalone_short,
            &raw.months_standalone_narrow,
        ],
        &mut put,
    );
    let (weekdays, weekdays_ok) = name_lists::<7, 6>(
        [
            &raw.weekdays,
            &raw.weekdays_short,
            &raw.weekdays_narrow,
            &raw.weekdays_standalone,
            &raw.weekdays_standalone_short,
            &raw.weekdays_standalone_narrow,
        ],
        &mut put,
    );
    let periods = (!raw.am.is_empty() && !raw.pm.is_empty())
        .then(|| Some([put(&raw.am)?, put(&raw.pm)?]))
        .flatten();
    let periods_ok = periods.is_some();
    let periods = periods.unwrap_or_default();
    let (eras, eras_ok) = name_lists::<2, 2>([&raw.eras, &raw.eras_long], &mut put);
    let names = Names {
        months: months_ok,
        weekdays: weekdays_ok,
        periods: periods_ok,
        eras: eras_ok,
    };

    let (by_name, numeric, counted, zero) = relative_words(raw, &mut put);

    let widest = Widest {
        months: months.map(|list| widest_of(&list)),
        weekdays: weekdays.map(|list| widest_of(&list)),
        periods: widest_of(&periods),
        eras: eras.map(|list| widest_of(&list)),
        digit: raw.digits[0].chars().next().map_or(1, char::len_utf8),
    };
    let (mut ops, forms, mut taken) = compile_forms(raw, names, &widest, force, push);
    let (ranges, range_fb) = range::derive(
        raw,
        names,
        &widest,
        digits,
        digits_fallback,
        force,
        &mut ops,
        push,
    );
    taken |= range_fb;
    // ISO 8601's week (Monday, 4 days) where the OS gave none.
    let first_weekday = match raw.first_weekday {
        day @ 1..=7 => Weekday::from_sunday(i64::from(day) - 1),
        _ => Weekday::Monday,
    };
    let min_days = match raw.min_days_in_first_week {
        days @ 1..=7 => days,
        _ => 4,
    };
    let dates = Dates {
        ops: ops.into_boxed_slice(),
        forms,
        names,
        months,
        weekdays,
        periods,
        eras,
        named: by_name,
        numeric,
        counted,
        zero,
        first_weekday,
        min_days,
        ranges,
    };
    (dates, taken)
}

/// Relative day words that fit [`DateText`], split around their count where
/// possible.
fn relative_words<'r>(
    raw: &'r RawFacts,
    put: &mut impl FnMut(&'r str) -> Option<Span>,
) -> ([Span; 5], [[Span; 2]; 60], u64, char) {
    let words = |list: &'r [(i8, String)], day: i8| -> Option<&'r str> {
        (list.iter())
            .find(|(d, _)| *d == day)
            .map(|(_, text)| text.as_str())
            .filter(|text| !text.is_empty() && text.len() <= DATE_TEXT_MAX)
    };
    let by_name = RELATIVE_NAMED.map(|day| {
        words(&raw.relative_named, day)
            .and_then(&mut *put)
            .unwrap_or_default()
    });
    let zero = (raw.digits[0].chars().next())
        .filter(|&z| {
            raw.relative_numeric
                .iter()
                .any(|(_, t)| t.chars().any(|c| in_digits(c, z)))
        })
        .unwrap_or('0');
    let mut counted = 0_u64;
    let mut numeric = [[Span::default(); 2]; 60];
    for (i, &day) in RELATIVE_DAYS.iter().enumerate() {
        let Some(text) = words(&raw.relative_numeric, day) else {
            continue;
        };
        let spans = match split_count(text, day.unsigned_abs(), zero) {
            Some((before, after)) => {
                counted |= 1 << i;
                put(before).zip(put(after)).map(<[Span; 2]>::from)
            }
            None => put(text).map(|whole| [whole, Span::default()]),
        };
        if let Some(spans) = spans {
            numeric[i] = spans;
        } else {
            counted &= !(1 << i);
        }
    }
    (by_name, numeric, counted, zero)
}

/// The widest text of each name list and of one digit, in bytes: what a
/// form's widest output is bounded with.
pub(super) struct Widest {
    pub(super) months: [usize; 5],
    weekdays: [usize; 6],
    periods: usize,
    eras: [usize; 2],
    pub(super) digit: usize,
}

/// The longest of `spans`.
fn widest_of(spans: &[Span]) -> usize {
    spans.iter().map(|s| usize::from(s.len)).max().unwrap_or(0)
}

/// The most bytes `ops` write for any date of years 1 to 9999: the widest
/// name of each list they read, at least two digits for a day, a month or
/// a time field, four for a year.
pub(super) fn widest_output(ops: &[Op], widest: &Widest) -> usize {
    let digits = |count: u8, at_least: u8| usize::from(count.max(at_least)) * widest.digit;
    (ops.iter())
        .map(|&op| match op {
            Op::Literal(_, len) => usize::from(len),
            Op::Era(width) => widest.eras[usize::from(width == Width::Wide)],
            Op::MonthName(width, standalone) => widest.months[month_list(width, standalone)],
            Op::Weekday(width, standalone) => widest.weekdays[weekday_list(width, standalone)],
            Op::DayPeriod => widest.periods,
            Op::Year(2) => digits(2, 2),
            Op::Year(count) => digits(count, 4),
            Op::Fraction(count) => digits(count, 1),
            Op::Month(count)
            | Op::Day(count)
            | Op::Hour(_, count)
            | Op::Minute(count)
            | Op::Second(count) => digits(count, 2),
        })
        .sum()
}

/// Each form's ops, compiled from the first pattern of its chain that
/// compiles and whose widest output fits [`DateText`] (its own, then the
/// medium date's for a date form; none: ISO 8601, written by [`date`]), in
/// one slice, and the fallbacks taken. So a form is chosen once a locale:
/// a column of dates never mixes two forms. A form in `force` skips its
/// own pattern; a forced medium date is skipped by every date form, so a
/// pattern the caller rejected is never used.
fn compile_forms(
    raw: &RawFacts,
    names: Names,
    widest: &Widest,
    force: Fallbacks,
    push: &mut impl FnMut(&str) -> Span,
) -> (Vec<Op>, [(u16, u8); 12], Fallbacks) {
    let pattern = |key: &str| {
        (raw.patterns.iter())
            .find(|(k, _)| k == key)
            .map_or("", |(_, p)| p.as_str())
    };
    let mut taken = Fallbacks::NONE;
    let mut ops = Vec::with_capacity(12 * 8);
    let mut forms = [(0, 0); 12];
    let medium_forced = force.contains(Fallbacks::date(DateForm::Medium));
    for form in DateForm::ALL {
        let mut chain = [pattern(form.key()), ""];
        if form.is_date() && !medium_forced {
            chain[1] = pattern(DateForm::Medium.key());
        }
        if force.contains(Fallbacks::date(form)) {
            chain[0] = "";
        }
        let mut taken_at = None;
        for (i, text) in chain.into_iter().enumerate() {
            if let Ok((compiled, fallbacks)) = pattern::compile(text, names, push)
                && widest_output(compiled.ops(), widest) <= DATE_TEXT_MAX
            {
                taken |= fallbacks;
                taken_at = Some(i);
                // At most 12 forms of 24 ops: within a u16.
                forms[form as usize] = (ops.len() as u16, compiled.ops().len() as u8);
                ops.extend_from_slice(compiled.ops());
                break;
            }
        }
        // Another pattern than its own, or none: a form left with no ops
        // is written in ISO 8601 by [`date`] (ASCII digits, the
        // astronomical year) and has no figure.
        if taken_at != Some(0) {
            taken |= Fallbacks::date(form);
        }
    }
    (ops, forms, taken)
}

/// Whether `c` is a digit of the system whose zero is `zero`.
pub(super) fn in_digits(c: char, zero: char) -> bool {
    (u32::from(zero)..=u32::from(zero) + 9).contains(&u32::from(c))
}

/// `text` split around `count`, written in `zero`'s digits, if that is the
/// only run of digits in it.
fn split_count(text: &str, count: u8, zero: char) -> Option<(&str, &str)> {
    let mut runs = text
        .char_indices()
        .filter(|&(_, c)| in_digits(c, zero) || c.is_ascii_digit());
    let (start, first) = runs.next()?;
    let mut end = start + first.len_utf8();
    for (at, c) in runs {
        if at != end {
            return None;
        }
        end = at + c.len_utf8();
    }
    let mut written = DateText::EMPTY;
    push_count(&mut written, count, zero);
    (text[start..end] == *written.as_str()).then(|| (&text[..start], &text[end..]))
}

/// Appends `count` (under 100) in `zero`'s digits.
fn push_count(out: &mut DateText, count: u8, zero: char) -> bool {
    let digit = |d: u8| char::from_u32(u32::from(zero) + u32::from(d)).unwrap_or('?');
    (count < 10 || out.push_char(digit(count / 10))) && out.push_char(digit(count % 10))
}

/// `N` lists of `L` names each, placed with `put`, and whether each is
/// whole: `L` names, none empty, each kept. A list that is not whole is
/// left empty, and a pattern that names it falls back.
fn name_lists<'r, const L: usize, const N: usize>(
    lists: [&'r Vec<String>; N],
    put: &mut impl FnMut(&'r str) -> Option<Span>,
) -> ([[Span; L]; N], [bool; N]) {
    let mut spans = [[Span::default(); L]; N];
    let mut ok = [false; N];
    for (i, list) in lists.iter().enumerate() {
        if list.len() != L || list.iter().any(String::is_empty) {
            continue;
        }
        let mut placed = [Span::default(); L];
        if placed
            .iter_mut()
            .zip(list.iter())
            .all(|(span, name)| put(name).map(|s| *span = s).is_some())
        {
            spans[i] = placed;
            ok[i] = true;
        }
    }
    (spans, ok)
}

/// `at` in `form`, as `loc` writes it.
///
/// A form whose widest output (years 1 to 9999) would not fit [`DateText`]
/// was given its next pattern when the locale was made, and reported
/// ([`Fallbacks::date`](crate::Fallbacks::date)). A later year that does
/// not fit takes the medium date (a date form), then ISO 8601; nothing is
/// cut.
#[must_use]
pub fn date(at: CivilDateTime, form: DateForm, loc: &Locale) -> DateText {
    let dates = loc.dates();
    let ops = dates.ops(form);
    let mut out = DateText::EMPTY;
    if !ops.is_empty() && forms::write(ops, loc.arena(), at, loc, &mut out) {
        return out;
    }
    if form.is_date() {
        out = DateText::EMPTY;
        let medium = dates.ops(DateForm::Medium);
        if !medium.is_empty() && forms::write(medium, loc.arena(), at, loc, &mut out) {
            return out;
        }
    }
    iso(at, form)
}

/// `date` in ISO 8601 (`YYYY-MM-DD`, ASCII digits, the astronomical year).
pub(super) fn iso_date(date: CivilDate) -> DateText {
    let mut out = DateText::EMPTY;
    push_number(&mut out, i64::from(date.year()), 4);
    out.push("-");
    push_number(&mut out, i64::from(date.month()), 2);
    out.push("-");
    push_number(&mut out, i64::from(date.day()), 2);
    out
}

/// `at` in ISO 8601, ASCII digits, the astronomical year (0 is 1 BC).
fn iso(at: CivilDateTime, form: DateForm) -> DateText {
    let mut out = DateText::EMPTY;
    let date = at.date();
    if !matches!(form, DateForm::Time | DateForm::TimeSeconds) {
        push_number(&mut out, i64::from(date.year()), 4);
        out.push("-");
        push_number(&mut out, i64::from(date.month()), 2);
        out.push("-");
        push_number(&mut out, i64::from(date.day()), 2);
    }
    if !form.is_date() {
        if form == DateForm::DateTime {
            out.push(" ");
        }
        push_number(&mut out, i64::from(at.hour()), 2);
        out.push(":");
        push_number(&mut out, i64::from(at.minute()), 2);
        if form == DateForm::TimeSeconds {
            out.push(":");
            push_number(&mut out, i64::from(at.second()), 2);
        }
    }
    out
}

/// Appends `value` in ASCII digits, at least `width` of them, after a
/// minus when negative.
fn push_number(out: &mut DateText, value: i64, width: usize) {
    let mut digits = [b'0'; 20];
    let mut rest = value.unsigned_abs();
    let mut len = 0;
    while rest > 0 || len < width {
        digits[19 - len] = b'0' + (rest % 10) as u8;
        rest /= 10;
        len += 1;
    }
    if value < 0 {
        out.push("-");
    }
    out.push(std::str::from_utf8(&digits[20 - len..]).unwrap_or_default());
}

/// `at` in a digit form as a [`Figure`], for the numeric fast path.
///
/// The digit forms are [`DateForm::Numeric`], [`DateForm::Time`] and
/// [`DateForm::TimeSeconds`]: the numbers and the marks between them (`:`,
/// `.`, `/`, `-`, a space, NBSP or NNBSP) go in the body, the day period
/// with its space in the prefix (ko: `오후 3:04`) or the suffix (en: `3:04`
/// + NNBSP + `PM`).
///
/// `None` for any other form, where the locale writes a letter between the
/// numbers (`HH 'h' mm`), a name, or the period between them, and for a
/// form that fell back to ISO 8601: [`date`] writes those.
#[must_use]
pub fn date_figure(at: CivilDateTime, form: DateForm, loc: &Locale) -> Option<Figure> {
    if !matches!(
        form,
        DateForm::Numeric | DateForm::Time | DateForm::TimeSeconds
    ) {
        return None;
    }
    let ops = loc.dates().ops(form);
    if ops.is_empty() {
        return None;
    }
    forms::figure(ops, loc.arena(), at, loc)
}

/// `day` from `today` in words, or `None` for the caller to show the date.
///
/// A named day where the OS gave one for that offset (`Yesterday`,
/// `Tomorrow`, −2 to +2), else `In 3 days` or `3 days ago` up to 30 days,
/// as at the start of a sentence (a label's form); `None` further off, and
/// where the locale has no words.
///
/// Both are local days: `today` is the date of the local now, and `day`
/// the date of an instant in the same zone.
#[must_use]
pub fn relative_day(day: CivilDate, today: CivilDate, loc: &Locale) -> Option<DateText> {
    let dates = loc.dates();
    let offset = day.days() - today.days();
    let named = match offset {
        -2..=2 => dates.named[(offset + 2) as usize],
        _ => Span::default(),
    };
    if named.len > 0 {
        return DateText::new(loc.text(named));
    }
    let i = match offset {
        -30..=-1 => offset + 30,
        1..=30 => offset + 29,
        _ => return None,
    } as usize;
    let [before, after] = dates.numeric[i];
    if before.len == 0 && after.len == 0 {
        return None;
    }
    let mut out = DateText::EMPTY;
    out.push(loc.text(before));
    if dates.counted & 1 << i != 0 {
        push_count(&mut out, offset.unsigned_abs() as u8, dates.zero);
    }
    out.push(loc.text(after));
    Some(out)
}

/// The fallbacks compiling `pattern` for `loc` reports and takes in place:
/// a flexible day period written as AM or PM, a dropped field, a 12-hour
/// clock with no period made 24-hour. A form written from it differs from
/// the OS's by them, as designed, so the self-check
/// ([`check`](crate::samples::check)) leaves it be. None when it does not
/// compile.
pub(crate) fn reported(pattern: &str, loc: &Locale) -> Fallbacks {
    // Nothing is placed: only the fallbacks are read.
    let mut push = |s: &str| Span {
        start: 0,
        len: u16::try_from(s.len()).unwrap_or(0),
    };
    pattern::compile(pattern, loc.dates().names, &mut push).map_or(Fallbacks::NONE, |(_, f)| f)
}

/// `pattern` compiled for `loc` and written for `at`: what the testing
/// feature checks the templates no form reads against. `None` when it
/// does not compile.
#[cfg(feature = "testing")]
pub(crate) fn format_pattern(pattern: &str, at: CivilDateTime, loc: &Locale) -> Option<DateText> {
    let mut arena = String::new();
    let mut push = |s: &str| {
        let span = Span::new(arena.len(), s.len());
        arena.push_str(s);
        span
    };
    let (compiled, _) = pattern::compile(pattern, loc.dates().names, &mut push).ok()?;
    let mut out = DateText::EMPTY;
    forms::write(compiled.ops(), &arena, at, loc, &mut out).then_some(out)
}

impl Locale {
    /// The first day of the week, for a calendar's header row.
    #[must_use]
    pub const fn first_weekday(&self) -> Weekday {
        self.dates().first_weekday
    }

    /// The fewest days of a year's first week.
    #[must_use]
    pub const fn min_days_in_first_week(&self) -> u8 {
        self.dates().min_days
    }

    /// Whether the user's clock is 12-hour (`3:04 PM`), from the time
    /// form's hours.
    #[must_use]
    pub fn hour12(&self) -> bool {
        pattern::cycle(self.dates().ops(DateForm::Time)).is_some_and(Cycle::is_12_hour)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A count is split out of its words only where the words hold it
    /// once, as `push_count` writes it.
    #[test]
    fn counts_split_out_of_their_words() {
        assert_eq!(split_count("3 days ago", 3, '0'), Some(("", " days ago")));
        assert_eq!(split_count("In 12 days", 12, '0'), Some(("In ", " days")));
        let arabic = '\u{660}';
        assert_eq!(
            split_count(
                "\u{642}\u{628}\u{644} \u{663} \u{623}\u{64a}\u{627}\u{645}",
                3,
                arabic
            ),
            Some(("\u{642}\u{628}\u{644} ", " \u{623}\u{64a}\u{627}\u{645}"))
        );
        // Another count, two runs, ASCII digits under another zero, a
        // padded count, no digits: kept whole.
        assert_eq!(split_count("4 days ago", 3, '0'), None);
        assert_eq!(split_count("3 of 3 days", 3, '0'), None);
        assert_eq!(split_count("\u{642}\u{628}\u{644} 3", 3, arabic), None);
        assert_eq!(split_count("03 days", 3, '0'), None);
        assert_eq!(split_count("two days ago", 2, '0'), None);
    }

    /// A list one of whose names the locale could not keep is not whole:
    /// left empty, so a pattern naming it falls back.
    #[test]
    fn a_list_with_a_name_left_out_is_not_whole() {
        let list: Vec<String> = ["a", "bb", "ccc"].map(String::from).into();
        let mut at = 0;
        let mut put = |name: &str| {
            let span = (name != "bb").then(|| Span::new(at, name.len()));
            at += name.len();
            span
        };
        let (spans, ok) = name_lists::<3, 1>([&list], &mut put);
        assert_eq!((spans, ok), ([[Span::default(); 3]], [false]));
        let mut keep = |name: &str| Some(Span::new(0, name.len()));
        let (spans, ok) = name_lists::<3, 1>([&list], &mut keep);
        assert_eq!(ok, [true]);
        assert_eq!(spans[0].map(|s| s.len), [1, 2, 3]);
    }
}
