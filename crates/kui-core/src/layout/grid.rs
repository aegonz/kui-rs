//! [`Grid`]: cells in rows of columns, fixed, fraction and auto widths.

use std::cell::RefCell;

use super::split::{Shares, device_px};
use super::{Constraints, Size};
use crate::phase::{Body, MeasureCx, PlaceCx, Rd, lane};

/// A [`Grid`] column's width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Track {
    /// This many logical units.
    Fixed(f32),
    /// A share, by weight, of the width the other columns and the gaps
    /// leave; as [`Track::Auto`] under an unbounded width.
    Fraction(u16),
    /// As wide as its widest cell asks to be: each cell is asked its size
    /// under an unbounded width ([`MeasureCx::size_of`]).
    Auto,
}

/// Cells in rows of columns: child `i` sits in column `i % n` of row
/// `i / n`, for `n` columns.
///
/// **Measure.** Fixed columns take their width. Each cell of an auto
/// column is asked its size under an unbounded width and the grid's max
/// height (a dry query: committed nothing, its reads charged to the grid),
/// and the column takes the widest. Fraction columns split the width left
/// by weight, in whole device pixels, largest remainder first. Then each
/// cell is committed once, tight to its column's width and up to the
/// grid's max height; a row is as tall as its tallest cell. The grid is
/// its columns and gaps wide and its rows and gaps tall, within its
/// constraints.
///
/// **Place.** From the committed sizes alone: a cell's left is the widths
/// before it in its row, and its top the heights of the rows above.
///
/// Cost: a run asks each auto cell once and commits each cell once, so
/// every run of the grid, whatever marked it, re-runs its auto cells in
/// dry mode (the dry cost, named in design §8). A place walks each row
/// twice. The column widths are kept in a buffer the grid allocates once,
/// when made.
#[derive(Debug)]
pub struct Grid {
    columns: Vec<Track>,
    gap: f32,
    /// Each column's width in device pixels: a run's scratch.
    widths: RefCell<Vec<u64>>,
}

impl Grid {
    /// A grid of `columns`, with `gap` logical units between two columns
    /// and between two rows.
    pub fn new(columns: impl Into<Vec<Track>>, gap: f32) -> Self {
        let columns = columns.into();
        let widths = RefCell::new(vec![0; columns.len()]);
        Self {
            columns,
            gap,
            widths,
        }
    }

    /// Update `columns` and `gap` in place, reusing the internal column and
    /// scratch buffers whenever `columns.len()` fits the existing capacity
    /// (`0` allocations on a `gap` change or a column swap within capacity).
    pub fn set(&mut self, columns: &[Track], gap: f32) {
        if self.columns == columns && self.gap.to_bits() == gap.to_bits() {
            return;
        }
        self.columns.clear();
        self.columns.extend_from_slice(columns);
        self.gap = gap;
        self.widths.get_mut().resize(columns.len(), 0);
    }
}

impl Body for Grid {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (c, scale, n) = (cx.constraints(), cx.scale(), self.columns.len());
        if n == 0 {
            return c.constrain(Size::ZERO);
        }
        let mut widths = self.widths.borrow_mut();
        let bounded = c.max.width.is_finite();
        let asked = |track: Track| {
            track == Track::Auto || (!bounded && matches!(track, Track::Fraction(_)))
        };
        for (width, &track) in widths.iter_mut().zip(&self.columns) {
            *width = match track {
                Track::Fixed(fixed) => device_px(fixed, scale),
                _ => 0,
            };
        }
        let ask = Constraints::loose(Size::new(f32::INFINITY, c.max.height));
        let (mut column, mut next) = (0, cx.first_child());
        while let Some(cell) = next {
            next = cx.next_sibling(cell);
            if asked(self.columns[column]) {
                let width = device_px(cx.size_of(cell, ask).width, scale);
                widths[column] = widths[column].max(width);
            }
            column = (column + 1) % n;
        }
        let gap = device_px(self.gap, scale);
        let weight = |track: &Track| match *track {
            Track::Fraction(weight) if bounded => u64::from(weight),
            _ => 0,
        };
        let sum: u64 = self.columns.iter().map(weight).sum();
        if sum > 0 {
            let used: u64 = widths.iter().copied().fold(0_u64, u64::saturating_add);
            let gaps = gap.saturating_mul(n as u64 - 1);
            let free = device_px(c.max.width, scale).saturating_sub(used.saturating_add(gaps));
            let mut shares = Shares::new(free, sum, || self.columns.iter().map(weight));
            for (width, track) in widths.iter_mut().zip(&self.columns) {
                let weight = weight(track);
                if weight > 0 {
                    *width = shares.next(weight);
                }
            }
        }
        let (mut height, mut row, mut rows) = (0_u64, 0_u64, 0_u64);
        let (mut column, mut next) = (0, cx.first_child());
        while let Some(cell) = next {
            next = cx.next_sibling(cell);
            let width = widths[column] as f32 / scale;
            let under = Constraints {
                min: Size::new(width, 0.0),
                max: Size::new(width, c.max.height),
            };
            row = row.max(device_px(cx.measure(cell, under).height, scale));
            column = (column + 1) % n;
            if column == 0 || next.is_none() {
                (height, row, rows) = (height.saturating_add(row), 0, rows + 1);
            }
        }
        let width = widths
            .iter()
            .copied()
            .fold(0_u64, u64::saturating_add)
            .saturating_add(gap.saturating_mul(n as u64 - 1));
        let height = height.saturating_add(gap.saturating_mul(rows.saturating_sub(1)));
        c.constrain(Size::new(width as f32 / scale, height as f32 / scale))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let (scale, n) = (cx.scale(), self.columns.len());
        if n == 0 {
            return;
        }
        let gap = device_px(self.gap, scale);
        let mut top = 0_u64;
        let mut start = cx.first_child();
        while let Some(first) = start {
            let mut tallest = 0_u64;
            let mut at = Some(first);
            for _ in 0..n {
                let Some(cell) = at else { break };
                tallest = tallest.max(device_px(cx.child_size(cell).height, scale));
                at = cx.next_sibling(cell);
            }
            let (mut left, mut at) = (0_u64, Some(first));
            for _ in 0..n {
                let Some(cell) = at else { break };
                cx.place(cell, left as f32 / scale, top as f32 / scale);
                left = left
                    .saturating_add(device_px(cx.child_size(cell).width, scale))
                    .saturating_add(gap);
                at = cx.next_sibling(cell);
            }
            start = at;
            top = top.saturating_add(tallest).saturating_add(gap);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{MountSpec, NodeKind};
    use crate::phase::{Config, Phases};
    use crate::slots::At;
    use kui_records::{DeltaCapacity, FrameDelta};

    #[test]
    fn grid_set_reuses_buffers_within_capacity() {
        let mut grid = Grid::new([Track::Fixed(80.0), Track::Fraction(1), Track::Auto], 4.0);
        let cols_ptr = grid.columns.as_ptr();
        let widths_ptr = grid.widths.get_mut().as_ptr();
        grid.set(&[Track::Fixed(80.0), Track::Fraction(1), Track::Auto], 12.0);
        assert_eq!(grid.columns.as_ptr(), cols_ptr, "gap update reuses columns");
        assert_eq!(
            grid.widths.get_mut().as_ptr(),
            widths_ptr,
            "gap update reuses widths"
        );
        assert_eq!(grid.gap, 12.0);

        grid.set(&[Track::Fixed(100.0), Track::Fixed(100.0)], 12.0);
        assert_eq!(
            grid.columns.as_ptr(),
            cols_ptr,
            "narrower column swap reuses columns"
        );
        assert_eq!(
            grid.widths.get_mut().as_ptr(),
            widths_ptr,
            "narrower column swap reuses widths"
        );
        assert_eq!(grid.columns.len(), 2);
        assert_eq!(grid.widths.get_mut().len(), 2);
    }

    #[test]
    fn grid_saturates_huge_gap_without_overflow_panic() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(300, 200, 1.0);
        let grid_node = {
            let mut lease = phases.lease();
            let root = lease.root();
            let grid = lease
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(0)),
                    Grid::new(
                        [Track::Fixed(50.0), Track::Fraction(1), Track::Fixed(50.0)],
                        f32::MAX,
                    ),
                )
                .expect("grid");
            for _ in 0..3 {
                lease
                    .mount(Some(grid), At::End, MountSpec::new(NodeKind::new(0)), ())
                    .expect("cell");
            }
            grid
        };
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 4 << 10,
            segments: 8,
            runs: 8,
            edits: 8,
            ids: 8,
        });
        phases.frame(true, &mut delta);
        let rect = phases.rect(grid_node).expect("grid measured");
        assert!(rect[2].is_finite() && rect[3].is_finite());
    }
}
