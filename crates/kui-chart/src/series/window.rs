//! A series' window: the points one plot shows, thinned once and kept
//! until the data, the base, the bucket width or the margin says otherwise.

use kui_core::range::{PlotMap, Points, Revision};

use super::Series;
use super::smooth;
use super::tree::NONE;
use crate::data::warn_grew;

/// The series shader's per-column segment limit: no pixel column's reach
/// (`stroke_dev + 4` device px) may receive more segments than this.
pub const COLUMN_SEGMENTS: u32 = kui_records::SeriesDrawRec::COLUMN_SEGMENTS;

/// Minimum buckets per device pixel when thinning: a power-of-two bucket
/// width in data units sits in `(1/32, 1/16]` device px (unless widened for
/// an unusually thick stroke to hold [`COLUMN_SEGMENTS`]).
const BUCKETS_PER_PX: f64 = 16.0;

/// The most points a device px a thinned window sends: two a bucket, a
/// bucket `1/32` to `1/16` of a device px wide.
pub const POINTS_PER_PX: f64 = 4.0 * BUCKETS_PER_PX;

/// Whole-series density threshold in points per device pixel of the plot's
/// own width (two points per `1/16` device px bucket).
const WHOLE_PER_PX: f64 = 2.0 * BUCKETS_PER_PX;

/// Reserve share for a smoothed line (flattened to at most one piece a px,
/// with room to spare).
const SMOOTH_RESERVE_PER_PX: f64 = 4.0;

/// The margin each side of the view a thinned window holds, as a share of
/// the view: a pan inside it writes no point, unless a smoothed line gets too
/// dense for that or thin enough.
const MARGIN: f64 = 0.25;
/// How far from the plot's base, in device px, a series sent whole may reach:
/// 2^21, where an `f32` step is a quarter of a px.
const WHOLE_REACH_PX: f64 = 2_097_152.0;

/// Points a px above which a smooth line adds nothing and is not smoothed.
const SMOOTH_MAX_PER_PX: f64 = 0.5;

/// A smooth window's room past [`room`]: the two segments to the points
/// beyond the view, cut into the most pieces a segment takes.
const SMOOTH_SLACK: usize = 2 * smooth::MAX_PIECES as usize;

/// Room past the per-px count: the ends, a partial bucket each side, a gap.
const ROOM_SLACK: usize = 8;

/// How a plot draws a series on screen: the display scale and the line
/// width in points (`0.0` for a filled area with no line).
///
/// [`Series::window`] converts the plot's box to device pixels with
/// `scale` so buckets stay at most `1/16` of a device pixel wide, and uses
/// `stroke_pt * scale` so no pixel column ever exceeds [`COLUMN_SEGMENTS`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawSpec {
    /// Device pixels per point (`1.0` at 1x, `2.0` at 2x). Non-positive or
    /// non-finite values fall back to `1.0`.
    pub scale: f32,
    /// The line's width in points; `0.0` for a filled area with no line.
    /// Negative or non-finite values fall back to `0.0`.
    pub stroke_pt: f32,
}

impl DrawSpec {
    /// A filled area with no line at display `scale`.
    #[must_use]
    pub const fn area(scale: f32) -> Self {
        Self {
            scale,
            stroke_pt: 0.0,
        }
    }

    /// Validated display scale (device px per point), falling back to `1.0`.
    fn clean_scale(self) -> f64 {
        let s = f64::from(self.scale);
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
    }

    /// Validated stroke width in device pixels (`0.0` for an area).
    fn stroke_dev(self, scale: f64) -> f64 {
        let w = f64::from(self.stroke_pt);
        if w.is_finite() && w > 0.0 {
            w * scale
        } else {
            0.0
        }
    }
}

/// Minimum bucket width in device pixels so no column's reach
/// (`stroke_dev + 4` px, plus 1 px rounding margin) can ever hold `cap`
/// consecutive emitted points (two per bucket, two edge buckets, plus
/// `before`/`after`/`newest`).
fn min_bucket_dev_px(stroke_dev: f64, cap: u32) -> f64 {
    let reach = stroke_dev + 5.0;
    let slots = f64::from(cap.saturating_sub(8) / 2).max(1.0);
    reach / slots
}

/// `v` as a count, saturating; NaN and negatives give 0.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturates by design"
)]
fn count(v: f64) -> usize {
    v as usize
}

/// A count as an `f64`, exact below 2^53.
#[expect(clippy::cast_precision_loss, reason = "counts stay far below 2^53")]
fn real(n: usize) -> f64 {
    n as f64
}

/// The nearest `f32`: points are `f32` by design.
#[expect(clippy::cast_possible_truncation, reason = "points are f32 by design")]
fn narrow(v: f64) -> f32 {
    v as f32
}

/// The points a window `px` px wide holds at most: `share` a px over the
/// view and its two margins.
fn room(px: f32, share: f64) -> usize {
    count((f64::from(px) * share * 2.0f64.mul_add(MARGIN, 1.0)).ceil()) + ROOM_SLACK
}

/// The power of two at or below `v` (finite, above 0).
fn floor_log2(v: f64) -> i32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to f64's exponents"
    )]
    let mut k = v.log2().floor().clamp(-1022.0, 1023.0) as i32;
    if k > -1022 && 2.0f64.powi(k) > v {
        k -= 1;
    }
    if k < 1023 && 2.0f64.powi(k + 1) <= v {
        k += 1;
    }
    k
}

/// The power of two at or above `v` (finite, above 0).
fn ceil_log2(v: f64) -> i32 {
    let k = floor_log2(v);
    if k < 1023 && 2.0f64.powi(k) < v {
        k + 1
    } else {
        k
    }
}

/// What a plot map and draw spec ask of a window.
struct Scale {
    /// Plot width in device pixels.
    width_dev: f64,
    /// Stroke width in device pixels (0 for an area with no line).
    stroke_dev: f64,
    /// The bucket width's power of two in data x: at most `1/16` device px
    /// (in `(1/32, 1/16]`), widened if needed to stay under [`COLUMN_SEGMENTS`].
    bucket: i32,
    /// Device pixels per unit of x and of y.
    px_per_unit: [f64; 2],
    /// Their powers of two at or above: a smooth line is cut for these, so
    /// a resize within a power of two keeps it.
    rounded: [i32; 2],
}

impl Scale {
    /// `None` when the map draws nothing: an empty or broken box or range.
    fn of(map: &PlotMap, draw: DrawSpec) -> Option<Self> {
        let scale = draw.clean_scale();
        let stroke_dev = draw.stroke_dev(scale);
        let [x0, y0, x1, y1] = map.rect.map(f64::from);
        let size = [(x1 - x0) * scale, (y1 - y0) * scale];
        let span = [map.x.end - map.x.start, map.y.end - map.y.start];
        let units_per_px = span[0] / size[0];
        let px_per_unit = [size[0] / span[0], size[1] / span[1]];
        let ok = |v: f64| v.is_finite() && v > 0.0;
        let all = size.into_iter().chain(span).chain(px_per_unit).all(ok);
        if !(all
            && ok(units_per_px)
            && map.x.start.is_finite()
            && map.base.iter().all(|b| b.is_finite()))
        {
            return None;
        }
        let quality_bucket = floor_log2(units_per_px / BUCKETS_PER_PX);
        let cap_bucket = ceil_log2(units_per_px * min_bucket_dev_px(stroke_dev, COLUMN_SEGMENTS));
        Some(Self {
            width_dev: size[0],
            stroke_dev,
            bucket: quality_bucket.max(cap_bucket),
            px_per_unit,
            rounded: px_per_unit.map(ceil_log2),
        })
    }
}

/// What a window holds, to keep it while a call asks for the same.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Held {
    stamp: u64,
    base: [f32; 2],
    /// A thinned window's bucket power and the x it covers; `None`: the
    /// whole series.
    thinned: Option<(i32, [f64; 2])>,
    /// The [`Scale::rounded`] a smoothed write was cut for; `None`: not
    /// smoothed.
    smoothed: Option<[i32; 2]>,
}

/// Counters of a window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowStats {
    /// Times its points were written.
    pub writes: u64,
    /// Times a call kept what it held: the same call again, a pan inside
    /// the margin that smooths as before, a resize of a series sent whole, a
    /// map that draws nothing.
    pub kept: u64,
    /// The last write's buckets (0 for a whole series).
    pub buckets: u64,
    /// Points and tree nodes the last write read to find its buckets'
    /// lowest and highest values.
    pub reads: u64,
    /// Whether the last write sent the whole series.
    pub whole: bool,
    /// Whether the last write smoothed the line.
    pub smoothed: bool,
}

/// The points one series sends one plot, in a buffer the plot body owns
/// (one a series), reserved once for the widest the plot draws.
///
/// [`Series::window`] fills it: thinned to the plot's view and a quarter
/// more each side (buckets at most `1/16` of a device px wide, widened for
/// very thick strokes to stay under [`COLUMN_SEGMENTS`]), or the whole
/// series when it fits the plot's own device width, room and column limit
/// and ends within 2^21 device px of the base (a smooth window: and lies
/// inside that cover). Points are `f32`, x and y
/// less the plot's base; a gap is one point with a NaN y and x at the gap's
/// middle.
#[derive(Debug)]
pub struct Window {
    points: Vec<[f32; 2]>,
    revision: Revision,
    base: [f32; 2],
    held: Option<Held>,
    max_px: f32,
    smooth: bool,
    /// A smooth window's points before smoothing, and their tangents.
    raw: Vec<[f32; 2]>,
    tangents: Vec<f64>,
    stats: WindowStats,
}

impl Window {
    /// A window for a plot at most `max_px` device px wide (the display's
    /// width, or a sparkline's own) of a series of up to `points` points. It
    /// reserves `min(points, 96 × max_px + 8)` points (the view and its
    /// margins at [`POINTS_PER_PX`] a device px), so a later write allocates
    /// nothing.
    #[must_use]
    pub fn new(max_px: f32, points: usize) -> Self {
        let max_px = if max_px.is_finite() && max_px > 0.0 {
            max_px
        } else {
            0.0
        };
        Self {
            points: Vec::with_capacity(room(max_px, POINTS_PER_PX).min(points)),
            revision: Revision::next(),
            base: [0.0; 2],
            held: None,
            max_px,
            smooth: false,
            raw: Vec::new(),
            tangents: Vec::new(),
            stats: WindowStats::default(),
        }
    }

    /// [`Self::new`] for as many points as `series` has room for.
    #[must_use]
    pub fn for_series(series: &Series, max_px: f32) -> Self {
        Self::new(max_px, series.capacity().max(series.len()))
    }

    /// Smooths the line, a monotone cubic flattened to within 0.1 device px,
    /// where the view and its margins hold at most half a point a device px
    /// (a missing one counts), and reserves the room for it. A view between
    /// two points, or a series of two, is a straight line. Pieces are no
    /// narrower than half a px and at most 64 a
    /// segment, past which a very sharp bend may stray further.
    #[must_use]
    pub fn smooth(mut self, on: bool) -> Self {
        self.smooth = on;
        if on {
            let sparse = self.points.capacity();
            self.raw.reserve(sparse);
            self.tangents.reserve(sparse);
            let pieces = room(self.max_px, SMOOTH_RESERVE_PER_PX) + SMOOTH_SLACK;
            self.points
                .reserve(pieces.saturating_sub(self.points.len()));
        }
        self
    }

    /// The widest, in px, the plot draws.
    #[must_use]
    pub const fn max_px(&self) -> f32 {
        self.max_px
    }

    /// What it holds: the points, their base and their revision.
    #[must_use]
    pub fn points(&self) -> Points<'_> {
        Points {
            points: &self.points,
            base: self.base,
            revision: self.revision,
        }
    }

    /// Its counters.
    #[must_use]
    pub const fn stats(&self) -> WindowStats {
        self.stats
    }

    pub(crate) fn fill(&mut self, series: &Series, map: &PlotMap, draw: DrawSpec) -> Points<'_> {
        let Some(scale) = Scale::of(map, draw) else {
            // Draws nothing: keep the points unless the base moved.
            if self.base == map.base {
                self.stats.kept += 1;
            } else {
                self.points.clear();
                self.base = map.base;
                self.revision = Revision::next();
                self.held = None;
            }
            return self.points();
        };
        let (start, end) = (map.x.start, map.x.end);
        let span = end - start;
        let cover = [span.mul_add(-MARGIN, start), span.mul_add(MARGIN, end)];
        let extent = series.x_range();
        let reach_dev = scale.stroke_dev + 5.0;
        let column_safe = series.min_column_span() * scale.px_per_unit[0] >= reach_dev;
        // Sent whole, a point far off screen is rounded as `f32` from the
        // base: a burst there could close up under a column's reach.
        let near = extent.as_ref().is_none_or(|x| {
            let far = |x: f64| (x - f64::from(map.base[0])).abs() * scale.px_per_unit[0];
            far(x.start).max(far(x.end)) <= WHOLE_REACH_PX
        });
        let fits_own_width = series.len() <= count((WHOLE_PER_PX * scale.width_dev).floor());
        let fits_room = series.len() <= count((POINTS_PER_PX * f64::from(self.max_px)).floor());
        let fits = fits_own_width && fits_room && column_safe && near;
        // A smooth line is cut by the px, so it goes whole only while the
        // whole series lies in the cover: its pieces then stay in the room.
        let whole = fits
            && (!self.smooth
                || extent
                    .as_ref()
                    .is_none_or(|x| cover[0] <= x.start && x.end <= cover[1]));
        // Asked at each call of the series and this view alone, never of the
        // points held: whether a line is smoothed does not depend on what was
        // shown before. (The bend at the outermost point sent still does,
        // until the next write.)
        let smooth = self.smooth && sparse(series, cover, scale.px_per_unit[0]);
        let smoothed = smooth.then_some(scale.rounded);
        if let Some(held) = self.held
            && held.stamp == series.stamp()
            && held.base == map.base
            && held.smoothed == smoothed
            && match held.thinned {
                None => whole,
                Some((k, kept)) => {
                    !whole && k == scale.bucket && kept[0] <= start && end <= kept[1]
                }
            }
        {
            self.stats.kept += 1;
            return self.points();
        }

        let reserved = self.points.capacity();
        self.points.clear();
        self.base = map.base;
        let mut stats = WindowStats {
            writes: self.stats.writes + 1,
            kept: self.stats.kept,
            whole,
            ..WindowStats::default()
        };
        let mut emit = Emit {
            out: &mut self.points,
            base: map.base.map(f64::from),
            prev_x: None,
            gap: false,
            last: None,
        };
        let thinned = if whole {
            for (i, (&x, &y)) in series.xs().iter().zip(series.ys()).enumerate() {
                emit.entry(i, x, y);
            }
            None
        } else {
            thin(series, &mut emit, cover, scale.bucket, &mut stats);
            Some((scale.bucket, cover))
        };
        if smooth {
            self.smooth_written(scale.rounded.map(|k| 2.0f64.powi(k)));
        }
        stats.smoothed = smooth;
        warn_grew("series window", self.points.len(), reserved);
        self.revision = Revision::next();
        self.held = Some(Held {
            stamp: series.stamp(),
            base: map.base,
            thinned,
            smoothed,
        });
        self.stats = stats;
        self.points()
    }

    /// Smooths the points written, cut for `px_per_unit` of x and y.
    fn smooth_written(&mut self, px_per_unit: [f64; 2]) {
        let reserved = self.raw.capacity();
        self.raw.clear();
        self.raw.extend_from_slice(&self.points);
        warn_grew("series window (smooth)", self.raw.len(), reserved);
        self.points.clear();
        smooth::flatten(&self.raw, px_per_unit, &mut self.tangents, &mut self.points);
    }
}

/// Whether `series` holds, at `px_per_x`, at most half a point a px over the
/// part of `cover` it spans, where points beyond `cover` do not count, however
/// far or near; and whether more than two points are sent, the one beyond each
/// side with them ([`thin`]), so a curve can bend.
fn sparse(series: &Series, cover: [f64; 2], px_per_x: f64) -> bool {
    let Some(all) = series.x_range() else {
        return false;
    };
    let xs = series.xs();
    let lo = xs.partition_point(|&x| x < cover[0]);
    let hi = xs.partition_point(|&x| x <= cover[1]);
    let sent = hi - lo + usize::from(lo > 0) + usize::from(hi < xs.len());
    let extent = all.end.min(cover[1]) - all.start.max(cover[0]);
    sent > 2 && real(hi - lo) <= SMOOTH_MAX_PER_PX * extent * px_per_x
}

/// Thins the points with x in `cover` into buckets `2^bucket` wide from
/// x = 0, keeping each bucket's lowest and highest in time order, one
/// point beyond each side, and the newest.
fn thin(
    series: &Series,
    emit: &mut Emit<'_>,
    cover: [f64; 2],
    bucket: i32,
    stats: &mut WindowStats,
) {
    let (xs, ys) = (series.xs(), series.ys());
    let width = 2.0f64.powi(bucket);
    let lo = xs.partition_point(|&x| x < cover[0]);
    let hi = xs.partition_point(|&x| x <= cover[1]);
    if let Some(before) = lo.checked_sub(1) {
        emit.entry(before, xs[before], ys[before]);
    }
    let mut s = lo;
    while s < hi {
        let e = gallop(xs, s, hi, ((xs[s] / width).floor() + 1.0) * width);
        stats.buckets += 1;
        if e - s <= 2 {
            // Sparse: both points, and the gap a missing one leaves.
            for i in s..e {
                emit.entry(i, xs[i], ys[i]);
            }
        } else {
            match series.extremes(s, e, &mut stats.reads) {
                [NONE, _] | [_, NONE] => emit.missing(),
                [a, b] => {
                    let (first, then) = (a.min(b) as usize, a.max(b) as usize);
                    emit.value(first, xs[first], ys[first]);
                    if then != first {
                        emit.value(then, xs[then], ys[then]);
                    }
                }
            }
        }
        s = e;
    }
    if let Some(newest) = xs.len().checked_sub(1)
        && (lo..hi).contains(&newest)
        && emit.last != Some(newest)
    {
        emit.entry(newest, xs[newest], ys[newest]);
    }
    if hi < xs.len() {
        emit.entry(hi, xs[hi], ys[hi]);
    }
}

/// The first index after `s` and up to `hi` whose x reaches `end`, found
/// by doubling steps from `s`: a bucket of `b` points costs about
/// `2 log2 b` reads of x. Always past `s`, so a bucket narrower than x's
/// precision still moves on.
fn gallop(xs: &[f64], s: usize, hi: usize, end: f64) -> usize {
    let (mut below, mut step) = (s, 1);
    let mut probe = s + 1;
    while probe < hi && xs[probe] < end {
        below = probe;
        step *= 2;
        probe = s + step;
    }
    let top = probe.min(hi);
    below + 1 + xs[below + 1..top].partition_point(|&x| x < end)
}

/// Writes points less the base, merging missing values into gap markers.
struct Emit<'a> {
    out: &'a mut Vec<[f32; 2]>,
    base: [f64; 2],
    /// The last value's x.
    prev_x: Option<f64>,
    /// A missing value since the last value.
    gap: bool,
    /// The last value's index.
    last: Option<usize>,
}

impl Emit<'_> {
    fn entry(&mut self, i: usize, x: f64, y: f64) {
        if y.is_nan() {
            self.missing();
        } else {
            self.value(i, x, y);
        }
    }

    /// A missing value: a gap, unless no value came before it.
    fn missing(&mut self) {
        self.gap |= self.prev_x.is_some();
    }

    /// A value, after one gap marker at the gap's middle when values went
    /// missing since the last one.
    fn value(&mut self, i: usize, x: f64, y: f64) {
        if self.gap
            && let Some(prev) = self.prev_x
        {
            let middle = (x - prev).mul_add(0.5, prev);
            self.out.push([narrow(middle - self.base[0]), f32::NAN]);
        }
        self.gap = false;
        self.out
            .push([narrow(x - self.base[0]), narrow(y - self.base[1])]);
        self.prev_x = Some(x);
        self.last = Some(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powers_of_two_bracket_exactly() {
        assert_eq!(floor_log2(1.0), 0);
        assert_eq!(floor_log2(0.75), -1);
        assert_eq!(floor_log2(500.0), 8);
        assert_eq!(floor_log2(512.0), 9);
        assert_eq!(ceil_log2(512.0), 9);
        assert_eq!(ceil_log2(513.0), 10);
        assert_eq!(floor_log2(f64::MIN_POSITIVE / 8.0), -1022);
        assert_eq!(ceil_log2(1e308), 1023);
    }

    #[test]
    fn a_gallop_finds_a_buckets_end_and_always_moves_on() {
        let xs: Vec<f64> = (0..100).map(f64::from).collect();
        for s in [0, 3, 50, 98] {
            for end in [0.0, 1.0, 37.5, 64.0, 99.0, 1e9] {
                let want = xs.partition_point(|&x| x < end).max(s + 1);
                assert_eq!(gallop(&xs, s, 100, end), want.min(100), "{s} {end}");
            }
        }
    }

    #[test]
    fn the_room_holds_the_view_and_its_margins_at_sixty_four_a_px() {
        assert_eq!(room(2_000.0, POINTS_PER_PX), 192_008);
        assert_eq!(room(0.0, POINTS_PER_PX), ROOM_SLACK);
    }
}
