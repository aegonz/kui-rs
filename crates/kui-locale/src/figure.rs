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

/// The bit of a figure's digit byte that says its locale writes some
/// right-to-left text ([`digit_byte`]): without it no affix holds any, and
/// none is scanned. It travels in a byte each figure copies from its locale
/// anyway, so it costs formatting nothing.
const WRITES_RTL: u8 = 0x40;
const _: () = assert!(
    ZEROS.len() <= WRITES_RTL as usize && WRITES_RTL & ARABIC_MARKS == 0,
    "a digit system's id leaves the bit free"
);

/// The digit byte the figures of a locale hold: its digit system, and
/// whether `text`, everything the locale writes, holds right-to-left text.
/// Read once, as the locale is derived.
pub(crate) fn digit_byte(digits: DigitSystem, text: &str) -> u8 {
    let rtl = holds_rtl(text.as_bytes(), text.len());
    digits.0 | if rtl { WRITES_RTL } else { 0 }
}

/// [`digit_byte`] for `digits` in place of the system in `byte`, a locale's:
/// a date's figures write its digits without the Arabic marks.
pub(crate) const fn digit_byte_with(digits: DigitSystem, byte: u8) -> u8 {
    digits.0 | (byte & WRITES_RTL)
}

/// N'Ko's index in [`ZEROS`]: the one system whose digits are strong
/// right-to-left ([`DigitSystem::is_rtl`]).
const NKO: u8 = 3;
const _: () = assert!(ZEROS[NKO as usize] == '\u{7c0}', "N'Ko's zero");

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

    /// Whether the digits are themselves right-to-left (Bidi_Class R:
    /// N'Ko's). A body of them, like an affix of right-to-left text
    /// ([`Figure::has_rtl_affix`]), makes the bidi algorithm order the
    /// figure's parts. The other systems' digits are EN or AN, which keep a
    /// left-to-right figure left to right.
    #[must_use]
    pub const fn is_rtl(self) -> bool {
        self.0 & !ARABIC_MARKS == NKO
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
    /// The digit system's id, and [`WRITES_RTL`].
    digits: u8,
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

/// The byte at `at` of `bytes[..len]`, 0 past its end.
const fn byte_at(bytes: &[u8], len: usize, at: usize) -> u8 {
    if at < len { bytes[at] } else { 0 }
}

/// Whether `bytes[..len]` holds right-to-left text: a character of a
/// right-to-left block (Hebrew, Arabic, Syriac, Thaana, N'Ko, Samaritan,
/// Mandaic and their extensions, U+0590 to U+08FF; the Hebrew and Arabic
/// presentation forms; the right-to-left blocks past the BMP, U+10800 to
/// U+10FFF and U+1E800 to U+1EFFF) or a right-to-left mark, embedding,
/// override or isolate (U+200F, U+202B, U+202E, U+2067). Read on the UTF-8
/// bytes, with no decoding: a continuation byte (0x80 to 0xBF) is never one
/// of the lead bytes it looks for. A few code points of those blocks are
/// not strong right-to-left characters (Hebrew points, Arabic-Indic
/// digits); counting them costs a shape, never a wrong order.
const fn holds_rtl(bytes: &[u8], len: usize) -> bool {
    let len = if len < bytes.len() { len } else { bytes.len() };
    let mut i = 0;
    while i < len {
        // Every lead byte below is 0xD6 or more: most text ends here.
        if bytes[i] < 0xd6 {
            i += 1;
            continue;
        }
        let (b1, b2) = (byte_at(bytes, len, i + 1), byte_at(bytes, len, i + 2));
        let rtl = match bytes[i] {
            // U+0590..=U+07FF (U+061C ARABIC LETTER MARK too).
            0xd6 => b1 >= 0x90,
            0xd7..=0xdf => true,
            // U+0800..=U+08FF.
            0xe0 => matches!(b1, 0xa0..=0xa3),
            // U+200F, U+202B, U+202E; U+2067.
            0xe2 => (b1 == 0x80 && matches!(b2, 0x8f | 0xab | 0xae)) || (b1 == 0x81 && b2 == 0xa7),
            // U+FB1D..=U+FDFF; U+FE70..=U+FEFC.
            0xef => {
                (b1 == 0xac && b2 >= 0x9d)
                    || matches!(b1, 0xad..=0xb7 | 0xba)
                    || (b1 == 0xb9 && b2 >= 0xb0)
                    || (b1 == 0xbb && b2 <= 0xbc)
            }
            // U+10800..=U+10FFF; U+1E800..=U+1EFFF.
            0xf0 => matches!(b1, 0x90 | 0x9e) && b2 >= 0xa0,
            _ => false,
        };
        if rtl {
            return true;
        }
        i += 1;
    }
    false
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
            digits: DigitSystem::LATIN.0,
            decimal: 2,
        }
    };

    /// An empty figure the formatter fills, holding its locale's `digits`
    /// ([`digit_byte`]).
    pub(crate) const fn empty(digits: u8) -> Self {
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

    /// Whether the prefix or the suffix holds right-to-left text: a
    /// character of a right-to-left script's blocks (Hebrew, Arabic,
    /// Syriac, Thaana, N'Ko and the others from U+0590 to U+08FF, the
    /// Hebrew and Arabic presentation forms, and their supplementary
    /// blocks) or a right-to-left control (RLM, RLE, RLO, RLI). That is a
    /// superset of the strong right-to-left characters: a neutral in those
    /// blocks (U+066A ARABIC PERCENT SIGN) counts too, which costs a figure
    /// a shape and never its order. ar_EG writes its sign `ALM -`, its
    /// percent sign `٪ ALM`, an RLM before its money and an Arabic currency
    /// or day period. Such a figure is ordered by the bidi algorithm as one
    /// text (UAX #9: ar_EG's minus lands right of the digits, its percent
    /// sign and currency left of them), so what draws it shapes it whole
    /// rather than its parts apart. An affix that [`Self::joins`] is
    /// written in marks, never right-to-left.
    ///
    /// A figure of a locale that writes no right-to-left text at all
    /// answers with one bit test; only another's affixes are scanned.
    #[inline]
    #[must_use]
    pub const fn has_rtl_affix(&self) -> bool {
        debug_assert!(
            self.digits & WRITES_RTL != 0 || !self.scan_affixes(),
            "an affix holds right-to-left text its locale does not write"
        );
        self.digits & WRITES_RTL != 0 && self.scan_affixes()
    }

    /// Whether an affix's bytes hold right-to-left text.
    #[cold]
    #[inline(never)]
    const fn scan_affixes(&self) -> bool {
        holds_rtl(&self.prefix, self.prefix_len as usize)
            || holds_rtl(&self.suffix, self.suffix_len as usize)
    }

    /// The digit system the body's codes are written in.
    #[must_use]
    pub const fn digits(&self) -> DigitSystem {
        DigitSystem(self.digits & !WRITES_RTL)
    }

    /// The index of the decimal mark in the body, or the body's length when
    /// it has none: where decimal alignment lines figures up.
    #[must_use]
    pub const fn decimal_at(&self) -> usize {
        self.decimal as usize
    }

    /// Where the decimal mark starts in the text [`Self::write_utf8`]
    /// writes, in bytes; where the body ends when it has none.
    #[must_use]
    pub fn decimal_byte(&self) -> usize {
        let before = &self.body()[..self.decimal_at().min(self.body().len())];
        let body: usize = before
            .iter()
            .map(|&code| self.digits().char(code).len_utf8())
            .sum();
        self.prefix_bytes().len() + body
    }

    /// The figure as the locale writes it, in `out`: the parts copied as
    /// bytes, checked once as a whole.
    pub fn write_utf8<'b>(&self, out: &'b mut [u8; UTF8_MAX]) -> &'b str {
        let mut len = 0;
        let prefix = self.prefix_bytes();
        out[..prefix.len()].copy_from_slice(prefix);
        len += prefix.len();
        for &code in self.body() {
            len += self.digits().char(code).encode_utf8(&mut out[len..]).len();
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
            && self.digits() == other.digits()
            && self.decimal == other.decimal
    }
}

impl Eq for Figure {}

impl std::hash::Hash for Figure {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.body().hash(state);
        self.prefix_bytes().hash(state);
        self.suffix_bytes().hash(state);
        self.digits().hash(state);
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
        let mut figure = Figure::empty(DigitSystem::LATIN.0);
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

    /// The right-to-left blocks and controls `holds_rtl` counts, by code
    /// point: the reference the byte scan is held to.
    fn rtl_reference(c: char) -> bool {
        matches!(
            u32::from(c),
            0x0590..=0x08ff
                | 0x200f
                | 0x202b
                | 0x202e
                | 0x2067
                | 0xfb1d..=0xfdff
                | 0xfe70..=0xfefc
                | 0x1_0800..=0x1_0fff
                | 0x1_e800..=0x1_efff
        )
    }

    #[test]
    fn holds_rtl_agrees_with_its_blocks_for_every_char() {
        for c in '\0'..=char::MAX {
            let mut buf = [0_u8; AFFIX_MAX];
            let len = c.encode_utf8(&mut buf).len();
            assert_eq!(
                holds_rtl(&buf, len),
                rtl_reference(c),
                "char U+{:04X}",
                u32::from(c),
            );
            // Behind marks and Latin text, and cut short: a lead byte whose
            // continuation is past the length reads nothing past it.
            let mut text = [0_u8; AFFIX_MAX];
            let head = "-\u{a0}CHF ".as_bytes();
            text[..head.len()].copy_from_slice(head);
            let at = head.len();
            text[at..at + len].copy_from_slice(&buf[..len]);
            assert_eq!(holds_rtl(&text, at + len), rtl_reference(c));
            assert!(!holds_rtl(&text, at), "U+{:04X}", u32::from(c));
            if len > 1 {
                assert_eq!(
                    holds_rtl(&text, at + 1),
                    matches!(buf[0], 0xd7..=0xdf),
                    "U+{:04X} cut after its lead byte",
                    u32::from(c)
                );
            }
        }
        assert!(!holds_rtl(&[0xd8; AFFIX_MAX], 0));
        assert!(holds_rtl(&[0xd8; AFFIX_MAX], AFFIX_MAX + 1));
    }

    #[test]
    fn a_figure_knows_its_right_to_left_affixes() {
        use crate::testing::{FIXTURE_IDS, fixture};
        use crate::{Currency, Fixed, Fmt, Locale};
        for id in FIXTURE_IDS {
            let loc = Locale::from_raw(&fixture(id).raw).0;
            let arabic = id.starts_with("ar_");
            let own = loc.currency();
            for (what, fmt, rtl) in [
                ("positive", Fmt::number(Fixed::new(12_345, 1)), false),
                ("negative", Fmt::number(Fixed::new(-12_345, 1)), arabic),
                ("percent", Fmt::percent(Fixed::new(1_234, 4)), arabic),
                ("money", Fmt::money(Fixed::new(123_456, 2), own), arabic),
                (
                    "USD",
                    Fmt::money(Fixed::new(-123_456, 2), Currency::code(*b"USD")),
                    arabic,
                ),
            ] {
                let figure = fmt.figure(&loc);
                assert_eq!(figure.has_rtl_affix(), rtl, "{id} {what}: {figure:?}");
                if figure.has_rtl_affix() {
                    assert_ne!(figure.joins(), [true, true], "{id} {what}");
                }
            }
        }
        assert!(!Figure::PLACEHOLDER.has_rtl_affix());
    }

    /// Only a locale that writes right-to-left text has its figures'
    /// affixes scanned: every other's answer with one bit, which is all a
    /// frame of their amounts pays. The bit changes neither what the figure
    /// says of its digits nor what it equals.
    #[test]
    fn only_a_right_to_left_locale_has_its_affixes_scanned() {
        use crate::testing::{FIXTURE_IDS, fixture};
        use crate::{Fixed, Fmt, Locale};
        for id in FIXTURE_IDS {
            let loc = Locale::from_raw(&fixture(id).raw).0;
            let figure = Fmt::money(Fixed::new(123_456, 2), loc.currency()).figure(&loc);
            assert_eq!(
                figure.digits & WRITES_RTL != 0,
                id.starts_with("ar_"),
                "{id}"
            );
            assert_eq!(figure.digits(), loc.digits(), "{id}");
            let mut other = figure;
            other.digits ^= WRITES_RTL;
            assert_eq!(figure, other, "{id}: the bit is no part of the text");
            assert_eq!(hash(&figure), hash(&other), "{id}: nor of its hash");
        }
        assert_eq!(Locale::ascii().figure_digits(), 0);
    }

    fn hash(figure: &Figure) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        figure.hash(&mut hasher);
        hasher.finish()
    }

    /// Any one text of a locale sets the bit: each alone, in a locale that
    /// writes no other right-to-left text, so a scan that misses one of
    /// them is seen.
    #[test]
    fn right_to_left_text_from_any_source_is_found() {
        use crate::testing::fixture;
        use crate::{
            CivilDate, CivilDateTime, Currency, DateForm, Fixed, Fmt, Locale, NumberStyle, Sign,
            date_figure,
        };
        let alef = "\u{5d0}";
        let ils = Currency::code(*b"ILS");
        let (number, money) = (
            Fmt::number(Fixed::new(-12, 0)),
            Fmt::money(Fixed::new(1, 0), ils),
        );
        for (what, builder, fmt) in [
            ("minus", Locale::builder().signs("\u{200f}-", "+"), number),
            (
                "plus",
                Locale::builder().signs("-", "\u{200f}+"),
                Fmt::number(Fixed::new(12, 0)).sign(Sign::Always),
            ),
            (
                "affix",
                Locale::builder().affixes(NumberStyle::Decimal, ["", ""], ["-", alef]),
                number,
            ),
            (
                "symbol",
                Locale::builder().add_currency(ils, alef, 2, [false, false]),
                money,
            ),
            (
                "compact letter",
                Locale::builder().compact(Some([alef; 4])),
                Fmt::compact(Fixed::new(12_000, 0)),
            ),
        ] {
            assert!(fmt.figure(&builder.build().0).has_rtl_affix(), "{what}");
        }
        let at = CivilDate::new(2026, 3, 14).and_then(|day| CivilDateTime::new(day, 15, 9, 0, 0));
        let at = at.expect("an afternoon");
        let mut raw = fixture("en_US").raw;
        raw.pm = "\u{645}".to_owned();
        let time = date_figure(at, DateForm::Time, &Locale::from_raw(&raw).0);
        assert!(time.expect("a time").has_rtl_affix(), "day period");
        // A date's figures write the digits without the Arabic marks.
        let ar = Locale::from_raw(&fixture("ar_EG").raw).0;
        let time = date_figure(at, DateForm::Time, &ar).expect("a time");
        assert_eq!(Some(time.digits()), DigitSystem::from_zero('\u{660}'));
    }

    /// The digit zeros whose Bidi_Class is R or AL (UnicodeData.txt): N'Ko
    /// and Adlam. Every other decimal digit is EN or AN.
    const RTL_ZEROS: [char; 2] = ['\u{7c0}', '\u{1e950}'];

    #[test]
    fn a_digit_system_knows_its_right_to_left_digits() {
        for zero in ZEROS {
            let digits = DigitSystem::from_zero(zero).expect("a zero KUI writes");
            let rtl = RTL_ZEROS.contains(&zero);
            assert_eq!(digits.is_rtl(), rtl, "{zero:?}");
            assert_eq!(digits.with_arabic_marks().is_rtl(), rtl, "{zero:?}");
        }
        assert!(!DigitSystem::LATIN.is_rtl());
    }

    #[test]
    fn the_decimal_byte_is_where_the_written_decimal_mark_starts() {
        use crate::testing::fixture;
        use crate::{Currency, Fixed, Fmt, Locale};
        for (id, fmt, mark) in [
            ("en_US", Fmt::number(Fixed::new(-12_345, 1)), Some('.')),
            (
                "ar_EG",
                Fmt::number(Fixed::new(-12_345, 1)),
                Some('\u{66b}'),
            ),
            (
                "ar_EG",
                Fmt::money(Fixed::new(123_456, 2), Currency::code(*b"EGP")),
                Some('\u{66b}'),
            ),
            ("fr_FR", Fmt::percent(Fixed::new(1_234, 4)), Some(',')),
            ("ar_EG", Fmt::number(Fixed::new(-12, 0)), None),
            ("en_US", Fmt::percent(Fixed::new(12, 2)), None),
        ] {
            let figure = fmt.figure(&Locale::from_raw(&fixture(id).raw).0);
            let mut out = [0; UTF8_MAX];
            let text = figure.write_utf8(&mut out);
            let at = figure.decimal_byte();
            match mark {
                Some(mark) => assert!(text[at..].starts_with(mark), "{id} {text:?} {at}"),
                None => assert_eq!(
                    at,
                    text.len() - figure.suffix_bytes().len(),
                    "{id} {text:?}: the body's end"
                ),
            }
        }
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
