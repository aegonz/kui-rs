//! [`Fmt`]: one `Copy` description of a formatted number, written into a
//! [`Figure`] with no allocation, no float and no lock.
//!
//! The steps (§3.5 of the design note): choose the decimals shown; round
//! exactly, on `i64` (`i128` for a compact value's thousands), half-even
//! unless told otherwise; write the body right
//! to left with the style's grouping; pick the affixes, putting the
//! currency in the `¤` slot with U+00A0 between a letter edge and a digit.
//! A value that rounds to zero shows no minus.

use std::cmp::Ordering;

use crate::facts::{Affix, Currency, Entry, Locale, Style};
use crate::figure::{AFFIX_MAX, BODY_MAX, Figure};
use crate::fixed::POW10;
use crate::raw::NumberStyle;
use crate::{Fixed, MAX_SCALE};

/// Which sign a number shows.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Sign {
    /// A minus on a negative number, nothing on the rest.
    #[default]
    Negative,
    /// A minus or a plus, zero with a plus.
    Always,
    /// No sign: the magnitude.
    Never,
}

/// How a number with more decimals than it shows is rounded.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Round {
    /// To the nearest, a tie to the even digit (2.125 → 2.12, 2.135 →
    /// 2.14): the OS's default.
    #[default]
    HalfEven,
    /// To the nearest, a tie away from zero.
    HalfUp,
    /// Toward zero.
    Down,
    /// Away from zero.
    Up,
}

/// What a figure shows.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Number,
    Money(Currency),
    Percent,
    Compact,
    CompactMoney(Currency),
    /// A value KUI cannot hold: `--`.
    Nothing,
}

/// What money shows in its currency's place.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum CurrencyDisplay {
    /// The currency's symbol, as the locale writes it (`$1,234.50`).
    #[default]
    Symbol,
    /// The ISO code (`USD 1,234.50`).
    Code,
    /// No currency, the spaces beside its place dropped (`1,234.50`).
    Hidden,
}

/// One formatted number, described: `Copy`, and written by
/// [`Self::figure`] with no allocation.
///
/// ```
/// use kui_locale::{Currency, Fixed, Fmt, Locale};
///
/// let ascii = Locale::ascii();
/// let figure = Fmt::number(Fixed::new(1_234_567, 2)).figure(&ascii);
/// assert_eq!(figure.to_string(), "12,345.67");
/// let usd = Currency::code(*b"USD");
/// let money = Fmt::money(Fixed::new(-12_345, 1), usd).figure(&ascii);
/// assert_eq!(money.to_string(), "-USD 1,234.50");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Fmt {
    value: Fixed,
    kind: Kind,
    decimals: Option<(u8, u8)>,
    grouping: bool,
    sign: Sign,
    round: Round,
    accounting: bool,
    display: CurrencyDisplay,
}

impl Fmt {
    const fn new(value: Fixed, kind: Kind) -> Self {
        Self {
            value,
            kind,
            decimals: None,
            grouping: true,
            sign: Sign::Negative,
            round: Round::HalfEven,
            accounting: false,
            display: CurrencyDisplay::Symbol,
        }
    }

    /// A number, at its own decimals unless [`Self::decimals`] says.
    #[must_use]
    pub const fn number(value: Fixed) -> Self {
        Self::new(value, Kind::Number)
    }

    /// An amount of `currency`, at the currency's decimals (JPY 0, USD 2,
    /// KWD 3) unless [`Self::decimals`] says.
    #[must_use]
    pub const fn money(value: Fixed, currency: Currency) -> Self {
        Self::new(value, Kind::Money(currency))
    }

    /// A ratio shown in hundredths: 0.125 is `12.5%` (en), `12,5 %` (de);
    /// at the ratio's own digits, up to two decimals, unless
    /// [`Self::decimals`] says.
    #[must_use]
    pub const fn percent(ratio: Fixed) -> Self {
        Self::new(ratio, Kind::Percent)
    }

    /// An axis value: `1.2K`, `12K`, `3.4M` where the locale writes compact
    /// numbers (two significant digits, every whole digit kept, trailing
    /// zeros dropped, unless [`Self::decimals`] says), else the full
    /// grouped number at its own decimals. Below a thousand the number
    /// keeps its own decimals too (`999.9996`): an axis sets
    /// [`Self::decimals`].
    #[must_use]
    pub const fn compact(value: Fixed) -> Self {
        Self::new(value, Kind::Compact)
    }

    /// An amount of `currency` on an axis: `$1.2K`, `$12K`, `$3.4M` where
    /// the locale writes compact amounts
    /// ([`Locale::compact_money_suffixes`]), by [`Self::compact`]'s rule,
    /// with the currency where [`Self::money`] puts it; else the full
    /// amount, as [`Self::money`] writes it. Below a thousand the amount
    /// keeps the currency's decimals (`$999.50`) unless [`Self::decimals`]
    /// says, and one that rounds to a thousand there carries (`$1K`); an
    /// axis sets [`Self::decimals`].
    #[must_use]
    pub const fn compact_money(value: Fixed, currency: Currency) -> Self {
        Self::new(value, Kind::CompactMoney(currency))
    }

    /// A number from a float, for charts only: `x × 10^decimals` as the
    /// float multiply gives it, rounded half-even to a whole number, at
    /// `decimals` (at most [`MAX_SCALE`]); `--` when it is not finite or
    /// passes `i64`. The multiply rounds first, so a value just under a tie
    /// may round up (1.115 shows `1.12`): exact values take [`Fixed`].
    #[must_use]
    pub fn from_f64(x: f64, decimals: u8) -> Self {
        /// 2^63, the first magnitude past `i64`.
        const LIMIT: f64 = 9_223_372_036_854_775_808.0;
        let decimals = decimals.min(MAX_SCALE);
        let scaled = (x * 10_f64.powi(i32::from(decimals))).round_ties_even();
        if scaled.is_finite() && (-LIMIT..LIMIT).contains(&scaled) {
            Self::number(Fixed::new(scaled as i64, decimals))
        } else {
            Self::new(Fixed::ZERO, Kind::Nothing)
        }
    }

    /// The fewest and most decimals shown; the value is rounded to the
    /// most and padded to the fewest.
    #[must_use]
    pub const fn decimals(mut self, min: u8, max: u8) -> Self {
        let min = if min > MAX_SCALE { MAX_SCALE } else { min };
        let max = if max > MAX_SCALE { MAX_SCALE } else { max };
        self.decimals = Some((min, if max < min { min } else { max }));
        self
    }

    /// Whether the whole digits are grouped (on by default).
    #[must_use]
    pub const fn grouping(mut self, on: bool) -> Self {
        self.grouping = on;
        self
    }

    /// The sign shown.
    #[must_use]
    pub const fn sign(mut self, sign: Sign) -> Self {
        self.sign = sign;
        self
    }

    /// The rounding.
    #[must_use]
    pub const fn round(mut self, round: Round) -> Self {
        self.round = round;
        self
    }

    /// Money in the locale's accounting style (`($1,234.50)` in en_US).
    #[must_use]
    pub const fn accounting(mut self) -> Self {
        self.accounting = true;
        self
    }

    /// What money shows in its currency's place: the symbol (the
    /// default), the ISO code, or nothing.
    #[must_use]
    pub const fn currency_display(mut self, display: CurrencyDisplay) -> Self {
        self.display = display;
        self
    }

    /// The figure, in `locale`.
    #[must_use]
    pub fn figure(&self, locale: &Locale) -> Figure {
        let value = self.value;
        if value.scale > MAX_SCALE {
            return Figure::PLACEHOLDER;
        }
        let style = match self.kind {
            Kind::Nothing => return Figure::PLACEHOLDER,
            Kind::Number | Kind::Compact => NumberStyle::Decimal,
            Kind::Percent => NumberStyle::Percent,
            Kind::Money(_) | Kind::CompactMoney(_) if self.accounting => NumberStyle::Accounting,
            Kind::Money(_) | Kind::CompactMoney(_) => NumberStyle::Currency,
        };
        let mut raw = value.raw;
        let mut scale = value.scale;
        if self.kind == Kind::Percent {
            // Hundredths: the scale less two, or the digits times 10^(2 −
            // scale), which only pads: past `i64` there, past it shown.
            if scale >= 2 {
                scale -= 2;
            } else {
                let Some(padded) = raw.checked_mul(POW10[usize::from(2 - scale)] as i64) else {
                    return Figure::PLACEHOLDER;
                };
                raw = padded;
                scale = 0;
            }
        }
        let compact = match self.kind {
            Kind::Compact => locale.compact_suffixes(),
            Kind::CompactMoney(_) => locale.compact_money_suffixes(),
            _ => None,
        };
        // Money's currency, looked up once.
        let currency = match self.kind {
            Kind::Money(code) | Kind::CompactMoney(code) => Some((code, locale.entry(code))),
            _ => None,
        };
        let shown = |own: u8| {
            let (min, max) = self.decimals.unwrap_or(match (self.kind, currency) {
                (_, Some((code, entry))) => {
                    // The table clamps its decimals to MAX_SCALE; KUI's own
                    // defaults are at most 3.
                    let digits = entry.map_or_else(|| code.default_digits(), Entry::digits);
                    (digits, digits)
                }
                (Kind::Percent, _) => (0, 2),
                _ => (0, MAX_SCALE),
            });
            own.clamp(min, max)
        };
        let (signed, decimals, letter) = match compact {
            Some(suffixes) => {
                // Money below a thousand keeps its currency's decimals.
                let below = currency.map(|_| shown(scale));
                match compact_digits(raw.into(), scale, self.decimals, self.round, below) {
                    Some((signed, decimals, 0)) => (signed, decimals, None),
                    Some((signed, decimals, k)) => (signed, decimals, Some(suffixes[k - 1])),
                    None => return Figure::PLACEHOLDER,
                }
            }
            None => {
                let decimals = shown(scale);
                match rounded(raw, scale, decimals, self.round) {
                    Some(signed) => (signed, decimals, None),
                    None => return Figure::PLACEHOLDER,
                }
            }
        };

        let s = locale.style(style);
        let money = matches!(style, NumberStyle::Currency | NumberStyle::Accounting);
        let mut figure = Figure::empty(locale.digits());
        // A value that rounds to zero is not negative.
        let affixes = match (self.sign, signed < 0) {
            (Sign::Never, _) => &s.positive,
            (_, true) => &s.negative,
            (Sign::Always, false) => &s.plus,
            (Sign::Negative, false) => &s.positive,
        };
        let [decimal, grouping] = locale.marks(money);
        let group = if self.grouping && grouping != 0 {
            (s.primary, s.secondary, locale.minimum_grouping())
        } else {
            (0, 0, 0)
        };
        let mut body = [0_u8; BODY_MAX];
        let (start, at) = write_body(
            signed.unsigned_abs(),
            decimals,
            [decimal, grouping],
            group,
            &mut body,
        );
        figure.set_body(&body[start..], at - start);

        put_affixes(
            &mut figure,
            locale,
            s,
            affixes,
            currency,
            self.display,
            letter,
        );
        figure.seal();
        figure
    }
}

/// Whether a quotient cut to its shown decimals moves one away from zero:
/// `half` is how the dropped part compares with half a unit, `odd` the
/// quotient's last digit, `exact` that nothing was dropped.
const fn away(round: Round, half: Ordering, odd: bool, exact: bool) -> bool {
    match round {
        Round::HalfEven => {
            matches!(half, Ordering::Greater) || (matches!(half, Ordering::Equal) && odd)
        }
        Round::HalfUp => !matches!(half, Ordering::Less),
        Round::Down => false,
        Round::Up => !exact,
    }
}

/// `raw × 10^-scale` at `shown` decimals (both at most [`MAX_SCALE`]),
/// rounded: the signed digits, or `None` past `i64`.
fn rounded(raw: i64, scale: u8, shown: u8, round: Round) -> Option<i64> {
    if shown >= scale {
        let pad = i64::try_from(*POW10.get(usize::from(shown - scale))?).ok()?;
        return raw.checked_mul(pad);
    }
    let unit = *POW10.get(usize::from(scale - shown))?;
    let magnitude = raw.unsigned_abs();
    let (q, r) = (magnitude / unit, magnitude % unit);
    // `unit` is at most 10^18, so twice the rest fits a `u64`.
    let q = q + u64::from(away(round, (2 * r).cmp(&unit), q % 2 != 0, r == 0));
    // At least a tenth of `i64::MIN`'s magnitude: it fits.
    let q = i64::try_from(q).ok()?;
    Some(if raw < 0 { -q } else { q })
}

/// [`rounded`] for a compact value, whose unit reaches past `u64`: a
/// thousand to the fourth times 10^18.
fn rounded_wide(raw: i128, scale: u8, shown: u8, round: Round) -> Option<i64> {
    let q = if shown >= scale {
        raw.checked_mul(10_i128.checked_pow(u32::from(shown - scale))?)?
    } else {
        let unit = 10_i128.checked_pow(u32::from(scale - shown))?;
        let (q, r) = (raw / unit, raw % unit);
        let half = (2 * r.abs()).cmp(&unit);
        if away(round, half, q % 2 != 0, r == 0) {
            q + raw.signum()
        } else {
            q
        }
    };
    i64::try_from(q).ok()
}

/// A compact value's digits: `(signed, decimals, k)` for `raw × 10^-scale`
/// in thousands to the `k`th power (0 for none). Below a thousand, with no
/// `decimals`, it keeps `below` decimals (money's: its currency's), else
/// its own.
fn compact_digits(
    raw: i128,
    scale: u8,
    decimals: Option<(u8, u8)>,
    round: Round,
    below: Option<u8>,
) -> Option<(i64, u8, usize)> {
    let whole = raw.unsigned_abs() / 10_u128.pow(u32::from(scale));
    let mut k = 0;
    while k < 4 && whole >= 1000_u128.pow(k as u32 + 1) {
        k += 1;
    }
    loop {
        let own = scale + 3 * k as u8;
        let (min, max) = decimals.unwrap_or_else(|| {
            // Two significant digits; every whole digit kept.
            let whole = raw.unsigned_abs() / 10_u128.pow(u32::from(own));
            (0, u8::from(k > 0 && whole < 10))
        });
        let shown = if k == 0 && decimals.is_none() {
            below.unwrap_or(own).min(MAX_SCALE)
        } else {
            own.clamp(min, max)
        };
        let mut signed = rounded_wide(raw, own, shown, round)?;
        // A carry into the next thousand (999.95K is 1M; 999.6 at no
        // decimals is 1K).
        if k < 4 && u128::from(signed.unsigned_abs()) >= 1000 * 10_u128.pow(u32::from(shown)) {
            k += 1;
            continue;
        }
        let mut shown = shown;
        if decimals.is_none() && k > 0 {
            while shown > 0 && signed % 10 == 0 {
                signed /= 10;
                shown -= 1;
            }
        }
        return Some((signed, shown, k));
    }
}

/// Writes `magnitude` with `decimals` decimals into the end of `out`, the
/// whole digits grouped by `(primary, secondary, minimum)` (no grouping for
/// a primary of 0): the body's start, and the decimal mark's index (the
/// end when there is none).
fn write_body(
    magnitude: u64,
    decimals: u8,
    [decimal, grouping]: [u8; 2],
    (primary, secondary, minimum): (u8, u8, u8),
    out: &mut [u8; BODY_MAX],
) -> (usize, usize) {
    let unit = POW10[usize::from(decimals)];
    let (mut whole, mut fraction) = (magnitude / unit, magnitude % unit);
    let mut at = out.len();
    let mut decimal_at = out.len();
    if decimals > 0 {
        for _ in 0..decimals {
            at -= 1;
            out[at] = b'0' + (fraction % 10) as u8;
            fraction /= 10;
        }
        at -= 1;
        out[at] = decimal;
        decimal_at = at;
    }
    let digits = whole.checked_ilog10().map_or(1, |log| log + 1);
    let grouped = primary > 0 && digits >= u32::from(primary) + u32::from(minimum.max(1));
    let (mut size, mut run) = (primary, 0);
    loop {
        at -= 1;
        out[at] = b'0' + (whole % 10) as u8;
        whole /= 10;
        if whole == 0 {
            break;
        }
        run += 1;
        if grouped && run == size {
            at -= 1;
            out[at] = grouping;
            run = 0;
            if secondary > 0 {
                size = secondary;
            }
        }
    }
    (at, decimal_at)
}

/// The spaces dropped beside a hidden symbol's place.
const SPACES: [char; 3] = [' ', '\u{a0}', '\u{202f}'];

/// Fills the figure's prefix and suffix from `affixes`: the currency (if
/// any) in the slot, a compact letter in front of the suffix.
fn put_affixes(
    figure: &mut Figure,
    locale: &Locale,
    style: &Style,
    affixes: &[Affix; 2],
    currency: Option<(Currency, Option<&Entry>)>,
    display: CurrencyDisplay,
    letter: Option<&str>,
) {
    let letters = currency.map(|(code, _)| code.letters());
    // A code that is no text shows as `Currency`'s `Display` does.
    let code = letters
        .as_ref()
        .map(|l| std::str::from_utf8(l).unwrap_or("???"))
        .unwrap_or_default();
    let shown = match (currency, display) {
        (None, _) => None,
        (Some(_), CurrencyDisplay::Hidden) => Some(("", [true, true])),
        (Some((_, entry)), CurrencyDisplay::Symbol) if !style.iso => {
            Some(entry.map_or((code, [false, false]), |e| {
                (locale.text(e.symbol), e.edges())
            }))
        }
        (Some(_), _) => Some((code, [false, false])),
    };
    for (i, affix) in affixes.iter().enumerate() {
        let prefix = i == 0;
        let text = locale.text(affix.text);
        let (buf, len) = if prefix {
            figure.prefix_mut()
        } else {
            figure.suffix_mut()
        };
        let mut w = Writer { buf, len: 0 };
        // Derivation keeps a compact letter within the room past the
        // style's text, the style's text within room for an ISO code, and
        // compact money to locales whose money suffixes keep room for the
        // letter, their text and an ISO code.
        let lettered = prefix || letter.is_none_or(|letter| w.put(letter));
        let written = lettered
            && match (affix.slot, shown) {
                (Some(slot), Some(symbol)) => {
                    let mark = w.len;
                    let fits = slotted(&mut w, text, usize::from(slot), symbol, prefix);
                    // A symbol too long for the affix: the ISO code.
                    fits || {
                        w.len = mark;
                        slotted(
                            &mut w,
                            text,
                            usize::from(slot),
                            (code, [false, false]),
                            prefix,
                        )
                    }
                }
                _ => w.put(text),
            };
        debug_assert!(written, "an affix past its room: {text:?}");
        *len = if written { w.len as u8 } else { 0 };
    }
}

/// Writes an affix with `symbol` in its slot at `slot`: U+00A0 between the
/// symbol and the body when the symbol's edge there is neither a symbol nor
/// a separator; with an empty symbol, the spaces beside the slot dropped.
fn slotted(
    w: &mut Writer<'_>,
    text: &str,
    slot: usize,
    (symbol, edges): (&str, [bool; 2]),
    prefix: bool,
) -> bool {
    let (mut before, mut after) = text.split_at(slot.min(text.len()));
    if symbol.is_empty() {
        before = before.trim_end_matches(SPACES);
        after = after.trim_start_matches(SPACES);
        return w.put(before) && w.put(after);
    }
    let space_after = prefix && after.is_empty() && !edges[1];
    let space_before = !prefix && before.is_empty() && !edges[0];
    w.put(before)
        && (!space_before || w.put("\u{a0}"))
        && w.put(symbol)
        && (!space_after || w.put("\u{a0}"))
        && w.put(after)
}

/// A bounded UTF-8 writer over an affix's buffer.
struct Writer<'a> {
    buf: &'a mut [u8; AFFIX_MAX],
    len: usize,
}

impl Writer<'_> {
    /// Appends `s`; `false`, writing nothing, when it does not fit.
    fn put(&mut self, s: &str) -> bool {
        let end = self.len + s.len();
        if end > AFFIX_MAX {
            return false;
        }
        self.buf[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_modes_at_ties_and_off_them() {
        let r = |raw, scale, shown, round| {
            let narrow = rounded(raw, scale, shown, round);
            // The compact path's wide rounding agrees.
            assert_eq!(rounded_wide(i128::from(raw), scale, shown, round), narrow);
            narrow
        };
        // Half-even: ties to the even digit, both signs.
        assert_eq!(r(2_125, 3, 2, Round::HalfEven), Some(212));
        assert_eq!(r(2_135, 3, 2, Round::HalfEven), Some(214));
        assert_eq!(r(-2_125, 3, 2, Round::HalfEven), Some(-212));
        assert_eq!(r(-2_135, 3, 2, Round::HalfEven), Some(-214));
        assert_eq!(r(5, 1, 0, Round::HalfEven), Some(0));
        assert_eq!(r(15, 1, 0, Round::HalfEven), Some(2));
        assert_eq!(r(21_251, 4, 2, Round::HalfEven), Some(213));
        assert_eq!(r(2_124, 3, 2, Round::HalfEven), Some(212));
        // The others.
        assert_eq!(r(2_125, 3, 2, Round::HalfUp), Some(213));
        assert_eq!(r(-2_125, 3, 2, Round::HalfUp), Some(-213));
        assert_eq!(r(2_129, 3, 2, Round::Down), Some(212));
        assert_eq!(r(-2_129, 3, 2, Round::Down), Some(-212));
        assert_eq!(r(2_121, 3, 2, Round::Up), Some(213));
        assert_eq!(r(-2_121, 3, 2, Round::Up), Some(-213));
        assert_eq!(r(2_120, 3, 2, Round::Up), Some(212));
        // Padding, and past i64.
        assert_eq!(r(7, 0, 3, Round::HalfEven), Some(7_000));
        assert_eq!(r(i64::MAX, 0, 1, Round::HalfEven), None);
        assert_eq!(r(i64::MIN, 0, 0, Round::HalfEven), Some(i64::MIN));
        assert_eq!(r(i64::MIN, 18, 0, Round::HalfEven), Some(-9));
        assert_eq!(r(i64::MAX, 1, 0, Round::Up), Some(i64::MAX / 10 + 1));
        assert_eq!(r(-5, 18, 17, Round::HalfEven), Some(0));
        assert_eq!(r(-15, 18, 17, Round::HalfEven), Some(-2));
    }

    #[test]
    fn bodies_group_by_primary_secondary_and_minimum() {
        let body = |magnitude, decimals, group| {
            let mut out = [0; BODY_MAX];
            let (start, at) = write_body(magnitude, decimals, [b'.', b','], group, &mut out);
            (
                String::from_utf8(out[start..].to_vec()).unwrap(),
                at - start,
            )
        };
        assert_eq!(body(1_234_567, 0, (3, 0, 1)).0, "1,234,567");
        assert_eq!(
            body(123_456_789, 2, (3, 2, 1)),
            ("12,34,567.89".to_owned(), 9)
        );
        assert_eq!(body(1_234, 0, (3, 0, 2)).0, "1234");
        assert_eq!(body(12_345, 0, (3, 0, 2)).0, "12,345");
        assert_eq!(body(5, 3, (3, 0, 1)), ("0.005".to_owned(), 1));
        assert_eq!(body(0, 0, (3, 0, 1)), ("0".to_owned(), 1));
        assert_eq!(body(1_234_567, 0, (0, 0, 0)).0, "1234567");
        assert_eq!(body(u64::MAX, 0, (3, 0, 1)).0, "18,446,744,073,709,551,615");
    }
}
