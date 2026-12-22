//! A date form's parts in the locale's order: the numbers, the names and
//! the text between them, for a caller that draws a date piece by piece
//! (a chart's axis draws the numbers on a path that never shapes text, and
//! each name list once) instead of as one text.

use super::DateForm;
use super::civil::CivilDateTime;
use super::forms::{self, Fits, year_of_era};
use super::pattern::{OPS_MAX, Op, Width, month_list, weekday_list};
use crate::facts::Locale;
use crate::figure::DigitSystem;

/// The most parts a date has ([`date_parts`]): a stack array this long
/// holds any date's.
pub const DATE_PARTS_MAX: usize = 24;

// A form's pattern compiles to at most `OPS_MAX` ops, one part each.
const _: () = assert!(DATE_PARTS_MAX >= OPS_MAX && DATE_PARTS_MAX >= ISO_PARTS_MAX as usize);

/// One of the locale's lists of date names, as a [`DatePart::Name`] reads
/// it; [`Locale::date_name`] gives each name. `Copy`, `Eq` and `Hash`: a
/// key for names shaped once.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DateNames(Names);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Names {
    /// One of the five month lists, in `Dates`' order.
    Months(u8),
    /// One of the six weekday lists, in `Dates`' order.
    Weekdays(u8),
    /// The short eras or the long ones.
    Eras(u8),
    /// AM and PM.
    Periods,
}

/// What a list of date names names.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum DateNameKind {
    /// Months, January first: 12 names.
    Month,
    /// Weekdays, Sunday first: 7 names.
    Weekday,
    /// The eras, before Christ first: 2 names.
    Era,
    /// The day periods, AM first: 2 names.
    DayPeriod,
}

impl DateNames {
    /// What the list names.
    #[must_use]
    pub const fn kind(self) -> DateNameKind {
        match self.0 {
            Names::Months(_) => DateNameKind::Month,
            Names::Weekdays(_) => DateNameKind::Weekday,
            Names::Eras(_) => DateNameKind::Era,
            Names::Periods => DateNameKind::DayPeriod,
        }
    }

    /// How many names the list holds: 12 months, 7 weekdays, 2 eras, 2
    /// day periods.
    #[must_use]
    pub const fn count(self) -> usize {
        match self.0 {
            Names::Months(_) => 12,
            Names::Weekdays(_) => 7,
            Names::Eras(_) | Names::Periods => 2,
        }
    }
}

/// A piece of a written date ([`date_parts`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DatePart<'l> {
    /// A number: `value` in decimal, at least `min_digits` digits (`5` or
    /// `05` for a day, `26` for a two-digit year), in the digits of
    /// [`DateParts::digits`], left to right.
    Number {
        /// The value.
        value: u32,
        /// The fewest digits it is written with, zeros in front: 1 to 10.
        min_digits: u8,
    },
    /// The name at `index` of `list` ([`Locale::date_name`]): a month's
    /// from 0 (January), a weekday's from 0 (Sunday).
    Name {
        /// The list.
        list: DateNames,
        /// The name's place in the list.
        index: usize,
    },
    /// Text as the locale writes it between the fields: marks, spaces,
    /// words (`de`, `年`). It may hold, or be only, bidi marks (U+200F in
    /// ar_EG's dates), which order the text a date is written as and
    /// which a caller laying out the pieces itself does not draw.
    Literal(&'l str),
}

/// The parts of a date in a form ([`date_parts`]), in the locale's order.
///
/// Written one after the other (each number in [`Self::digits`], each
/// name read with [`Locale::date_name`]), they are what
/// [`date`](super::date) writes for the same date and form, fallbacks
/// included.
///
/// That is the text's logical order, not always the order it shows in. A
/// caller that lays out the pieces itself takes the shown order from the
/// bidi algorithm (UAX #9) over the written text, never from the locale's
/// direction alone. ar_EG's `d/M/y` holds a right-to-left mark before each
/// `/`, so its parts run from the right; without the marks a single `/` or
/// `.` between two numbers joins them, and the same date runs from the
/// left even in a right-to-left line. Each number's digits run left to
/// right, N'Ko's alone right to left.
///
/// Read [`Self::digits`] before the parts are taken:
///
/// ```
/// use kui_locale::{CivilDate, CivilDateTime, DateForm, DatePart, Locale, date, date_parts};
///
/// let loc = Locale::ascii();
/// let at = CivilDateTime::new(CivilDate::new(2026, 3, 14).unwrap(), 9, 5, 0, 0).unwrap();
/// let parts = date_parts(at, DateForm::Medium, &loc);
/// let digits = parts.digits();
/// let mut text = String::new();
/// for part in parts {
///     match part {
///         DatePart::Number { value, min_digits } => {
///             let ascii = format!("{value:0width$}", width = usize::from(min_digits));
///             text.extend(ascii.bytes().map(|code| digits.char(code)));
///         }
///         DatePart::Name { list, index } => text.push_str(loc.date_name(list, index)),
///         DatePart::Literal(literal) => text.push_str(literal),
///     }
/// }
/// assert_eq!(text, date(at, DateForm::Medium, &loc).as_str());
/// ```
#[derive(Clone, Debug)]
pub struct DateParts<'l> {
    loc: &'l Locale,
    at: CivilDateTime,
    source: Source<'l>,
    digits: DigitSystem,
}

/// Where the parts come from.
#[derive(Clone, Debug)]
enum Source<'l> {
    /// A compiled pattern's ops.
    Ops(std::slice::Iter<'l, Op>),
    /// ISO 8601, when none of the locale's patterns fit: the form, the
    /// next part's place and how many there are; each part is made alone
    /// when it is taken ([`iso_part`]).
    Iso { form: DateForm, next: u8, len: u8 },
}

impl DateParts<'_> {
    /// The digits the numbers are written in: the locale's ten digits
    /// (a date's numbers hold no `.` or `,`, so [`Locale::digits`]'s
    /// Arabic marks do not apply), or ASCII for a form that fell back to
    /// ISO 8601.
    #[must_use]
    pub const fn digits(&self) -> DigitSystem {
        self.digits
    }
}

impl<'l> Iterator for DateParts<'l> {
    type Item = DatePart<'l>;

    fn next(&mut self) -> Option<DatePart<'l>> {
        match &mut self.source {
            Source::Ops(ops) => ops.next().map(|&op| part(op, self.at, self.loc)),
            Source::Iso { form, next, len } => {
                if *next >= *len {
                    return None;
                }
                *next += 1;
                iso_part(self.at, *form, *next - 1)
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = match &self.source {
            Source::Ops(ops) => ops.len(),
            Source::Iso { next, len, .. } => usize::from(len - next),
        };
        (left, Some(left))
    }
}

impl ExactSizeIterator for DateParts<'_> {}

/// The part one op writes for `at`.
fn part(op: Op, at: CivilDateTime, loc: &Locale) -> DatePart<'_> {
    let name = |list, index| DatePart::Name {
        list: DateNames(list),
        index,
    };
    match op {
        Op::Literal(start, len) => {
            let start = usize::from(start);
            DatePart::Literal(
                loc.arena()
                    .get(start..start + usize::from(len))
                    .unwrap_or_default(),
            )
        }
        Op::Era(width) => name(
            Names::Eras(u8::from(width == Width::Wide)),
            year_of_era(at.date().year()).1,
        ),
        Op::MonthName(width, standalone) => name(
            Names::Months(month_list(width, standalone) as u8),
            usize::from(at.date().month() - 1),
        ),
        Op::Weekday(width, standalone) => name(
            Names::Weekdays(weekday_list(width, standalone) as u8),
            at.date().weekday() as usize,
        ),
        Op::DayPeriod => name(Names::Periods, usize::from(at.hour() >= 12)),
        op => {
            let (value, min_digits) = forms::number(op, at).unwrap_or_default();
            DatePart::Number { value, min_digits }
        }
    }
}

/// `at` in `form` as parts, in the locale's order ([`DateParts`]).
///
/// The form's pattern, or the pattern [`date`](super::date) falls back to
/// (the medium date for a date form whose own does not fit the date, then
/// ISO 8601), so the parts written out are [`date`](super::date)'s text.
/// Which pattern, and so which name lists, can change with the date: a
/// year past 9999 can move a form to its fallback. Nothing is allocated:
/// the parts borrow the locale's text.
#[must_use]
pub fn date_parts(at: CivilDateTime, form: DateForm, loc: &Locale) -> DateParts<'_> {
    let dates = loc.dates();
    // Whether `date` would write `ops`: the same code counts the text
    // instead of writing it.
    let fits = |ops: &[Op]| {
        !ops.is_empty() && forms::write(ops, loc.arena(), at, loc, &mut Fits::default())
    };
    let own = dates.ops(form);
    let ops = if fits(own) {
        Some(own)
    } else if form.is_date() && fits(dates.ops(DateForm::Medium)) {
        Some(dates.ops(DateForm::Medium))
    } else {
        None
    };
    let (source, digits) = match ops {
        Some(ops) => (
            Source::Ops(ops.iter()),
            DigitSystem::from_zero(loc.digits().zero()).unwrap_or(DigitSystem::LATIN),
        ),
        None => (
            Source::Iso {
                form,
                next: 0,
                len: (0..ISO_PARTS_MAX)
                    .find(|&index| iso_part(at, form, index).is_none())
                    .unwrap_or(ISO_PARTS_MAX),
            },
            DigitSystem::LATIN,
        ),
    };
    DateParts {
        loc,
        at,
        source,
        digits,
    }
}

/// The most parts an ISO 8601 text has: a sign, five of the date, a space
/// and three of the time (a form with seconds writes no date).
const ISO_PARTS_MAX: u8 = 10;

/// Part `index` of `at` in ISO 8601, as [`iso`](super::iso) writes it,
/// or `None` past the last: `[-]YYYY-MM-DD` for a date form, `hh:mm[:ss]`
/// for a time, `YYYY-MM-DD hh:mm` for a date and time.
fn iso_part(at: CivilDateTime, form: DateForm, index: u8) -> Option<DatePart<'static>> {
    let number = |value: u32, min_digits| DatePart::Number { value, min_digits };
    let date = at.date();
    let mut index = index;
    if !matches!(form, DateForm::Time | DateForm::TimeSeconds) {
        if date.year() < 0 {
            if index == 0 {
                return Some(DatePart::Literal("-"));
            }
            index -= 1;
        }
        match index {
            0 => return Some(number(date.year().unsigned_abs(), 4)),
            1 | 3 => return Some(DatePart::Literal("-")),
            2 => return Some(number(u32::from(date.month()), 2)),
            4 => return Some(number(u32::from(date.day()), 2)),
            _ => index -= 5,
        }
        if form.is_date() {
            return None;
        }
        if index == 0 {
            return Some(DatePart::Literal(" "));
        }
        index -= 1;
    }
    let seconds = form == DateForm::TimeSeconds;
    Some(match index {
        0 => number(u32::from(at.hour()), 2),
        1 => DatePart::Literal(":"),
        2 => number(u32::from(at.minute()), 2),
        3 if seconds => DatePart::Literal(":"),
        4 if seconds => number(u32::from(at.second()), 2),
        _ => return None,
    })
}

impl Locale {
    /// The name at `index` of `list` (a [`DatePart::Name`]'s): empty past
    /// the list's end.
    #[must_use]
    pub fn date_name(&self, list: DateNames, index: usize) -> &str {
        let dates = self.dates();
        let span = match list.0 {
            Names::Months(at) => dates.months[usize::from(at)].get(index),
            Names::Weekdays(at) => dates.weekdays[usize::from(at)].get(index),
            Names::Eras(at) => dates.eras[usize::from(at)].get(index),
            Names::Periods => dates.periods.get(index),
        };
        span.map_or("", |&span| self.text(span))
    }
}
