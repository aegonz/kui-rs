//! Dates read back from text (design note §3.8): plain functions, with no
//! allocation, no float and no lock, callable from any thread.
//!
//! [`parse_date`] reads a typed, pasted or imported date: ISO 8601 first,
//! then the locale's own numeric order, then a month's name in either
//! grammatical form. [`detect_order`] picks the order of an imported
//! column's numbers.

use super::DateForm;
use super::civil::{CivilDate, CivilDateTime, MAX_YEAR};
use super::pattern::{Op, Width, month_list, weekday_list};
use crate::facts::Locale;
use crate::fold;
use crate::parse::{char_at, digit, is_bidi, offset};

/// The order of a numeric date's three numbers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DateOrder {
    /// Day, month, year (`9.12.2026`).
    DayMonthYear,
    /// Month, day, year (`12/9/2026`).
    MonthDayYear,
    /// Year, month, day (`2026/12/09`).
    YearMonthDay,
}

/// What [`parse_date`] reads.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DateParse {
    /// The order of a numeric date's numbers; `None` for the locale's.
    /// An import of a file written elsewhere gives it
    /// ([`detect_order`]).
    pub order: Option<DateOrder>,
    /// Today's date. A two-digit year is the year with those last digits
    /// in the hundred years that start 80 years before today's.
    pub today: CivilDate,
}

impl DateParse {
    /// The locale's order, with `today` for two-digit years.
    #[must_use]
    pub const fn new(today: CivilDate) -> Self {
        Self { order: None, today }
    }

    /// `order` for a numeric date's numbers, not the locale's.
    #[must_use]
    pub const fn order(mut self, order: DateOrder) -> Self {
        self.order = Some(order);
        self
    }
}

/// What [`parse_date`] read.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ParsedDate {
    /// The date, at the time of day written, else at midnight.
    pub at: CivilDateTime,
    /// Whether a time of day was written (ISO 8601 only).
    pub time: bool,
    /// The offset from UTC written, in seconds (`Z` is 0); `None` when
    /// none was (ISO 8601 only).
    pub offset_s: Option<i32>,
}

/// Why a text is no date. Positions are byte offsets into the input,
/// 65,535 for any past it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DateError {
    /// Nothing but spaces and marks.
    Empty,
    /// A character that belongs to no date here, at this byte.
    Character {
        /// The byte offset of the character, or of the word it starts.
        at: u16,
    },
    /// A part is missing: a day, a month or the year.
    Incomplete,
    /// The month has no such day, or the year no such month
    /// (`31.2.2026`).
    NoSuchDay,
    /// A time of day past its range (`24:00`, `14:60`), or an offset past
    /// 23:59.
    NoSuchTime,
    /// The year is past [`MAX_YEAR`].
    YearRange,
    /// The weekday written is not the date's.
    Weekday,
}

/// The most numbers and words [`parse_date`] reads a date from. Past
/// them the input is no date, and the parse stops there.
pub const DATE_TOKENS_MAX: usize = 12;

/// The longest word [`parse_date`] reads, in bytes: at least three times
/// the longest word of a month's, a weekday's or an era's name in the
/// fixture locales (a test holds it). A longer word is no date.
pub const DATE_WORD_MAX: usize = 128;

/// The most names and words one word of the input is cut into (Japanese
/// `日水曜日` is two). Past them the input is no date.
const PIECES_MAX: usize = 4;

/// Reads `input` as a date in `loc`'s ways.
///
/// In order:
/// - **ISO 8601**, extended or basic: `2026-12-09`, `20261209`, with a
///   time of day after `T` or a space (`14:30`, `14:30:05.250`, `1430`)
///   and an offset (`Z`, `+01:00`, `-0500`, `+01`);
/// - **the locale's numeric order** (`opts.order` when given): three
///   numbers in any of the separators (`9.12.2026`, `12/9/26`,
///   `2026年12月9日`), the locale's digits, ASCII or fullwidth;
/// - **a month's name**, format or standalone, wide or short, compared as
///   search compares text (case and accents aside), a trailing dot left
///   off: `9. Dez. 2026`, `Dec 9, 2026`, `9 декабря 2026`. The words the
///   locale's date patterns write (`de`, `г.`) are allowed, and so is a
///   weekday's name, which must be the date's.
///
/// A two-digit year is placed by `opts.today`, and a year written with
/// its era stands as written. Every date is Gregorian. Spaces and bidi
/// marks around the date are skipped; a colon separates nothing, so a
/// time of day (`08:15:30`) is no date, and a sign before any number
/// (`-0044-03-15`, `15.03.-0044`) is refused, not dropped.
///
/// A word that is both the patterns' and a short weekday's (Japanese `月`
/// and `日`, Korean `월` and `일`) is the patterns' right after a number
/// (`12月`) and the weekday anywhere else (`(月)`, Monday, checked). A
/// word that is both a month's and a weekday's name (Spanish `mar`) is
/// the month, unless another month's name comes too, or three numbers do
/// (`mar 8/12/2026`): then it is the weekday, checked.
///
/// **Cost.** A parse reads the input once, left to right, and stops at
/// the first character that cannot belong to a date: it reads no further
/// than [`DATE_TOKENS_MAX`] numbers and words, a word longer than
/// [`DATE_WORD_MAX`] bytes is no date, and a word is cut into at most four
/// names (`日水曜日`). Each word or piece is compared with the locale's
/// names and the words of its date patterns, a fixed set, each comparison
/// bounded by the word's length. So the work is linear in the input's
/// length, with a cost per byte that depends only on the locale.
///
/// # Errors
///
/// The first thing that makes `input` no date ([`DateError`]).
pub fn parse_date(input: &str, loc: &Locale, opts: DateParse) -> Result<ParsedDate, DateError> {
    let zero = loc.digits().zero();
    if let Some(iso) = iso(input, zero) {
        return iso;
    }
    let mut tokens = [Token::Number {
        value: 0,
        digits: 0,
        at: 0,
    }; DATE_TOKENS_MAX];
    let count = tokenize(input, zero, &mut tokens)?;
    if count == 0 {
        return Err(DateError::Empty);
    }
    read(input, &tokens[..count], loc, opts)
}

/// The order of an imported column's numeric dates, from its first rows:
/// `None` when no row decides it, or two rows decide it differently.
///
/// A row decides by its first three numbers, whatever lies between them
/// (`13.2.2026`, `2026年2月13日`, `Fri 13/2/2026`): when the first has three
/// digits or more (year first), or one of the first two is over 12 and
/// the other is not (that one is the day). A row with a month's name has
/// too few numbers to decide, and a colon right after one of them
/// (`13:45:10`) makes it a time, which decides nothing. The digits read are ASCII, fullwidth
/// and Arabic-Indic (both kinds). A two-digit year written first
/// (`26/12/31`) cannot be told from a day and reads as day first. The
/// work is linear in the samples' total length.
#[must_use]
pub fn detect_order(samples: &[&str]) -> Option<DateOrder> {
    let mut found = None;
    for sample in samples {
        let Some(order) = sample_order(sample) else {
            continue;
        };
        match found {
            None => found = Some(order),
            Some(seen) if seen != order => return None,
            Some(_) => {}
        }
    }
    found
}

/// A number or a word of the input.
#[derive(Clone, Copy, Debug)]
enum Token {
    /// A run of digits: its value (saturated), how many digits (saturated)
    /// and where it starts.
    Number { value: u32, digits: u8, at: u16 },
    /// A run of other characters, `input[start..end]`; `glued` when a
    /// number ends where it starts (`12月`).
    Word {
        start: usize,
        end: usize,
        glued: bool,
    },
}

impl Token {
    fn at(self) -> u16 {
        match self {
            Self::Number { at, .. } => at,
            Self::Word { start, .. } => offset(start),
        }
    }
}

/// Whether `c` separates a date's parts: spaces, bidi marks, a dash, and
/// a dot, a comma, a slash, an apostrophe (`’26`) or a parenthesis,
/// ASCII, fullwidth or another script's. Not a colon: a time of day is
/// no date.
fn is_separator(c: char) -> bool {
    const OTHERS: [char; 10] = [
        '\u{2019}', '\u{b7}', '\u{60c}', '\u{3001}', '\u{3002}', '\u{ff08}', '\u{ff09}',
        '\u{ff0c}', '\u{ff0e}', '\u{ff0f}',
    ];
    c.is_whitespace()
        || is_bidi(c)
        || is_dash(c)
        || matches!(c, '.' | ',' | '/' | '\'' | '(' | ')')
        || (!c.is_ascii() && OTHERS.contains(&c))
}

/// Whether `c` is a dash: the ASCII one, a hyphen or dash from U+2010 to
/// U+2015, the minus sign or the fullwidth one. Between two parts it
/// separates; right before a number, after a separator or the start, it
/// is a sign.
const fn is_dash(c: char) -> bool {
    matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{ff0d}')
}

/// Splits `input` into numbers and words, the separators between them
/// skipped; how many. More than [`DATE_TOKENS_MAX`] is no date.
fn tokenize(
    input: &str,
    zero: char,
    out: &mut [Token; DATE_TOKENS_MAX],
) -> Result<usize, DateError> {
    let mut count = 0;
    let mut at = 0;
    let mut number_end = None;
    while let Some((c, len)) = char_at(input, at) {
        if is_separator(c) {
            at += len;
            continue;
        }
        let start = at;
        let token = if let Some(first) = digit(c, zero) {
            // A dash right before a number and after a separator or the
            // start is a sign (`-0044-03-15`, `15.03.-0044`): refused, never
            // read unsigned. Between two parts it separates (`9-12-2026`).
            if let Some((sign, dash)) = input[..start].char_indices().next_back()
                && is_dash(dash)
                && input[..sign].chars().next_back().is_none_or(is_separator)
            {
                return Err(DateError::Character { at: offset(sign) });
            }
            let (mut value, mut digits) = (u32::from(first), 1_u8);
            at += len;
            while let Some((c, len)) = char_at(input, at) {
                let Some(d) = digit(c, zero) else {
                    break;
                };
                value = value.saturating_mul(10).saturating_add(u32::from(d));
                digits = digits.saturating_add(1);
                at += len;
            }
            number_end = Some(at);
            Token::Number {
                value,
                digits,
                at: offset(start),
            }
        } else {
            at += len;
            while let Some((c, len)) = char_at(input, at) {
                if is_separator(c) || digit(c, zero).is_some() {
                    break;
                }
                at += len;
                if at - start > DATE_WORD_MAX {
                    return Err(DateError::Character { at: offset(start) });
                }
            }
            Token::Word {
                start,
                end: at,
                glued: number_end == Some(start),
            }
        };
        let Some(slot) = out.get_mut(count) else {
            return Err(DateError::Character { at: token.at() });
        };
        *slot = token;
        count += 1;
    }
    Ok(count)
}

/// The words of `text`, as [`tokenize`] splits them.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_separator).filter(|word| !word.is_empty())
}

/// Whether `a` and `b` fold alike ([`fold::eq`]), first rejecting two
/// texts that start with different ASCII letters: the fold maps an ASCII
/// letter to its lower case and nothing else, so they cannot.
fn same_word(a: &str, b: &str) -> bool {
    if let (Some(x), Some(y)) = (a.as_bytes().first(), b.as_bytes().first())
        && x.is_ascii_alphabetic()
        && y.is_ascii_alphabetic()
        && !x.eq_ignore_ascii_case(y)
    {
        return false;
    }
    fold::eq(a, b)
}

/// How many of `tokens`, from the first, are `name`'s words in order
/// (compared folded); 0 when they are not, or `name` has none.
fn matches_name(tokens: &[Token], input: &str, name: &str) -> usize {
    let mut used = 0;
    for word in words(name) {
        match tokens.get(used) {
            Some(&Token::Word { start, end, .. }) if same_word(&input[start..end], word) => {
                used += 1;
            }
            _ => return 0,
        }
    }
    used
}

/// What a run of words is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A month's name: its number from 1.
    Month(u8),
    /// A weekday's name: its index from Sunday.
    Weekday(u8),
    /// An era's name: before Christ or not.
    Era { before: bool },
    /// A word of the locale's date patterns (`de`, `г.`).
    Literal,
}

/// The forms whose patterns a written date may follow.
const DATE_FORMS: [DateForm; 4] = [
    DateForm::Numeric,
    DateForm::Medium,
    DateForm::Long,
    DateForm::Full,
];

/// Calls `f` with each name and word a date in `loc` may hold, and what
/// it is: each word of the date forms' literals, then the months' names
/// (format and standalone, wide and short), the weekdays' and the eras'.
/// The literals come first, so they win a tie: Japanese `月` and `日` are
/// the patterns' words for month and day before they are short weekdays,
/// and so is Korean `월`, the word of a month's name (`12월`).
fn for_each_name(loc: &Locale, mut f: impl FnMut(Kind, &str)) {
    let dates = loc.dates();
    let arena = loc.arena();
    let zero = loc.digits().zero();
    for form in DATE_FORMS {
        for op in dates.ops(form) {
            if let Op::Literal(at, len) = *op {
                let at = usize::from(at);
                for word in words(arena.get(at..at + usize::from(len)).unwrap_or_default()) {
                    f(Kind::Literal, word);
                }
            }
        }
    }
    for (width, standalone) in [
        (Width::Wide, false),
        (Width::Short, false),
        (Width::Wide, true),
        (Width::Short, true),
    ] {
        for (month, &name) in dates.months[month_list(width, standalone)]
            .iter()
            .enumerate()
        {
            let name = loc.text(name);
            // A name written as the month's number and a word (Korean
            // `12월`) reads as the number, and its word as the patterns'.
            let word = name.trim_start_matches(|c| digit(c, zero).is_some());
            if word.len() < name.len() {
                for word in words(word) {
                    f(Kind::Literal, word);
                }
            } else {
                f(Kind::Month(month as u8 + 1), name);
            }
        }
        for (day, &name) in dates.weekdays[weekday_list(width, standalone)]
            .iter()
            .enumerate()
        {
            f(Kind::Weekday(day as u8), loc.text(name));
        }
    }
    for list in &dates.eras {
        for (after, &name) in list.iter().enumerate() {
            f(Kind::Era { before: after == 0 }, loc.text(name));
        }
    }
}

/// A name or word the input matched: what it is, how much it takes (words
/// of the input, or bytes inside one), and the weekday a month's name may
/// be instead (Spanish `mar`, March or Tuesday).
#[derive(Clone, Copy, Debug)]
struct Name {
    kind: Kind,
    used: usize,
    weekday: Option<u8>,
}

/// Keeps in `best` the better of it and `kind` taking `used`: the longer.
/// On a tie the first in [`for_each_name`]'s order stays (the patterns'
/// words first), except that a word not glued to a number before it is a
/// weekday before it is the patterns' word (Japanese `(月)`, Monday); a
/// weekday tied with a month's name is kept aside.
fn consider(best: &mut Option<Name>, kind: Kind, used: usize, glued: bool) {
    match best {
        _ if used == 0 => {}
        Some(found) if used < found.used => {}
        Some(found) if used == found.used => {
            if !glued && found.kind == Kind::Literal && matches!(kind, Kind::Weekday(_)) {
                found.kind = kind;
            } else if let (Kind::Month(_), Kind::Weekday(day)) = (found.kind, kind) {
                found.weekday.get_or_insert(day);
            }
        }
        _ => {
            *best = Some(Name {
                kind,
                used,
                weekday: None,
            });
        }
    }
}

/// What the words from `tokens[0]` are: the longest name that matches
/// whole words ([`consider`]); `None` when none does.
fn classify(tokens: &[Token], input: &str, loc: &Locale) -> Option<Name> {
    let glued = matches!(tokens.first(), Some(Token::Word { glued: true, .. }));
    let mut best = None;
    for_each_name(loc, |kind, name| {
        consider(&mut best, kind, matches_name(tokens, input, name), glued);
    });
    best
}

/// The longest one-word name or literal word that `input[at..end]` starts
/// with, by its length in bytes ([`consider`]): for a word that runs
/// several together (Japanese `日水曜日`, the day's `日` and Wednesday). A
/// piece is compared at the name's own length, so one that folds alike
/// at another length is not found here (whole words are, by [`classify`]).
fn prefix(input: &str, at: usize, end: usize, glued: bool, loc: &Locale) -> Option<Name> {
    let mut best = None;
    for_each_name(loc, |kind, name| {
        let mut name_words = words(name);
        let (Some(word), None) = (name_words.next(), name_words.next()) else {
            return;
        };
        let len = word.len();
        if at + len <= end
            && input
                .get(at..at + len)
                .is_some_and(|piece| same_word(piece, word))
        {
            consider(&mut best, kind, len, glued);
        }
    });
    best
}

/// The parts read from the tokens.
#[derive(Default)]
struct Parts {
    /// The numbers, in order (at most three).
    numbers: [(u32, u8, u16); 3],
    count: usize,
    month: Option<u8>,
    /// The weekday the month's name may be instead (Spanish `mar`).
    month_weekday: Option<u8>,
    weekday: Option<u8>,
    /// The era written: before Christ or not.
    era: Option<bool>,
}

impl Parts {
    /// Takes `name`, read at `at`: a second month, weekday or era is no
    /// date, but of two months' names one may be a weekday's (Spanish
    /// `mar, 8 dic 2026`): the second if it can be, else the first.
    fn take(&mut self, name: Name, at: u16) -> Result<(), DateError> {
        let repeated = match name.kind {
            Kind::Month(month) => match (self.month, self.weekday) {
                (None, _) => {
                    self.month = Some(month);
                    self.month_weekday = name.weekday;
                    false
                }
                (Some(_), None) if name.weekday.is_some() => {
                    self.weekday = name.weekday;
                    false
                }
                (Some(_), None) if self.month_weekday.is_some() => {
                    self.weekday = self.month_weekday.take();
                    self.month = Some(month);
                    false
                }
                (Some(_), _) => true,
            },
            Kind::Weekday(day) => self.weekday.replace(day).is_some(),
            Kind::Era { before } => self.era.replace(before).is_some(),
            Kind::Literal => false,
        };
        if repeated {
            return Err(DateError::Character { at });
        }
        Ok(())
    }
}

/// Reads the numbers and words of a non-ISO date.
fn read(
    input: &str,
    tokens: &[Token],
    loc: &Locale,
    opts: DateParse,
) -> Result<ParsedDate, DateError> {
    let mut parts = Parts::default();
    let mut i = 0;
    while let Some(&token) = tokens.get(i) {
        match token {
            Token::Number { value, digits, at } => {
                let Some(slot) = parts.numbers.get_mut(parts.count) else {
                    return Err(DateError::Character { at });
                };
                *slot = (value, digits, at);
                parts.count += 1;
                i += 1;
            }
            Token::Word { start, end, glued } => {
                if let Some(name) = classify(&tokens[i..], input, loc) {
                    parts.take(name, token.at())?;
                    i += name.used;
                    continue;
                }
                let (mut at, mut glued) = (start, glued);
                for _ in 0..PIECES_MAX {
                    if at == end {
                        break;
                    }
                    let Some(name) = prefix(input, at, end, glued, loc) else {
                        return Err(DateError::Character { at: offset(at) });
                    };
                    parts.take(name, offset(at))?;
                    at += name.used;
                    glued = false;
                }
                if at < end {
                    return Err(DateError::Character { at: offset(at) });
                }
                i += 1;
            }
        }
    }
    // Three numbers and a month's name that may be a weekday's (Spanish
    // `mar 8/12/2026`): the name is the weekday.
    if parts.count == 3
        && parts.weekday.is_none()
        && let Some(day) = parts.month_weekday.take()
    {
        parts.weekday = Some(day);
        parts.month = None;
    }
    let (year, month, day) = match parts.month {
        Some(month) => {
            let [a, b, c] = parts.numbers;
            match parts.count {
                0 | 1 => return Err(DateError::Incomplete),
                2 => {}
                _ => return Err(DateError::Character { at: c.2 }),
            }
            // The year is the longer number, else where the locale's
            // named forms put it.
            let year_first = match (a.1 > 2, b.1 > 2) {
                (true, false) => true,
                (false, true) => false,
                _ => year_before_day(loc, DateForm::Medium),
            };
            let (year, day) = if year_first { (a, b) } else { (b, a) };
            (year, u32::from(month), day)
        }
        None => {
            if parts.count < 3 {
                return Err(DateError::Incomplete);
            }
            let [a, b, c] = parts.numbers;
            // A first number of three digits or more is a year, whatever
            // the order: `2026-1-5` under German facts.
            let order = if a.1 > 2 {
                DateOrder::YearMonthDay
            } else {
                opts.order.unwrap_or_else(|| locale_order(loc))
            };
            match order {
                DateOrder::DayMonthYear => (c, b.0, a),
                DateOrder::MonthDayYear => (c, a.0, b),
                DateOrder::YearMonthDay => (a, b.0, c),
            }
        }
    };
    // A year with its era is as written (`44 v. Chr.`), from 1; before
    // Christ, year 1 is year 0.
    let year = match parts.era {
        None => full_year(year.0, year.1, opts.today)?,
        Some(before) => match full_year(year.0, u8::MAX, opts.today)? {
            0 => return Err(DateError::YearRange),
            written if before => 1 - written,
            written => written,
        },
    };
    let date = civil(year, month, day.0)?;
    if parts
        .weekday
        .is_some_and(|weekday| weekday != date.weekday() as u8)
    {
        return Err(DateError::Weekday);
    }
    Ok(ParsedDate {
        at: midnight(date),
        time: false,
        offset_s: None,
    })
}

/// The year of a number written with `digits` digits: two or fewer
/// placed by `today`, else as written (`u8::MAX` digits: as written).
fn full_year(value: u32, digits: u8, today: CivilDate) -> Result<i32, DateError> {
    if digits <= 2 {
        let base = today.year() - 80;
        return Ok(base + (value as i32 - base).rem_euclid(100));
    }
    match i32::try_from(value) {
        Ok(year) if year <= MAX_YEAR => Ok(year),
        _ => Err(DateError::YearRange),
    }
}

/// The date, or why it is none.
fn civil(year: i32, month: u32, day: u32) -> Result<CivilDate, DateError> {
    if year.unsigned_abs() > MAX_YEAR.unsigned_abs() {
        return Err(DateError::YearRange);
    }
    let (Ok(month), Ok(day)) = (u8::try_from(month), u8::try_from(day)) else {
        return Err(DateError::NoSuchDay);
    };
    CivilDate::new(year, month, day).ok_or(DateError::NoSuchDay)
}

fn midnight(date: CivilDate) -> CivilDateTime {
    CivilDateTime::new(date, 0, 0, 0, 0).unwrap_or_else(|| unreachable!("midnight is a time"))
}

/// The first index of each field in `form`'s ops: the year, the month
/// (number or name) and the day.
fn positions(loc: &Locale, form: DateForm) -> [Option<usize>; 3] {
    let ops = loc.dates().ops(form);
    let find = |want: fn(&Op) -> bool| ops.iter().position(want);
    [
        find(|op| matches!(op, Op::Year(_))),
        find(|op| matches!(op, Op::Month(_) | Op::MonthName(..))),
        find(|op| matches!(op, Op::Day(_))),
    ]
}

/// The order of the locale's numeric date: y-M-d when it is ISO 8601 (no
/// pattern of its own) or an order not among the three.
fn locale_order(loc: &Locale) -> DateOrder {
    match positions(loc, DateForm::Numeric) {
        [Some(y), Some(m), Some(d)] if d < m && m < y => DateOrder::DayMonthYear,
        [Some(y), Some(m), Some(d)] if m < d && d < y => DateOrder::MonthDayYear,
        _ => DateOrder::YearMonthDay,
    }
}

/// Whether `form` writes the year before the day.
fn year_before_day(loc: &Locale, form: DateForm) -> bool {
    matches!(positions(loc, form), [Some(y), _, Some(d)] if y < d)
}

/// The order an import row's numbers decide, if any.
fn sample_order(sample: &str) -> Option<DateOrder> {
    let mut numbers = [(0_u32, 0_u8); 3];
    let mut count = 0;
    let mut at = 0;
    while count < 3
        && let Some((c, len)) = char_at(sample, at)
    {
        let Some(first) = any_digit(c) else {
            // A colon right after a number makes a time (`08:15:30`); one
            // after a label does not (`Date: 13/2/2026`).
            if matches!(c, ':' | '\u{ff1a}')
                && sample[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|p| any_digit(p).is_some())
            {
                return None;
            }
            at += len;
            continue;
        };
        let (mut value, mut digits) = (u32::from(first), 1_u8);
        at += len;
        while let Some((c, len)) = char_at(sample, at) {
            let Some(d) = any_digit(c) else {
                break;
            };
            value = value.saturating_mul(10).saturating_add(u32::from(d));
            digits = digits.saturating_add(1);
            at += len;
        }
        numbers[count] = (value, digits);
        count += 1;
    }
    if count < 3 {
        return None;
    }
    let [(a, a_digits), (b, _), _] = numbers;
    if a_digits > 2 {
        Some(DateOrder::YearMonthDay)
    } else if (13..=31).contains(&a) && (1..=12).contains(&b) {
        Some(DateOrder::DayMonthYear)
    } else if (13..=31).contains(&b) && (1..=12).contains(&a) {
        Some(DateOrder::MonthDayYear)
    } else {
        None
    }
}

/// A digit in ASCII, fullwidth, Arabic-Indic or extended Arabic-Indic.
const fn any_digit(c: char) -> Option<u8> {
    match digit(c, '\u{660}') {
        Some(d) => Some(d),
        None => digit(c, '\u{6f0}'),
    }
}

/// A cursor over the input for ISO 8601.
struct Cursor<'a> {
    input: &'a str,
    at: usize,
    zero: char,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        char_at(self.input, self.at).map(|(c, _)| c)
    }

    fn bump(&mut self) {
        if let Some((_, len)) = char_at(self.input, self.at) {
            self.at += len;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        if found {
            self.bump();
        }
        found
    }

    /// A run of digits from here: its value, saturated, and how many,
    /// counting every digit but keeping the value of the first `keep`.
    fn digits(&mut self, keep: u8) -> (u32, u8) {
        let (mut value, mut count) = (0_u32, 0_u8);
        while let Some(d) = self.peek().and_then(|c| digit(c, self.zero)) {
            if count < keep {
                value = value.saturating_mul(10).saturating_add(u32::from(d));
            }
            count = count.saturating_add(1);
            self.bump();
        }
        (value, count)
    }

    fn character(&self) -> DateError {
        DateError::Character {
            at: offset(self.at),
        }
    }

    /// Whether only spaces and bidi marks are left.
    fn at_end(&self) -> bool {
        self.input
            .get(self.at..)
            .is_some_and(|rest| rest.chars().all(|c| c.is_whitespace() || is_bidi(c)))
    }
}

/// `input` read as ISO 8601: `None` when it does not start as an ISO
/// date (four digits and a dash, or eight digits) followed by its end or a
/// time, and the locale's ways read it.
fn iso(input: &str, zero: char) -> Option<Result<ParsedDate, DateError>> {
    let mut cur = Cursor { input, at: 0, zero };
    while cur.peek().is_some_and(|c| c.is_whitespace() || is_bidi(c)) {
        cur.bump();
    }
    let (run, digits) = cur.digits(8);
    let (year, month, day, basic) = match digits {
        4 if cur.eat('-') => {
            let (month, two) = cur.digits(2);
            if two != 2 || !cur.eat('-') {
                return None;
            }
            let (day, two) = cur.digits(2);
            if two != 2 {
                return None;
            }
            (run, month, day, false)
        }
        8 => (run / 10_000, run / 100 % 100, run % 100, true),
        _ => return None,
    };
    // A time follows `T`, or a space and a digit; anything else after the
    // date (`2026-12-09, Mittwoch`) is for the locale's ways.
    let time_next = match cur.peek() {
        Some('T' | 't') => true,
        Some(' ') => char_at(input, cur.at + 1).is_some_and(|(c, _)| digit(c, zero).is_some()),
        _ => false,
    };
    if !(time_next || cur.at_end()) {
        return None;
    }
    let date = match civil(year as i32, month, day) {
        Ok(date) => date,
        Err(error) => return Some(Err(error)),
    };
    Some(iso_time(&mut cur, date, basic))
}

/// The time of day and offset after an ISO date, if written.
fn iso_time(cur: &mut Cursor<'_>, date: CivilDate, basic: bool) -> Result<ParsedDate, DateError> {
    if cur.at_end() {
        return Ok(ParsedDate {
            at: midnight(date),
            time: false,
            offset_s: None,
        });
    }
    cur.bump(); // `T` or the space.
    let (hour, minute, second) = {
        let (run, digits) = cur.digits(6);
        match digits {
            2 if !basic && cur.eat(':') => {
                let (minute, two) = cur.digits(2);
                if two != 2 {
                    return Err(cur.character());
                }
                let second = if cur.eat(':') {
                    let (second, two) = cur.digits(2);
                    if two != 2 {
                        return Err(cur.character());
                    }
                    Some(second)
                } else {
                    None
                };
                (run, minute, second)
            }
            4 if basic => (run / 100, run % 100, None),
            6 if basic => (run / 10_000, run / 100 % 100, Some(run % 100)),
            _ => return Err(cur.character()),
        }
    };
    let nanos = if matches!(cur.peek(), Some('.' | ',')) {
        // A fraction only of a second: ISO's `14:30.5`, half a minute, is
        // not read.
        if second.is_none() {
            return Err(cur.character());
        }
        cur.bump();
        let (value, count) = cur.digits(9);
        if count == 0 {
            return Err(cur.character());
        }
        value * 10_u32.pow(u32::from(9 - count.min(9)))
    } else {
        0
    };
    let offset_s = iso_offset(cur, basic)?;
    if !cur.at_end() {
        return Err(cur.character());
    }
    let (Ok(hour), Ok(minute), Ok(second)) = (
        u8::try_from(hour),
        u8::try_from(minute),
        u8::try_from(second.unwrap_or(0)),
    ) else {
        return Err(DateError::NoSuchTime);
    };
    let at = CivilDateTime::new(date, hour, minute, second, nanos).ok_or(DateError::NoSuchTime)?;
    Ok(ParsedDate {
        at,
        time: true,
        offset_s,
    })
}

/// An ISO offset: `Z`, or a sign and hours, with minutes after a colon
/// (extended) or not (basic).
fn iso_offset(cur: &mut Cursor<'_>, basic: bool) -> Result<Option<i32>, DateError> {
    let sign = match cur.peek() {
        Some('Z' | 'z') => {
            cur.bump();
            return Ok(Some(0));
        }
        Some('+') => 1,
        Some('-' | '\u{2212}') => -1,
        _ => return Ok(None),
    };
    cur.bump();
    let (run, digits) = cur.digits(4);
    let (hours, minutes) = match digits {
        2 if !basic && cur.eat(':') => {
            let (minutes, two) = cur.digits(2);
            if two != 2 {
                return Err(cur.character());
            }
            (run, minutes)
        }
        2 => (run, 0),
        4 => (run / 100, run % 100),
        _ => return Err(cur.character()),
    };
    if hours > 23 || minutes > 59 {
        return Err(DateError::NoSuchTime);
    }
    Ok(Some(sign * (hours as i32 * 3_600 + minutes as i32 * 60)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u8, day: u8) -> CivilDate {
        CivilDate::new(year, month, day).unwrap()
    }

    #[test]
    fn the_window_takes_eighty_years_back_and_nineteen_on() {
        let today = day(2026, 12, 17);
        assert_eq!(full_year(46, 2, today), Ok(1946));
        assert_eq!(full_year(45, 2, today), Ok(2045));
        assert_eq!(full_year(26, 2, today), Ok(2026));
        assert_eq!(full_year(0, 2, today), Ok(2000));
        assert_eq!(full_year(99, 2, today), Ok(1999));
        assert_eq!(full_year(26, 4, today), Ok(26));
        assert_eq!(full_year(1_000_000, 7, today), Err(DateError::YearRange));
    }

    #[test]
    fn a_column_decides_its_order() {
        assert_eq!(
            detect_order(&["1/2/2026", "13/2/2026"]),
            Some(DateOrder::DayMonthYear)
        );
        assert_eq!(
            detect_order(&["1/2/2026", "2/13/2026"]),
            Some(DateOrder::MonthDayYear)
        );
        assert_eq!(detect_order(&["2026-02-13"]), Some(DateOrder::YearMonthDay));
        assert_eq!(detect_order(&["13/2/2026", "2/13/2026"]), None);
        assert_eq!(detect_order(&["1/2/2026", "3/4/2026"]), None);
        assert_eq!(detect_order(&["9 Dec 2026"]), None);
        assert_eq!(
            detect_order(&["2026年2月13日"]),
            Some(DateOrder::YearMonthDay)
        );
        assert_eq!(
            detect_order(&["Fri 13/2/2026"]),
            Some(DateOrder::DayMonthYear)
        );
        assert_eq!(detect_order(&[]), None);
    }
}
