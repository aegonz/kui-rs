//! [`Cats`]: categories × stacks of exact amounts at one scale.

use kui_locale::Fixed;

use super::{CatLabel, warn_grew};

/// Categories × stacks of exact amounts at one scale: the data of a bar
/// chart (12 months by up to 8 regions, in cents).
///
/// Amounts are `i64` digits at [`Self::scale`] decimals (`Fixed`'s raw
/// form: `12_345` at scale 2 is 123.45). Category `c`'s amount in stack `s`
/// is `minor(c, s)` ([`Self::minor`]). A stacked chart draws a category's positive
/// amounts up from 0 and its negative ones down from 0, each in stack
/// order; a grouped chart draws them side by side.
///
/// Capacity is reserved once ([`Self::with_capacity`]); [`Self::set_from`]
/// and [`Self::set_one`] copy into it and allocate nothing while the data
/// fits (past it they allocate, and a debug build warns). Both return
/// whether anything changed, for `Local::edit_if`: equal contents mark no
/// reader. A clone holds room for its contents only: reserve again before
/// writing more into it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Cats {
    cats: Vec<CatLabel>,
    stacks: Vec<CatLabel>,
    /// By category, then stack: `values[cat * stacks.len() + stack]`.
    values: Vec<i64>,
    scale: u8,
}

impl Cats {
    /// No data, with room for `cats` categories of `stacks` stacks.
    #[must_use]
    pub fn with_capacity(cats: usize, stacks: usize) -> Self {
        Self {
            cats: Vec::with_capacity(cats),
            stacks: Vec::with_capacity(stacks),
            values: Vec::with_capacity(cats.saturating_mul(stacks)),
            scale: 0,
        }
    }

    /// Copies `cats`, `stacks` and their amounts (`minor`, by category then
    /// stack: `cats.len() × stacks.len()` of them, at `scale` decimals).
    /// Returns whether anything changed; on no change nothing is written.
    ///
    /// A `minor` shorter than that leaves the rest 0, and a longer one's
    /// extra amounts are dropped (a debug build stops on either: it is a
    /// caller's bug). A `scale` past `MAX_SCALE` is no number, and the
    /// chart reads it as no data (a debug build stops on it).
    pub fn set_from(
        &mut self,
        cats: &[CatLabel],
        stacks: &[CatLabel],
        minor: &[i64],
        scale: u8,
    ) -> bool {
        debug_assert!(
            scale <= kui_locale::MAX_SCALE,
            "Cats::set_from: scale {scale} past MAX_SCALE"
        );
        let n = cats.len().saturating_mul(stacks.len());
        debug_assert_eq!(
            minor.len(),
            n,
            "Cats::set_from: {} amounts for {} categories × {} stacks",
            minor.len(),
            cats.len(),
            stacks.len()
        );
        let given = &minor[..minor.len().min(n)];
        let same = self.scale == scale
            && self.cats == cats
            && self.stacks == stacks
            && self.values.len() == n
            && self.values[..given.len()] == *given
            && self.values[given.len()..].iter().all(|&v| v == 0);
        if same {
            return false;
        }
        warn_grew("Cats categories", cats.len(), self.cats.capacity());
        warn_grew("Cats stacks", stacks.len(), self.stacks.capacity());
        warn_grew("Cats amounts", n, self.values.capacity());
        self.cats.clear();
        self.cats.extend_from_slice(cats);
        self.stacks.clear();
        self.stacks.extend_from_slice(stacks);
        self.values.clear();
        self.values.extend_from_slice(given);
        self.values.resize(n, 0);
        self.scale = scale;
        true
    }

    /// Sets category `cat`'s amount in stack `stack`, at [`Self::scale`].
    /// Returns whether it changed: `false` for an equal amount, and for a
    /// category or stack past the data (a debug build stops on that).
    pub fn set_one(&mut self, cat: usize, stack: usize, minor: i64) -> bool {
        let Some(at) = self.index(cat, stack) else {
            debug_assert!(
                false,
                "Cats::set_one: ({cat}, {stack}) past {} × {}",
                self.cats.len(),
                self.stacks.len()
            );
            return false;
        };
        if self.values[at] == minor {
            return false;
        }
        self.values[at] = minor;
        true
    }

    /// The categories' labels, in order.
    #[must_use]
    pub fn cats(&self) -> &[CatLabel] {
        &self.cats
    }

    /// The stacks' labels, in order.
    #[must_use]
    pub fn stacks(&self) -> &[CatLabel] {
        &self.stacks
    }

    /// The decimals every amount has.
    #[must_use]
    pub const fn scale(&self) -> u8 {
        self.scale
    }

    /// Whether there is no amount: no category or no stack.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The room reserved: categories and stacks.
    #[must_use]
    pub fn capacity(&self) -> (usize, usize) {
        (self.cats.capacity(), self.stacks.capacity())
    }

    /// Category `cat`'s amount in stack `stack`, as digits at
    /// [`Self::scale`].
    #[must_use]
    pub fn minor(&self, cat: usize, stack: usize) -> Option<i64> {
        self.index(cat, stack).map(|at| self.values[at])
    }

    /// Category `cat`'s amount in stack `stack`.
    #[must_use]
    pub fn value(&self, cat: usize, stack: usize) -> Option<Fixed> {
        self.minor(cat, stack)
            .map(|raw| Fixed::new(raw, self.scale))
    }

    /// Category `cat`'s amounts, one a stack, as digits.
    #[must_use]
    pub fn row(&self, cat: usize) -> &[i64] {
        let n = self.stacks.len();
        let start = cat.saturating_mul(n).min(self.values.len());
        let end = start.saturating_add(n).min(self.values.len());
        &self.values[start..end]
    }

    /// Category `cat`'s stacked extent as digits, exact: the sum of its
    /// negative amounts (at most 0) and of its positive ones (at least 0).
    #[must_use]
    pub fn stack_sums(&self, cat: usize) -> (i128, i128) {
        self.stack_sums_shown(cat, 0)
    }

    /// [`Self::stack_sums`] of the stacks `hidden` leaves shown: stack `k`
    /// is hidden when bit `k` is set (stacks past 15 are always shown).
    #[must_use]
    pub fn stack_sums_shown(&self, cat: usize, hidden: u16) -> (i128, i128) {
        let add = |(down, up): (i128, i128), v: i64| {
            if v < 0 {
                (down + i128::from(v), up)
            } else {
                (down, up + i128::from(v))
            }
        };
        let row = self.row(cat).iter();
        if hidden == 0 {
            row.fold((0, 0), |sums, &v| add(sums, v))
        } else {
            (row.enumerate())
                .filter(|&(k, _)| shown(k, hidden))
                .fold((0, 0), |sums, (_, &v)| add(sums, v))
        }
    }

    /// The lowest and highest the chart draws, at [`Self::scale`]: the
    /// stacked extents' when `stacked` (every category's negative and
    /// positive sums), the amounts' own otherwise. Both 0 with no data;
    /// a sum past `i64` saturates.
    #[must_use]
    pub fn extent(&self, stacked: bool) -> (Fixed, Fixed) {
        self.extent_shown(stacked, 0)
    }

    /// [`Self::extent`] of the stacks `hidden` leaves shown (see
    /// [`Self::stack_sums_shown`]); both 0 when none is.
    #[must_use]
    pub fn extent_shown(&self, stacked: bool, hidden: u16) -> (Fixed, Fixed) {
        let n = self.stacks.len();
        let any = (0..n).any(|k| shown(k, hidden));
        let (lo, hi) = if self.values.is_empty() || !any {
            (0, 0)
        } else if stacked {
            (0..self.cats.len())
                .map(|cat| self.stack_sums_shown(cat, hidden))
                .fold((0, 0), |(lo, hi), (down, up)| (down.min(lo), up.max(hi)))
        } else {
            let wider =
                |(lo, hi): (i128, i128), v: i64| (lo.min(i128::from(v)), hi.max(i128::from(v)));
            let all = (i128::MAX, i128::MIN);
            if hidden == 0 {
                self.values.iter().fold(all, |ends, &v| wider(ends, v))
            } else {
                (self.values.iter().enumerate())
                    .filter(|&(i, _)| shown(i % n, hidden))
                    .fold(all, |ends, (_, &v)| wider(ends, v))
            }
        };
        (
            Fixed::new(saturate(lo), self.scale),
            Fixed::new(saturate(hi), self.scale),
        )
    }

    /// The amount's index, if both are in the data.
    fn index(&self, cat: usize, stack: usize) -> Option<usize> {
        (cat < self.cats.len() && stack < self.stacks.len())
            .then(|| cat * self.stacks.len() + stack)
    }
}

/// Whether stack `k` is shown under the hidden mask `hidden`.
#[must_use]
pub(crate) const fn shown(k: usize, hidden: u16) -> bool {
    k >= 16 || hidden & (1 << k) == 0
}

/// `v` held to `i64`.
pub(super) fn saturate(v: i128) -> i64 {
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<CatLabel> {
        list.iter().map(|n| CatLabel::text(n)).collect()
    }

    /// Test 8: equal contents report no change and write nothing; any
    /// difference (a label, an amount, the scale) reports one.
    #[test]
    fn equal_contents_report_no_change() {
        let cats = names(&["Jan", "Feb", "Mar"]);
        let stacks = names(&["North", "South"]);
        let minor = [100, 200, -50, 300, 0, 7];
        let mut c = Cats::with_capacity(3, 2);
        assert!(c.set_from(&cats, &stacks, &minor, 2), "first fill");
        assert!(!c.set_from(&cats, &stacks, &minor, 2), "equal");
        assert!(c.set_from(&cats, &stacks, &minor, 1), "scale");
        assert!(c.set_from(&cats, &stacks, &minor, 2));
        let mut other = minor;
        other[5] = 8;
        assert!(c.set_from(&cats, &stacks, &other, 2), "an amount");
        assert!(
            c.set_from(&names(&["Jan", "Feb", "Apr"]), &stacks, &other, 2),
            "a label"
        );
        assert!(!c.set_one(0, 1, 200), "an equal amount");
        assert!(c.set_one(0, 1, 201));
        assert_eq!(c.minor(0, 1), Some(201));
        assert_eq!(c.value(1, 0), Some(Fixed::new(-50, 2)));
        assert_eq!(c.row(2), &[0, 8]);
        assert_eq!((c.minor(3, 0), c.minor(0, 2)), (None, None));
    }

    /// Stacked extents sum each category's negatives and positives apart
    /// (exact, in `i128`); grouped extents are the amounts' own.
    #[test]
    fn extents_sum_signs_apart() {
        let mut c = Cats::with_capacity(2, 3);
        c.set_from(
            &names(&["a", "b"]),
            &names(&["x", "y", "z"]),
            &[5, -3, 4, -10, 2, -1],
            0,
        );
        assert_eq!(c.stack_sums(0), (-3, 9));
        assert_eq!(c.stack_sums(1), (-11, 2));
        assert_eq!(c.extent(true), (Fixed::new(-11, 0), Fixed::new(9, 0)));
        assert_eq!(c.extent(false), (Fixed::new(-10, 0), Fixed::new(5, 0)));
        let empty = Cats::with_capacity(0, 0);
        assert_eq!(empty.extent(true), (Fixed::new(0, 0), Fixed::new(0, 0)));
        // Sums past i64 saturate rather than wrap.
        let mut big = Cats::with_capacity(1, 2);
        big.set_from(
            &names(&["a"]),
            &names(&["x", "y"]),
            &[i64::MAX, i64::MAX],
            0,
        );
        assert_eq!(big.stack_sums(0), (0, 2 * i128::from(i64::MAX)));
        assert_eq!(big.extent(true).1, Fixed::new(i64::MAX, 0));
    }

    /// A hidden stack adds to no extent, stacked or grouped; with every
    /// stack hidden both ends are 0.
    #[test]
    fn hidden_stacks_leave_the_extents() {
        let mut c = Cats::with_capacity(2, 3);
        c.set_from(
            &names(&["a", "b"]),
            &names(&["x", "y", "z"]),
            &[5, -3, 4, -10, 2, -1],
            0,
        );
        let f = |raw| Fixed::new(raw, 0);
        // y hidden: a is 5 and 4, b is -10 and -1.
        assert_eq!(c.stack_sums_shown(0, 0b010), (0, 9));
        assert_eq!(c.stack_sums_shown(1, 0b010), (-11, 0));
        assert_eq!(c.extent_shown(true, 0b010), (f(-11), f(9)));
        assert_eq!(c.extent_shown(false, 0b010), (f(-10), f(5)));
        // x hidden: the grouped ends are y's and z's alone.
        assert_eq!(c.extent_shown(false, 0b001), (f(-3), f(4)));
        assert_eq!(c.extent_shown(true, 0b001), (f(-3), f(4)));
        assert_eq!(c.extent_shown(false, 0b111), (f(0), f(0)));
        assert_eq!(c.extent_shown(true, 0), c.extent(true));
        assert_eq!(c.extent_shown(false, 0), c.extent(false));
    }
}
