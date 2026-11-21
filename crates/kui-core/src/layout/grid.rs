//! [`Grid`]: cells in rows of columns, fixed, fraction and auto widths.

use std::cell::RefCell;

use super::split::{Shares, pixels};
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
                Track::Fixed(fixed) => pixels(fixed, scale),
                _ => 0,
            };
        }
        let ask = Constraints::loose(Size::new(f32::INFINITY, c.max.height));
        let (mut column, mut next) = (0, cx.first_child());
        while let Some(cell) = next {
            next = cx.next_sibling(cell);
            if asked(self.columns[column]) {
                let width = pixels(cx.size_of(cell, ask).width, scale);
                widths[column] = widths[column].max(width);
            }
            column = (column + 1) % n;
        }
        let gap = pixels(self.gap, scale);
        let weight = |track: &Track| match *track {
            Track::Fraction(weight) if bounded => u64::from(weight),
            _ => 0,
        };
        let sum: u64 = self.columns.iter().map(weight).sum();
        if sum > 0 {
            let used: u64 = widths.iter().sum();
            let gaps = gap * (n as u64 - 1);
            let free = pixels(c.max.width, scale).saturating_sub(used + gaps);
            let mut shares = Shares::new(free, sum, || self.columns.iter().map(weight));
            for (width, track) in widths.iter_mut().zip(&self.columns) {
                let weight = weight(track);
                if weight > 0 {
                    *width = shares.next(weight);
                }
            }
        }
        let (mut height, mut row, mut rows) = (0, 0, 0_u64);
        let (mut column, mut next) = (0, cx.first_child());
        while let Some(cell) = next {
            next = cx.next_sibling(cell);
            let width = widths[column] as f32 / scale;
            let under = Constraints {
                min: Size::new(width, 0.0),
                max: Size::new(width, c.max.height),
            };
            row = row.max(pixels(cx.measure(cell, under).height, scale));
            column = (column + 1) % n;
            if column == 0 || next.is_none() {
                (height, row, rows) = (height + row, 0, rows + 1);
            }
        }
        let width = widths.iter().sum::<u64>() + gap * (n as u64 - 1);
        let height = height + gap * rows.saturating_sub(1);
        c.constrain(Size::new(width as f32 / scale, height as f32 / scale))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let (scale, n) = (cx.scale(), self.columns.len());
        let gap = pixels(self.gap, scale);
        let mut top = 0;
        let mut start = cx.first_child();
        while let Some(first) = start {
            let mut tallest = 0;
            let mut at = Some(first);
            for _ in 0..n {
                let Some(cell) = at else { break };
                tallest = tallest.max(pixels(cx.child_size(cell).height, scale));
                at = cx.next_sibling(cell);
            }
            let (mut left, mut at) = (0, Some(first));
            for _ in 0..n {
                let Some(cell) = at else { break };
                cx.place(cell, left as f32 / scale, top as f32 / scale);
                left += pixels(cx.child_size(cell).width, scale) + gap;
                at = cx.next_sibling(cell);
            }
            start = at;
            top += tallest + gap;
        }
    }
}
