//! The data a chart reads, held in the app's state: [`Cats`] and
//! [`Slices`], their labels ([`CatLabel`]) and the civil month a label
//! may name ([`Month`]).
//!
//! Neither container has a revision of its own: the `Local` that holds it
//! marks its readers. Their writers return whether anything changed, which
//! is what `Local::edit_if` asks, so a write of equal contents marks
//! nothing:
//!
//! ```
//! use kui_chart::{CatLabel, Cats};
//!
//! let mut c = Cats::with_capacity(2, 1);
//! let months = [CatLabel::text("Jan"), CatLabel::text("Feb")];
//! let stacks = [CatLabel::text("North")];
//! assert!(c.set_from(&months, &stacks, &[120_000, 118_050], 2));
//! assert!(!c.set_from(&months, &stacks, &[120_000, 118_050], 2), "equal: no change");
//! assert!(c.set_one(1, 0, 119_000));
//! ```

mod cats;
mod slices;

pub use cats::Cats;
pub(crate) use cats::shown;
pub use slices::Slices;

use kui_locale::CivilDate;
use kui_widgets::InlineText;

/// The most bytes of UTF-8 a [`CatLabel::Text`] holds.
pub const LABEL_MAX: usize = 24;

/// A civil month of the proleptic Gregorian calendar: a year and a month
/// from 1 to 12, as [`CivilDate`] counts them.
///
/// A category key for monthly buckets: kui-chart writes it in the locale's
/// month-and-year form, so a locale change re-labels the axis.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Month {
    year: i32,
    month: u8,
}

impl Month {
    /// The month, if `month` is 1 to 12 and the year is one [`CivilDate`]
    /// holds.
    #[must_use]
    pub const fn new(year: i32, month: u8) -> Option<Self> {
        match CivilDate::new(year, month, 1) {
            Some(_) => Some(Self { year, month }),
            None => None,
        }
    }

    /// The month `day` falls in.
    #[must_use]
    pub const fn of(day: CivilDate) -> Self {
        Self {
            year: day.year(),
            month: day.month(),
        }
    }

    /// The year: 0 is 1 BC.
    #[must_use]
    pub const fn year(self) -> i32 {
        self.year
    }

    /// The month, 1 to 12.
    #[must_use]
    pub const fn month(self) -> u8 {
        self.month
    }

    /// Its 1st.
    #[must_use]
    pub const fn first_day(self) -> CivilDate {
        match CivilDate::new(self.year, self.month, 1) {
            Some(day) => day,
            // `new` and `of` keep the month in range: never reached.
            None => CivilDate::EPOCH,
        }
    }
}

/// A category's or a stack's label: a name the app supplies, or a month or
/// a day that kui-chart writes in the locale's form
/// ([`labels::cat`](crate::labels::cat)).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CatLabel {
    /// A name, up to [`LABEL_MAX`] bytes of UTF-8.
    Text(InlineText<LABEL_MAX>),
    /// A month (`Mar 2026` in en-US).
    Month(Month),
    /// A day (`Mar 14` in en-US).
    Day(CivilDate),
}

impl CatLabel {
    /// A name, cut at the last whole character within [`LABEL_MAX`]
    /// bytes.
    #[must_use]
    pub fn text(name: &str) -> Self {
        Self::Text(InlineText::from_str_truncating(name))
    }
}

/// Warns, in a debug build, that `what` grew past the capacity reserved for
/// it: that write allocated, where one inside the capacity does not.
pub(crate) fn warn_grew(what: &str, needed: usize, reserved: usize) {
    if cfg!(debug_assertions) && needed > reserved {
        tracing::warn!(
            container = what,
            needed,
            reserved,
            "chart data grew past its reserved capacity: this write allocated"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_month_is_a_civil_month() {
        let march = Month::new(2026, 3).unwrap();
        assert_eq!((march.year(), march.month()), (2026, 3));
        assert_eq!(march.first_day(), CivilDate::new(2026, 3, 1).unwrap());
        assert_eq!(
            Month::of(CivilDate::new(2024, 2, 29).unwrap()),
            Month::new(2024, 2).unwrap()
        );
        assert_eq!(Month::new(2026, 0), None);
        assert_eq!(Month::new(2026, 13), None);
        assert!(
            Month::new(2025, 12).unwrap() < march,
            "ordered by year, then month"
        );
    }

    #[test]
    fn a_text_label_is_cut_on_a_character() {
        let CatLabel::Text(t) = CatLabel::text("Groceries and household") else {
            unreachable!()
        };
        assert_eq!(t.as_str(), "Groceries and household");
        // 23 ASCII bytes and a two-byte character: the character goes whole.
        let CatLabel::Text(t) = CatLabel::text("abcdefghijklmnopqrstuvwé") else {
            unreachable!()
        };
        assert_eq!(t.as_str(), "abcdefghijklmnopqrstuvw");
    }
}
