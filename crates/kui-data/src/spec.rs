//! What the worker sorts, filters and totals by: the app's [`RowSpec`], and
//! the sort it is asked for ([`SortSpec`]).

use std::cmp::Ordering;

/// How many totaled columns a spec may declare ([`RowSpec::totals_len`]).
pub const MAX_TOTALS: usize = 8;

/// The app's description of its rows: what the worker mirrors of each row,
/// how a column sorts, what a query keeps, and what it totals.
///
/// Every method runs on the worker thread, never on the UI thread. They
/// must not panic: a panic ends the worker thread (the UI then shows its
/// last publication for good).
pub trait RowSpec: Send + 'static {
    /// A row as the row table holds it.
    type Row: Copy + PartialEq + Send + 'static;
    /// What sort, filter and totals read of a row: the worker keeps one per
    /// key. The row itself, or a smaller copy of the fields they read.
    type Proj: Copy + Send + 'static;
    /// A search or filter. The UI's handler clones it once; the worker
    /// compares a new one with the current one, and does nothing when they
    /// are equal.
    type Query: Clone + PartialEq + Send + 'static;

    /// What the worker keeps of `row`.
    fn project(&self, row: &Self::Row) -> Self::Proj;

    /// An order-preserving key for column `col`: rows sort by it, then by
    /// [`Self::tie`], then by row key. All 64 bits are the key's: integers
    /// with the sign bit flipped, floats with the sign bit flipped when
    /// positive and every bit flipped when negative, text as its first
    /// eight bytes in collation order.
    ///
    /// `None` is a blank (empty text, a missing value, NaN): blanks sort
    /// after every value in both directions, among themselves by row key.
    fn sort_key(&self, p: &Self::Proj, col: u8) -> Option<u64>;

    /// The order of two rows whose [`Self::sort_key`] is equal (text past
    /// its first eight bytes). It must be a total preorder (transitive, and
    /// `Equal` both ways). The default leaves them to the row key.
    fn tie(&self, a: &Self::Proj, b: &Self::Proj, col: u8) -> Ordering {
        let _ = (a, b, col);
        Ordering::Equal
    }

    /// Whether `q` keeps the row.
    fn matches(&self, p: &Self::Proj, q: &Self::Query) -> bool;

    /// How many totaled columns [`Self::totals`] writes: at most
    /// [`MAX_TOTALS`]. The default is none.
    fn totals_len(&self) -> u8 {
        0
    }

    /// The row's part of each total, in exact minor units: the first
    /// [`Self::totals_len`] entries of `out`, which start at 0. The worker
    /// sums them in `i128` over the rows the query keeps.
    fn totals(&self, p: &Self::Proj, out: &mut [i64; MAX_TOTALS]) {
        let _ = (p, out);
    }
}

/// A sort direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Dir {
    /// Lowest first.
    #[default]
    Asc,
    /// Highest first. The exact mirror of [`Self::Asc`] for every value
    /// and every [`RowSpec::tie`], except that blanks still sort last and
    /// equal rows still sort by row key, lowest first.
    Desc,
}

/// The order the worker keeps: a column and a direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SortSpec {
    /// The column, or `None` for key order. Keys are reused once freed, so
    /// key order is not insertion order. `None` with [`Dir::Desc`] is key
    /// order, highest first.
    pub col: Option<u8>,
    /// The direction.
    pub dir: Dir,
}

impl SortSpec {
    /// Key order, lowest first.
    pub const KEYS: Self = Self {
        col: None,
        dir: Dir::Asc,
    };

    /// Column `col`, lowest first.
    #[must_use]
    pub const fn asc(col: u8) -> Self {
        Self {
            col: Some(col),
            dir: Dir::Asc,
        }
    }

    /// Column `col`, highest first.
    #[must_use]
    pub const fn desc(col: u8) -> Self {
        Self {
            col: Some(col),
            dir: Dir::Desc,
        }
    }

    /// Whether the direction is [`Dir::Desc`].
    #[must_use]
    pub const fn is_desc(self) -> bool {
        matches!(self.dir, Dir::Desc)
    }

    /// The sort in 10 bits: the column in the low 8, whether there is one
    /// in bit 8, the direction in bit 9.
    pub(crate) const fn pack(self) -> u32 {
        let col = match self.col {
            Some(col) => col as u32 | 1 << 8,
            None => 0,
        };
        col | (self.is_desc() as u32) << 9
    }

    /// The sort [`Self::pack`] wrote.
    pub(crate) const fn unpack(bits: u32) -> Self {
        Self {
            col: if bits & 1 << 8 != 0 {
                Some(bits as u8)
            } else {
                None
            },
            dir: if bits & 1 << 9 != 0 {
                Dir::Desc
            } else {
                Dir::Asc
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Dir, SortSpec};

    /// Every sort packs and unpacks to itself.
    #[test]
    fn a_sort_packs_both_ways() {
        for col in [None, Some(0), Some(7), Some(255)] {
            for dir in [Dir::Asc, Dir::Desc] {
                let sort = SortSpec { col, dir };
                assert_eq!(SortSpec::unpack(sort.pack()), sort);
                assert!(sort.pack() < 1 << 10);
            }
        }
    }
}
