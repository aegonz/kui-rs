//! Date ticks: [`dates`], on civil dates.

use kui_locale::{CivilDate, Weekday};

use super::{DateLevel, DateTicks, LevelWidths, MAX_TICKS};

/// The least room between two date labels, beside the widest label, in the
/// unit of [`dates`]' `px_per_day`.
pub const LABEL_GAP: f64 = 16.0;

/// The date axis's ticks from `from` to `to` (in either order, both
/// included), on an axis `px_per_day` long a day.
///
/// The level is the first of [`DateLevel::LADDER`] that passes both tests:
/// its shortest gap ([`DateLevel::min_gap_days`] × `px_per_day`) is at
/// least the widest label it can print ([`LevelWidths::widest`]) plus
/// [`LABEL_GAP`], and the range holds at most [`MAX_TICKS`] of its ticks.
/// When none passes (an axis with no room, or a range of more than a
/// million years), the coarsest level, cut to its first [`MAX_TICKS`]
/// ticks.
///
/// An axis always has a label: when the level holds no tick in the range
/// (three weeks on an axis with room only for months, none of them
/// starting inside it), the ticks are one, at `from`, at the day level, so
/// it reads as the full medium date ([`DateTicks::form`]).
///
/// Every tick is a civil date, with no time of day and no zone: days count
/// from 1970-01-01, weeks start on `first_weekday` (the locale's,
/// `Locale::first_weekday`), months on their 1st, quarters and halves on
/// the 1st of January, April, July and October, years on January 1st.
#[must_use]
pub fn dates(
    from: CivilDate,
    to: CivilDate,
    px_per_day: f64,
    widest: &LevelWidths,
    first_weekday: Weekday,
) -> DateTicks {
    let (from, to) = if from <= to { (from, to) } else { (to, from) };
    for level in DateLevel::LADDER {
        let roomy = f64::from(level.min_gap_days()) * px_per_day
            >= f64::from(widest.widest(level)) + LABEL_GAP;
        if !roomy {
            continue;
        }
        let mut ticks = DateTicks::empty(level);
        if fill(&mut ticks, from, to, first_weekday) {
            return ticks.or_start(from);
        }
    }
    let mut coarsest = DateTicks::empty(DateLevel::LADDER[DateLevel::LADDER.len() - 1]);
    fill(&mut coarsest, from, to, first_weekday);
    coarsest.or_start(from)
}

impl DateTicks {
    /// No tick, at `level`.
    const fn empty(level: DateLevel) -> Self {
        Self {
            level,
            days: [0; MAX_TICKS],
            count: 0,
        }
    }

    /// These ticks, or with none, one at `from` at the day level.
    fn or_start(self, from: CivilDate) -> Self {
        if self.count > 0 {
            return self;
        }
        let mut start = Self::empty(DateLevel::Day(1));
        start.push(from.days());
        start
    }

    /// Adds `day`, if there is room: whether there was.
    fn push(&mut self, day: i64) -> bool {
        let at = usize::from(self.count);
        if at == MAX_TICKS {
            return false;
        }
        // A civil date's day count is within ±366 million: an i32.
        self.days[at] = day as i32;
        self.count += 1;
        true
    }
}

/// Fills `ticks` with its level's ticks from `from` to `to`: whether they
/// all fit (else the first [`MAX_TICKS`] are kept).
fn fill(ticks: &mut DateTicks, from: CivilDate, to: CivilDate, first_weekday: Weekday) -> bool {
    let (start, end) = (from.days(), to.days());
    match ticks.level {
        DateLevel::Day(n) => every(ticks, start, end, 0, i64::from(n.max(1))),
        DateLevel::Week(n) => {
            // The first of 1970's days that is a `first_weekday`: every
            // seventh day from it is one, before 1970 too.
            let base = (0..7)
                .find(|&d| {
                    CivilDate::from_days(d).is_some_and(|day| day.weekday() == first_weekday)
                })
                .unwrap_or(0);
            every(ticks, start, end, base, 7 * i64::from(n.max(1)))
        }
        DateLevel::Month(n) => {
            let n = i64::from(n.max(1));
            let mut month = i64::from(from.year()) * 12 + i64::from(from.month()) - 1;
            if from.day() > 1 {
                month += 1;
            }
            month = -(-month).div_euclid(n) * n;
            loop {
                let first = month_start(month);
                match first {
                    Some(day) if day <= to => {
                        if !ticks.push(day.days()) {
                            return false;
                        }
                    }
                    _ => return true,
                }
                month += n;
            }
        }
        DateLevel::Year(n) => {
            let n = i64::from(n.max(1));
            let mut year = i64::from(from.year());
            if (from.month(), from.day()) != (1, 1) {
                year += 1;
            }
            year = -(-year).div_euclid(n) * n;
            loop {
                let first = i32::try_from(year)
                    .ok()
                    .and_then(|y| CivilDate::new(y, 1, 1));
                match first {
                    Some(day) if day <= to => {
                        if !ticks.push(day.days()) {
                            return false;
                        }
                    }
                    _ => return true,
                }
                year += n;
            }
        }
    }
}

/// Every day from `start` to `end` that is `base` more than a multiple of
/// `step`.
fn every(ticks: &mut DateTicks, start: i64, end: i64, base: i64, step: i64) -> bool {
    let mut day = base + -(-(start - base)).div_euclid(step) * step;
    while day <= end {
        if !ticks.push(day) {
            return false;
        }
        day += step;
    }
    true
}

/// The 1st of month `index` (months from January of year 0).
fn month_start(index: i64) -> Option<CivilDate> {
    let year = i32::try_from(index.div_euclid(12)).ok()?;
    CivilDate::new(year, (index.rem_euclid(12) + 1) as u8, 1)
}
