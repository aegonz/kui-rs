//! `YearMonth` newtype and grid-math iterator.

use jiff::Span;
use jiff::civil::{Date, Weekday};

use crate::cell::{CalendarCell, WeekdayOrder};

/// A validated calendar month, stored as its first civil date.
///
/// The stored date is accepted only when every cell in its six-row grid can
/// be represented. This makes grid rendering infallible after construction.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct YearMonth {
    first_day: Date,
}

impl YearMonth {
    /// Constructs a calendar month whose complete 42-cell grid is renderable.
    pub fn new(year: i16, month: i8) -> Result<Self, jiff::Error> {
        Self::from_date(Date::new(year, month, 1)?)
    }

    /// The calendar month containing `date` when its complete grid is renderable.
    pub fn from_date(date: Date) -> Result<Self, jiff::Error> {
        let first_day = date.first_of_month();
        first_day.checked_sub(Span::new().days(6))?;
        first_day.checked_add(Span::new().days(41))?;
        Ok(Self { first_day })
    }

    /// The calendar year.
    #[must_use]
    pub fn year(self) -> i16 {
        self.first_day.year()
    }

    /// Month number, `1..=12`.
    #[must_use]
    pub fn month(self) -> i8 {
        self.first_day.month()
    }

    /// Year-month immediately before this one. Wraps Jan → previous Dec.
    pub fn prev(self) -> Result<Self, jiff::Error> {
        self.add_months(-1)
    }

    /// Year-month immediately after this one. Wraps Dec → next Jan.
    pub fn next(self) -> Result<Self, jiff::Error> {
        self.add_months(1)
    }

    /// Offset by `months`; negative goes backwards.
    pub fn add_months(self, months: i32) -> Result<Self, jiff::Error> {
        let date = self
            .first_day
            .checked_add(Span::new().try_months(months)?)?;
        Self::from_date(date)
    }

    /// Offset by `years`; month unchanged.
    pub fn add_years(self, years: i32) -> Result<Self, jiff::Error> {
        let date = self.first_day.checked_add(Span::new().try_years(years)?)?;
        Self::from_date(date)
    }

    /// First date of this month (e.g., Jun 2024 → 2024-06-01).
    #[must_use]
    pub fn first_day(self) -> Date {
        self.first_day
    }

    /// Last date of this month (e.g., Jun 2024 → 2024-06-30, Feb 2024 → 2024-02-29).
    #[must_use]
    pub fn last_day(self) -> Date {
        self.first_day.last_of_month()
    }

    /// Number of days in this month, accounting for leap years.
    #[must_use]
    pub fn days_in_month(self) -> i8 {
        self.first_day.days_in_month()
    }

    /// True iff `date` falls within this year-month.
    #[must_use]
    pub fn contains(self, date: Date) -> bool {
        date.year() == self.year() && date.month() == self.month()
    }

    /// Iterator over the 42 cells (6 rows × 7 cols) of this month's grid,
    /// including prev/next-month spillover at the edges.
    pub fn cells(
        self,
        order: WeekdayOrder,
        today: Date,
    ) -> impl ExactSizeIterator<Item = CalendarCell> {
        let offset = order.offset_from_start(self.first_day.weekday());
        let grid_start = self
            .first_day
            .checked_sub(Span::new().days(i64::from(offset)))
            .expect("YearMonth construction proves the grid start");
        (0_i32..42).map(move |index| {
            let date = grid_start
                .checked_add(Span::new().days(i64::from(index)))
                .expect("YearMonth construction proves every grid cell");
            let weekday = date.weekday();
            CalendarCell {
                date,
                is_current_month: self.contains(date),
                is_today: date == today,
                is_weekend: matches!(weekday, Weekday::Saturday | Weekday::Sunday),
                weekday,
                row: usize::try_from(index / 7).unwrap(),
                col: usize::try_from(index % 7).unwrap(),
            }
        })
    }
}
