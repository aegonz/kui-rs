//! x/y series: points in the app's state, thinned for the screen.
//!
//! A [`Series`] holds its points in `f64`, x running forward, a missing
//! value as NaN. A plot body owns a [`Base`] and one [`Window`] a series,
//! and in its `Props` hands kui-core what the window holds:
//!
//! ```
//! use kui_chart::series::{Base, DrawSpec, Series, Window};
//!
//! let mut rainfall = Series::with_capacity(4_000); // in the app's state
//! for day in 0..365 {
//!     rainfall.push(20_000.0 + f64::from(day), f64::from(day % 9)).unwrap();
//! }
//!
//! // The plot body's own, made once (2,560: the widest the plot draws, in device px).
//! let mut base = Base::new();
//! let mut window = Window::for_series(&rainfall, 2_560.0);
//!
//! // In its Props: the map for `set_plot`, the points for `set_points`.
//! let map = base.follow([0.0, 0.0, 800.0, 300.0], 20_000.0..20_365.0, 0.0..10.0);
//! let draw = DrawSpec { scale: 1.0, stroke_pt: 2.0 };
//! let view = rainfall.window(&mut window, &map, draw);
//! assert_eq!(view.base, map.base);
//! assert_eq!(view.points.len(), 365);
//! ```
//!
//! - **The window thins on the CPU.** Buckets a power of two wide in x,
//!   between 1/32 and 1/16 of a device px (widened if a very thick stroke
//!   would otherwise pass the shader's column limit), counted from x = 0 so
//!   a pan never regroups, keep their lowest and highest values in time
//!   order: at most 64 points a device px reach the GPU, whatever the
//!   spacing, and every pixel column stays inside [`COLUMN_SEGMENTS`].
//! - **The whole series goes out once** when it fits the plot's own device
//!   width and column limit and does not end millions of px away, so a
//!   resize writes no points while it fits.
//! - **From 4,096 points** a min/max tree answers a bucket's extremes and
//!   the y axis's fit ([`Series::y_range`]) in a few dozen reads.

mod base;
mod smooth;
mod tree;
mod window;

pub use base::{BASE_REACH_PX, Base};
pub use kui_core::range::{PlotMap, Points};
pub use window::{COLUMN_SEGMENTS, DrawSpec, POINTS_PER_PX, Window, WindowStats};

use std::fmt;
use std::ops::{Range, RangeInclusive};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::data::warn_grew;
use tree::{NONE, TREE_MIN, Tree};

/// The most points a series holds.
pub const MAX_LEN: usize = 1 << 31;

/// Why [`Series::push`] or [`Series::set_last`] refused a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Its x is before the last point's: a series runs forward in x.
    Backwards,
    /// Its x is not finite, or its y is infinite. A missing y is NaN.
    NotFinite,
    /// The series holds [`MAX_LEN`] points.
    Full,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Backwards => "the point's x is before the last point's",
            Self::NotFinite => "the point's x is not finite, or its y is infinite",
            Self::Full => "the series is full",
        })
    }
}

impl std::error::Error for Refused {}

/// Counters of a series.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeriesStats {
    /// The nodes of its min/max tree (none under 4,096 points).
    pub tree_nodes: usize,
    /// The tree nodes the last push or [`Series::set_last`] wrote: one a
    /// level, all of them on the push that builds it.
    pub push_nodes: usize,
}

/// A new stamp: one process-wide counter, so two contents never share one.
fn next_stamp() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Points in x order: dates as days, times as seconds, any `f64` unit. A
/// missing value is a NaN y; a run of them draws as one gap.
///
/// It reserves its capacity once ([`Self::with_capacity`]), the min/max
/// tree's room included, so a push that fits allocates nothing. A clone
/// holds room for its contents only.
#[derive(Debug, Clone)]
pub struct Series {
    xs: Vec<f64>,
    ys: Vec<f64>,
    tree: Tree,
    /// Its contents' stamp: a new one at each change. A window keeps what
    /// it holds while the stamp it was written from stays.
    stamp: u64,
    push_nodes: usize,
    /// The narrowest x extent of [`COLUMN_RUN`] consecutive points, or
    /// infinity while the series holds fewer.
    min_column_span: f64,
}

/// The points in a row whose narrowest extent [`Series::push`] keeps: 2
/// fewer than kui-core's check reads ([`COLUMN_SEGMENTS`]). A series sent
/// whole draws a run of missing values as one marker at the gap's middle,
/// so of the check's points in a row the first and the last may be markers,
/// away from the missing points they stand for. The others lie within the
/// extent of as many points of the series, or more.
const COLUMN_RUN: usize = COLUMN_SEGMENTS as usize - 2;

impl Default for Series {
    fn default() -> Self {
        Self::new()
    }
}

impl Series {
    /// An empty series that holds nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            xs: Vec::new(),
            ys: Vec::new(),
            tree: Tree::new(),
            stamp: 0,
            push_nodes: 0,
            min_column_span: f64::INFINITY,
        }
    }

    /// An empty series with room for `points`, its tree's included.
    #[must_use]
    pub fn with_capacity(points: usize) -> Self {
        let mut tree = Tree::default();
        tree.reserve(points);
        Self {
            xs: Vec::with_capacity(points),
            ys: Vec::with_capacity(points),
            tree,
            stamp: 0,
            push_nodes: 0,
            min_column_span: f64::INFINITY,
        }
    }

    /// Appends a point; NaN `y` is a missing value.
    ///
    /// # Errors
    ///
    /// Refuses, keeping the series as it was, an `x` before the last
    /// point's, an `x` that is not finite or a `y` that is infinite, and any
    /// point past [`MAX_LEN`].
    pub fn push(&mut self, x: f64, y: f64) -> Result<(), Refused> {
        if !x.is_finite() || y.is_infinite() {
            return Err(Refused::NotFinite);
        }
        if self.xs.last().is_some_and(|&last| x < last) {
            return Err(Refused::Backwards);
        }
        let len = self.xs.len();
        if len >= MAX_LEN {
            return Err(Refused::Full);
        }
        warn_grew("Series", len + 1, self.xs.capacity());
        self.xs.push(x);
        self.ys.push(y);
        if let Some(first) = self.xs.len().checked_sub(COLUMN_RUN) {
            self.min_column_span = self.min_column_span.min(x - self.xs[first]);
        }
        self.push_nodes = match (len + 1).cmp(&TREE_MIN) {
            std::cmp::Ordering::Less => 0,
            std::cmp::Ordering::Equal => self.tree.build(&self.ys),
            std::cmp::Ordering::Greater => self.tree.push(&self.ys),
        };
        self.stamp = next_stamp();
        Ok(())
    }

    /// Gives the last point the value `y`, NaN for a missing one: today's
    /// balance as it changes. Its x stays. Returns whether anything changed:
    /// not for the value it has, nor on an empty series, which has no point
    /// to give it to ([`Self::push`] adds one).
    ///
    /// # Errors
    ///
    /// Refuses an infinite `y`, keeping the series as it was.
    pub fn set_last(&mut self, y: f64) -> Result<bool, Refused> {
        if y.is_infinite() {
            return Err(Refused::NotFinite);
        }
        let Some(last) = self.ys.last_mut() else {
            return Ok(false);
        };
        if *last == y || (last.is_nan() && y.is_nan()) {
            return Ok(false);
        }
        *last = y;
        self.push_nodes = self.tree.set_last(&self.ys);
        self.stamp = next_stamp();
        Ok(true)
    }

    /// Empties it, keeping its room.
    pub fn clear(&mut self) {
        if self.xs.is_empty() {
            return;
        }
        self.xs.clear();
        self.ys.clear();
        self.tree.clear();
        self.min_column_span = f64::INFINITY;
        self.stamp = next_stamp();
    }

    /// Its points.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.xs.len()
    }

    /// Whether it holds no point.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.xs.is_empty()
    }

    /// The points it holds without allocating.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.xs.capacity()
    }

    /// Its x values, in order.
    #[must_use]
    pub fn xs(&self) -> &[f64] {
        &self.xs
    }

    /// Its y values; NaN where missing.
    #[must_use]
    pub fn ys(&self) -> &[f64] {
        &self.ys
    }

    /// Point `i` as `[x, y]`.
    #[must_use]
    pub fn get(&self, i: usize) -> Option<[f64; 2]> {
        Some([*self.xs.get(i)?, self.ys[i]])
    }

    /// Its first and last x; `None` when empty.
    #[must_use]
    pub fn x_range(&self) -> Option<Range<f64>> {
        Some(*self.xs.first()?..*self.xs.last()?)
    }

    /// The lowest and highest value with x in `x`, both ends of `x`
    /// included, for an axis fitted to the view; `None` when every value
    /// there is missing. A few dozen reads from 4,096 points, a pass under.
    #[must_use]
    pub fn y_range(&self, x: Range<f64>) -> Option<RangeInclusive<f64>> {
        let lo = self.xs.partition_point(|&v| v < x.start);
        let hi = self.xs.partition_point(|&v| v <= x.end);
        if lo >= hi {
            return None;
        }
        match self.extremes(lo, hi, &mut 0) {
            [NONE, _] | [_, NONE] => None,
            [min, max] => Some(self.ys[min as usize]..=self.ys[max as usize]),
        }
    }

    /// Its counters.
    #[must_use]
    pub fn stats(&self) -> SeriesStats {
        SeriesStats {
            tree_nodes: self.tree.nodes(),
            push_nodes: self.push_nodes,
        }
    }

    /// The points to send a plot drawn with `map` and `draw`, thinned for
    /// it into `window` when they are not already there: the same call
    /// twice, a pan inside the window's margin, or a resize of a series
    /// sent whole that would be sent whole again writes nothing and keeps
    /// the revision (but for a smooth window where the view gets too dense
    /// to smooth, or thin enough). Hand the result to kui-core's
    /// `set_points` with the same plot row as `map`'s `set_plot`.
    pub fn window<'w>(&self, window: &'w mut Window, map: &PlotMap, draw: DrawSpec) -> Points<'w> {
        window.fill(self, map, draw)
    }

    pub(crate) const fn stamp(&self) -> u64 {
        self.stamp
    }

    /// The narrowest x extent of [`COLUMN_RUN`] consecutive points, or
    /// infinity while the series holds fewer: no [`COLUMN_SEGMENTS`] points
    /// in a row of the series sent whole lie closer.
    pub(crate) const fn min_column_span(&self) -> f64 {
        self.min_column_span
    }

    /// The indices of the lowest and highest values in `lo..hi`, the
    /// earlier on a tie, `NONE` when all are missing; `reads` counts the
    /// points and tree nodes read.
    pub(crate) fn extremes(&self, lo: usize, hi: usize, reads: &mut u64) -> [u32; 2] {
        if self.tree.is_built() {
            self.tree.extremes(&self.ys, lo, hi, reads)
        } else {
            tree::scan(&self.ys, lo, hi, reads)
        }
    }
}
