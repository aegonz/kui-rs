//! Axis ticks: exact value steps ([`nice`]) and civil date steps
//! ([`dates`]).
//!
//! Both are pure functions of their inputs, with no memory: the same data
//! and size give the same ticks whether the chart was just mounted or has
//! been on screen for an hour. Neither allocates; their results are `Copy`
//! and compare equal when the ticks are the same, so a memo over them marks
//! its readers only when a tick moves.

mod date;
mod nice;

pub use date::{LABEL_GAP, dates};
pub use nice::{MAX_TARGET, MIN_TARGET, PX_PER_INTERVAL, nice, target_for};

use kui_locale::{CivilDate, DateForm, Fixed, MAX_SCALE};

/// The most ticks an axis has: [`DateTicks`]' room. A value axis has at
/// most `MAX_TARGET + 1` (13).
pub const MAX_TICKS: usize = 24;

/// A value axis's ticks: `count` values from `first`, `step` apart, all
/// exact at `decimals` decimals (the scale of `step` and `first`).
///
/// [`nice`] makes them. `step` is 1, 2, 2.5 or 5 × 10^k in the data's own
/// units, never with more decimals than the data has; `first` is a whole
/// number of steps.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NiceTicks {
    /// The distance between two ticks, at `decimals` decimals.
    pub step: Fixed,
    /// The lowest tick, at `decimals` decimals.
    pub first: Fixed,
    /// How many ticks: at least 1, at most `MAX_TARGET + 1`.
    pub count: u8,
    /// The decimals every tick has: the scale of `step` and `first`.
    pub decimals: u8,
}

impl NiceTicks {
    /// Tick `i` (0 is [`Self::first`]), saturating at `i64`'s range.
    #[must_use]
    pub const fn tick(&self, i: u8) -> Fixed {
        let raw = self
            .first
            .raw
            .saturating_add(self.step.raw.saturating_mul(i as i64));
        Fixed::new(raw, self.decimals)
    }

    /// The highest tick.
    #[must_use]
    pub const fn last(&self) -> Fixed {
        self.tick(self.count.saturating_sub(1))
    }

    /// Every tick, lowest first.
    #[must_use]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Fixed> + '_ {
        (0..self.count).map(|i| self.tick(i))
    }

    /// Where `v` falls between the lowest tick (0) and the highest (1),
    /// for the map from data to the plot; outside 0 to 1 when `v` is
    /// outside the ticks. Exact until the final division. 0 with one tick,
    /// and for a value with no number (a scale past `MAX_SCALE`).
    #[must_use]
    pub fn fraction(&self, v: Fixed) -> f64 {
        if v.scale > MAX_SCALE || self.decimals > MAX_SCALE || self.count < 2 {
            return 0.0;
        }
        let scale = v.scale.max(self.decimals);
        let up = |raw: i64, from: u8| i128::from(raw) * 10_i128.pow(u32::from(scale - from));
        let at = up(v.raw, v.scale) - up(self.first.raw, self.decimals);
        let span = up(self.step.raw, self.decimals) * i128::from(self.count - 1);
        at as f64 / span as f64
    }
}

/// A date axis's step: a number of days, of weeks, of months or of years.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DateLevel {
    /// Every `n` days (a tick on each day whose count from 1970-01-01 is a
    /// multiple of `n`).
    Day(u8),
    /// Every `n` weeks, on the locale's first weekday.
    Week(u8),
    /// The 1st of every `n`th month (3: quarters, 6: halves), counted from
    /// January.
    Month(u8),
    /// January 1st of every year that is a multiple of `n`.
    Year(u16),
}

impl DateLevel {
    /// The ladder [`dates`] climbs, finest first: 1 and 2 days, 1 and 2
    /// weeks, months, quarters and halves, then 1, 2 and 5 × 10^k years up
    /// to 50,000 (past 100 years only for spans of more than 2,400 years).
    pub const LADDER: [Self; 22] = [
        Self::Day(1),
        Self::Day(2),
        Self::Week(1),
        Self::Week(2),
        Self::Month(1),
        Self::Month(3),
        Self::Month(6),
        Self::Year(1),
        Self::Year(2),
        Self::Year(5),
        Self::Year(10),
        Self::Year(20),
        Self::Year(50),
        Self::Year(100),
        Self::Year(200),
        Self::Year(500),
        Self::Year(1_000),
        Self::Year(2_000),
        Self::Year(5_000),
        Self::Year(10_000),
        Self::Year(20_000),
        Self::Year(50_000),
    ];

    /// The form its labels take: the month and day for days and weeks
    /// (the medium date at a year crossing and on the first label,
    /// [`DateTicks::form`]), the month and year for months, the year for
    /// years.
    #[must_use]
    pub const fn form(self) -> DateForm {
        match self {
            Self::Day(_) | Self::Week(_) => DateForm::MonthDay,
            Self::Month(_) => DateForm::YearMonth,
            Self::Year(_) => DateForm::Year,
        }
    }

    /// The fewest days between two neighbouring ticks of the level: what
    /// its labels' room is judged by.
    #[must_use]
    pub const fn min_gap_days(self) -> u32 {
        match self {
            Self::Day(n) => n as u32,
            Self::Week(n) => 7 * n as u32,
            Self::Month(n) => min_month_run(n),
            Self::Year(n) => 365 * n as u32,
        }
    }
}

/// The fewest days in `n` consecutive months, February at 28.
const fn min_month_run(n: u8) -> u32 {
    const DAYS: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut best = u32::MAX;
    let mut start = 0;
    while start < 12 {
        let mut sum = 0;
        let mut i = 0;
        while i < n as usize {
            sum += DAYS[(start + i) % 12];
            i += 1;
        }
        if sum < best {
            best = sum;
        }
        start += 1;
    }
    best
}

/// The widest label of each date form a date axis prints, measured once per
/// locale and style by whoever draws the axis, in the unit of
/// [`dates`]' `px_per_day`.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct LevelWidths {
    /// The widest month and day (`Sep 30`).
    pub month_day: f32,
    /// The widest medium date (`Sep 30, 2026`): a day or week axis's first
    /// label and its labels at a year crossing.
    pub medium: f32,
    /// The widest month and year (`Sep 2026`).
    pub year_month: f32,
    /// The widest year (`2026`).
    pub year: f32,
}

impl LevelWidths {
    /// The widest label `level` can print, of any of its forms: a day or a
    /// week level prints the medium date at a year crossing, which is wider
    /// than the month and day.
    #[must_use]
    pub const fn widest(&self, level: DateLevel) -> f32 {
        match level {
            DateLevel::Day(_) | DateLevel::Week(_) => self.month_day.max(self.medium),
            DateLevel::Month(_) => self.year_month,
            DateLevel::Year(_) => self.year,
        }
    }
}

/// A date axis's ticks: `count` civil dates, as days from 1970-01-01, at
/// one `level`.
///
/// [`dates`] makes them. The slots past `count` hold 0, so two equal tick
/// sets compare equal.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DateTicks {
    /// The step.
    pub level: DateLevel,
    /// Each tick as days from 1970-01-01 (negative before it), earliest
    /// first.
    pub days: [i32; MAX_TICKS],
    /// How many ticks: from 1 to [`MAX_TICKS`].
    pub count: u8,
}

impl DateTicks {
    /// Tick `i`'s date.
    #[must_use]
    pub fn day(&self, i: usize) -> Option<CivilDate> {
        if i >= usize::from(self.count) {
            return None;
        }
        CivilDate::from_days(i64::from(self.days[i]))
    }

    /// Every tick's date, earliest first.
    pub fn iter(&self) -> impl Iterator<Item = CivilDate> + '_ {
        (0..usize::from(self.count)).filter_map(|i| self.day(i))
    }

    /// The form tick `i`'s label takes: its level's ([`DateLevel::form`]),
    /// but the medium date for a day or week level's first tick and for one
    /// in another year than the tick before it, so the year shows where it
    /// changes.
    #[must_use]
    pub fn form(&self, i: usize) -> DateForm {
        let form = self.level.form();
        if !matches!(form, DateForm::MonthDay) {
            return form;
        }
        let year = |i: usize| self.day(i).map(CivilDate::year);
        if i == 0 || year(i) != year(i - 1) {
            DateForm::Medium
        } else {
            form
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_runs_count_the_shortest_months() {
        assert_eq!(DateLevel::Month(1).min_gap_days(), 28);
        assert_eq!(DateLevel::Month(2).min_gap_days(), 59);
        assert_eq!(DateLevel::Month(3).min_gap_days(), 89);
        assert_eq!(DateLevel::Month(6).min_gap_days(), 181);
        assert_eq!(DateLevel::Month(12).min_gap_days(), 365);
        assert_eq!(DateLevel::Week(2).min_gap_days(), 14);
        assert_eq!(DateLevel::Year(5).min_gap_days(), 1_825);
    }

    #[test]
    fn the_ladder_climbs() {
        let gaps = DateLevel::LADDER.map(DateLevel::min_gap_days);
        assert!(gaps.windows(2).all(|w| w[0] < w[1]), "{gaps:?}");
    }

    #[test]
    fn the_fraction_maps_the_ticks_to_zero_and_one() {
        // 0 to 1,250 at 0 decimals, step 250: six ticks.
        let t = NiceTicks {
            step: Fixed::new(250, 0),
            first: Fixed::new(0, 0),
            count: 6,
            decimals: 0,
        };
        assert_eq!(t.last(), Fixed::new(1_250, 0));
        assert_eq!(t.fraction(Fixed::new(0, 2)), 0.0);
        assert_eq!(t.fraction(Fixed::new(125_000, 2)), 1.0);
        assert_eq!(t.fraction(Fixed::new(31_250, 2)), 0.25);
        assert_eq!(t.fraction(Fixed::new(-125, 0)), -0.1);
        assert_eq!(t.fraction(Fixed::new(1, 19)), 0.0, "no number");
        let one = NiceTicks { count: 1, ..t };
        assert_eq!(one.fraction(Fixed::new(5, 0)), 0.0);
        assert_eq!(t.iter().len(), 6);
    }
}
