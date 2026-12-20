//! Axis labels in the locale: a value tick as a [`Figure`], a date tick or
//! a category's label as [`DateText`], both on the stack.
//!
//! Every tick of a value axis is written at the same decimals, from its
//! [`NiceTicks`], so the labels line up and none rounds: money at the
//! currency's minor digits unless every tick is whole (`$0.50`, never
//! `$0.5`), a percentage at the ticks' decimals less two.
//!
//! **Drawn with zero shaping.** A value is drawn as the pieces
//! [`Split`] cuts it into: each run of the numeric alphabet (digits, `.`,
//! `,`, `-`, `+`, `%`, `:`, `(`, `)`, the space) from the window's numeric
//! table, which never shapes; each other piece (a currency sign, a
//! no-break space that groups, a minus sign the table does not hold) as a
//! short text from a small set, shaped once and a cache hit after. So an
//! axis that changes its ticks during a live resize shapes nothing, in
//! every locale whose digits are ASCII. Names (a category's, a stack's)
//! are the only chart text that shapes, once each.

use kui_core::layout::{Align, Align2};
use kui_core::numeric::{MAX_NUM_BYTES, Num, NumBuf};
use kui_core::phase::{MeasureCx, PaintCx};
use kui_locale::{
    CivilDate, CivilDateTime, Currency, DateForm, DateText, Figure, Fixed, Fmt, Locale, UTF8_MAX,
    codes,
};
use kui_records::Paint;
use kui_text::StyleId;

use crate::data::CatLabel;
use crate::ticks::{DateTicks, NiceTicks};

/// What a value axis counts, and so how its labels are written.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Unit {
    /// A plain number (`1,250`).
    Number,
    /// Money in a currency (`$1,250`, `1.250 €`).
    Money(Currency),
    /// A ratio shown in hundredths (`0.25` is `25%`).
    Percent,
    /// A number in thousands, millions and up where the locale writes them
    /// so (`250K`, `1.25M`), else the full grouped number. For money, put
    /// the currency in the axis's title.
    Compact,
}

/// Value tick `v` of `ticks`, as `loc` writes `unit`: the figure's body is
/// what the numeric path draws, its prefix and suffix the sign, currency
/// and percent sign.
///
/// The decimals come from the tick set, not from `v`: a number shows
/// `ticks.decimals`; money 0 when every tick is whole, else the larger of
/// that and the currency's minor digits; a percentage two fewer than the
/// ratio's; a compact value as many as show the step in the value's own
/// thousands (`750K`, `1.25M`), so no tick rounds. A value with more
/// decimals than the ticks (not a tick) is rounded half-even.
#[must_use]
pub fn value(v: Fixed, ticks: &NiceTicks, unit: Unit, loc: &Locale) -> Figure {
    let d = ticks.decimals;
    let fmt = match unit {
        Unit::Number => Fmt::number(v).decimals(d, d),
        Unit::Money(currency) => {
            let n = if d == 0 {
                0
            } else {
                d.max(loc.currency_digits(currency))
            };
            Fmt::money(v, currency).decimals(n, n)
        }
        Unit::Percent => {
            let n = d.saturating_sub(2);
            Fmt::percent(v).decimals(n, n)
        }
        Unit::Compact => {
            let n = compact_decimals(v, ticks, loc);
            Fmt::compact(v).decimals(n, n)
        }
    };
    fmt.figure(loc)
}

/// `v` as `loc` writes `unit`, exactly, for a readout: at its own decimals,
/// money at the currency's minor digits at least, a percentage at two
/// fewer, and a compact unit as the whole grouped number.
#[must_use]
pub fn exact(v: Fixed, unit: Unit, loc: &Locale) -> Figure {
    let d = v.scale;
    let fmt = match unit {
        Unit::Number | Unit::Compact => Fmt::number(v).decimals(d, d),
        Unit::Money(currency) => {
            let n = d.max(loc.currency_digits(currency));
            Fmt::money(v, currency).decimals(n, n)
        }
        Unit::Percent => {
            let n = d.saturating_sub(2);
            Fmt::percent(v).decimals(n, n)
        }
    };
    fmt.figure(loc)
}

/// The decimals a compact tick needs to show the step exactly in the
/// tick's own thousands: `d + 3k` less the step's trailing zeros, where `k`
/// counts the thousands as the locale's compact form does. Just `d` where
/// the locale writes no compact form.
fn compact_decimals(v: Fixed, ticks: &NiceTicks, loc: &Locale) -> u8 {
    let d = ticks.decimals;
    if loc.compact_suffixes().is_none() || v.scale > kui_locale::MAX_SCALE {
        return d;
    }
    let whole = v.raw.unsigned_abs() / 10_u64.pow(u32::from(v.scale));
    let mut k = 0_u8;
    while k < 4 && u128::from(whole) >= 1000_u128.pow(u32::from(k) + 1) {
        k += 1;
    }
    let mut step = ticks.step.raw.unsigned_abs();
    let mut zeros = 0_u8;
    while step != 0 && step.is_multiple_of(10) {
        step /= 10;
        zeros += 1;
    }
    (d + 3 * k).saturating_sub(zeros)
}

/// `day` in `form`, as `loc` writes it.
#[must_use]
pub fn date(day: CivilDate, form: DateForm, loc: &Locale) -> DateText {
    match CivilDateTime::new(day, 0, 0, 0, 0) {
        Some(at) => kui_locale::date(at, form, loc),
        None => DateText::EMPTY,
    }
}

/// Date tick `i` of `ticks`, in the form its place asks
/// ([`DateTicks::form`]: the year shows on the first tick and where it
/// changes); `None` past the ticks.
#[must_use]
pub fn date_tick(ticks: &DateTicks, i: usize, loc: &Locale) -> Option<DateText> {
    ticks.day(i).map(|day| date(day, ticks.form(i), loc))
}

/// A category's or a stack's label: a name as the app gave it, a month in
/// the locale's month and year (`Mar 2026`), a day in its month and day
/// (`Mar 14`).
#[must_use]
pub fn cat(label: &CatLabel, loc: &Locale) -> DateText {
    match label {
        CatLabel::Text(name) => DateText::new(name.as_str()).unwrap_or(DateText::EMPTY),
        CatLabel::Month(month) => date(month.first_day(), DateForm::YearMonth, loc),
        CatLabel::Day(day) => date(*day, DateForm::MonthDay, loc),
    }
}

/// The most pieces [`Split`] cuts a figure into; a figure that would need
/// more is drawn as one text.
pub const MAX_PIECES: usize = 16;

/// One piece of a figure as drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Piece<'a> {
    /// A run of the numeric alphabet, drawn from the numeric table: no
    /// shaping.
    Num(&'a [u8]),
    /// A short text from a small set (a currency sign, a grouping mark the
    /// table does not hold), shaped once.
    Text(&'a str),
}

/// A piece's place in [`Split`]'s bytes.
#[derive(Clone, Copy, Default)]
struct Span {
    start: u8,
    len: u8,
    num: bool,
}

/// A figure cut into the pieces it is drawn in, on the stack: runs of the
/// numeric alphabet and the texts between them, in drawing order.
///
/// An affix's characters in the alphabet (a `-` sign, a `%`, a space)
/// join the run beside them; the rest (a currency sign) are texts. A
/// figure in digits that are not ASCII, or one that would need more than
/// [`MAX_PIECES`] pieces, is one text, shaped once per value: no locale
/// KUI captures does the latter.
#[derive(Clone, Copy)]
pub struct Split {
    bytes: [u8; UTF8_MAX],
    spans: [Span; MAX_PIECES],
    len: u8,
    used: u8,
}

impl Split {
    /// No piece.
    pub const EMPTY: Self = Self {
        bytes: [0; UTF8_MAX],
        spans: [Span {
            start: 0,
            len: 0,
            num: false,
        }; MAX_PIECES],
        len: 0,
        used: 0,
    };

    /// `fig`'s pieces.
    #[must_use]
    pub fn of(fig: &Figure) -> Self {
        let mut split = Self::EMPTY;
        if fig.digits().is_latin() && split.cut(fig).is_some() {
            return split;
        }
        let mut out = [0; UTF8_MAX];
        let text = fig.write_utf8(&mut out);
        split.len = 0;
        split.used = 0;
        let _ = split.push(text.as_bytes(), false);
        split
    }

    /// Cuts `fig`; `None` past [`MAX_PIECES`] pieces.
    fn cut(&mut self, fig: &Figure) -> Option<()> {
        let mut run = Run::default();
        self.affix(fig.prefix(), &mut run)?;
        for &code in fig.body() {
            if in_alphabet(code) {
                self.extend(&mut run, code)?;
            } else {
                self.flush(&mut run)?;
                if code.is_ascii() {
                    self.push(&[code], false)?;
                } else {
                    self.push(mark(code)?.as_bytes(), false)?;
                }
            }
        }
        self.affix(fig.suffix(), &mut run)?;
        self.flush(&mut run)
    }

    /// An affix: its characters in the alphabet onto the run, each stretch
    /// of others (a currency sign) a text of its own.
    fn affix(&mut self, affix: &str, run: &mut Run) -> Option<()> {
        let mut text: Option<usize> = None;
        for (i, ch) in affix.char_indices() {
            match u8::try_from(ch).ok().filter(|&b| in_alphabet(b)) {
                Some(b) => {
                    if let Some(start) = text.take() {
                        self.flush(run)?;
                        self.push(&affix.as_bytes()[start..i], false)?;
                    }
                    self.extend(run, b)?;
                }
                None if text.is_none() => text = Some(i),
                None => {}
            }
        }
        if let Some(start) = text {
            self.flush(run)?;
            self.push(&affix.as_bytes()[start..], false)?;
        }
        Some(())
    }

    /// `b` onto the run, flushing it first when it is full.
    fn extend(&mut self, run: &mut Run, b: u8) -> Option<()> {
        if usize::from(run.len) == MAX_NUM_BYTES {
            self.flush(run)?;
        }
        run.bytes[usize::from(run.len)] = b;
        run.len += 1;
        Some(())
    }

    /// The run as a piece, if it holds anything.
    fn flush(&mut self, run: &mut Run) -> Option<()> {
        if run.len == 0 {
            return Some(());
        }
        let len = usize::from(run.len);
        run.len = 0;
        let bytes = run.bytes;
        self.push(&bytes[..len], true)
    }

    /// `bytes` as a piece.
    fn push(&mut self, bytes: &[u8], num: bool) -> Option<()> {
        let at = usize::from(self.used);
        let n = usize::from(self.len);
        if n == MAX_PIECES || at + bytes.len() > UTF8_MAX {
            return None;
        }
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
        self.spans[n] = Span {
            start: u8::try_from(at).ok()?,
            len: u8::try_from(bytes.len()).ok()?,
            num,
        };
        self.len += 1;
        self.used = u8::try_from(at + bytes.len()).ok()?;
        Some(())
    }

    /// How many pieces.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether there is no piece (an empty figure).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Piece `i`.
    #[must_use]
    pub fn get(&self, i: usize) -> Option<Piece<'_>> {
        let span = *self.spans[..self.len()].get(i)?;
        let bytes = &self.bytes[usize::from(span.start)..][..usize::from(span.len)];
        Some(if span.num {
            Piece::Num(bytes)
        } else {
            Piece::Text(std::str::from_utf8(bytes).unwrap_or_default())
        })
    }

    /// Every piece, in drawing order.
    #[must_use = "an iterator does nothing unless walked"]
    pub fn iter(&self) -> impl Iterator<Item = Piece<'_>> {
        (0..self.len()).filter_map(|i| self.get(i))
    }
}

/// A numeric run being gathered.
struct Run {
    bytes: [u8; MAX_NUM_BYTES],
    len: u8,
}

impl Default for Run {
    fn default() -> Self {
        Self {
            bytes: [0; MAX_NUM_BYTES],
            len: 0,
        }
    }
}

/// Bitmask of [`kui_text::ALPHABET`]: every byte in the alphabet is under
/// 64, so membership is a single shift-and-test independent of rodata
/// alignment (unlike `ALPHABET.contains(&b)`, whose `memchr` falls out of
/// its word path whenever the 19-byte constant lands off an 8-byte
/// boundary).
const ALPHABET_MASK: u64 = {
    let mut mask = 0_u64;
    let mut i = 0;
    while i < kui_text::ALPHABET.len() {
        let b = kui_text::ALPHABET[i];
        assert!(b < 64, "kui_text::ALPHABET byte fits in a u64 bitmask");
        mask |= 1_u64 << b;
        i += 1;
    }
    mask
};

/// Whether the numeric table draws `b`.
#[inline]
const fn in_alphabet(b: u8) -> bool {
    b < 64 && (ALPHABET_MASK & (1_u64 << b)) != 0
}

/// The text of a body's mark code past ASCII; `None` for a code that is
/// no mark.
const fn mark(code: u8) -> Option<&'static str> {
    match code {
        codes::NBSP => Some("\u{a0}"),
        codes::NNBSP => Some("\u{202f}"),
        codes::RSQUO => Some("\u{2019}"),
        codes::MINUS => Some("\u{2212}"),
        _ => None,
    }
}

/// A figure laid out: each piece's width and the whole width, in points,
/// as [`measure`] measured them, for [`draw`] to place the pieces with.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Laid {
    widths: [f32; MAX_PIECES],
    /// The whole figure's width.
    pub width: f32,
    /// The tallest piece's height.
    pub height: f32,
}

impl Laid {
    /// Nothing laid out.
    pub const ZERO: Self = Self {
        widths: [0.0; MAX_PIECES],
        width: 0.0,
        height: 0.0,
    };
}

/// Measures `split`'s pieces in `style`: the numeric runs from the numeric
/// table (no shaping once it has landed), the texts from the shape cache.
pub fn measure(cx: &mut MeasureCx<'_>, split: &Split, style: StyleId) -> Laid {
    let mut laid = Laid::default();
    for (i, piece) in split.iter().enumerate() {
        let size = match piece {
            Piece::Num(bytes) => match NumBuf::from_ascii(bytes) {
                Some(buf) => cx.numeric(Num::from_buf(buf), style).size,
                None => {
                    cx.text(std::str::from_utf8(bytes).unwrap_or_default(), style)
                        .size
                }
            },
            Piece::Text(text) => cx.text(text, style).size,
        };
        laid.widths[i] = size.width;
        laid.width += size.width;
        laid.height = laid.height.max(size.height);
    }
    laid
}

/// Draws `split`, laid out as `laid`, with its right edge at `right` and
/// centred on `y`, in `style` and `paint`.
pub fn draw(
    cx: &mut PaintCx<'_>,
    split: &Split,
    laid: &Laid,
    [right, y]: [f32; 2],
    style: StyleId,
    paint: Paint,
) {
    let align = Align2::new(Align::Min, Align::Center);
    let mut x = right - laid.width;
    for (i, piece) in split.iter().enumerate() {
        match piece {
            Piece::Num(bytes) => match NumBuf::from_ascii(bytes) {
                Some(buf) => cx.numeric([x, y], Num::from_buf(buf), style, align, paint),
                None => cx.text_str_unbounded(
                    [x, y],
                    std::str::from_utf8(bytes).unwrap_or_default(),
                    style,
                    align,
                    paint,
                ),
            },
            Piece::Text(text) => cx.text_str_unbounded([x, y], text, style, align, paint),
        }
        x += laid.widths[i];
    }
}

/// The most texts [`Advances`] holds the widths of.
pub const MAX_TEXTS: usize = 8;

/// The longest text [`Advances`] holds a width for, in bytes: an affix.
const TEXT_MAX: usize = 24;

/// What a Paint lays a figure out with, measured once in a Measure.
///
/// It holds the advance of each character of the numeric alphabet, and the
/// widths of the few texts a unit's figures carry in a locale (a currency
/// sign, a grouping mark). [`Self::lay`] then lays any figure out with no
/// measuring: a hover readout's values, which change with every category,
/// are placed by sums.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Advances {
    num: [f32; kui_text::ALPHABET.len()],
    texts: [([u8; TEXT_MAX], u8, f32); MAX_TEXTS],
    count: u8,
    height: f32,
}

impl Advances {
    /// Nothing measured: every piece is 0 wide.
    pub const NONE: Self = Self {
        num: [0.0; kui_text::ALPHABET.len()],
        texts: [([0; TEXT_MAX], 0, 0.0); MAX_TEXTS],
        count: 0,
        height: 0.0,
    };

    /// Measures, in `style`, each character of the numeric alphabet and the
    /// text pieces of `samples` (the first [`MAX_TEXTS`] distinct ones).
    pub fn measure<'a>(
        cx: &mut MeasureCx<'_>,
        style: StyleId,
        samples: impl IntoIterator<Item = &'a Split>,
    ) -> Self {
        let mut out = Self::NONE;
        for (adv, &b) in out.num.iter_mut().zip(&kui_text::ALPHABET) {
            let size = match NumBuf::from_ascii(&[b]) {
                Some(buf) => cx.numeric(Num::from_buf(buf), style).size,
                None => {
                    cx.text(std::str::from_utf8(&[b]).unwrap_or_default(), style)
                        .size
                }
            };
            *adv = size.width;
            out.height = out.height.max(size.height);
        }
        for split in samples {
            for piece in split.iter() {
                let Piece::Text(text) = piece else {
                    continue;
                };
                if usize::from(out.count) == MAX_TEXTS
                    || text.len() > TEXT_MAX
                    || out.text(text).is_some()
                {
                    continue;
                }
                let size = cx.text(text, style).size;
                let mut bytes = [0; TEXT_MAX];
                bytes[..text.len()].copy_from_slice(text.as_bytes());
                out.texts[usize::from(out.count)] = (bytes, text.len() as u8, size.width);
                out.count += 1;
                out.height = out.height.max(size.height);
            }
        }
        out
    }

    /// The width of `text` if it was measured.
    fn text(&self, text: &str) -> Option<f32> {
        self.texts[..usize::from(self.count)]
            .iter()
            .find(|(bytes, len, _)| &bytes[..usize::from(*len)] == text.as_bytes())
            .map(|&(_, _, width)| width)
    }

    /// The tallest piece's height.
    #[must_use]
    pub const fn height(&self) -> f32 {
        self.height
    }

    /// `split` laid out by sums of the measured advances. A text that was
    /// not measured counts a zero's advance a character.
    #[must_use]
    pub fn lay(&self, split: &Split) -> Laid {
        let zero = self.num[0];
        let mut laid = Laid {
            height: self.height,
            ..Laid::default()
        };
        for (i, piece) in split.iter().enumerate() {
            let width = match piece {
                Piece::Num(bytes) => bytes
                    .iter()
                    .map(|b| {
                        let at = kui_text::ALPHABET.iter().position(|a| a == b);
                        at.map_or(zero, |at| self.num[at])
                    })
                    .sum(),
                Piece::Text(text) => self
                    .text(text)
                    .unwrap_or_else(|| zero * text.chars().count() as f32),
            };
            laid.widths[i] = width;
            laid.width += width;
        }
        laid
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;
    use kui_locale::testing::fixture;

    fn locale(id: &str) -> Locale {
        Locale::from_raw(&fixture(id).raw).0
    }

    fn pieces(fig: &Figure) -> Vec<String> {
        Split::of(fig)
            .iter()
            .map(|p| match p {
                Piece::Num(b) => format!("#{}", std::str::from_utf8(b).unwrap()),
                Piece::Text(t) => format!("t{t}"),
            })
            .collect()
    }

    #[test]
    fn values_split_into_numeric_runs_and_short_texts() {
        let usd = Currency::code(*b"USD");
        let eur = Currency::code(*b"EUR");
        let us = locale("en_US");
        // The sign joins the run; the currency sign is a text.
        let fig = Fmt::money(Fixed::new(-125_050, 2), usd).figure(&us);
        assert_eq!(fig.to_string(), "-$1,250.50");
        assert_eq!(pieces(&fig), ["#-", "t$", "#1,250.50"]);
        let fig = Fmt::number(Fixed::new(125_000, 2))
            .decimals(2, 2)
            .figure(&us);
        assert_eq!(pieces(&fig), ["#1,250.00"]);
        let fig = Fmt::percent(Fixed::new(25, 2)).figure(&us);
        assert_eq!(pieces(&fig), ["#25%"]);
        // fr_FR groups with a narrow no-break space and puts the euro after.
        let fr = locale("fr_FR");
        let fig = Fmt::money(Fixed::new(125_050, 2), eur).figure(&fr);
        let all: String = pieces(&fig).iter().map(|p| &p[1..]).collect();
        assert_eq!(all, fig.to_string(), "the pieces write the figure");
        assert!(
            pieces(&fig).iter().any(|p| p == "t\u{202f}"),
            "{:?}",
            pieces(&fig)
        );
        assert!(pieces(&fig).iter().filter(|p| p.starts_with('#')).count() >= 2);
    }

    #[test]
    fn in_alphabet_matches_kui_text_alphabet_for_every_byte() {
        for b in 0..=u8::MAX {
            assert_eq!(
                in_alphabet(b),
                kui_text::ALPHABET.contains(&b),
                "byte {b:#04x}",
            );
        }
    }

    #[test]
    fn every_locale_s_pieces_write_its_figure() {
        let usd = Currency::code(*b"USD");
        for id in [
            "en_US", "de_DE", "fr_FR", "de_CH", "sv_SE", "fi_FI", "ar_EG", "en_IN",
        ] {
            let loc = locale(id);
            for raw in [0_i64, 5, -5, 125_050, -98_765_432_100] {
                for fig in [
                    Fmt::money(Fixed::new(raw, 2), usd).figure(&loc),
                    Fmt::number(Fixed::new(raw, 2)).decimals(2, 2).figure(&loc),
                ] {
                    let split = Split::of(&fig);
                    let all: String = split
                        .iter()
                        .map(|p| match p {
                            Piece::Num(b) => std::str::from_utf8(b).unwrap().to_owned(),
                            Piece::Text(t) => t.to_owned(),
                        })
                        .collect();
                    assert_eq!(all, fig.to_string(), "{id} {raw}");
                    assert!(!split.is_empty());
                    if fig.digits().is_latin() {
                        // Every digit is drawn by the table.
                        for p in split.iter() {
                            if let Piece::Text(t) = p {
                                assert!(!t.bytes().any(|b| b.is_ascii_digit()), "{id}: {t}");
                            }
                        }
                    }
                }
            }
        }
    }
}
