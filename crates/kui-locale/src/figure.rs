//! [`Figure`]: a formatted number as a body of codes and two affixes.
//!
//! The body is what the numeric fast path draws: digits, grouping marks and
//! the decimal mark, one byte each. A digit is its ASCII code whatever the
//! locale writes; the figure's [`DigitSystem`] turns it into the locale's
//! digit when the figure is written out. A mark is its ASCII byte or one of
//! [`codes`]' four codes for the non-ASCII marks. The prefix and the suffix
//! (sign, currency symbol, percent sign, parentheses and the spaces between
//! them and the body) are UTF-8 as the locale writes them.

use std::fmt;

/// The most codes a body holds: an `i64`'s 19 digits, their grouping marks
/// and the decimal mark fit with room to spare.
pub const BODY_MAX: usize = 48;

/// The most UTF-8 bytes a prefix or a suffix holds.
pub const AFFIX_MAX: usize = 24;

/// The most UTF-8 bytes [`Figure::write_utf8`] writes: both affixes, and a
/// body whose every code takes three bytes.
pub const UTF8_MAX: usize = 2 * AFFIX_MAX + 3 * BODY_MAX;

/// The body's codes for the marks that are not ASCII.
///
/// An ASCII mark (`.`, `,`, `'`, a space) is its own byte. kui-text's
/// numeric table takes the same four codes for its marks
/// (`kui_text::NUMERIC_MARKS`), and a kui-core test (`mark_codes_agree`)
/// holds the two lists equal.
pub mod codes {
    /// U+00A0 NO-BREAK SPACE (grouping in fi, ru, sv; de_AT's numbers).
    pub const NBSP: u8 = 0x80;
    /// U+202F NARROW NO-BREAK SPACE (grouping in fr_FR).
    pub const NNBSP: u8 = 0x81;
    /// U+2019 RIGHT SINGLE QUOTATION MARK (a Swiss grouping mark).
    pub const RSQUO: u8 = 0x82;
    /// U+2212 MINUS SIGN (Finnish and Swedish minus).
    pub const MINUS: u8 = 0x83;

    /// The code of a mark a body may hold: the ASCII marks of the numeric
    /// alphabet, and the four above.
    #[must_use]
    pub const fn of(mark: char) -> Option<u8> {
        match mark {
            '.' | ',' | '\'' | ' ' | '-' | '+' | '%' | ':' | '(' | ')' | '/' => Some(mark as u8),
            '\u{a0}' => Some(NBSP),
            '\u{202f}' => Some(NNBSP),
            '\u{2019}' => Some(RSQUO),
            '\u{2212}' => Some(MINUS),
            _ => None,
        }
    }

    /// The character a mark's code stands for, `None` for a byte that is
    /// no mark (a digit, a letter, or a byte past the four codes).
    #[must_use]
    pub const fn mark(code: u8) -> Option<char> {
        match code {
            b'.' | b',' | b'\'' | b' ' | b'-' | b'+' | b'%' | b':' | b'(' | b')' | b'/' => {
                Some(code as char)
            }
            NBSP => Some('\u{a0}'),
            NNBSP => Some('\u{202f}'),
            RSQUO => Some('\u{2019}'),
            MINUS => Some('\u{2212}'),
            _ => None,
        }
    }
}

/// The zero of each digit system KUI writes, by id: decimal systems whose
/// ten digits are consecutive code points.
const ZEROS: [char; 26] = [
    '0',        // Latin
    '\u{660}',  // Arabic-Indic
    '\u{6f0}',  // Extended Arabic-Indic (Persian, Urdu)
    '\u{7c0}',  // N'Ko
    '\u{966}',  // Devanagari
    '\u{9e6}',  // Bengali
    '\u{a66}',  // Gurmukhi
    '\u{ae6}',  // Gujarati
    '\u{b66}',  // Oriya
    '\u{be6}',  // Tamil
    '\u{c66}',  // Telugu
    '\u{ce6}',  // Kannada
    '\u{d66}',  // Malayalam
    '\u{de6}',  // Sinhala
    '\u{e50}',  // Thai
    '\u{ed0}',  // Lao
    '\u{f20}',  // Tibetan
    '\u{1040}', // Myanmar
    '\u{17e0}', // Khmer
    '\u{1810}', // Mongolian
    '\u{1946}', // Limbu
    '\u{19d0}', // New Tai Lue
    '\u{1b50}', // Balinese
    '\u{a9d0}', // Javanese
    '\u{aa50}', // Cham
    '\u{ff10}', // Fullwidth
];

/// The id bit that swaps the body's `.` and `,` for the Arabic decimal and
/// grouping marks (U+066B, U+066C) when a figure is written out.
const ARABIC_MARKS: u8 = 0x80;

/// The ten digits a locale writes, named by its zero, and whether it swaps
/// in the Arabic marks (`٫` and `٬`, as ar_EG writes them).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct DigitSystem(u8);

impl DigitSystem {
    /// ASCII digits and ASCII marks.
    pub const LATIN: Self = Self(0);

    /// The system whose zero is `zero`, if KUI writes it.
    #[must_use]
    pub fn from_zero(zero: char) -> Option<Self> {
        ZEROS.iter().position(|&z| z == zero).map(|i| Self(i as u8))
    }

    /// The same digits, with the body's `.` and `,` written as U+066B and
    /// U+066C.
    #[must_use]
    pub const fn with_arabic_marks(self) -> Self {
        Self(self.0 | ARABIC_MARKS)
    }

    /// The zero digit.
    #[must_use]
    pub const fn zero(self) -> char {
        ZEROS[(self.0 & !ARABIC_MARKS) as usize]
    }

    /// Whether `.` and `,` are written as U+066B and U+066C.
    #[must_use]
    pub const fn arabic_marks(self) -> bool {
        self.0 & ARABIC_MARKS != 0
    }

    /// Whether the digits are ASCII and the marks are not swapped: the
    /// body's codes are what is drawn.
    #[must_use]
    pub const fn is_latin(self) -> bool {
        self.0 == 0
    }

    /// The character a body code stands for in this system.
    #[must_use]
    pub fn char(self, code: u8) -> char {
        match code {
            b'0'..=b'9' => {
                let zero = u32::from(self.zero());
                char::from_u32(zero + u32::from(code - b'0')).unwrap_or('?')
            }
            b'.' if self.arabic_marks() => '\u{66b}',
            b',' if self.arabic_marks() => '\u{66c}',
            _ => codes::mark(code).unwrap_or('?'),
        }
    }
}

/// A formatted number: a body of codes, a prefix and a suffix.
///
/// `Copy`, `Eq` and `Hash`, 101 bytes, made with no allocation
/// ([`Fmt::figure`](crate::Fmt::figure)). [`Display`](fmt::Display) and
/// [`Self::write_utf8`] write it as the locale writes it. Two figures are
/// equal when their body, prefix, suffix, digit system and decimal mark's
/// index are: en_US's `1,500` (no decimals) and de_DE's `1.500` at three
/// decimals both write `1,500` in ASCII digits, but differ in where the
/// decimal mark is, which decimal alignment reads. The bytes past each
/// part's length are not compared.
#[derive(Clone, Copy)]
pub struct Figure {
    body: [u8; BODY_MAX],
    prefix: [u8; AFFIX_MAX],
    suffix: [u8; AFFIX_MAX],
    body_len: u8,
    prefix_len: u8,
    suffix_len: u8,
    digits: DigitSystem,
    decimal: u8,
}

/// Whether `bytes[..len]` is written in marks alone ([`codes::of`]): every
/// mark in [`codes`] is either one of eleven ASCII bytes or one of four
/// fixed UTF-8 sequences, so scanning bytes directly is exact (and rejects
/// invalid UTF-8 by construction) without decoding twice.
const fn in_marks(bytes: &[u8; AFFIX_MAX], len: usize) -> bool {
    if len > AFFIX_MAX {
        return false;
    }
    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'.' | b',' | b'\'' | b' ' | b'-' | b'+' | b'%' | b':' | b'(' | b')' | b'/' => {
                i += 1;
            }
            // U+00A0 NO-BREAK SPACE: C2 A0.
            0xc2 if i + 1 < len && bytes[i + 1] == 0xa0 => i += 2,
            // U+2019 (E2 80 99), U+202F (E2 80 AF), U+2212 (E2 88 92).
            0xe2 if i + 2 < len
                && ((bytes[i + 1] == 0x80 && (bytes[i + 2] == 0x99 || bytes[i + 2] == 0xaf))
                    || (bytes[i + 1] == 0x88 && bytes[i + 2] == 0x92)) =>
            {
                i += 3;
            }
            _ => return false,
        }
    }
    true
}

impl Figure {
    /// The figure of a value KUI cannot show (past `i64` once rounded, a
    /// scale past [`MAX_SCALE`](crate::MAX_SCALE)): `--`, as kui-core's
    /// `Num` writes it.
    pub const PLACEHOLDER: Self = {
        let mut body = [0; BODY_MAX];
        body[0] = b'-';
        body[1] = b'-';
        Self {
            body,
            prefix: [0; AFFIX_MAX],
            suffix: [0; AFFIX_MAX],
            body_len: 2,
            prefix_len: 0,
            suffix_len: 0,
            digits: DigitSystem::LATIN,
            decimal: 2,
        }
    };

    /// An empty figure the formatter fills.
    pub(crate) const fn empty(digits: DigitSystem) -> Self {
        Self {
            body: [0; BODY_MAX],
            prefix: [0; AFFIX_MAX],
            suffix: [0; AFFIX_MAX],
            body_len: 0,
            prefix_len: 0,
            suffix_len: 0,
            digits,
            decimal: 0,
        }
    }

    /// The body: digit codes (`b'0'..=b'9'`) and mark codes.
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body[..usize::from(self.body_len)]
    }

    /// The text before the body.
    #[must_use]
    pub fn prefix(&self) -> &str {
        std::str::from_utf8(self.prefix_bytes()).unwrap_or_default()
    }

    /// The text after the body.
    #[must_use]
    pub fn suffix(&self) -> &str {
        std::str::from_utf8(self.suffix_bytes()).unwrap_or_default()
    }

    /// The prefix's UTF-8 as bytes, with no check: the formatter writes
    /// only text. A key for what draws it.
    #[must_use]
    pub fn prefix_bytes(&self) -> &[u8] {
        &self.prefix[..usize::from(self.prefix_len)]
    }

    /// The suffix's UTF-8 as bytes, as [`Self::prefix_bytes`].
    #[must_use]
    pub fn suffix_bytes(&self) -> &[u8] {
        &self.suffix[..usize::from(self.suffix_len)]
    }

    /// Whether the prefix and the suffix are each written in marks alone
    /// ([`codes::of`]: a sign, a percent sign and the space before it,
    /// parentheses; an empty affix too), so a numeric table that draws the
    /// body can draw them with it, as codes. A currency symbol or a letter
    /// is not a mark. Checked directly on the affix bytes on demand, so
    /// formatting pays nothing when a caller does not ask.
    #[inline]
    #[must_use]
    pub const fn joins(&self) -> [bool; 2] {
        [
            in_marks(&self.prefix, self.prefix_len as usize),
            in_marks(&self.suffix, self.suffix_len as usize),
        ]
    }

    /// The digit system the body's codes are written in.
    #[must_use]
    pub const fn digits(&self) -> DigitSystem {
        self.digits
    }

    /// The index of the decimal mark in the body, or the body's length when
    /// it has none: where decimal alignment lines figures up.
    #[must_use]
    pub const fn decimal_at(&self) -> usize {
        self.decimal as usize
    }

    /// The figure as the locale writes it, in `out`: the parts copied as
    /// bytes, checked once as a whole.
    pub fn write_utf8<'b>(&self, out: &'b mut [u8; UTF8_MAX]) -> &'b str {
        let mut len = 0;
        let prefix = self.prefix_bytes();
        out[..prefix.len()].copy_from_slice(prefix);
        len += prefix.len();
        for &code in self.body() {
            len += self.digits.char(code).encode_utf8(&mut out[len..]).len();
        }
        let suffix = self.suffix_bytes();
        out[len..len + suffix.len()].copy_from_slice(suffix);
        len += suffix.len();
        std::str::from_utf8(&out[..len]).unwrap_or_default()
    }

    /// Sets the body and its decimal mark's index; the formatter keeps
    /// within [`BODY_MAX`].
    pub(crate) fn set_body(&mut self, codes: &[u8], decimal: usize) {
        self.body[..codes.len()].copy_from_slice(codes);
        self.body_len = codes.len() as u8;
        self.decimal = decimal as u8;
    }

    /// The prefix's buffer and length, for the formatter to fill.
    pub(crate) const fn prefix_mut(&mut self) -> (&mut [u8; AFFIX_MAX], &mut u8) {
        (&mut self.prefix, &mut self.prefix_len)
    }

    /// The suffix's buffer and length, for the formatter to fill.
    pub(crate) const fn suffix_mut(&mut self) -> (&mut [u8; AFFIX_MAX], &mut u8) {
        (&mut self.suffix, &mut self.suffix_len)
    }
}

impl PartialEq for Figure {
    fn eq(&self, other: &Self) -> bool {
        self.body() == other.body()
            && self.prefix_bytes() == other.prefix_bytes()
            && self.suffix_bytes() == other.suffix_bytes()
            && self.digits == other.digits
            && self.decimal == other.decimal
    }
}

impl Eq for Figure {}

impl std::hash::Hash for Figure {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.body().hash(state);
        self.prefix_bytes().hash(state);
        self.suffix_bytes().hash(state);
        self.digits.hash(state);
        self.decimal.hash(state);
    }
}

impl fmt::Display for Figure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = [0; UTF8_MAX];
        f.write_str(self.write_utf8(&mut out))
    }
}

impl fmt::Debug for Figure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Figure({:?})", self.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_figure_is_101_bytes() {
        assert_eq!(std::mem::size_of::<Figure>(), 101);
    }

    #[test]
    fn an_affix_joins_when_it_is_written_in_marks() {
        let mut figure = Figure::empty(DigitSystem::LATIN);
        assert_eq!(figure.joins(), [true, true]);
        for (prefix, suffix, joins) in [
            ("-", "", [true, true]),
            ("\u{2212}", "\u{a0}%", [true, true]),
            ("(", ")", [true, true]),
            ("\u{2019}", "\u{202f}%", [true, true]),
            ("$", "", [false, true]),
            ("-$", " CHF", [false, false]),
            ("", "\u{a0}\u{20ac}", [true, false]),
            ("", "\u{202f}$US", [true, false]),
        ] {
            let (buf, len) = figure.prefix_mut();
            buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
            *len = prefix.len() as u8;
            let (buf, len) = figure.suffix_mut();
            buf[..suffix.len()].copy_from_slice(suffix.as_bytes());
            *len = suffix.len() as u8;
            assert_eq!(figure.joins(), joins, "{prefix:?} {suffix:?}");
            assert_eq!(figure.prefix_bytes(), prefix.as_bytes());
            assert_eq!(figure.suffix_bytes(), suffix.as_bytes());
        }
    }

    #[test]
    fn in_marks_agrees_with_codes_of_for_every_char_and_rejects_bad_utf8() {
        let mut buf = [0_u8; AFFIX_MAX];
        for c in '\0'..=char::MAX {
            let len = c.encode_utf8(&mut buf).len();
            assert_eq!(
                in_marks(&buf, len),
                codes::of(c).is_some(),
                "char U+{:04X}",
                u32::from(c),
            );
        }
        // Multi-byte marks combined with other marks and non-marks, plus
        // truncated or invalid UTF-8 sequences.
        for (bytes, expected) in [
            (b"".as_slice(), true),
            ("-\u{a0}\u{202f}\u{2019}\u{2212}%".as_bytes(), true),
            ("\u{a0}$".as_bytes(), false),
            ("\u{202f}$US".as_bytes(), false),
            (&[0xc2][..], false),
            (&[0xc2, 0xa1][..], false),
            (&[0xe2][..], false),
            (&[0xe2, 0x80][..], false),
            (&[0xe2, 0x80, 0x80][..], false),
            (&[0xe2, 0x88, 0x91][..], false),
            (&[0xff][..], false),
        ] {
            buf = [0_u8; AFFIX_MAX];
            buf[..bytes.len()].copy_from_slice(bytes);
            assert_eq!(in_marks(&buf, bytes.len()), expected, "{bytes:02x?}");
        }
        assert!(!in_marks(&[b'-'; AFFIX_MAX], AFFIX_MAX + 1));
    }

    #[test]
    fn codes_round_trip() {
        for c in [
            '.', ',', '\'', ' ', '\u{a0}', '\u{202f}', '\u{2019}', '\u{2212}',
        ] {
            let code = codes::of(c).unwrap();
            assert_eq!(codes::mark(code), Some(c));
        }
        assert_eq!(codes::of('€'), None);
        assert_eq!(codes::of('5'), None);
        assert_eq!(codes::mark(b'5'), None);
    }

    #[test]
    fn digit_systems_write_their_digits_and_marks() {
        let arab = DigitSystem::from_zero('\u{660}').unwrap();
        assert_eq!(arab.char(b'7'), '\u{667}');
        assert_eq!(arab.char(b'.'), '.');
        let arab = arab.with_arabic_marks();
        assert_eq!((arab.char(b'.'), arab.char(b',')), ('\u{66b}', '\u{66c}'));
        assert!(!arab.is_latin() && arab.arabic_marks());
        let deva = DigitSystem::from_zero('\u{966}').unwrap();
        assert_eq!(deva.char(b'9'), '\u{96f}');
        assert_eq!(deva.char(codes::NBSP), '\u{a0}');
        assert_eq!(DigitSystem::from_zero('A'), None);
        assert!(DigitSystem::LATIN.is_latin());
        // Every zero starts ten digits.
        for zero in ZEROS {
            let nine = char::from_u32(u32::from(zero) + 9).unwrap();
            assert!(nine.is_numeric(), "{zero:?}");
        }
    }

    #[test]
    fn the_placeholder_writes_two_dashes() {
        assert_eq!(Figure::PLACEHOLDER.to_string(), "--");
        assert_eq!(Figure::PLACEHOLDER.body(), b"--");
    }
}
