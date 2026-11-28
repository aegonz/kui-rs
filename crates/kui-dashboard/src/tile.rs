//! What a dashboard holds: tiles, by id and kind, in rects of grid cells.

use std::num::NonZeroU64;

/// A tile's id: unique in its dashboard, chosen by the app, which keeps
/// it across runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileId(pub NonZeroU64);

impl TileId {
    /// The id `id`; `None` for 0.
    #[must_use]
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    /// The id as a number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// What a tile shows, numbered by the app: its [`crate::Tiles`] gives the kind's
/// [`crate::Sizing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileKind(pub u32);

/// A rect of grid cells: the column `x` and row `y` of its top-left cell,
/// `w` columns wide and `h` rows tall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    /// Its first column.
    pub x: u16,
    /// Its first row.
    pub y: u16,
    /// Its width in columns.
    pub w: u16,
    /// Its height in rows.
    pub h: u16,
}

impl Rect {
    /// The rect at column `x` and row `y`, `w` columns by `h` rows.
    #[must_use]
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    /// The column past its right edge.
    #[must_use]
    pub const fn right(self) -> u32 {
        self.x as u32 + self.w as u32
    }

    /// The row past its bottom edge.
    #[must_use]
    pub const fn bottom(self) -> u32 {
        self.y as u32 + self.h as u32
    }

    /// Whether it has no cell.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// Whether it and `other` share a cell; an empty rect shares none.
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && (self.x as u32) < other.right()
            && (other.x as u32) < self.right()
            && (self.y as u32) < other.bottom()
            && (other.y as u32) < self.bottom()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_overlap_when_they_share_a_cell() {
        let a = Rect::new(0, 0, 3, 2);
        assert!(a.overlaps(Rect::new(2, 1, 3, 2)));
        assert!(!a.overlaps(Rect::new(3, 0, 3, 2)), "side by side");
        assert!(!a.overlaps(Rect::new(0, 2, 3, 2)), "one above the other");
        assert!(!a.overlaps(Rect::new(1, 1, 0, 0)), "an empty rect");
        let edge = Rect::new(u16::MAX, u16::MAX, u16::MAX, u16::MAX);
        assert_eq!((edge.right(), edge.bottom()), (131_070, 131_070));
    }
}
