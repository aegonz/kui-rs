//! A series record as the series rule defines its ink, worked out on many
//! thin columns a pixel with exact intervals down each.
//!
//! The rule (1.13 §4.1-4.2): a line is every point within half its width of
//! its run of points, so its joins and ends are round; an area is every
//! point between the run's points, joined straight, and its baseline (a
//! whole pixel row), over the run's own span. A gap marker (a point whose y
//! is NaN) ends one run and starts the next, and each run owns the x on its
//! side of the marker: a narrow gap cuts both ends straight at its middle.
//! An area with a line is one layer: the line over the fill, and the layer
//! blended once.
//!
//! Nothing here is the shader's: each pixel is cut into
//! [`SERIES_COLUMNS`] columns, and down each column's centre the ink is the
//! exact union of every segment's interval there (each segment's outline is
//! its two offset edges and its two end circles), with no one-interval
//! assumption, no pieces and no closed-form ramp. A pixel's coverage is the
//! mean over its columns of the length of that union inside its row.
//!
//! One part of the shader can be modelled on request: its column walk's
//! cap ([`SeriesRange::walk`]), which segments a device column reads when
//! its reach holds more than the cap. The rule itself has no cap.

use std::ops::Range;

use kui_records::{Paint32, Record, RowResolved, SeriesDrawRec, flags};

use crate::Scene;
use crate::canvas::{Canvas, Coverage, PixelRect, paint_linear};

/// The columns each pixel is cut into.
pub const SERIES_COLUMNS: usize = 64;

/// A range's points as a series record reads them: x and y less the plot's
/// base, a NaN y for a gap marker, and the base's y.
#[derive(Clone, Copy, Debug)]
pub struct SeriesRange<'a> {
    /// The points, in data units less the base.
    pub points: &'a [[f32; 2]],
    /// The base's y, taken off every point's y and the baseline.
    pub base_y: f32,
    /// `None` draws the rule. `Some(cap)` models the series shader's
    /// column walk: a device column draws only the `cap` segments from the
    /// last point at or left of its walk's left edge (the column's left
    /// edge less half the line's width less 1 px, and 1 px more for every
    /// column of a record but its first; the first point when none is),
    /// on the column's own thin columns. For a range with no gap marker.
    pub walk: Option<usize>,
}

/// One run of points in device pixels, and the x it owns.
struct Run {
    points: Vec<[f64; 2]>,
    from: f64,
    to: f64,
}

/// The runs of `points` mapped by `row`'s upright affine.
fn runs(points: &[[f32; 2]], row: &RowResolved) -> Vec<Run> {
    let [[ax, _], [_, ay], [bx, by]] = row.affine.map(|c| c.map(f64::from));
    let mut runs = Vec::new();
    let mut run = Run {
        points: Vec::new(),
        from: f64::NEG_INFINITY,
        to: f64::INFINITY,
    };
    for &[x, y] in points {
        let px = ax * f64::from(x) + bx;
        if y.is_nan() {
            let from = px;
            run.to = px;
            runs.push(std::mem::replace(
                &mut run,
                Run {
                    points: Vec::new(),
                    from,
                    to: f64::INFINITY,
                },
            ));
        } else {
            run.points.push([px, ay * f64::from(y) + by]);
        }
    }
    runs.push(run);
    runs.retain(|run| !run.points.is_empty());
    runs
}

/// A closed interval of y.
type Span = [f64; 2];

/// The interval at x of the round-ended stroke of half width `half` along
/// segment `start` to `end` (`start == end`: a disc), or `None`.
fn stroke_span(start: [f64; 2], end: [f64; 2], half: f64, x: f64) -> Option<Span> {
    let mut span: Option<Span> = None;
    let mut take = |y: f64| {
        span = Some(match span {
            Some([lo, hi]) => [lo.min(y), hi.max(y)],
            None => [y, y],
        });
    };
    for cap in [start, end] {
        let dist = x - cap[0];
        if dist.abs() <= half {
            let reach = (half * half - dist * dist).max(0.0).sqrt();
            take(cap[1] - reach);
            take(cap[1] + reach);
        }
    }
    let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
    let len = dx.hypot(dy);
    if len > 0.0 {
        // The two edges, start and end moved `half` along the segment's normal.
        let normal = [-dy / len * half, dx / len * half];
        for side in [1.0, -1.0] {
            let (edge_a, edge_b) = (
                [start[0] + side * normal[0], start[1] + side * normal[1]],
                [end[0] + side * normal[0], end[1] + side * normal[1]],
            );
            let (lo, hi) = (edge_a[0].min(edge_b[0]), edge_a[0].max(edge_b[0]));
            if edge_b[0] != edge_a[0] && x >= lo && x <= hi {
                take(
                    edge_a[1] + (x - edge_a[0]) / (edge_b[0] - edge_a[0]) * (edge_b[1] - edge_a[1]),
                );
            }
        }
    }
    span
}

/// The length of the union of `spans` inside `[r, r + 1]`.
fn union_in(spans: &mut [Span], r: f64) -> f64 {
    spans.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let (mut total, mut reach) = (0.0, f64::NEG_INFINITY);
    for &[lo, hi] in spans.iter() {
        let lo = lo.max(reach).max(r);
        let hi = hi.min(r + 1.0);
        if hi > lo {
            total += hi - lo;
        }
        reach = reach.max(hi);
    }
    total
}

/// The run's line y at x, or `None` outside its span. `sorted`: the run's
/// x never goes backwards, so the search starts at x.
fn line_at(points: &[[f64; 2]], x: f64, sorted: bool) -> Option<f64> {
    let first = points.first()?;
    if points.len() == 1 {
        return (x == first[0]).then_some(first[1]);
    }
    // Every pair before the last point left of x ends left of x.
    let from = if sorted {
        points.partition_point(|p| p[0] < x).saturating_sub(1)
    } else {
        0
    };
    points[from..].windows(2).find_map(|pair| {
        let ([ax, ay], [ex, ey]) = (pair[0], pair[1]);
        (x >= ax && x <= ex).then(|| {
            if ex > ax {
                ay + (x - ax) / (ex - ax) * (ey - ay)
            } else {
                ay.min(ey)
            }
        })
    })
}

/// The points of `points` (a run whose x never goes backwards) a device
/// column at `px` reads under the shader's column walk of `cap` segments:
/// `lead` is 1 for every column of a record but its first.
fn walked(points: &[[f64; 2]], px: f64, lead: f64, h: f64, cap: usize) -> Range<usize> {
    let left = px - lead - h - 1.0;
    let first = points.partition_point(|p| p[0] <= left).saturating_sub(1);
    first..(first + cap + 1).min(points.len())
}

/// The line's and the fill's coverage of `draw` over `area`. `walk`: the
/// shader's column walk to model ([`SeriesRange::walk`]), with one run.
fn coverages(
    runs: &[Run],
    h: f64,
    baseline: Option<f64>,
    line: bool,
    area: PixelRect,
    walk: Option<usize>,
) -> (Coverage, Coverage) {
    let mut line_cover = Coverage::zeroed(area);
    let mut fill_cover = Coverage::zeroed(area);
    let rows = area.height() as usize;
    let mut line_sum = vec![0.0; rows];
    let mut fill_sum = vec![0.0; rows];
    let mut spans: Vec<Span> = Vec::new();
    let sorted: Vec<bool> = runs
        .iter()
        .map(|run| run.points.windows(2).all(|w| w[0][0] <= w[1][0]))
        .collect();
    for px in area.left..area.right {
        line_sum.fill(0.0);
        fill_sum.fill(0.0);
        let lead = if px == area.left { 0.0 } else { 1.0 };
        let read = walk.map(|cap| {
            assert!(
                runs.len() == 1 && sorted[0],
                "the walk is modelled on one sorted run"
            );
            walked(&runs[0].points, f64::from(px), lead, h, cap)
        });
        for column in 0..SERIES_COLUMNS {
            let x = f64::from(px) + (column as f64 + 0.5) / SERIES_COLUMNS as f64;
            let Some(at) = runs.iter().position(|run| x >= run.from && x < run.to) else {
                continue;
            };
            let run = &runs[at];
            let points = match &read {
                Some(read) => &run.points[read.clone()],
                None => &run.points[..],
            };
            if line {
                spans.clear();
                if run.points.len() == 1 {
                    spans.extend(stroke_span(points[0], points[0], h, x));
                }
                // With x sorted, only the pairs from the last point left of
                // x - h to the first right of x + h can reach x.
                let pairs = if sorted[at] {
                    let lo = points.partition_point(|p| p[0] < x - h).saturating_sub(1);
                    let hi = (points.partition_point(|p| p[0] <= x + h) + 1).min(points.len());
                    &points[lo..hi.max(lo)]
                } else {
                    points
                };
                for pair in pairs.windows(2) {
                    if x >= pair[0][0].min(pair[1][0]) - h && x <= pair[0][0].max(pair[1][0]) + h {
                        spans.extend(stroke_span(pair[0], pair[1], h, x));
                    }
                }
                if !spans.is_empty() {
                    for (row, sum) in line_sum.iter_mut().enumerate() {
                        *sum += union_in(&mut spans, f64::from(area.top) + row as f64);
                    }
                }
            }
            if let (Some(base), Some(y)) = (baseline, line_at(points, x, sorted[at])) {
                let mut span = [[y.min(base), y.max(base)]];
                for (row, sum) in fill_sum.iter_mut().enumerate() {
                    *sum += union_in(&mut span, f64::from(area.top) + row as f64);
                }
            }
        }
        for row in 0..rows {
            let y = area.top + row as i32;
            line_cover.set(px, y, (line_sum[row] / SERIES_COLUMNS as f64) as f32);
            fill_cover.set(px, y, (fill_sum[row] / SERIES_COLUMNS as f64) as f32);
        }
    }
    (line_cover, fill_cover)
}

/// Draw series record `draw` onto `canvas`: its chunk's 16 columns of its
/// range from `ranges` (none: nothing), under its plot row, which must not
/// turn (a turned row draws nothing). A band fill draws nothing; a dashed line draws solid and a
/// gradient area in its first colour, as the renderer's series pipelines
/// draw them today.
pub(crate) fn draw_series(
    canvas: &mut Canvas,
    scene: &Scene<'_>,
    ranges: &[SeriesRange<'_>],
    draw: &SeriesDrawRec,
) {
    let (Some(row), Some(range)) = (
        scene.rows.get(draw.row() as usize),
        ranges.get(draw.range as usize),
    ) else {
        return;
    };
    if row.affine[0][1] != 0.0 || row.affine[1][0] != 0.0 || row.opacity <= 0.0 {
        return;
    }
    let mode = draw.mode();
    let with_line = draw.flags() & SeriesDrawRec::AREA_LINE != 0;
    let (line, fill) = match mode {
        SeriesDrawRec::MODE_LINE => (true, false),
        SeriesDrawRec::MODE_AREA => (with_line, true),
        _ => return,
    };
    // The paints at their own alpha: the row's opacity comes once, on the
    // line and fill blended as one layer.
    let lit = |word: Paint32, literal: bool| paint_linear(word.decode(literal), scene.palette);
    let first = lit(draw.paint(), draw.flags() & flags::LIT0 != 0);
    let (line_rgba, fill_rgba) = if mode == SeriesDrawRec::MODE_LINE {
        (first, [0.0; 4])
    } else if with_line {
        let stroke = lit(
            draw.stroke(),
            draw.flags() & SeriesDrawRec::STROKE_LITERAL != 0,
        );
        (stroke, first)
    } else {
        ([0.0; 4], first)
    };
    let runs = runs(range.points, row);
    let h = if line {
        f64::from(draw.width) * 0.5
    } else {
        0.0
    };
    let [ay, by] = [f64::from(row.affine[1][1]), f64::from(row.affine[2][1])];
    let baseline = fill
        .then(|| (ay * (f64::from(draw.baseline) - f64::from(range.base_y)) + by + 0.5).floor());
    let clip = row.clip_box;
    let frame = canvas.area();
    // The columns from the floor of the clip box's left edge (on the
    // target) to its right edge, the rows inside it; of them, the record's
    // chunk: 16 columns, the first chunk at the first of them.
    let area = PixelRect::touched_by(clip).intersect(frame);
    let left =
        (i64::from(area.left) + i64::from(draw.chunk) * 16).min(i64::from(area.right)) as i32;
    let area = PixelRect::new(
        left,
        area.top,
        area.right.min(left.saturating_add(16)),
        area.bottom,
    );
    if area.is_empty() {
        return;
    }
    let (mut line_cover, mut fill_cover) = coverages(&runs, h, baseline, line, area, range.walk);
    line_cover.clip(clip);
    fill_cover.clip(clip);
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            let (l, f) = (line_cover.at(x, y), fill_cover.at(x, y));
            if l <= 0.0 && f <= 0.0 {
                continue;
            }
            // The line over the fill in one layer, under the row's opacity,
            // blended once.
            let layer: [f32; 4] = std::array::from_fn(|c| {
                (line_rgba[c] * l + fill_rgba[c] * f * (1.0 - line_rgba[3] * l)) * row.opacity
            });
            canvas.blend_premultiplied(x, y, layer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_segments_span_is_its_width_and_its_end_is_round() {
        let span = stroke_span([0.0, 10.0], [10.0, 10.0], 1.0, 5.0).expect("inside");
        assert!((span[0] - 9.0).abs() < 1e-12 && (span[1] - 11.0).abs() < 1e-12);
        let end = stroke_span([0.0, 10.0], [10.0, 10.0], 1.0, 10.6).expect("on the end's circle");
        let r = (1.0f64 - 0.36).sqrt();
        assert!((end[0] - (10.0 - r)).abs() < 1e-12 && (end[1] - (10.0 + r)).abs() < 1e-12);
        assert_eq!(stroke_span([0.0, 10.0], [10.0, 10.0], 1.0, 11.5), None);
    }

    #[test]
    fn a_slanted_segments_span_reaches_its_edges() {
        // A 45 degree segment, half width 1: its edges are sqrt(2) above
        // and below the centre line, in y.
        let span = stroke_span([0.0, 0.0], [10.0, 10.0], 1.0, 5.0).expect("inside");
        let reach = 2f64.sqrt();
        assert!((span[0] - (5.0 - reach)).abs() < 1e-9 && (span[1] - (5.0 + reach)).abs() < 1e-9);
    }

    #[test]
    fn the_union_counts_an_overlap_once() {
        let mut spans = [[0.2, 0.6], [0.4, 0.9], [2.0, 3.0]];
        assert!((union_in(&mut spans, 0.0) - 0.7).abs() < 1e-12);
        assert!((union_in(&mut spans, 2.0) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn a_marker_splits_the_runs_at_its_x() {
        let row = RowResolved::IDENTITY;
        let points = [[0.0, 1.0], [2.0, 1.0], [3.0, f32::NAN], [4.0, 5.0]];
        let runs = runs(&points, &row);
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].from, runs[0].to), (f64::NEG_INFINITY, 3.0));
        assert_eq!((runs[1].from, runs[1].to), (3.0, f64::INFINITY));
        assert_eq!(runs[1].points, vec![[4.0, 5.0]]);
    }
}
