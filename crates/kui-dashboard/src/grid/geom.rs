//! The grid's geometry: whole device pixels, one column width.

use crate::spec::GridSpec;
use crate::tile::Rect;

/// The grid's geometry at one width and scale, in whole device pixels.
///
/// Every column is one width, and the slack, less than a pixel a column,
/// goes to the margins: moving a tile is then a pure translation, which
/// keeps its size and its subtree's layout. A tile `w` cells wide is
/// `w·col + (w−1)·gap` pixels, so its size in points rounds back to the
/// same pixels. The math saturates, so no width or scale panics: a grid
/// narrower than its columns gets columns of one pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    breakpoint: u8,
    cols: u16,
    col: i32,
    row: i32,
    gap: i32,
    margin: i32,
    left: i32,
    scale: f32,
}

impl Geometry {
    /// The geometry of `spec` at a width of `width` points and `scale`. A
    /// scale that is not positive and finite is taken as 1; a width that
    /// is not finite as the spec's minimum (a debug build stops: the
    /// dashboard measures its grid at a finite width), and one below 0 as
    /// 0.
    #[must_use]
    pub fn new(spec: &GridSpec, width: f32, scale: f32) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        debug_assert!(
            !width.is_infinite(),
            "the grid is measured at a finite width"
        );
        let width = if width.is_finite() {
            width.max(0.0)
        } else {
            spec.min_width()
        };
        let breakpoint = spec.breakpoint(width);
        let cols = i32::from(spec.breakpoints.get(breakpoint).cols);
        // `as` saturates, and takes a NaN to 0.
        let px = |points: f32| (points * scale).round() as i32;
        let gap = px(f32::from(spec.gap));
        let margin = px(f32::from(spec.margin));
        let row = px(f32::from(spec.row)).max(1);
        let inner = px(width)
            .saturating_sub(margin.saturating_mul(2))
            .saturating_sub((cols - 1).saturating_mul(gap));
        let col = (inner / cols).max(1);
        let slack = inner.saturating_sub(cols.saturating_mul(col)).max(0);
        Self {
            breakpoint: breakpoint as u8,
            cols: cols as u16,
            col,
            row,
            gap,
            margin,
            left: margin.saturating_add(slack / 2),
            scale,
        }
    }

    /// The breakpoint, by its index in the spec's.
    #[must_use]
    pub const fn breakpoint(&self) -> usize {
        self.breakpoint as usize
    }

    /// Its columns (1 at least).
    #[must_use]
    pub const fn cols(&self) -> u16 {
        self.cols
    }

    /// A column's width in device pixels (1 at least).
    #[must_use]
    pub const fn col(&self) -> i32 {
        self.col
    }

    /// A row's height in device pixels (1 at least).
    #[must_use]
    pub const fn row(&self) -> i32 {
        self.row
    }

    /// The gap between columns, and between rows, in device pixels.
    #[must_use]
    pub const fn gap(&self) -> i32 {
        self.gap
    }

    /// The margin above the first row and below the last, in device
    /// pixels.
    #[must_use]
    pub const fn margin(&self) -> i32 {
        self.margin
    }

    /// The first column's left edge, in device pixels: the margin and
    /// half the slack.
    #[must_use]
    pub const fn left(&self) -> i32 {
        self.left
    }

    /// Device pixels per point (positive and finite).
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    /// `rect`'s box from the grid's origin, in device pixels: x, y, width
    /// and height.
    #[must_use]
    pub fn rect_px(&self, rect: Rect) -> [i32; 4] {
        [
            self.left.saturating_add(
                i32::from(rect.x).saturating_mul(self.col.saturating_add(self.gap)),
            ),
            self.margin.saturating_add(
                i32::from(rect.y).saturating_mul(self.row.saturating_add(self.gap)),
            ),
            span(rect.w, self.col, self.gap),
            span(rect.h, self.row, self.gap),
        ]
    }

    /// The grid's height for `rows` rows, in device pixels: the rows, the
    /// gaps between them and the two margins.
    #[must_use]
    pub fn height_px(&self, rows: u32) -> i32 {
        let margins = self.margin.saturating_mul(2);
        if rows == 0 {
            return margins.max(0);
        }
        let rows = i32::try_from(rows).unwrap_or(i32::MAX);
        margins
            .saturating_add(rows.saturating_mul(self.row.saturating_add(self.gap)))
            .saturating_sub(self.gap)
            .max(0)
    }

    /// `px` device pixels, in points.
    #[must_use]
    pub fn points(&self, px: i32) -> f32 {
        px as f32 / self.scale
    }
}

/// `cells` cells of `size` pixels and the gaps between them.
fn span(cells: u16, size: i32, gap: i32) -> i32 {
    let cells = i32::from(cells);
    cells
        .saturating_mul(size)
        .saturating_add((cells - 1).max(0).saturating_mul(gap))
}

#[cfg(test)]
mod tests {
    use kui_core::layout::snap;

    use super::*;
    use crate::spec::{Breakpoints, Compact};

    /// The default spec at 1000 points and scale 1: 12 columns of
    /// (1000 − 16 − 88) / 12 = 74, a slack of 896 − 888 = 8, split 4 a side.
    #[test]
    fn columns_are_one_width_and_the_slack_is_in_the_margins() {
        let spec = GridSpec::DEFAULT;
        let geom = Geometry::new(&spec, 1000.0, 1.0);
        assert_eq!(
            (geom.breakpoint, geom.cols, geom.col, geom.gap, geom.left),
            (0, 12, 74, 8, 12)
        );
        for width in [600.0, 873.0, 1000.0, 1999.0, 2561.0] {
            for scale in [1.0, 1.5, 2.0] {
                let geom = Geometry::new(&spec, width, scale);
                let cols = i32::from(geom.cols);
                let wpx = (width * scale).round() as i32;
                let slack = wpx - 2 * geom.margin - (cols - 1) * geom.gap - cols * geom.col;
                assert!(
                    (0..cols).contains(&slack),
                    "{width} at {scale}: slack {slack} for {cols} columns"
                );
                assert_eq!(geom.left, geom.margin + slack / 2);
                // Each column steps by the same pixels: a move is a translation.
                let xs: Vec<i32> = (0..geom.cols)
                    .map(|x| geom.rect_px(Rect::new(x, 0, 1, 1))[0])
                    .collect();
                assert!(xs.windows(2).all(|w| w[1] - w[0] == geom.col + geom.gap));
                // A tile's width is the same wherever it sits.
                let widths: Vec<i32> = (0..=geom.cols - 3)
                    .map(|x| geom.rect_px(Rect::new(x, 0, 3, 1))[2])
                    .collect();
                assert!(widths.iter().all(|&w| w == 3 * geom.col + 2 * geom.gap));
            }
        }
    }

    /// A box's pixels, in points, snap back to the same pixels: the
    /// constraints a tile gets are its pixels exactly.
    #[test]
    fn boxes_round_trip_through_the_device_grid() {
        let spec = GridSpec::DEFAULT;
        for scale in [1.0, 1.5, 2.0] {
            for width in [640.0, 900.0, 1333.0] {
                let geom = Geometry::new(&spec, width, scale);
                for rect in [
                    Rect::new(0, 0, 1, 1),
                    Rect::new(2, 3, 3, 2),
                    Rect::new(geom.cols - 1, 7, 1, 4),
                ] {
                    for px in geom.rect_px(rect) {
                        let points = geom.points(px);
                        assert_eq!(snap(points, scale), points, "{px} px at {scale}");
                        assert_eq!((points * scale).round() as i32, px);
                    }
                }
                let height = geom.points(geom.height_px(9));
                assert_eq!(snap(height, scale), height);
            }
        }
    }

    #[test]
    fn the_height_is_rows_gaps_and_margins() {
        let geom = Geometry::new(&GridSpec::DEFAULT, 1000.0, 2.0);
        assert_eq!((geom.row, geom.gap, geom.margin), (128, 16, 16));
        assert_eq!(geom.height_px(0), 32, "the margins alone");
        assert_eq!(geom.height_px(1), 32 + 128);
        assert_eq!(geom.height_px(3), 32 + 3 * 128 + 2 * 16);
        assert_eq!(geom.height_px(u32::MAX), i32::MAX - 16, "saturated");
    }

    /// No width or scale panics: a 0-wide grid gets columns of a pixel, a
    /// huge one saturates, a bad scale is 1.
    #[test]
    fn degenerate_widths_and_scales_saturate() {
        let spec = GridSpec::DEFAULT;
        let zero = Geometry::new(&spec, 0.0, 1.0);
        assert_eq!((zero.breakpoint, zero.col, zero.left), (2, 1, 8));
        let narrow = Geometry::new(&spec, 100.0, 2.0);
        assert_eq!(narrow.col, (200 - 32 - 3 * 16) / 4);
        let huge = Geometry::new(&spec, 1.0e30, 1.0);
        assert!(huge.col > 0 && huge.left >= huge.margin);
        let far = huge.rect_px(Rect::new(u16::MAX, u16::MAX, u16::MAX, u16::MAX));
        assert_eq!([far[0], far[2]], [i32::MAX; 2], "saturated: {far:?}");
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(Geometry::new(&spec, 1000.0, scale).scale, 1.0);
        }
        assert_eq!(Geometry::new(&spec, -5.0, 1.0), zero);
        let least = Geometry::new(&spec, spec.min_width(), 1.0);
        assert_eq!(Geometry::new(&spec, f32::NAN, 1.0), least);
        let tiny = GridSpec {
            row: 0,
            gap: 0,
            margin: 0,
            breakpoints: Breakpoints::single(1, 0),
            compact: Compact::None,
        };
        let geom = Geometry::new(&tiny, 0.0, 1.0);
        assert_eq!((geom.col, geom.row, geom.height_px(2)), (1, 1, 2));
    }
}
