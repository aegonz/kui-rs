//! [`Slices`]: the parts of one whole, exact, at one scale.

use kui_locale::Fixed;

use super::cats::saturate;
use super::{CatLabel, warn_grew};

/// The parts of one whole, as exact amounts at one scale: the data of a
/// donut (this month's sales by region).
///
/// Amounts are `i64` digits at [`Self::scale`] decimals, as [`Cats`]'s
/// are. Capacity is reserved once ([`Self::with_capacity`]);
/// [`Self::set_from`] and [`Self::set_one`] copy into it, allocate nothing
/// while the data fits (past it they allocate, and a debug build warns),
/// and return whether anything changed, for `Local::edit_if`. A clone
/// holds room for its contents only.
///
/// [`Cats`]: crate::Cats
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Slices {
    labels: Vec<CatLabel>,
    values: Vec<i64>,
    scale: u8,
}

impl Slices {
    /// No data, with room for `slices` parts.
    #[must_use]
    pub fn with_capacity(slices: usize) -> Self {
        Self {
            labels: Vec::with_capacity(slices),
            values: Vec::with_capacity(slices),
            scale: 0,
        }
    }

    /// Copies the parts' labels and amounts (`minor`, one a label, at
    /// `scale` decimals). Returns whether anything changed; on no change
    /// nothing is written.
    ///
    /// A `minor` shorter than `labels` leaves the rest 0, and a longer
    /// one's extra amounts are dropped (a debug build stops on either: it
    /// is a caller's bug). A `scale` past `MAX_SCALE` is no number (a
    /// debug build stops on it).
    pub fn set_from(&mut self, labels: &[CatLabel], minor: &[i64], scale: u8) -> bool {
        debug_assert!(
            scale <= kui_locale::MAX_SCALE,
            "Slices::set_from: scale {scale} past MAX_SCALE"
        );
        let n = labels.len();
        debug_assert_eq!(
            minor.len(),
            n,
            "Slices::set_from: {} amounts for {n} labels",
            minor.len()
        );
        let given = &minor[..minor.len().min(n)];
        let same = self.scale == scale
            && self.labels == labels
            && self.values.len() == n
            && self.values[..given.len()] == *given
            && self.values[given.len()..].iter().all(|&v| v == 0);
        if same {
            return false;
        }
        warn_grew("Slices", n, self.labels.capacity());
        self.labels.clear();
        self.labels.extend_from_slice(labels);
        self.values.clear();
        self.values.extend_from_slice(given);
        self.values.resize(n, 0);
        self.scale = scale;
        true
    }

    /// Sets part `slice`'s amount, at [`Self::scale`]. Returns whether it
    /// changed: `false` for an equal amount, and for a part past the data
    /// (a debug build stops on that).
    pub fn set_one(&mut self, slice: usize, minor: i64) -> bool {
        let Some(value) = self.values.get_mut(slice) else {
            debug_assert!(false, "Slices::set_one: {slice} past {}", self.labels.len());
            return false;
        };
        if *value == minor {
            return false;
        }
        *value = minor;
        true
    }

    /// The parts' labels, in order.
    #[must_use]
    pub fn labels(&self) -> &[CatLabel] {
        &self.labels
    }

    /// How many parts.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether there is no part.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The room reserved, in parts.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.labels.capacity()
    }

    /// The decimals every amount has.
    #[must_use]
    pub const fn scale(&self) -> u8 {
        self.scale
    }

    /// Part `slice`'s amount, as digits at [`Self::scale`].
    #[must_use]
    pub fn minor(&self, slice: usize) -> Option<i64> {
        self.values.get(slice).copied()
    }

    /// Part `slice`'s amount.
    #[must_use]
    pub fn value(&self, slice: usize) -> Option<Fixed> {
        self.minor(slice).map(|raw| Fixed::new(raw, self.scale))
    }

    /// Every part's amount, as digits, in order.
    #[must_use]
    pub fn minors(&self) -> &[i64] {
        &self.values
    }

    /// The sum of every part, exact, saturating at `i64`'s range.
    #[must_use]
    pub fn total(&self) -> Fixed {
        let sum: i128 = self.values.iter().map(|&v| i128::from(v)).sum();
        Fixed::new(saturate(sum), self.scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_contents_report_no_change() {
        let labels = [
            CatLabel::text("East"),
            CatLabel::text("West"),
            CatLabel::text("Central"),
        ];
        let mut s = Slices::with_capacity(4);
        assert!(s.set_from(&labels, &[1_250, 300, 45], 2));
        assert!(!s.set_from(&labels, &[1_250, 300, 45], 2), "equal");
        assert!(s.set_from(&labels, &[1_250, 300, 46], 2), "an amount");
        assert!(s.set_from(&labels[..2], &[1_250, 300], 2), "fewer parts");
        assert!(!s.set_one(1, 300));
        assert!(s.set_one(1, 301));
        assert_eq!((s.len(), s.minor(1), s.minor(2)), (2, Some(301), None));
        assert_eq!(s.total(), Fixed::new(1_551, 2));
        let mut big = Slices::with_capacity(2);
        big.set_from(&labels[..2], &[i64::MAX, 1], 0);
        assert_eq!(big.total(), Fixed::new(i64::MAX, 0), "saturates");
    }
}
