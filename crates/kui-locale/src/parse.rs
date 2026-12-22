//! Numbers read back from text (design note §3.8): plain functions, with no
//! allocation, no float and no lock, callable from any thread.
//!
//! [`parse_number`] reads a typed or pasted number into a [`Fixed`] at the
//! scale it was written with; [`check_partial`] answers mid-entry whether a
//! field's text is a number, may become one, or cannot; [`is_number_key`]
//! filters a field's keys; [`detect_marks`] picks an imported column's
//! marks. Positions are byte offsets into the input (65,535 for any past
//! it).
//!
//! One pass reads the text around the number (signs, parentheses, a
//! currency, a percent sign, spaces) and finds the body, the run of digits
//! and marks; a second gives each mark its role and reads the digits.
//! Bidi marks (U+200E, U+200F, U+061C) are skipped everywhere. A digit is
//! ASCII, fullwidth or the locale's own. A currency is matched as search
//! matches text ([`crate::fold`]): `ZŁ` is `zł`, `Kč` is `KC`, a fullwidth
//! `ＥＵＲ` is `EUR`.

use crate::facts::Locale;
use crate::{Currency, Fixed, MAX_SCALE, NumberStyle, codes, fold};

/// How strict a parse is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Parse {
    /// A field being typed: only the locale's marks, in their roles,
    /// grouping only where the locale groups. Under the Arabic marks
    /// (U+066B, U+066C), `.` and `,` in the same roles too, never both
    /// kinds in one number.
    #[default]
    Typed,
    /// Pasted or imported text. Besides the locale's rules: when two
    /// different marks appear, the last is the decimal mark; a mark that
    /// appears twice groups; groups of three are taken whatever the
    /// locale's sizes.
    ///
    /// One mark once, `.` or `,`, is the decimal mark where no grouping
    /// writes it: after a leading zero or more than three digits, or before
    /// any number of digits but three (`0.125`, `1234.567`, `12.50`), as
    /// [`detect_marks`] reads it.
    ///
    /// Between one to three digits and exactly three, the text alone can
    /// mean two amounts: `1.234` is 1234 in Germany and 1.234 in the United
    /// States. The locale's own role decides. Where that is no answer the
    /// text is [`ParseError::Grouping`], never a guess:
    /// - the locale has no role for the mark (`1,234` in Switzerland, and
    ///   either mark where the locale's own are the Arabic ones), or opposite
    ///   ones in its numbers and its money;
    /// - it is the decimal mark, and the value has fewer than three decimals
    ///   ([`NumberParse::decimals`]): `1,234 €` in Germany.
    ///
    /// A plain number pasted from another region can still read a thousand
    /// times off, in those two shapes and no other. An import gives the
    /// file's own marks ([`NumberParse::marks`], from [`detect_marks`] over
    /// the column).
    Pasted,
}

/// A decimal mark and a grouping mark, given for an import of a file
/// written elsewhere (a bank's CSV with `1234.56` under German facts).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Marks {
    /// The decimal mark.
    pub decimal: char,
    /// The grouping mark; `None` when the text groups nothing.
    pub grouping: Option<char>,
}

/// What [`parse_number`] reads.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct NumberParse {
    /// How strict it is.
    pub how: Parse,
    /// An amount of money: the locale's money marks are tried first (they
    /// differ in de_AT and fr_CH), and a currency may be written.
    pub money: bool,
    /// The currency asked for; `None` for the locale's. A written
    /// currency that names another is [`ParseError::WrongCurrency`].
    pub currency: Option<Currency>,
    /// The marks, fixed; `None` for the locale's.
    pub marks: Option<Marks>,
    /// How many decimals the value asked for has: a field's own. `None` for
    /// the currency's, of an amount of money ([`Locale::currency_digits`]),
    /// and for any number of them otherwise. It rounds and refuses nothing
    /// but the pasted mark that would need three ([`Parse::Pasted`]).
    pub decimals: Option<u8>,
}

impl NumberParse {
    /// A typed number.
    #[must_use]
    pub const fn typed() -> Self {
        Self {
            how: Parse::Typed,
            money: false,
            currency: None,
            marks: None,
            decimals: None,
        }
    }

    /// A pasted or imported number.
    #[must_use]
    pub const fn pasted() -> Self {
        Self {
            how: Parse::Pasted,
            ..Self::typed()
        }
    }

    /// For a value of `decimals` decimals ([`Self::decimals`]).
    #[must_use]
    pub const fn decimals(mut self, decimals: u8) -> Self {
        self.decimals = Some(decimals);
        self
    }

    /// An amount in `currency`.
    #[must_use]
    pub const fn money(mut self, currency: Currency) -> Self {
        self.money = true;
        self.currency = Some(currency);
        self
    }

    /// With `marks` in place of the locale's.
    #[must_use]
    pub const fn marks(mut self, marks: Marks) -> Self {
        self.marks = Some(marks);
        self
    }
}

/// A number read back.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Parsed {
    /// The value at the scale it was written with (`1,50` is `raw: 150,
    /// scale: 2`); with [`Self::percent`], the ratio (`12,5 %` is `raw:
    /// 125, scale: 3`).
    pub value: Fixed,
    /// The currency, when one was written.
    pub currency: Option<Currency>,
    /// Whether a percent sign was written.
    pub percent: bool,
}

/// Why a text is not a number. Positions are byte offsets into the input,
/// 65,535 for any past it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ParseError {
    /// No digit.
    Empty,
    /// A character that has no place there.
    Character {
        /// Where it is.
        at: u16,
    },
    /// A grouping mark where the locale groups no digits, a group of the
    /// wrong size, groups that start with a zero (`0.125` where `.` groups
    /// is no 125), or a pasted mark that could group or be the decimal mark
    /// where the locale uses it as neither.
    Grouping {
        /// The mark, or the end of the group that is the wrong size.
        at: u16,
    },
    /// A second decimal mark.
    TwoDecimals {
        /// The second one.
        at: u16,
    },
    /// Past `i64`'s digits.
    Overflow,
    /// More decimals than [`MAX_SCALE`].
    TooManyDecimals,
    /// A currency other than the one asked for.
    WrongCurrency {
        /// Where it is written.
        at: u16,
    },
}

/// What a field's text is, mid-entry.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Partial {
    /// A number now.
    Valid(Parsed),
    /// Not yet a number, but more typing can make it one (`-`, `1.`,
    /// `1.234,`, `(`, `€ `).
    Incomplete,
    /// No more typing makes it a number.
    Invalid {
        /// Where it went wrong.
        at: u16,
    },
}

/// What a field holds, for [`is_number_key`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FieldKind {
    /// A plain number.
    Number,
    /// An amount of money: the currency and spaces are keys too.
    Money,
    /// A percentage: the percent sign is a key too.
    Percent,
}

/// `input` read as a number, in `locale`'s marks and digits.
///
/// # Errors
///
/// [`ParseError`] names what is wrong and where.
pub fn parse_number(input: &str, locale: &Locale, opts: NumberParse) -> Result<Parsed, ParseError> {
    run(input, locale, opts, true).map_err(|fail| fail.error)
}

/// Whether `input` is a number, may become one with more typing, or cannot.
///
/// Every prefix of a valid input is `Valid` or `Incomplete`, so a field
/// shows its error only for a real error.
#[must_use]
pub fn check_partial(input: &str, locale: &Locale, opts: NumberParse) -> Partial {
    // Only where it fails is read: another currency written is no more
    // than a character there.
    match run(input, locale, opts, false) {
        Ok(parsed) => Partial::Valid(parsed),
        Err(fail) if fail.incomplete => Partial::Incomplete,
        Err(fail) => Partial::Invalid {
            at: offset(fail.at),
        },
    }
}

/// Whether a key that types `text` belongs in a field of `kind`.
///
/// Digits (ASCII, fullwidth and the locale's), the locale's marks (and `.`
/// and `,` under the Arabic marks, as [`Parse::Typed`] takes them), the
/// signs and parentheses (a minus) belong in every field; for money also
/// spaces and what folds into the currency's symbol or code (`Ł` for `zł`,
/// `ｅ` for `EUR`, a combining caron for `Kč`), for a percentage the percent
/// sign and spaces.
#[must_use]
pub fn is_number_key(text: &str, locale: &Locale, kind: FieldKind) -> bool {
    let signs = Signs::of(locale);
    let zero = locale.digits().zero();
    let kinds = [locale_kinds(locale, false), locale_kinds(locale, true)];
    // The Latin marks in the Arabic marks' roles, as a typed number takes
    // them.
    let latin = kinds.map(latin_for_arabic);
    let currency = locale.currency();
    let symbol = locale
        .entry(currency)
        .map_or("", |entry| locale.text(entry.symbol));
    let letters = currency.letters();
    let code = if currency == Currency::NONE {
        ""
    } else {
        std::str::from_utf8(&letters).unwrap_or_default()
    };
    !text.is_empty()
        && text.chars().all(|c| {
            digit(c, zero).is_some()
                || is_bidi(c)
                || signs.minus(c)
                || signs.plus(c)
                || matches!(c, '(' | ')')
                || mark_kind(c).is_some_and(|k| {
                    (kinds.iter().chain(latin.iter().flatten()))
                        .flatten()
                        .any(|&m| m == k)
                })
                || match kind {
                    FieldKind::Number => false,
                    FieldKind::Money => {
                        is_space(c)
                            || folds_into(c, symbol)
                            || folds_into(c, code)
                            || drops_after(c, symbol)
                            || drops_after(c, code)
                    }
                    FieldKind::Percent => is_space(c) || signs.percent(c),
                }
        })
}

/// The marks of a column of numbers, from its first rows.
///
/// Two different marks in one value make the last the decimal mark; a mark
/// that appears twice in one value groups; a single `.` or `,` followed by
/// exactly three digits is ambiguous and decided by the other rows, unless
/// the digits before it start with a zero (ASCII or fullwidth) or are more
/// than three (`0.125`, `1234.567`), which no grouping writes: it is then
/// the decimal mark. `None` when the rows disagree or decide nothing.
#[must_use]
pub fn detect_marks(samples: &[&str]) -> Option<Marks> {
    /// Records `kind` in `slot`; `false` when the slot holds another.
    fn decide(slot: &mut Option<u8>, kind: u8) -> bool {
        match *slot {
            Some(seen) => seen == kind,
            None => {
                *slot = Some(kind);
                true
            }
        }
    }
    let mut decimal: Option<u8> = None;
    let mut grouping: Option<u8> = None;
    for sample in samples {
        let mut seen: [(u8, u8); 4] = [(NO_MARK, 0); 4];
        let mut kinds = 0;
        let mut last = NO_MARK;
        let mut after_last = 0_u32;
        let mut digits = 0_u32;
        let mut leading_zero = false;
        let mut chars = sample.chars().filter(|&c| !is_bidi(c)).peekable();
        while let Some(c) = chars.next() {
            if digit(c, '0').is_some() || c.is_numeric() {
                leading_zero |= digits == 0 && digit(c, '0') == Some(0);
                digits += 1;
                after_last += 1;
                continue;
            }
            let Some(kind) = mark_kind(c) else { continue };
            // A mark counts between two digits only.
            let next_digit = chars
                .peek()
                .is_some_and(|&n| digit(n, '0').is_some() || n.is_numeric());
            if digits == 0 || !next_digit {
                continue;
            }
            match seen[..kinds].iter_mut().find(|(k, _)| *k == kind) {
                Some(entry) => entry.1 = entry.1.saturating_add(1),
                None if kinds < 4 => {
                    seen[kinds] = (kind, 1);
                    kinds += 1;
                }
                None => return None,
            }
            last = kind;
            after_last = 0;
        }
        let count = |kind: u8| {
            seen[..kinds]
                .iter()
                .find(|(k, _)| *k == kind)
                .map_or(0, |e| e.1)
        };
        let fine = match kinds {
            0 => true,
            1 if count(last) > 1 || !decimal_capable(last) => decide(&mut grouping, last),
            // A single mark before exactly three digits: either role, unless
            // the digits before it cannot be a group's.
            1 if after_last == 3 && !(leading_zero || digits - after_last > 3) => true,
            1 => decide(&mut decimal, last),
            _ if decimal_capable(last) && count(last) == 1 => {
                decide(&mut decimal, last)
                    && seen[..kinds]
                        .iter()
                        .filter(|(k, _)| *k != last)
                        .all(|&(k, _)| decide(&mut grouping, k))
            }
            _ => false,
        };
        if !fine {
            return None;
        }
    }
    let (decimal, grouping) = match (decimal, grouping) {
        (Some(d), g) => (d, g),
        (None, Some(g)) => (if g == DOT { COMMA } else { DOT }, Some(g)),
        (None, None) => return None,
    };
    (Some(decimal) != grouping).then(|| Marks {
        decimal: kind_char(decimal),
        grouping: grouping.map(kind_char),
    })
}

/// Whether `c` folds to characters that are all in `token`'s fold (`Ł` and
/// `ł` in `zł`).
fn folds_into(c: char, token: &str) -> bool {
    let mut buf = [0; 4];
    let mut folded = fold::chars(c.encode_utf8(&mut buf)).peekable();
    folded.peek().is_some() && folded.all(|f| fold::chars(token).any(|t| t == f))
}

/// Whether `c` folds to nothing after one of `token`'s characters: a mark
/// typed after `Kc` for `Kč`, which the parser reads past.
fn drops_after(c: char, token: &str) -> bool {
    token.chars().any(|t| {
        let mut buf = [0; 8];
        let base = t.encode_utf8(&mut buf).len();
        let both = base + c.encode_utf8(&mut buf[base..]).len();
        std::str::from_utf8(&buf[..both])
            .is_ok_and(|pair| fold::chars(pair).count() == fold::chars(&pair[..base]).count())
    })
}

/// Whether `c` is a bidi mark, skipped everywhere: LRM, RLM and the Arabic
/// letter mark.
pub(crate) const fn is_bidi(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{61c}')
}

/// The most marks a body holds: an `i64`'s 19 digits grouped in twos (the
/// Indian secondary size) take nine, the decimal mark and a trailing mark
/// two more.
const MARKS_MAX: usize = 16;

/// The bare symbols a currency takes when its own symbol contains one
/// (`$` for `CA$`).
const BARE: [char; 4] = ['$', '€', '£', '¥'];

/// The five spaces: a space beside a sign or a currency, or a grouping
/// mark where the locale groups with one (a typed U+0020 for fr's U+202F).
const fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}' | '\u{2009}' | '\u{2007}')
}

/// A digit's value: ASCII, fullwidth, or the locale's (`zero` on).
pub(crate) const fn digit(c: char, zero: char) -> Option<u8> {
    let c = c as u32;
    let ascii = c.wrapping_sub('0' as u32);
    if ascii < 10 {
        return Some(ascii as u8);
    }
    let fullwidth = c.wrapping_sub('\u{ff10}' as u32);
    if fullwidth < 10 {
        return Some(fullwidth as u8);
    }
    let own = c.wrapping_sub(zero as u32);
    if own < 10 { Some(own as u8) } else { None }
}

/// The character at byte `at` (a boundary) and its length: ASCII read as
/// its byte.
pub(crate) fn char_at(input: &str, at: usize) -> Option<(char, usize)> {
    let &byte = input.as_bytes().get(at)?;
    if byte.is_ascii() {
        return Some((char::from(byte), 1));
    }
    let c = input.get(at..)?.chars().next()?;
    Some((c, c.len_utf8()))
}

/// Whether the first character from `at` that is no bidi mark is a digit.
fn next_is_digit(input: &str, mut at: usize, zero: char) -> bool {
    while let Some((c, len)) = char_at(input, at) {
        if !is_bidi(c) {
            return digit(c, zero).is_some();
        }
        at += len;
    }
    false
}

/// The first byte from `from` that is no bidi mark.
fn past_bidi(input: &str, mut from: usize) -> usize {
    while let Some((c, len)) = char_at(input, from) {
        if !is_bidi(c) {
            break;
        }
        from += len;
    }
    from
}

/// Whether only spaces and bidi marks follow `from`.
fn rest_blank(input: &str, from: usize) -> bool {
    input
        .get(from..)
        .is_some_and(|rest| rest.chars().all(|c| is_space(c) || is_bidi(c)))
}

// A mark's kind: the marks that are written alike made one (every space,
// the apostrophes, the fullwidth `.` and `,` as ASCII).
/// No mark: a grouping that groups nothing, or a given mark no body holds.
const NO_MARK: u8 = 0;
const DOT: u8 = 1;
const COMMA: u8 = 2;
const APOSTROPHE: u8 = 3;
const SPACE: u8 = 4;
const ARABIC_DECIMAL: u8 = 5;
const ARABIC_GROUP: u8 = 6;

/// A character's mark kind; `None` for a character that is no mark.
const fn mark_kind(c: char) -> Option<u8> {
    match c {
        '.' | '\u{ff0e}' => Some(DOT),
        ',' | '\u{ff0c}' => Some(COMMA),
        '\'' | '\u{2019}' => Some(APOSTROPHE),
        '\u{66b}' => Some(ARABIC_DECIMAL),
        '\u{66c}' => Some(ARABIC_GROUP),
        _ if is_space(c) => Some(SPACE),
        _ => None,
    }
}

/// The kind of a figure's mark code; `arabic` when `.` and `,` stand for
/// the Arabic marks.
const fn code_kind(code: u8, arabic: bool) -> u8 {
    match code {
        b'.' if arabic => ARABIC_DECIMAL,
        b',' if arabic => ARABIC_GROUP,
        b'.' => DOT,
        b',' => COMMA,
        b'\'' | codes::RSQUO => APOSTROPHE,
        b' ' | codes::NBSP | codes::NNBSP => SPACE,
        _ => NO_MARK,
    }
}

/// The locale's decimal and grouping kinds: money's or the numbers'.
fn locale_kinds(locale: &Locale, money: bool) -> [u8; 2] {
    let arabic = locale.digits().arabic_marks();
    locale.marks(money).map(|code| code_kind(code, arabic))
}

/// The Latin marks a typed number may take in place of the Arabic pair, in
/// the same roles (`.` for U+066B, `,` for U+066C, as a Latin keyboard
/// types them where the Arabic marks are the locale's); `None` for any
/// other pair. The roles are fixed here, not read from the locale's Latin
/// facts, which some Arabic-script regions write the other way round.
const fn latin_for_arabic(pair: [u8; 2]) -> Option<[u8; 2]> {
    match pair {
        [ARABIC_DECIMAL, ARABIC_GROUP] => Some([DOT, COMMA]),
        [ARABIC_DECIMAL, NO_MARK] => Some([DOT, NO_MARK]),
        _ => None,
    }
}

/// The mark a kind is written as, for [`detect_marks`]' answer.
const fn kind_char(kind: u8) -> char {
    match kind {
        DOT => '.',
        COMMA => ',',
        APOSTROPHE => '\'',
        SPACE => ' ',
        ARABIC_DECIMAL => '\u{66b}',
        ARABIC_GROUP => '\u{66c}',
        _ => '\0',
    }
}

/// Whether a mark of this kind may be a decimal mark: `.`, `,` and the
/// Arabic decimal mark; the others only group.
const fn decimal_capable(kind: u8) -> bool {
    matches!(kind, DOT | COMMA | ARABIC_DECIMAL)
}

/// The signs a parse takes: the common forms and the locale's own.
struct Signs {
    minus: char,
    plus: char,
    percent: char,
}

impl Signs {
    const fn of(locale: &Locale) -> Self {
        let [minus, plus, percent] = locale.sign_chars();
        Self {
            minus,
            plus,
            percent,
        }
    }

    fn minus(&self, c: char) -> bool {
        matches!(c, '-' | '\u{2212}' | '\u{ff0d}') || c == self.minus
    }

    fn plus(&self, c: char) -> bool {
        matches!(c, '+' | '\u{ff0b}') || c == self.plus
    }

    fn percent(&self, c: char) -> bool {
        matches!(c, '%' | '\u{66a}' | '\u{ff05}') || c == self.percent
    }
}

/// How a token compares with the input at a place.
enum Match {
    /// The whole token, ending here.
    Whole(usize),
    /// The input ends inside the token.
    Prefix,
    No,
}

/// Compares `token` with `input` from `at`, both folded as search folds
/// them (case, accents and width), skipping bidi marks in both. A whole
/// match ends past the marks that fold to nothing after it (`Kc` and a
/// combining caron for `Kč`), and never inside one character's fold (`s`
/// is not `ß`).
fn match_at(input: &str, at: usize, token: &str) -> Match {
    let Some(rest) = input.get(at..) else {
        return Match::No;
    };
    match (rest.as_bytes().first(), token.as_bytes().first()) {
        // Two ASCII characters fold alike only as one letter in either case.
        (Some(i), Some(t)) if i.is_ascii() && t.is_ascii() => {
            if !i.eq_ignore_ascii_case(t) {
                return Match::No;
            }
        }
        // An ASCII character and one whose fold never starts with ASCII
        // (`€` and `E`) never fold alike: no fold is compared.
        (Some(i), Some(t)) if i.is_ascii() != t.is_ascii() => {
            let other = if i.is_ascii() { token } else { rest };
            if (other.chars().next()).is_some_and(|c| !is_bidi(c) && !fold::may_start_ascii(c)) {
                return Match::No;
            }
        }
        _ => {}
    }
    // Written as it is, the token matches whole when no mark that folds
    // to nothing can follow it (one that does is read past below).
    if let Some(tail) = rest.strip_prefix(token)
        && token.chars().next_back().is_some_and(|c| !is_bidi(c))
        && tail.as_bytes().first().is_none_or(u8::is_ascii)
    {
        return Match::Whole(at + token.len());
    }
    let mut want = fold::chars(token).filter(|&c| !is_bidi(c)).peekable();
    if want.peek().is_none() {
        return Match::No;
    }
    let mut have = fold::chars(rest);
    for t in want {
        let c = loop {
            match have.next() {
                None => return Match::Prefix,
                Some(c) if is_bidi(c) => {}
                Some(c) => break c,
            }
        };
        if c != t {
            return Match::No;
        }
    }
    if have.inside() {
        return Match::No;
    }
    have.skip_dropped();
    Match::Whole(at + have.offset())
}

/// The tokens of the asked currency: its symbol, its code and the bare
/// symbols its symbol contains; no token for no currency.
struct Tokens<'a> {
    symbol: &'a str,
    code: &'a str,
}

impl Tokens<'_> {
    /// The longest token at `at`, or whether the input ends inside one.
    /// A symbol that begins its own code (`F` and `FRF`) is the symbol
    /// when the input ends after it, and a prefix of the code when more
    /// of the code follows.
    fn at(&self, input: &str, at: usize) -> Match {
        if self.code.is_empty() {
            return Match::No;
        }
        let mut whole: Option<usize> = None;
        let mut prefix = false;
        for token in [self.symbol, self.code] {
            match match_at(input, at, token) {
                Match::Whole(end) => whole = Some(whole.map_or(end, |w| w.max(end))),
                Match::Prefix => prefix = true,
                Match::No => {}
            }
        }
        match whole {
            Some(end) if prefix && past_bidi(input, end) < input.len() => return Match::Prefix,
            Some(end) => return Match::Whole(end),
            None => {}
        }
        for bare in BARE {
            let mut buf = [0; 4];
            let bare = bare.encode_utf8(&mut buf);
            // A symbol that is the bare symbol was tried above.
            if self.symbol != bare
                && self.symbol.contains(&*bare)
                && let Match::Whole(end) = match_at(input, at, bare)
            {
                return Match::Whole(end);
            }
        }
        if prefix { Match::Prefix } else { Match::No }
    }
}

/// Whether another currency is written at `at`, folded: a code or a symbol
/// of the locale's table (`usd`, `ＵＳＤ`, `zł`), or a bare symbol.
fn other_currency(input: &str, at: usize, locale: &Locale) -> bool {
    let Some(rest) = input.get(at..) else {
        return false;
    };
    let mut code = [0_u8; 3];
    let mut folded = fold::chars(rest);
    let mut letters = 0;
    while letters < 3 {
        match folded.next() {
            Some(c) if c.is_ascii_lowercase() => code[letters] = c.to_ascii_uppercase() as u8,
            _ => break,
        }
        letters += 1;
    }
    // A code ends where a character's fold ends, as a token does: `uß` is
    // `USS`, `usß` is no code.
    if letters == 3 && !folded.inside() && locale.currency_info(Currency::code(code)).is_some() {
        return true;
    }
    // A symbol is matched whole only when its first character is the one
    // written.
    let first = |text: &str| fold::chars(text).find(|&c| !is_bidi(c));
    let Some(written) = first(rest) else {
        return false;
    };
    let whole = |token: &str| {
        first(token) == Some(written) && matches!(match_at(input, at, token), Match::Whole(_))
    };
    BARE.iter().any(|b| whole(b.encode_utf8(&mut [0; 4])))
        || locale.currencies().any(|c| whole(c.symbol))
}

/// A failed parse: the error, where it is, and whether more typing can
/// mend it.
#[derive(Clone, Copy, Debug)]
struct Fail {
    error: ParseError,
    at: usize,
    incomplete: bool,
}

impl Fail {
    const fn new(error: ParseError, at: usize) -> Self {
        Self {
            error,
            at,
            incomplete: false,
        }
    }

    const fn incomplete(mut self) -> Self {
        self.incomplete = true;
        self
    }
}

pub(crate) fn offset(at: usize) -> u16 {
    u16::try_from(at).unwrap_or(u16::MAX)
}

fn character(at: usize) -> Fail {
    Fail::new(ParseError::Character { at: offset(at) }, at)
}

fn grouping(at: usize) -> Fail {
    Fail::new(ParseError::Grouping { at: offset(at) }, at)
}

/// One mark in the body: its kind, the digits since the mark before it (or
/// the body's start), and where it is.
#[derive(Clone, Copy, Default)]
struct Mark {
    kind: u8,
    digits: u8,
    at: u32,
}

impl Mark {
    const fn at(self) -> usize {
        self.at as usize
    }
}

/// What the first pass found.
#[derive(Default)]
struct Scan {
    /// The body's first and past-last byte.
    body: (usize, usize),
    marks: [Mark; MARKS_MAX],
    count: usize,
    /// The digits after the last mark.
    tail: u8,
    /// Every digit of the body in turn, saturating: past both ends of
    /// `i64` once it stops at `u64::MAX`.
    magnitude: u64,
    negative: bool,
    currency: Option<Currency>,
    percent: bool,
    /// Whether nothing but spaces and bidi marks follow the body.
    body_ends_input: bool,
    /// A mark at the end with no digit after it yet (`1.`, `1.234,`): the
    /// body's last mark, and the parse is incomplete at best.
    trailing: Option<usize>,
}

/// The first pass: the text around the number, and the body, into `out`.
/// With `named`, a character that starts another currency is
/// [`ParseError::WrongCurrency`]; without, it is a character, with no walk
/// through the table's currencies.
fn scan(
    input: &str,
    locale: &Locale,
    asked: Currency,
    out: &mut Scan,
    named: bool,
) -> Result<(), Fail> {
    let signs = Signs::of(locale);
    let zero = locale.digits().zero();
    let letters = asked.letters();
    // Looked up when a character may start a currency, not before.
    let mut tokens: Option<Tokens<'_>> = None;
    let mut body = false;
    let mut sign = false;
    let mut open = false;
    let mut close = false;
    let mut at = 0;
    while let Some((c, len)) = char_at(input, at) {
        if is_space(c) || is_bidi(c) {
            at += len;
            continue;
        }
        // A digit, or a mark before one, starts the body.
        let starts_body = digit(c, zero).is_some()
            || (mark_kind(c).is_some_and(decimal_capable) && next_is_digit(input, at + len, zero));
        if starts_body {
            if body || close {
                return Err(character(at));
            }
            body = true;
            at = scan_body(input, at, zero, out)?;
            out.body_ends_input = rest_blank(input, out.body.1);
            continue;
        }
        let fail = character(at);
        if signs.minus(c) || signs.plus(c) {
            if sign || open {
                return Err(fail);
            }
            sign = true;
            out.negative = signs.minus(c);
        } else if c == '(' {
            if open || sign || body {
                return Err(fail);
            }
            open = true;
            out.negative = true;
        } else if c == ')' {
            if !open || !body || close {
                return Err(fail);
            }
            close = true;
        } else if signs.percent(c) {
            if out.percent {
                return Err(fail);
            }
            out.percent = true;
        } else {
            let tokens = tokens.get_or_insert_with(|| Tokens {
                symbol: locale
                    .entry(asked)
                    .map_or("", |entry| locale.text(entry.symbol)),
                code: if asked == Currency::NONE {
                    ""
                } else {
                    std::str::from_utf8(&letters).unwrap_or_default()
                },
            });
            match tokens.at(input, at) {
                Match::Whole(_) if out.currency.is_some() => return Err(fail),
                Match::Whole(end) => {
                    out.currency = Some(asked);
                    at = end;
                    continue;
                }
                Match::Prefix => return Err(fail.incomplete()),
                Match::No => {}
            }
            if let Some(kind) = mark_kind(c) {
                // A mark with no digit after it yet, last: the body's, so
                // the roles still decide (`1,2,` is two decimal marks), or
                // the start of one (`.` before `.5`), which only a mark
                // that may be a decimal mark can be.
                let ends_body = if body {
                    at == past_bidi(input, out.body.1)
                } else {
                    decimal_capable(kind)
                };
                if !(ends_body && rest_blank(input, at + len)) || out.count == MARKS_MAX {
                    return Err(fail);
                }
                if !body {
                    body = true;
                    out.body.0 = at;
                }
                out.marks[out.count] = Mark {
                    kind,
                    digits: out.tail,
                    at: at as u32,
                };
                out.count += 1;
                out.tail = 0;
                out.trailing = Some(at);
                out.body.1 = at + len;
                out.body_ends_input = true;
                break;
            }
            if named && other_currency(input, at, locale) {
                return Err(Fail::new(ParseError::WrongCurrency { at: offset(at) }, at));
            }
            return Err(fail);
        }
        at += len;
    }
    if !body {
        // Nothing wrong yet, and no digit: more typing.
        return Err(Fail::new(ParseError::Empty, input.len()).incomplete());
    }
    if open && !close {
        return Err(character(input.len()).incomplete());
    }
    if out.percent && out.currency.is_some() {
        return Err(character(out.body.1));
    }
    Ok(())
}

/// Reads the body from `start` into `out`: its digits, counted between the
/// marks and taken into the magnitude, and its marks, each with a digit
/// after it. The byte after the body.
fn scan_body(input: &str, start: usize, zero: char, out: &mut Scan) -> Result<usize, Fail> {
    let bytes = input.as_bytes();
    let mut at = start;
    let mut end = start;
    let mut run = 0_u8;
    let mut magnitude = 0_u64;
    while let Some(&byte) = bytes.get(at) {
        // ASCII digits, most of a body, read as bytes.
        let (c, len) = if byte.is_ascii() {
            (char::from(byte), 1)
        } else if let Some(read) = char_at(input, at) {
            read
        } else {
            break;
        };
        if let Some(d) = digit(c, zero) {
            magnitude = magnitude.saturating_mul(10).saturating_add(u64::from(d));
            run = run.saturating_add(1);
            at += len;
            end = at;
            continue;
        }
        if is_bidi(c) {
            at += len;
            continue;
        }
        let Some(kind) = mark_kind(c) else { break };
        if !next_is_digit(input, at + len, zero) {
            break;
        }
        if out.count == MARKS_MAX {
            return Err(grouping(at));
        }
        out.marks[out.count] = Mark {
            kind,
            digits: run,
            at: at as u32,
        };
        out.count += 1;
        run = 0;
        at += len;
    }
    out.body = (start, end);
    out.tail = run;
    out.magnitude = magnitude;
    Ok(end)
}

/// The digits in each style's groups: next to the decimal mark, then each
/// further group.
type Sizes = (u8, u8);

/// `input` read as a number: the scan, then each pair of marks in turn.
/// With `named`, the failure's kind is read ([`scan`]).
fn run(input: &str, locale: &Locale, opts: NumberParse, named: bool) -> Result<Parsed, Fail> {
    let asked = opts.currency.unwrap_or_else(|| locale.currency());
    let mut scan_out = Scan::default();
    scan(input, locale, asked, &mut scan_out, named)?;
    let scan = &scan_out;
    let money = opts.money || scan.currency.is_some();
    let mut pairs = match opts.marks {
        Some(m) => [
            Some([
                mark_kind(m.decimal).unwrap_or(NO_MARK),
                m.grouping.and_then(mark_kind).unwrap_or(NO_MARK),
            ]),
            None,
        ],
        None if money => [
            Some(locale_kinds(locale, true)),
            Some(locale_kinds(locale, false)),
        ],
        // A paste may be an amount the locale writes with money's marks.
        None if opts.how == Parse::Pasted => [
            Some(locale_kinds(locale, false)),
            Some(locale_kinds(locale, true)),
        ],
        None => [Some(locale_kinds(locale, false)), None],
    };
    if pairs[1] == pairs[0] {
        pairs[1] = None;
    }
    let fixed = opts.marks.is_some() || opts.how == Parse::Typed;
    if !fixed {
        let places = match opts.decimals {
            None if money => locale.currency_digits(asked),
            places => places.unwrap_or(MAX_SCALE),
        };
        pairs = told_roles(pairs, places);
    }
    let parsed = |value| Parsed {
        value,
        currency: scan.currency,
        percent: scan.percent,
    };
    let mut first: Option<Fail> = None;
    let mut incomplete = false;
    for pair in pairs.into_iter().flatten() {
        match read(input, locale, scan, pair, fixed, (money, opts.how)) {
            Ok(value) => return Ok(parsed(value)),
            Err(fail) => {
                incomplete |= fail.incomplete;
                first.get_or_insert(fail);
            }
        }
    }
    // Typed under the Arabic marks, the Latin marks in the same roles (`12.5`
    // as `12٫5`, from a Latin layout). Each pair reads every mark, so an
    // input that mixes the two is refused. Not pasted: some of these regions
    // write the Latin marks the other way round, and the locale does not say.
    if opts.marks.is_none() && opts.how == Parse::Typed {
        for pair in pairs.into_iter().flatten().filter_map(latin_for_arabic) {
            match read(input, locale, scan, pair, fixed, (money, opts.how)) {
                Ok(value) => return Ok(parsed(value)),
                Err(fail) => {
                    incomplete |= fail.incomplete;
                    // A number typed with Latin marks fails the Arabic pair
                    // at its first mark: the stand-in's own failure names
                    // the error (`1.2.3` is two decimal marks at 3, not a
                    // character at 1). When both refuse a mark (a mix of
                    // kinds), the one further on does.
                    if first.as_ref().is_none_or(|held| {
                        refuses_mark(held) && (!refuses_mark(&fail) || fail.at > held.at)
                    }) {
                        first = Some(fail);
                    }
                }
            }
        }
    }
    let fail = first.unwrap_or_else(|| character(0));
    Err(if incomplete { fail.incomplete() } else { fail })
}

/// `pairs` with the roles that decide nothing for a pasted lone mark taken
/// out ([`pasted_roles`]): the decimal mark's, for a value of fewer than
/// three decimals (`places`), as three digits follow the mark; and both of a
/// mark that the one pair groups with and the other has for its decimal mark.
fn told_roles(pairs: [Option<[u8; 2]>; 2], places: u8) -> [Option<[u8; 2]>; 2] {
    let [first, second] = pairs;
    let told = |own: [u8; 2], other: Option<[u8; 2]>| {
        let [decimal, group] = own;
        let [other_decimal, other_group] = other.unwrap_or(own);
        [
            if places < 3 || decimal == other_group {
                NO_MARK
            } else {
                decimal
            },
            if group == other_decimal {
                NO_MARK
            } else {
                group
            },
        ]
    };
    [
        first.map(|own| told(own, second)),
        second.map(|own| told(own, first)),
    ]
}

/// Whether the body starts with a zero: with a mark after it, digits that
/// no grouping writes.
fn starts_with_zero(input: &str, scan: &Scan, zero: char) -> bool {
    char_at(input, scan.body.0).and_then(|(c, _)| digit(c, zero)) == Some(0)
}

/// Whether [`read`]'s failure is a mark of neither of its pair's kinds,
/// under fixed roles: the only character it refuses that more typing
/// cannot complete.
const fn refuses_mark(fail: &Fail) -> bool {
    matches!(fail.error, ParseError::Character { .. }) && !fail.incomplete
}

/// The marks' roles under `pair` (decimal, grouping kinds; a grouping of
/// [`NO_MARK`] groups nothing), then the value. `fixed` keeps the pair's
/// roles; otherwise the pasted rules decide.
fn read(
    input: &str,
    locale: &Locale,
    scan: &Scan,
    [decimal, grouping_kind]: [u8; 2],
    fixed: bool,
    sizes: (bool, Parse),
) -> Result<Fixed, Fail> {
    let marks = &scan.marks[..scan.count];
    // A number with no mark, most of them, asks nothing more of its digits.
    let zero_led = !marks.is_empty() && starts_with_zero(input, scan, locale.digits().zero());
    let (decimal, grouping_kind) = if fixed {
        (
            Some(decimal),
            (grouping_kind != NO_MARK).then_some(grouping_kind),
        )
    } else {
        // One mark once could group where the groups it makes are valid ones.
        let could_group = || !zero_led && check_groups(locale, scan, None, sizes).is_ok();
        pasted_roles(marks, could_group, decimal, grouping_kind)
    };
    // Each mark's role: grouping marks, then at most one decimal mark.
    let mut decimal_index: Option<usize> = None;
    for (i, mark) in marks.iter().enumerate() {
        if Some(mark.kind) == decimal {
            if decimal_index.is_some() {
                let at = mark.at();
                return Err(Fail::new(ParseError::TwoDecimals { at: offset(at) }, at));
            }
            decimal_index = Some(i);
        } else if Some(mark.kind) != grouping_kind {
            let fail = grouping(mark.at());
            return Err(if fixed {
                character(mark.at())
            } else if decimal.is_none() && grouping_kind.is_none() && scan.body_ends_input {
                // A lone mark of no known role: more digits, or another
                // mark, tell it (`1.234` of `1.234,56`).
                fail.incomplete()
            } else {
                fail
            });
        } else if decimal_index.is_some() {
            return Err(grouping(mark.at()));
        }
    }
    if zero_led && decimal_index != Some(0) {
        return Err(grouping(marks[0].at()));
    }
    check_groups(locale, scan, decimal_index, sizes)?;
    let value = value(input, locale, scan, decimal_index)?;
    match scan.trailing {
        Some(at) => Err(character(at).incomplete()),
        None => Ok(value),
    }
}

/// The pasted rules ([`Parse::Pasted`]): the decimal and grouping kinds
/// among the body's marks, neither for a mark whose role cannot be told.
/// `could_group`: whether the marks, all grouping, make valid groups.
fn pasted_roles(
    marks: &[Mark],
    could_group: impl Fn() -> bool,
    decimal: u8,
    grouping_kind: u8,
) -> (Option<u8>, Option<u8>) {
    let Some(last) = marks.last().map(|m| m.kind) else {
        return (None, None);
    };
    let count = |kind: u8| marks.iter().filter(|m| m.kind == kind).count();
    let other = marks.iter().map(|m| m.kind).find(|&k| k != last);
    match other {
        // Two different marks: the last is the decimal mark, when it may
        // be one (`1,234 567` is no number, not 1234.567).
        Some(other) if decimal_capable(last) => (Some(last), Some(other)),
        Some(_) => (None, Some(last)),
        // One kind, twice or more, or one that only groups: grouping.
        None if count(last) > 1 || !decimal_capable(last) => (None, Some(last)),
        // One mark once where no grouping writes one: the decimal mark.
        None if !could_group() => (Some(last), None),
        // Where a grouping writes one: the locale's role, or none.
        None if last == grouping_kind => (None, Some(last)),
        None if last == decimal => (Some(last), None),
        None => (None, None),
    }
}

/// Checks the integer part's groups (the marks before the decimal mark, if
/// any) against the candidate sizes: money's styles' and the numbers', or a
/// percentage's and the numbers', and groups of three when pasted. Valid
/// under one of them, or an error at the first misfit (from the decimal
/// mark leftwards) under the first.
fn check_groups(
    locale: &Locale,
    scan: &Scan,
    decimal_index: Option<usize>,
    (money, how): (bool, Parse),
) -> Result<(), Fail> {
    let groups = decimal_index.unwrap_or(scan.count);
    if groups == 0 {
        return Ok(());
    }
    let size = |style: NumberStyle| {
        let s = locale.style(style);
        Some((s.primary, s.secondary))
    };
    let styles: [Option<Sizes>; 3] = if money {
        [
            size(NumberStyle::Currency),
            size(NumberStyle::Accounting),
            size(NumberStyle::Decimal),
        ]
    } else if scan.percent {
        [size(NumberStyle::Percent), size(NumberStyle::Decimal), None]
    } else {
        [size(NumberStyle::Decimal), None, None]
    };
    let threes = (how == Parse::Pasted).then_some((3, 3));
    // Digits in each group, from the left, and the byte that ends each.
    let marks = &scan.marks[..scan.count];
    let mut lens = [0_u8; MARKS_MAX + 1];
    let mut ends = [0_u32; MARKS_MAX + 1];
    for (i, mark) in marks[..groups].iter().enumerate() {
        lens[i] = mark.digits;
        ends[i] = mark.at;
    }
    (lens[groups], ends[groups]) = match decimal_index {
        Some(i) => (marks[i].digits, marks[i].at),
        None => (scan.tail, scan.body.1 as u32),
    };
    let lens = &lens[..=groups];
    let ends = &ends[..=groups];
    let last_open = decimal_index.is_none() && scan.body_ends_input;
    // The first misfit is the error, unless one style's sizes only lack
    // digits still to come.
    let mut first: Option<Fail> = None;
    let mut open: Option<Fail> = None;
    for (p, s) in styles.into_iter().flatten().chain(threes) {
        let at = match fit(lens, ends, p, s) {
            Fit::Yes => return Ok(()),
            Fit::Short(at) if last_open => {
                open.get_or_insert(grouping(at).incomplete());
                at
            }
            Fit::Short(at) | Fit::No(at) => at,
        };
        first.get_or_insert(grouping(at));
    }
    Err(open.or(first).unwrap_or_else(|| character(scan.body.0)))
}

/// How groups fit one style's sizes.
enum Fit {
    Yes,
    /// Only the last group is short: more digits may come.
    Short(usize),
    No(usize),
}

/// Whether groups of `lens` digits (ending at `ends`) fit primary `p`,
/// secondary `s` (0 for `p`).
fn fit(lens: &[u8], ends: &[u32], p: u8, s: u8) -> Fit {
    let s = if s == 0 { p } else { s };
    if p == 0 {
        return Fit::No(ends[0] as usize);
    }
    let n = lens.len() - 1;
    // The rest of the groups, right to left, before the last's verdict.
    for i in (0..n).rev() {
        let ok = if i == 0 {
            (1..=s).contains(&lens[i])
        } else {
            lens[i] == s
        };
        if !ok {
            return Fit::No(ends[i] as usize);
        }
    }
    match lens[n].cmp(&p) {
        std::cmp::Ordering::Equal => Fit::Yes,
        std::cmp::Ordering::Less => Fit::Short(ends[n] as usize),
        std::cmp::Ordering::Greater => Fit::No(ends[n] as usize),
    }
}

/// The value: the scan's magnitude, at the decimals after the decimal mark
/// (two more for a percentage's ratio).
fn value(
    input: &str,
    locale: &Locale,
    scan: &Scan,
    decimal_index: Option<usize>,
) -> Result<Fixed, Fail> {
    let marks = &scan.marks[..scan.count];
    let decimals = decimal_index.map_or(0, |i| {
        marks[i + 1..]
            .iter()
            .fold(scan.tail, |n, m| n.saturating_add(m.digits))
    });
    // The most a magnitude may be: i64::MAX, or one more for a negative.
    let limit = i64::MAX as u64 + u64::from(scan.negative);
    if scan.magnitude > limit || decimals > MAX_SCALE {
        let decimal_at = decimal_index.map(|i| marks[i].at());
        return Err(digits_failure(input, locale, scan, decimal_at, limit));
    }
    let scale = if scan.percent {
        if decimals > MAX_SCALE - 2 {
            return Err(Fail::new(ParseError::TooManyDecimals, scan.body.1));
        }
        decimals + 2
    } else {
        decimals
    };
    let raw = if scan.negative {
        // 2^63 at most: `i64::MIN`.
        (scan.magnitude as i64).wrapping_neg()
    } else {
        scan.magnitude as i64
    };
    Ok(Fixed::new(raw, scale))
}

/// The first of `Overflow` and `TooManyDecimals` in reading order, and
/// where: the body's digits read again, on the error's path only.
fn digits_failure(
    input: &str,
    locale: &Locale,
    scan: &Scan,
    decimal_at: Option<usize>,
    limit: u64,
) -> Fail {
    let zero = locale.digits().zero();
    let (start, end) = scan.body;
    let mut magnitude: u64 = 0;
    let mut scale: u8 = 0;
    for (i, c) in input[start..end].char_indices() {
        let Some(d) = digit(c, zero) else { continue };
        let at = start + i;
        if decimal_at.is_some_and(|d_at| at > d_at) {
            if scale == MAX_SCALE {
                return Fail::new(ParseError::TooManyDecimals, at);
            }
            scale += 1;
        }
        magnitude = magnitude.saturating_mul(10).saturating_add(u64::from(d));
        if magnitude > limit {
            return Fail::new(ParseError::Overflow, at);
        }
    }
    Fail::new(ParseError::Overflow, end)
}

#[cfg(test)]
mod tests {
    use super::{Fit, Marks, detect_marks, fit};

    #[test]
    fn groups_fit_primary_then_secondary() {
        let ends = [1_u32, 2, 3, 4];
        assert!(matches!(fit(&[1, 3, 3], &ends, 3, 0), Fit::Yes));
        assert!(matches!(fit(&[12, 2, 3], &ends, 3, 2), Fit::No(1)));
        assert!(matches!(fit(&[2, 2, 3], &ends, 3, 2), Fit::Yes));
        assert!(matches!(fit(&[1, 3, 2], &ends, 3, 0), Fit::Short(3)));
        assert!(matches!(fit(&[1, 3, 4], &ends, 3, 0), Fit::No(3)));
        assert!(matches!(fit(&[4, 3], &ends, 3, 0), Fit::No(1)));
        assert!(matches!(fit(&[1, 3], &ends, 0, 0), Fit::No(1)));
    }

    #[test]
    fn a_column_decides_its_marks() {
        let de = Marks {
            decimal: ',',
            grouping: Some('.'),
        };
        assert_eq!(detect_marks(&["1.234,56", "12,5"]), Some(de));
        // Ambiguous alone, decided by the other row.
        assert_eq!(detect_marks(&["1.234", "1.234.567"]), Some(de));
        assert_eq!(
            detect_marks(&["1234.56", "7"]),
            Some(Marks {
                decimal: '.',
                grouping: None
            })
        );
        assert_eq!(detect_marks(&["1.234", "5.678"]), None, "undecided");
        assert_eq!(detect_marks(&["1.5", "2,5"]), None, "rows disagree");
        assert_eq!(
            detect_marks(&["1'234.5"]),
            Some(Marks {
                decimal: '.',
                grouping: Some('\''),
            })
        );
    }
}
