//! The base a plot takes off its series' points, so that an `f32` holds
//! them exactly enough: dates in seconds, or values of 1,250,000 ± 50.

use std::ops::Range;

use kui_core::range::PlotMap;

/// How far the view may lie from the base, in px, before the base moves to
/// it. Inside that distance an `f32` place is exact to 0.004 px.
pub const BASE_REACH_PX: f64 = 65_536.0;

/// A plot's base: kept while the view lies within [`BASE_REACH_PX`] of it,
/// then moved to the view's start.
///
/// The plot body owns one and every series it draws takes the same base,
/// so they cannot disagree. A new base changes the map and every point:
/// the plot row and its ranges go out in one frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Base {
    at: Option<[f32; 2]>,
}

impl Base {
    /// No base yet: the first [`Self::follow`] takes the view's start.
    #[must_use]
    pub const fn new() -> Self {
        Self { at: None }
    }

    /// The base now, once a [`Self::follow`] has set one.
    #[must_use]
    pub const fn get(&self) -> Option<[f32; 2]> {
        self.at
    }

    /// The map of a plot whose box is `rect` (`[x0, y0, x1, y1]` in the
    /// node's units) showing `x` and `y`, with the base kept or moved. A
    /// box or a range that is empty or not finite keeps the base.
    ///
    /// The base is an `f32`: under a view shorter than the `f32` spacing
    /// at its place (about 2 s of epoch seconds) the nearest one lies past
    /// the reach, and positions there lose precision.
    #[must_use]
    pub fn follow(&mut self, rect: [f32; 4], x: Range<f64>, y: Range<f64>) -> PlotMap {
        let [x0, y0, x1, y1] = rect.map(f64::from);
        let base = [
            axis(self.at.map(|b| b[0]), &x, x1 - x0),
            axis(self.at.map(|b| b[1]), &y, y1 - y0),
        ];
        self.at = Some(base);
        PlotMap { rect, base, x, y }
    }
}

/// One axis's base: `old` while both ends of `view` lie within reach of it
/// over `px` px, else the view's start as the nearest `f32`.
fn axis(old: Option<f32>, view: &Range<f64>, px: f64) -> f32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the nearest f32 is the point"
    )]
    let start = view.start as f32;
    let fresh = if start.is_finite() {
        start
    } else {
        old.unwrap_or(0.0)
    };
    let Some(old) = old else {
        return fresh;
    };
    let per_px = px / (view.end - view.start);
    if !(per_px.is_finite() && per_px > 0.0 && start.is_finite()) {
        return old;
    }
    let far = (view.start - f64::from(old))
        .abs()
        .max((view.end - f64::from(old)).abs());
    if far * per_px <= BASE_REACH_PX {
        old
    } else {
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: [f32; 4] = [0.0, 0.0, 1_000.0, 500.0];

    #[test]
    fn the_first_view_sets_it_and_a_near_pan_keeps_it() {
        let mut base = Base::new();
        let map = base.follow(RECT, 1_700_000_000.0..1_700_086_400.0, 0.0..120.0);
        assert_eq!(map.base, [1_700_000_000.0, 0.0]);
        // Within 65,536 px: 86.4 s a px, so about 5.6 million s away.
        let near = base.follow(RECT, 1_705_000_000.0..1_705_086_400.0, 0.0..120.0);
        assert_eq!(near.base, map.base);
    }

    #[test]
    fn a_far_pan_or_a_deep_zoom_moves_it_to_the_view() {
        let mut base = Base::new();
        let _ = base.follow(RECT, 0.0..1_000.0, 0.0..1.0);
        // 70,000 px to the right at 1 unit a px.
        let far = base.follow(RECT, 70_000.0..71_000.0, 0.0..1.0);
        assert_eq!(far.base, [70_000.0, 0.0]);
        // The same place at 100 px a unit: 50,000 units is 5 million px.
        let _ = base.follow(RECT, 0.0..1_000.0, 0.0..1.0);
        let deep = base.follow(RECT, 50_000.0..50_010.0, 0.0..1.0);
        assert_eq!(deep.base[0], 50_000.0);
    }

    #[test]
    fn an_empty_box_or_range_keeps_it() {
        let mut base = Base::new();
        let _ = base.follow(RECT, 10.0..20.0, 5.0..6.0);
        let empty = base.follow([0.0, 0.0, 0.0, 0.0], 9e9..9e9, f64::NAN..1.0);
        assert_eq!(empty.base, [10.0, 5.0]);
    }
}
