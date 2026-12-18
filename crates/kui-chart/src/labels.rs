//! Axis labels in the locale: a value tick as a [`Figure`], a date tick or
//! a category's label as [`DateText`], both on the stack.
//!
//! Every tick of a value axis is written at the same decimals, from its
//! [`NiceTicks`], so the labels line up and none rounds: money at the
//! currency's minor digits unless every tick is whole (`$0.50`, never
//! `$0.5`), a percentage at the ticks' decimals less two.

use kui_locale::{
    CivilDate, CivilDateTime, Currency, DateForm, DateText, Figure, Fixed, Fmt, Locale,
};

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
