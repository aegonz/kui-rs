//! Writing a compiled pattern: into [`DateText`], or into a [`Figure`] when
//! every field is a number and every inner literal is in the numeric
//! alphabet.

use std::fmt;

use super::civil::CivilDateTime;
use super::pattern::{Cycle, Op, Width, month_list, weekday_list};
use crate::facts::Locale;
use crate::figure::{AFFIX_MAX, BODY_MAX, DigitSystem, Figure, codes, digit_byte_with};

/// The most UTF-8 bytes [`DateText`] holds.
pub const DATE_TEXT_MAX: usize = 128;

/// Formatted text: a date, a time or relative words, inline.
///
/// `Copy`, `Eq` and `Hash`, 129 bytes, made with no allocation. A form
/// that would not fit takes a shorter one; text is never cut.
#[derive(Clone, Copy)]
pub struct DateText {
    bytes: [u8; DATE_TEXT_MAX],
    len: u8,
}

impl DateText {
    /// No text.
    pub const EMPTY: Self = Self {
        bytes: [0; DATE_TEXT_MAX],
        len: 0,
    };

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }

    /// The text's length in bytes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether there is no text.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// `text` as words, if it fits.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let mut words = Self::EMPTY;
        words.push(text).then_some(words)
    }

    /// Appends `text` whole, or nothing and `false` when it does not fit.
    pub(crate) fn push(&mut self, text: &str) -> bool {
        let at = usize::from(self.len);
        let Some(room) = self.bytes.get_mut(at..at + text.len()) else {
            return false;
        };
        room.copy_from_slice(text.as_bytes());
        self.len += text.len() as u8;
        true
    }

    /// Appends one character, as [`Self::push`].
    pub(crate) fn push_char(&mut self, c: char) -> bool {
        self.push(c.encode_utf8(&mut [0; 4]))
    }
}

/// Where [`write`] puts a pattern's text: a [`DateText`], or [`Fits`],
/// which only counts it.
pub(crate) trait Sink {
    /// Appends `text` whole, or nothing and `false` when it does not fit.
    fn push(&mut self, text: &str) -> bool;

    /// Appends one character, as [`Self::push`].
    fn push_char(&mut self, c: char) -> bool {
        self.push(c.encode_utf8(&mut [0; 4]))
    }
}

impl Sink for DateText {
    fn push(&mut self, text: &str) -> bool {
        Self::push(self, text)
    }
}

/// The bytes [`write`] would put in a [`DateText`], counted and not
/// written: whether a pattern fits a date, by the same code that writes
/// it, so the answer is [`write`]'s own.
#[derive(Default)]
pub(crate) struct Fits(usize);

impl Sink for Fits {
    fn push(&mut self, text: &str) -> bool {
        let len = self.0 + text.len();
        if len > DATE_TEXT_MAX {
            return false;
        }
        self.0 = len;
        true
    }
}

impl PartialEq for DateText {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for DateText {}

impl std::hash::Hash for DateText {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl AsRef<str> for DateText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for DateText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for DateText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DateText({:?})", self.as_str())
    }
}

/// The year of the era (1 BC is year 1) and the era: 0 before Christ, 1
/// after.
pub(super) const fn year_of_era(year: i32) -> (u32, usize) {
    if year > 0 {
        (year as u32, 1)
    } else {
        ((1 - year as i64) as u32, 0)
    }
}

/// The hour as `cycle` numbers it.
pub(crate) const fn hour_in(cycle: Cycle, hour: u8) -> u8 {
    match cycle {
        Cycle::H23 => hour,
        Cycle::H11 => hour % 12,
        Cycle::H12 if hour.is_multiple_of(12) => 12,
        Cycle::H12 => hour % 12,
        Cycle::H24 if hour == 0 => 24,
        Cycle::H24 => hour,
    }
}

/// A number field's value and the fewest digits it is written with (1 to
/// 10, as [`digits_of`] writes them), or `None` for a field that is no
/// number.
pub(super) fn number(op: Op, at: CivilDateTime) -> Option<(u32, u8)> {
    let date = at.date();
    let (value, fewest) = match op {
        Op::Year(2) => (year_of_era(date.year()).0 % 100, 2),
        Op::Year(digits) => (year_of_era(date.year()).0, digits),
        Op::Month(digits) => (u32::from(date.month()), digits),
        Op::Day(digits) => (u32::from(date.day()), digits),
        Op::Hour(cycle, digits) => (u32::from(hour_in(cycle, at.hour())), digits),
        Op::Minute(digits) => (u32::from(at.minute()), digits),
        Op::Second(digits) => (u32::from(at.second()), digits),
        // The first digits of the nanoseconds, cut (as the OS writes them).
        Op::Fraction(digits) => (
            at.nanos() / 10_u32.pow(9 - u32::from(digits.min(9))),
            digits,
        ),
        _ => return None,
    };
    Some((value, fewest.clamp(1, 10)))
}

/// The digits of `value`, at least `fewest` of them, as ASCII codes in
/// `out`; returns how many.
pub(super) fn digits_of(mut value: u32, fewest: u8, out: &mut [u8; 10]) -> usize {
    let mut len = 0;
    while value > 0 || len < usize::from(fewest).clamp(1, 10) {
        out[9 - len] = b'0' + (value % 10) as u8;
        value /= 10;
        len += 1;
    }
    out.copy_within(10 - len.., 0);
    len
}

/// Appends `value` padded to at least `fewest` digits in `digits`'s script
/// into `out`; `false` when it does not fit.
pub(super) fn write_digits(
    value: u32,
    fewest: u8,
    digits: DigitSystem,
    out: &mut impl Sink,
) -> bool {
    let mut codes = [0; 10];
    let len = digits_of(value, fewest, &mut codes);
    if digits.is_latin() {
        out.push(std::str::from_utf8(&codes[..len]).unwrap_or_default())
    } else {
        codes[..len].iter().all(|&c| out.push_char(digits.char(c)))
    }
}

/// Writes `ops` for `at` into `out`, literals read from `arena`, names and
/// digits from `loc`; `false` when it does not fit. Into [`Fits`], it
/// only says whether the text fits a [`DateText`].
pub(crate) fn write(
    ops: &[Op],
    arena: &str,
    at: CivilDateTime,
    loc: &Locale,
    out: &mut impl Sink,
) -> bool {
    let dates = loc.dates();
    let digits = DigitSystem::from_zero(loc.digits().zero()).unwrap_or(DigitSystem::LATIN);
    for &op in ops {
        let fits = match op {
            Op::Literal(start, len) => {
                let start = usize::from(start);
                out.push(
                    arena
                        .get(start..start + usize::from(len))
                        .unwrap_or_default(),
                )
            }
            Op::Era(width) => {
                let list = usize::from(width == Width::Wide);
                out.push(loc.text(dates.eras[list][year_of_era(at.date().year()).1]))
            }
            Op::MonthName(width, standalone) => {
                let month = usize::from(at.date().month() - 1);
                out.push(loc.text(dates.months[month_list(width, standalone)][month]))
            }
            Op::Weekday(width, standalone) => {
                let day = at.date().weekday() as usize;
                out.push(loc.text(dates.weekdays[weekday_list(width, standalone)][day]))
            }
            Op::DayPeriod => out.push(loc.text(dates.periods[usize::from(at.hour() >= 12)])),
            op => {
                let (value, fewest) = number(op, at).unwrap_or_default();
                write_digits(value, fewest, digits, out)
            }
        };
        if !fits {
            return false;
        }
    }
    true
}

/// Whether `c` may stand between a figure's numbers: the marks a time or
/// a numeric date writes.
const fn in_alphabet(c: char) -> bool {
    matches!(c, ':' | '.' | '/' | '-' | ' ' | '\u{a0}' | '\u{202f}')
}

/// Writes `ops` for `at` as a figure: the numbers and the literals between
/// them in the body, a day period with the literal next to it as the
/// prefix (first) or the suffix (last). `None` when a field is a name, an
/// inner literal is outside the alphabet, the period is inside, or a part
/// does not fit.
pub(crate) fn figure(ops: &[Op], arena: &str, at: CivilDateTime, loc: &Locale) -> Option<Figure> {
    let digits = DigitSystem::from_zero(loc.digits().zero()).unwrap_or(DigitSystem::LATIN);
    let literal = |op: &Op| match *op {
        Op::Literal(start, len) => {
            let start = usize::from(start);
            Some(
                arena
                    .get(start..start + usize::from(len))
                    .unwrap_or_default(),
            )
        }
        _ => None,
    };
    // The body's ops, between the day period's and its literal's.
    let mut body = ops;
    let mut prefix = [""; 2];
    let mut suffix = [""; 2];
    let period = loc.dates().periods[usize::from(at.hour() >= 12)];
    if let [Op::DayPeriod, rest @ ..] = body {
        prefix[0] = loc.text(period);
        body = rest;
        if let [first, rest @ ..] = body
            && let Some(text) = literal(first)
        {
            prefix[1] = text;
            body = rest;
        }
    } else if let [rest @ .., Op::DayPeriod] = body {
        suffix[1] = loc.text(period);
        body = rest;
        if let [rest @ .., last] = body
            && let Some(text) = literal(last)
        {
            suffix[0] = text;
            body = rest;
        }
    }
    let mut out = Figure::empty(digit_byte_with(digits, loc.figure_digits()));
    let mut codes = [0; BODY_MAX];
    let mut len = 0;
    for op in body {
        if let Some(text) = literal(op) {
            for c in text.chars() {
                let code = codes::of(c).filter(|_| in_alphabet(c))?;
                *codes.get_mut(len)? = code;
                len += 1;
            }
            continue;
        }
        let (value, fewest) = number(*op, at)?;
        let mut number = [0; 10];
        let n = digits_of(value, fewest, &mut number);
        codes.get_mut(len..len + n)?.copy_from_slice(&number[..n]);
        len += n;
    }
    out.set_body(&codes[..len], len);
    fill(out.prefix_mut(), prefix)?;
    fill(out.suffix_mut(), suffix)?;
    Some(out)
}

/// Writes the parts into an affix, if they fit.
fn fill((buf, len): (&mut [u8; AFFIX_MAX], &mut u8), parts: [&str; 2]) -> Option<()> {
    let mut at = 0;
    for part in parts {
        buf.get_mut(at..at + part.len())?
            .copy_from_slice(part.as_bytes());
        at += part.len();
    }
    *len = at as u8;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_in_each_cycle() {
        let at = |cycle| [0, 1, 11, 12, 13, 23].map(|h| hour_in(cycle, h));
        assert_eq!(at(Cycle::H12), [12, 1, 11, 12, 1, 11]);
        assert_eq!(at(Cycle::H23), [0, 1, 11, 12, 13, 23]);
        assert_eq!(at(Cycle::H11), [0, 1, 11, 0, 1, 11]);
        assert_eq!(at(Cycle::H24), [24, 1, 11, 12, 13, 23]);
    }

    #[test]
    fn digits_and_eras() {
        let mut out = [0; 10];
        let mut text = |v, n| {
            let len = digits_of(v, n, &mut out);
            String::from_utf8(out[..len].to_vec()).unwrap()
        };
        assert_eq!(text(0, 1), "0");
        assert_eq!(text(7, 2), "07");
        assert_eq!(text(2026, 1), "2026");
        assert_eq!(text(5, 4), "0005");
        assert_eq!(text(u32::MAX, 1), "4294967295");
        assert_eq!(year_of_era(2026), (2026, 1));
        assert_eq!(year_of_era(1), (1, 1));
        assert_eq!(year_of_era(0), (1, 0));
        assert_eq!(year_of_era(-43), (44, 0));
    }

    #[test]
    fn words_hold_whole_text_only() {
        let mut words = DateText::EMPTY;
        assert!(words.push(&"é".repeat(63)));
        assert!(!words.push("abc"));
        assert_eq!(words.len(), 126);
        assert!(words.push("a"));
        assert!(!words.push_char('é'));
        assert_eq!(words.len(), 127);
        assert_eq!(DateText::new(&"a".repeat(129)), None);
        assert_eq!(DateText::new("Today").unwrap().as_str(), "Today");
        assert_eq!(size_of::<DateText>(), 129);
    }
}
