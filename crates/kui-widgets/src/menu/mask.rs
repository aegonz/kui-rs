//! [`RowMask`]: one bit for each of a menu's rows.

use super::MAX_ROWS;

/// One bit for each of a menu's rows, at most [`MAX_ROWS`]: which rows can
/// be picked now, or which carry a check.
///
/// `Copy`, 32 bytes, so it travels in a button's props and a row turning on
/// or off never makes a new list.
///
/// Made from a list's values with [`super::MenuItems::mask`]; a row past
/// [`MAX_ROWS`] reads off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowMask([u64; MAX_ROWS / 64]);

impl RowMask {
    /// Every row on: a menu whose rows can all be picked.
    pub const ALL: Self = Self([u64::MAX; MAX_ROWS / 64]);

    /// Every row off: a menu with no checks.
    pub const NONE: Self = Self([0; MAX_ROWS / 64]);

    /// Whether `row` is on.
    #[must_use]
    pub const fn get(self, row: usize) -> bool {
        row < MAX_ROWS && self.0[row / 64] & (1 << (row % 64)) != 0
    }

    /// This mask with `row` turned `on` (or off); a row past [`MAX_ROWS`]
    /// leaves it as it is.
    #[must_use]
    pub const fn with(mut self, row: usize, on: bool) -> Self {
        if row < MAX_ROWS {
            let bit = 1 << (row % 64);
            if on {
                self.0[row / 64] |= bit;
            } else {
                self.0[row / 64] &= !bit;
            }
        }
        self
    }
}

impl Default for RowMask {
    /// Every row off.
    fn default() -> Self {
        Self::NONE
    }
}
