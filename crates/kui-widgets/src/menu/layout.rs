//! Where a menu's rows lie: the running sum of their heights, made once per
//! item list, and the walks over it (design 1.4 §5.2). Hit tests, the
//! highlight, reveal and the keys all use it.

use super::{MAX_ROWS, RowKind, RowMask};

/// A row that can be picked: its height, in points.
pub const ITEM_HEIGHT: f32 = 24.0;
/// A separator's height, in points.
pub const SEPARATOR_HEIGHT: f32 = 9.0;
/// A heading's height, in points.
pub const HEADING_HEIGHT: f32 = 22.0;
/// The space above the first row and below the last, in points: a menu's
/// end padding. The sum starts and ends with it, so cutting n points off
/// the top of a menu is a scroll offset of exactly n points.
pub const END_PADDING: f32 = 5.0;

/// The height of a row of `kind`.
#[must_use]
pub const fn row_height(kind: RowKind) -> f32 {
    match kind {
        RowKind::Item => ITEM_HEIGHT,
        RowKind::Separator => SEPARATOR_HEIGHT,
        RowKind::Heading => HEADING_HEIGHT,
    }
}

/// The rows of one list: their kinds and their tops, in the list's own
/// points (0 at the list's top edge, above the end padding).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Layout {
    kinds: Box<[RowKind]>,
    /// `tops[i]` is row `i`'s top; `tops[len]` the last row's bottom.
    tops: Box<[f32]>,
}

/// A step the keys take through a menu's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Down: the next row.
    Next,
    /// Up: the previous row.
    Back,
    /// Home.
    First,
    /// End.
    Last,
    /// Page Down: about one visible height down.
    PageDown,
    /// Page Up: about one visible height up.
    PageUp,
}

impl Layout {
    /// The layout of rows of `kinds`, at most [`MAX_ROWS`].
    pub(crate) fn new(kinds: Box<[RowKind]>) -> Self {
        debug_assert!(kinds.len() <= MAX_ROWS);
        let mut tops = Vec::with_capacity(kinds.len() + 1);
        let mut at = END_PADDING;
        for &kind in &kinds {
            tops.push(at);
            at += row_height(kind);
        }
        tops.push(at);
        Self {
            kinds,
            tops: tops.into_boxed_slice(),
        }
    }

    /// How many rows.
    pub(crate) const fn len(&self) -> usize {
        self.kinds.len()
    }

    /// Row `row`'s kind.
    pub(crate) fn kind(&self, row: usize) -> Option<RowKind> {
        self.kinds.get(row).copied()
    }

    /// The whole list's height: the rows and both end paddings.
    pub(crate) fn height(&self) -> f32 {
        self.tops[self.len()] + END_PADDING
    }

    /// Row `row`'s top and bottom.
    pub(crate) fn span(&self, row: usize) -> Option<[f32; 2]> {
        (row < self.len()).then(|| [self.tops[row], self.tops[row + 1]])
    }

    /// The row at `y` in the list's points: the one whose span holds it
    /// (its top in, its bottom out); none in the end paddings or past them.
    pub(crate) fn row_at(&self, y: f32) -> Option<usize> {
        let len = self.len();
        if !(y >= self.tops[0] && y < self.tops[len]) {
            return None;
        }
        // The first top past `y`, less one.
        Some(self.tops[..len].partition_point(|&top| top <= y) - 1)
    }

    /// Whether `row` can be picked: an item, and on in `enabled`.
    pub(crate) fn selectable(&self, row: usize, enabled: RowMask) -> bool {
        self.kind(row) == Some(RowKind::Item) && enabled.get(row)
    }

    /// The row the keys go to from `from` by `step`, passing separators,
    /// headings and rows off in `enabled`; it stops at the ends, never
    /// wrapping. With no row (`from` none), Down and Page Down go to the
    /// first, Up and Page Up to the last. `port` is the visible height,
    /// for the page steps. None when no row takes the step: the keys stay.
    pub(crate) fn step(
        &self,
        from: Option<usize>,
        step: Step,
        enabled: RowMask,
        port: f32,
    ) -> Option<usize> {
        let first = || (0..self.len()).find(|&row| self.selectable(row, enabled));
        let last = || {
            (0..self.len())
                .rev()
                .find(|&row| self.selectable(row, enabled))
        };
        let Some(from) = from.filter(|&row| row < self.len()) else {
            return match step {
                Step::Next | Step::First | Step::PageDown => first(),
                Step::Back | Step::Last | Step::PageUp => last(),
            };
        };
        let to = match step {
            Step::First => first(),
            Step::Last => last(),
            Step::Next => (from + 1..self.len()).find(|&row| self.selectable(row, enabled)),
            Step::Back => (0..from).rev().find(|&row| self.selectable(row, enabled)),
            Step::PageDown => {
                // The last row that starts within a page below, else the
                // next one.
                let limit = self.tops[from] + port.max(0.0);
                (from + 1..self.len())
                    .take_while(|&row| self.tops[row] <= limit)
                    .filter(|&row| self.selectable(row, enabled))
                    .last()
                    .or_else(|| self.step(Some(from), Step::Next, enabled, port))
            }
            Step::PageUp => {
                let limit = self.tops[from] - port.max(0.0);
                (0..from)
                    .rev()
                    .take_while(|&row| self.tops[row] >= limit)
                    .filter(|&row| self.selectable(row, enabled))
                    .last()
                    .or_else(|| self.step(Some(from), Step::Back, enabled, port))
            }
        };
        to.filter(|&row| row != from)
    }
}
