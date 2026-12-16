//! Remembered values: the small scalars a window keeps across runs under
//! names the app chooses (a split's fraction, a column's width, the
//! selected tab, a list's position).
//!
//! A view claims a [`Slot`] for a [`RememberKey`] and a sub-index once, in
//! setup, reads the value the last run left there, and writes the value as
//! it changes; the window saves the values that changed with its session.
//! The core holds the table (`kui-core`), the session file holds the values
//! (`kui-session`). Text and structured data are not remembered values:
//! they are the app's data, and belong in its stores.

use core::fmt;

/// 2^63, exact as an `f64`: the first whole number past `i64`'s range.
const TWO_63: f64 = 9_223_372_036_854_775_808.0;

/// The app-chosen name of a remembered value: stable across builds, and
/// not a place in the tree, so moving a view keeps its value.
///
/// A key has several values through the sub-index of its claim (one per
/// column, say). The session file names a value by its key for sub-index 0
/// and `key/<sub>` otherwise, so a key holds no `/`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RememberKey(&'static str);

impl RememberKey {
    /// The key `name`.
    ///
    /// # Panics
    ///
    /// When `name` is empty or holds a `/` (in a `const`, the build
    /// fails).
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        let bytes = name.as_bytes();
        assert!(!bytes.is_empty(), "a remembered value's key is empty");
        let mut at = 0;
        while at < bytes.len() {
            assert!(bytes[at] != b'/', "a remembered value's key holds a '/'");
            at += 1;
        }
        Self(name)
    }

    /// The key's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.0
    }
}

impl fmt::Debug for RememberKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RememberKey({:?})", self.0)
    }
}

/// A claimed remembered value's place in its window's table: reads and
/// writes go by it, with no search.
///
/// A slot is its window's: another window's table holds another value at
/// the same place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Slot(u16);

impl Slot {
    /// The slot of a claim the window's table refused (it was full of
    /// values claimed this run): it reads nothing, and its writes are
    /// ignored.
    pub const REFUSED: Self = Self(u16::MAX);

    /// The slot at `index` of a window's table. Made by the table's claim.
    #[doc(hidden)]
    #[must_use]
    pub const fn at(index: u16) -> Self {
        Self(index)
    }

    /// The slot's place in its window's table.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A remembered value.
///
/// The session file keeps each as a plain JSON number, boolean or
/// `{ "row", "within" }`, so the kind a value is read back as can differ
/// from the one written: read it with the accessors, which convert
/// (a `2` saved by [`Int`](Self::Int) reads as `2.0` through
/// [`as_f64`](Self::as_f64)). A value read back is untrusted input: each
/// reader clamps it to its own range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Remembered {
    /// A number: a fraction, a width, an offset. Finite only.
    Num(f64),
    /// A whole number: an index, a count.
    Int(i64),
    /// A flag.
    Bool(bool),
    /// A list's position: its first row and how far into it, in points.
    /// `within` is finite only.
    Row {
        /// The row at the list's top edge.
        row: u32,
        /// How far the list is scrolled into that row, in points.
        within: f32,
    },
}

impl Remembered {
    /// The value as a number: a [`Num`](Self::Num), or an
    /// [`Int`](Self::Int) converted.
    #[must_use]
    pub const fn as_f64(self) -> Option<f64> {
        match self {
            Self::Num(value) => Some(value),
            // A whole number past 2^53 reads as the nearest number.
            Self::Int(value) => Some(value as f64),
            Self::Bool(_) | Self::Row { .. } => None,
        }
    }

    /// The value as a whole number: an [`Int`](Self::Int), or a
    /// [`Num`](Self::Num) that is a whole number in `i64`'s range.
    #[must_use]
    pub fn as_i64(self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(value),
            // 2^63 as an f64 is exact: every whole number below it, and
            // at or above -2^63, converts exactly.
            Self::Num(value) if value.fract() == 0.0 && (-TWO_63..TWO_63).contains(&value) => {
                Some(value as i64)
            }
            Self::Num(_) | Self::Bool(_) | Self::Row { .. } => None,
        }
    }

    /// The value as a flag.
    #[must_use]
    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(value),
            Self::Num(_) | Self::Int(_) | Self::Row { .. } => None,
        }
    }

    /// The value as a list's position: its row and how far into it.
    #[must_use]
    pub const fn as_row(self) -> Option<(u32, f32)> {
        match self {
            Self::Row { row, within } => Some((row, within)),
            Self::Num(_) | Self::Int(_) | Self::Bool(_) => None,
        }
    }

    /// No number in the value is infinite or not a number: a value that is
    /// not finite is never remembered.
    #[must_use]
    pub const fn is_finite(self) -> bool {
        match self {
            Self::Num(value) => value.is_finite(),
            Self::Row { within, .. } => within.is_finite(),
            Self::Int(_) | Self::Bool(_) => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RememberKey, Remembered, Slot};

    #[test]
    fn a_number_and_a_whole_number_read_as_each_other() {
        assert_eq!(Remembered::Int(2).as_f64(), Some(2.0));
        assert_eq!(Remembered::Num(2.0).as_i64(), Some(2));
        assert_eq!(Remembered::Num(-3.0).as_i64(), Some(-3));
        assert_eq!(Remembered::Num(2.5).as_i64(), None);
        assert_eq!(Remembered::Num(1e30).as_i64(), None);
        assert_eq!(Remembered::Num(-super::TWO_63).as_i64(), Some(i64::MIN));
        assert_eq!(Remembered::Num(super::TWO_63).as_i64(), None);
        assert_eq!(Remembered::Bool(true).as_f64(), None);
        assert_eq!(
            Remembered::Row {
                row: 3,
                within: 1.5
            }
            .as_row(),
            Some((3, 1.5))
        );
        assert_eq!(Remembered::Int(1).as_bool(), None);
    }

    #[test]
    fn a_value_with_a_number_not_finite_is_not_finite() {
        assert!(!Remembered::Num(f64::NAN).is_finite());
        assert!(!Remembered::Num(f64::INFINITY).is_finite());
        assert!(
            !Remembered::Row {
                row: 0,
                within: f32::NAN
            }
            .is_finite()
        );
        assert!(Remembered::Num(0.28).is_finite());
        assert!(Remembered::Int(i64::MAX).is_finite());
    }

    #[test]
    fn a_key_names_itself_and_a_slot_its_place() {
        const SPLIT: RememberKey = RememberKey::new("ledger.split");
        assert_eq!(SPLIT.name(), "ledger.split");
        assert_eq!(Slot::at(7).index(), 7);
    }

    #[test]
    #[should_panic(expected = "holds a '/'")]
    fn a_key_with_a_slash_is_refused() {
        let _ = RememberKey::new(std::hint::black_box("ledger/cols"));
    }

    #[test]
    #[should_panic(expected = "is empty")]
    fn an_empty_key_is_refused() {
        let _ = RememberKey::new(std::hint::black_box(""));
    }
}
