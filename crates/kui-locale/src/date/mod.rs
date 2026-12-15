//! Dates and times in the user's locale (design note §3.6): civil
//! arithmetic, the locale's patterns compiled once, the forms written into
//! [`Words`] or, for the digit forms, into a [`Figure`], and relative days.
//!
//! Gregorian only: a locale whose calendar is another is formatted in its
//! Gregorian patterns. Nothing here allocates once the locale is made.

mod civil;
mod forms;
mod pattern;

pub use civil::{CivilDate, CivilDateTime, MAX_YEAR, Weekday};
pub use forms::{WORDS_MAX, Words};

use crate::facts::{Fallbacks, Locale, Span};
use crate::figure::Figure;
use crate::raw::RawFacts;
use crate::samples::{RELATIVE_DAYS, RELATIVE_NAMED};
use pattern::{Cycle, Names, Op};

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

    /// The ISO 8601 pattern the form ends its fallbacks with.
    const fn iso(self) -> &'static str {
        match self {
            Self::Time => "HH:mm",
            Self::TimeSeconds => "HH:mm:ss",
            Self::DateTime => "yyyy-MM-dd HH:mm",
            _ => "yyyy-MM-dd",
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
}

impl Dates {
    fn ops(&self, form: DateForm) -> &[Op] {
        let (start, len) = self.forms[form as usize];
        let start = usize::from(start);
        self.ops
            .get(start..start + usize::from(len))
            .unwrap_or_default()
    }
}

/// The dates of `raw`, their text placed with `push`, and the fallbacks
/// they took.
pub(crate) fn derive<'r>(
    raw: &'r RawFacts,
    push: &mut impl FnMut(&str) -> Span,
) -> (Dates, Fallbacks) {
    // Names and words, each text placed once.
    let mut placed: Vec<(&'r str, Span)> = Vec::with_capacity(256);
    let mut put = |text: &'r str| -> Span {
        if let Some(&(_, span)) = placed.iter().find(|&&(t, _)| t == text) {
            return span;
        }
        let span = push(text);
        placed.push((text, span));
        span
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
    let periods_ok = !raw.am.is_empty() && !raw.pm.is_empty();
    let periods = if periods_ok {
        [put(&raw.am), put(&raw.pm)]
    } else {
        [Span::default(); 2]
    };
    let (eras, eras_ok) = name_lists::<2, 2>([&raw.eras, &raw.eras_long], &mut put);
    let names = Names {
        months: months_ok,
        weekdays: weekdays_ok,
        periods: periods_ok,
        eras: eras_ok,
    };

    // Relative words that fit [`Words`]; the others are none.
    let words = |list: &'r [(i8, String)], day: i8| -> Option<&'r str> {
        (list.iter())
            .find(|(d, _)| *d == day)
            .map(|(_, text)| text.as_str())
            .filter(|text| !text.is_empty() && text.len() <= WORDS_MAX)
    };
    let by_name = RELATIVE_NAMED
        .map(|day| words(&raw.relative_named, day).map_or_else(Span::default, &mut put));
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
        numeric[i] = match split_count(text, day.unsigned_abs(), zero) {
            Some((before, after)) => {
                counted |= 1 << i;
                [put(before), put(after)]
            }
            None => [put(text), Span::default()],
        };
    }

    let (ops, forms, taken) = compile_forms(raw, names, push);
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
        ops,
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
    };
    (dates, taken)
}

/// Each form's ops, compiled from the first pattern of its chain that
/// compiles (its own, the medium date's for a date form, ISO 8601's), in
/// one slice, and the fallbacks taken.
fn compile_forms(
    raw: &RawFacts,
    names: Names,
    push: &mut impl FnMut(&str) -> Span,
) -> (Box<[Op]>, [(u16, u8); 12], Fallbacks) {
    let pattern = |key: &str| {
        (raw.patterns.iter())
            .find(|(k, _)| k == key)
            .map_or("", |(_, p)| p.as_str())
    };
    let mut taken = Fallbacks::NONE;
    let mut ops = Vec::with_capacity(12 * 8);
    let mut forms = [(0, 0); 12];
    for form in DateForm::ALL {
        let mut chain = [pattern(form.key()), "", form.iso()];
        if form.is_date() {
            chain[1] = pattern(DateForm::Medium.key());
        }
        for (i, text) in chain.into_iter().enumerate() {
            if let Ok((compiled, fallbacks)) = pattern::compile(text, names, push) {
                taken |= fallbacks;
                if i > 0 {
                    taken |= Fallbacks::DATES;
                }
                // At most 12 forms of 24 ops: within a u16.
                forms[form as usize] = (ops.len() as u16, compiled.ops().len() as u8);
                ops.extend_from_slice(compiled.ops());
                break;
            }
        }
    }
    // A form none of whose patterns compiled (the ISO ones always do) has
    // no ops: [`date`] writes ISO 8601 itself.
    (ops.into_boxed_slice(), forms, taken)
}

/// Whether `c` is a digit of the system whose zero is `zero`.
fn in_digits(c: char, zero: char) -> bool {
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
    let mut written = Words::EMPTY;
    push_count(&mut written, count, zero);
    (text[start..end] == *written.as_str()).then(|| (&text[..start], &text[end..]))
}

/// Appends `count` (under 100) in `zero`'s digits.
fn push_count(out: &mut Words, count: u8, zero: char) -> bool {
    let digit = |d: u8| char::from_u32(u32::from(zero) + u32::from(d)).unwrap_or('?');
    (count < 10 || out.push_char(digit(count / 10))) && out.push_char(digit(count % 10))
}

/// `N` lists of `L` names each, placed with `put`, and whether each is
/// whole: `L` names, none empty. A list that is not whole is left empty,
/// and a pattern that names it falls back.
fn name_lists<'r, const L: usize, const N: usize>(
    lists: [&'r Vec<String>; N],
    put: &mut impl FnMut(&'r str) -> Span,
) -> ([[Span; L]; N], [bool; N]) {
    let mut spans = [[Span::default(); L]; N];
    let mut ok = [false; N];
    for (i, list) in lists.iter().enumerate() {
        if list.len() != L || list.iter().any(String::is_empty) {
            continue;
        }
        ok[i] = true;
        for (span, name) in spans[i].iter_mut().zip(list.iter()) {
            *span = put(name);
        }
    }
    (spans, ok)
}

/// `at` in `form`, as `loc` writes it.
///
/// A form that would not fit [`Words`] takes the medium date (a date form)
/// and then ISO 8601; nothing is cut.
#[must_use]
pub fn date(at: CivilDateTime, form: DateForm, loc: &Locale) -> Words {
    let dates = loc.dates();
    let ops = dates.ops(form);
    let mut out = Words::EMPTY;
    if !ops.is_empty() && forms::write(ops, loc.arena(), at, loc, &mut out) {
        return out;
    }
    if form.is_date() {
        out = Words::EMPTY;
        let medium = dates.ops(DateForm::Medium);
        if !medium.is_empty() && forms::write(medium, loc.arena(), at, loc, &mut out) {
            return out;
        }
    }
    iso(at, form)
}

/// `at` in ISO 8601, ASCII digits, the astronomical year (0 is 1 BC).
fn iso(at: CivilDateTime, form: DateForm) -> Words {
    let mut out = Words::EMPTY;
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
fn push_number(out: &mut Words, value: i64, width: usize) {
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
/// `None` for any other form, and where the locale writes a letter
/// between the numbers (`HH 'h' mm`), a name, or the period between them:
/// [`date`] writes those.
#[must_use]
pub fn date_figure(at: CivilDateTime, form: DateForm, loc: &Locale) -> Option<Figure> {
    if !matches!(
        form,
        DateForm::Numeric | DateForm::Time | DateForm::TimeSeconds
    ) {
        return None;
    }
    forms::figure(loc.dates().ops(form), loc.arena(), at, loc)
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
pub fn relative_day(day: CivilDate, today: CivilDate, loc: &Locale) -> Option<Words> {
    let dates = loc.dates();
    let offset = day.days() - today.days();
    let named = match offset {
        -2..=2 => dates.named[(offset + 2) as usize],
        _ => Span::default(),
    };
    if named.len > 0 {
        return Words::new(loc.text(named));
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
    let mut out = Words::EMPTY;
    out.push(loc.text(before));
    if dates.counted & 1 << i != 0 {
        push_count(&mut out, offset.unsigned_abs() as u8, dates.zero);
    }
    out.push(loc.text(after));
    Some(out)
}

/// `pattern` compiled for `loc` and written for `at`: what the testing
/// feature checks the templates no form reads against. `None` when it
/// does not compile.
#[cfg(feature = "testing")]
pub(crate) fn format_pattern(pattern: &str, at: CivilDateTime, loc: &Locale) -> Option<Words> {
    let mut arena = String::new();
    let mut push = |s: &str| {
        let span = Span::new(arena.len(), s.len());
        arena.push_str(s);
        span
    };
    let (compiled, _) = pattern::compile(pattern, loc.dates().names, &mut push).ok()?;
    let mut out = Words::EMPTY;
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
