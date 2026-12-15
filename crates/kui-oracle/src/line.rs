//! A line record as tiny-skia strokes it: the segment cut into its dashes,
//! each dash capped, in the frame the renderer strokes it in.
//!
//! The frame is chosen as the renderer's vertex shader chooses it
//! (`kui-render/src/shaders/line.wgsl`):
//!
//! - A line without `PIXEL_FIXED` is stroked in its row's local units and
//!   the stroke then mapped to the device by the row: the transformed local
//!   stroke, which is what its footprint covers. Width, caps and dash
//!   lengths all scale with the row.
//! - A pixel-fixed line is stroked on the device between its transformed
//!   ends, `width` device pixels wide.
//! - A snapped line that is horizontal or vertical on the device is
//!   stroked on the device too: its width (the local width as the row
//!   stretches it across the line, unless pixel-fixed) rounds to whole
//!   pixels, halves up and at least one; its centre goes to a pixel centre
//!   (odd widths) or edge (even widths), and its ends to pixel edges. Its
//!   caps reach no further along than its footprint holds: the record's
//!   local reach (half the width, a square cap's corner half the diagonal)
//!   as the row stretches it along the line, plus one pixel. Where half the
//!   snapped width reaches further, the stroke is squashed along by that
//!   ratio (a round cap becomes an ellipse), with its dashes kept at their
//!   device lengths.
//!
//! - A line with `LINE_SNAP_ON_SCALE` snaps only under a row on the
//!   window's scale, where glyphs snap.
//! - A line hung from a baseline (`LINE_BASELINE`) is the stroke from `a`'s
//!   x to `b`'s x at `b`'s height. Snapped, its baseline (`a`'s height)
//!   goes to a pixel edge as a glyph origin does, and the stroke keeps its
//!   device distance below it, its exact width and pixel-edge ends.
//!
//! Dash lengths are in widths of the stroked line; a squashed line's are
//! taken before the squash.

use kui_records::{DashEntry, LineCap, LineRec, RowResolved, flags};
use resvg::tiny_skia::{self, PathBuilder, Stroke, StrokeDash, Transform};

use crate::canvas::{Coverage, PixelRect, Sampling, fill_path};

/// Two device coordinates closer than this are the same, for deciding
/// whether a snapped line is horizontal or vertical.
const AXIS_EPSILON: f32 = 1.0e-3;

/// A line in the frame it is stroked in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LineShape {
    /// The ends, in the frame's units.
    pub(crate) a: [f32; 2],
    pub(crate) b: [f32; 2],
    /// The width, in the frame's units.
    pub(crate) width: f32,
    pub(crate) cap: LineCap,
    /// On and off lengths in the frame's units; empty for a solid line.
    pub(crate) dashes: Vec<f32>,
    /// The frame to the device: the row's affine, or the identity.
    pub(crate) to_device: Transform,
}

fn snap(v: f32) -> f32 {
    (v + 0.5).floor()
}

/// The centre of a snapped line of whole-pixel `width` across the axis at
/// `v`: a pixel centre for an odd width, a pixel edge for an even one.
fn snap_centre(v: f32, width: f32) -> f32 {
    if width as u32 % 2 == 1 {
        v.floor() + 0.5
    } else {
        snap(v)
    }
}

/// How far a cap reaches from the end, in half widths, at any angle (the
/// record's footprint grows its ends by this much).
fn cap_reach(cap: LineCap) -> f32 {
    match cap {
        LineCap::Square => std::f32::consts::SQRT_2,
        LineCap::Butt | LineCap::Round => 1.0,
    }
}

/// The shape `line` draws under `row` with the dash `table` in a window of
/// `scale`, or `None` for one that draws nothing (no width, a reserved cap,
/// a collapsing row).
pub(crate) fn shape(
    line: &LineRec,
    row: &RowResolved,
    table: &[DashEntry],
    scale: f32,
) -> Option<LineShape> {
    let cap = line.cap()?;
    if !(line.width > 0.0 && line.width.is_finite()) {
        return None;
    }
    let [ex, ey, t] = row.affine;
    let device = |p: [f32; 2]| {
        [
            ex[0] * p[0] + ey[0] * p[1] + t[0],
            ex[1] * p[0] + ey[1] * p[1] + t[1],
        ]
    };
    // A line hung from a baseline is stroked at b's height.
    let hung = line.flags() & flags::LINE_BASELINE != 0;
    let [ax, ay, bx, by] = line.ab;
    let ay = if hung { by } else { ay };
    let (mut a, mut b) = (device([ax, ay]), device([bx, by]));
    let fixed = line.flags() & flags::PIXEL_FIXED != 0;
    let horizontal = (a[1] - b[1]).abs() <= AXIS_EPSILON;
    let vertical = (a[0] - b[0]).abs() <= AXIS_EPSILON;
    let snaps = line.flags() & flags::SNAP != 0
        && (line.flags() & flags::LINE_SNAP_ON_SCALE == 0 || crate::glyph::on_scale(ex, ey, scale));
    let snapped = snaps && horizontal != vertical;
    // The squash along a snapped line's frame (1 for every other line).
    let mut squash = 1.0;
    let (a, b, width, to_device) = if snapped && hung {
        // Its exact width; its baseline on the pixel edge a glyph's origin
        // snaps to, the stroke as far below it as it was.
        let width = if fixed {
            line.width
        } else {
            line.width * (ex[0] * ey[1] - ex[1] * ey[0]).abs() / ex[0].hypot(ex[1])
        };
        let base = device([line.ab[0], line.ab[1]]);
        let y = snap(base[1]) + (a[1] - base[1]);
        (
            [snap(a[0]), y],
            [snap(b[0]), y],
            width,
            Transform::identity(),
        )
    } else if snapped {
        let width = if fixed {
            line.width
        } else {
            // The local width as the row stretches it across the line, and
            // the footprint's reach as it stretches it along.
            let det = (ex[0] * ey[1] - ex[1] * ey[0]).abs();
            let along = [bx - ax, by - ay];
            let length = along[0].hypot(along[1]);
            let unit = [along[0] / length, along[1] / length];
            let stretched = [
                ex[0] * unit[0] + ey[0] * unit[1],
                ex[1] * unit[0] + ey[1] * unit[1],
            ];
            let along = stretched[0].hypot(stretched[1]);
            let width = line.width * det / along;
            let reach = line.width * 0.5 * cap_reach(cap);
            squash = ((reach * along + 1.0) / (snap(width).max(1.0) * 0.5)).min(1.0);
            width
        };
        let width = snap(width).max(1.0);
        let (across, along) = if horizontal { (1, 0) } else { (0, 1) };
        let centre = snap_centre((a[across] + b[across]) * 0.5, width);
        a[across] = centre;
        b[across] = centre;
        a[along] = snap(a[along]) / squash;
        b[along] = snap(b[along]) / squash;
        let to_device = if horizontal {
            Transform::from_scale(squash, 1.0)
        } else {
            Transform::from_scale(1.0, squash)
        };
        (a, b, width, to_device)
    } else if fixed {
        (a, b, line.width, Transform::identity())
    } else {
        let det = ex[0] * ey[1] - ex[1] * ey[0];
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let to_device = Transform::from_row(ex[0], ex[1], ey[0], ey[1], t[0], t[1]);
        ([ax, ay], [bx, by], line.width, to_device)
    };
    let entry = table
        .get(usize::from(line.dash()))
        .copied()
        .unwrap_or_default();
    let dashes = entry.lengths().iter().map(|l| l * width / squash).collect();
    Some(LineShape {
        a,
        b,
        width,
        cap,
        dashes,
        to_device,
    })
}

impl LineShape {
    /// tiny-skia's anti-aliased coverage of the stroked line within
    /// `frame`, sampled as `sampling` says.
    pub(crate) fn coverage(&self, frame: PixelRect, sampling: Sampling) -> Coverage {
        let Some(path) = self
            .outline(sampling.factor() as f32)
            .and_then(|p| p.transform(self.to_device))
        else {
            return Coverage::empty();
        };
        let bounds = path.bounds();
        let edges = [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()];
        let area = PixelRect::touched_by(edges).outset(1);
        fill_path(&path, Transform::identity(), area, frame, true, sampling)
    }

    /// The filled outline in the frame: the dashes stroked with the cap,
    /// or the cap's shape alone (on the frame's axes) for a line whose
    /// ends meet. Its curves are flattened for the device's scale times
    /// `finer`, the times larger it is drawn ([`Sampling::factor`]).
    fn outline(&self, finer: f32) -> Option<tiny_skia::Path> {
        let half = self.width * 0.5;
        if self.a == self.b {
            let [x, y] = self.a;
            return match self.cap {
                LineCap::Butt => None,
                LineCap::Square => {
                    let rect = tiny_skia::Rect::from_ltrb(x - half, y - half, x + half, y + half)?;
                    Some(PathBuilder::from_rect(rect))
                }
                LineCap::Round => PathBuilder::from_circle(x, y, half),
            };
        }
        let mut builder = PathBuilder::new();
        builder.move_to(self.a[0], self.a[1]);
        builder.line_to(self.b[0], self.b[1]);
        let mut path = builder.finish()?;
        if !self.dashes.is_empty() {
            // A straight path's dashes are exact at any resolution: only
            // the stroke below needs `finer`.
            path = path.dash(&StrokeDash::new(self.dashes.clone(), 0.0)?, 1.0)?;
        }
        let stroke = Stroke {
            width: self.width,
            line_cap: match self.cap {
                LineCap::Butt => tiny_skia::LineCap::Butt,
                LineCap::Square => tiny_skia::LineCap::Square,
                LineCap::Round => tiny_skia::LineCap::Round,
            },
            ..Stroke::default()
        };
        // The stroke's curves are flattened for the device's scale.
        let scale = self.to_device.get_scale();
        path.stroke(&stroke, scale.0.max(scale.1).max(1.0) * finer)
    }
}

#[cfg(test)]
mod tests {
    use kui_records::{Paint, RowIndex, RowLocal};

    use super::*;

    fn row(affine: [[f32; 2]; 3]) -> RowResolved {
        RowResolved::new(affine, 1.0, RowLocal::NO_CLIP, RowResolved::UNCLIPPED_BOX)
    }

    const TABLE: [DashEntry; 4] = DashEntry::BUILT_IN;

    fn line(a: [f32; 2], b: [f32; 2], width: f32) -> LineRec {
        LineRec::new(a, b, width, Paint::slot(1), RowIndex::ZERO)
    }

    #[test]
    fn a_line_is_the_local_stroke_mapped_by_its_row_unless_pixel_fixed() {
        let stretch = row([[3.0, 0.0], [0.0, 2.0], [0.0, 0.0]]);
        let frame = PixelRect::frame(40, 40);
        let flat =
            shape(&line([0.0, 5.0], [10.0, 5.0], 1.5), &stretch, &TABLE, 1.0).expect("drawn");
        let flat = flat.coverage(frame, Sampling::Native);
        // Rows 8.5..11.5 across, columns 0..30 along.
        assert_eq!(
            (flat.at(15, 9), flat.at(15, 10), flat.at(29, 10)),
            (1.0, 1.0, 1.0)
        );
        assert_eq!(
            (flat.at(15, 7), flat.at(15, 12), flat.at(30, 10)),
            (0.0, 0.0, 0.0)
        );
        let square = line([0.0, 5.0], [10.0, 5.0], 1.5).with_cap(LineCap::Square);
        let square = shape(&square, &stretch, &TABLE, 1.0)
            .expect("drawn")
            .coverage(frame, Sampling::Native);
        // The cap is half the local width, stretched along: 2.25 px.
        assert_eq!((square.at(31, 10), square.at(33, 10)), (1.0, 0.0));
        let fixed = line([0.0, 5.0], [10.0, 5.0], 1.5).with_common_flags(flags::PIXEL_FIXED);
        let fixed = shape(&fixed, &stretch, &TABLE, 1.0).expect("drawn");
        assert_eq!(
            (fixed.a, fixed.b, fixed.width),
            ([0.0, 10.0], [30.0, 10.0], 1.5)
        );
        assert!(shape(&line([0.0, 0.0], [1.0, 0.0], 0.0), &stretch, &TABLE, 1.0).is_none());
        let collapsed = row([[1.0, 0.0], [0.0, 0.0], [0.0, 0.0]]);
        assert!(shape(&line([0.0, 0.0], [1.0, 0.0], 1.0), &collapsed, &TABLE, 1.0).is_none());
    }

    #[test]
    fn a_snapped_axis_line_gets_whole_pixels_and_a_diagonal_keeps_its_place() {
        let identity = RowResolved::IDENTITY;
        let odd = line([0.4, 3.2], [9.6, 3.2], 1.2).with_common_flags(flags::SNAP);
        let odd = shape(&odd, &identity, &TABLE, 1.0).expect("drawn");
        assert_eq!((odd.a, odd.b, odd.width), ([0.0, 3.5], [10.0, 3.5], 1.0));
        let even = line([2.6, 0.0], [2.6, 5.0], 2.4).with_common_flags(flags::SNAP);
        let even = shape(&even, &identity, &TABLE, 1.0).expect("drawn");
        assert_eq!((even.a, even.b, even.width), ([3.0, 0.0], [3.0, 5.0], 2.0));
        let up = line([2.6, 0.0], [2.6, 5.0], 2.5).with_common_flags(flags::SNAP);
        let up = shape(&up, &identity, &TABLE, 1.0).expect("drawn");
        assert_eq!((up.a, up.width), ([2.5, 0.0], 3.0), "halves round up");
        let scaled = line([0.0, 1.0], [4.0, 1.0], 1.0).with_common_flags(flags::SNAP);
        let scaled = shape(
            &scaled,
            &row([[2.0, 0.0], [0.0, 2.0], [0.0, 0.0]]),
            &TABLE,
            1.0,
        );
        assert_eq!(scaled.expect("drawn").width, 2.0, "the stretch across");
        let diagonal = line([0.3, 0.3], [5.3, 4.3], 1.2).with_common_flags(flags::SNAP);
        let diagonal = shape(&diagonal, &identity, &TABLE, 1.0).expect("drawn");
        assert_eq!((diagonal.a, diagonal.width), ([0.3, 0.3], 1.2));
        assert_eq!(up.to_device, Transform::identity(), "a cap that fits");
    }

    #[test]
    fn a_snapped_cap_past_its_footprint_is_squashed_along() {
        // A quarter along and 4 across: 8 px across, so half the width (4
        // px) passes the round cap's footprint along (1 x 0.25 + 1 px).
        let stretch = row([[0.25, 0.0], [0.0, 4.0], [0.0, 0.0]]);
        let round = line([0.0, 1.0], [40.0, 1.0], 2.0)
            .with_cap(LineCap::Round)
            .with_dash(1)
            .with_common_flags(flags::SNAP);
        let round = shape(&round, &stretch, &TABLE, 1.0).expect("drawn");
        assert_eq!(round.width, 8.0);
        assert_eq!(round.to_device, Transform::from_scale(0.3125, 1.0));
        assert_eq!((round.a, round.b), ([0.0, 4.0], [32.0, 4.0]));
        // The dashes keep their device lengths: 4 and 2 widths of 8 px.
        assert_eq!(round.dashes, vec![32.0 / 0.3125, 16.0 / 0.3125]);
        // A square cap's corner reaches half the diagonal of the local cap.
        let square = line([1.0, 0.0], [1.0, 40.0], 2.0)
            .with_cap(LineCap::Square)
            .with_common_flags(flags::SNAP);
        let tall = row([[4.0, 0.0], [0.0, 0.25], [0.0, 0.0]]);
        let square = shape(&square, &tall, &TABLE, 1.0).expect("drawn");
        let squash = (std::f32::consts::SQRT_2 * 0.25 + 1.0) / 4.0;
        assert_eq!(square.to_device, Transform::from_scale(1.0, squash));
        // Vertical lines under the stretch row fit: nothing changes.
        let fits = line([1.0, 0.0], [1.0, 40.0], 2.0)
            .with_cap(LineCap::Round)
            .with_common_flags(flags::SNAP);
        let fits = shape(&fits, &stretch, &TABLE, 1.0).expect("drawn");
        assert_eq!((fits.to_device, fits.width), (Transform::identity(), 1.0));
    }

    #[test]
    fn a_fine_round_capped_dashed_line_lands_where_the_exact_one_does() {
        // About 10 degrees, 2 px wide, round caps, the first built-in dash.
        let (from, to) = ([3.0f64, 4.2], [57.0f64, 13.7]);
        let dashed = line([3.0, 4.2], [57.0, 13.7], 2.0)
            .with_cap(LineCap::Round)
            .with_dash(1);
        let dashed = shape(&dashed, &RowResolved::IDENTITY, &TABLE, 1.0).expect("drawn");
        let frame = PixelRect::frame(64, 20);
        let native = dashed.coverage(frame, Sampling::Native);
        let fine = dashed.coverage(frame, Sampling::Fine);
        // The exact picture: each dash a capsule of radius 1 around its
        // piece of the line, the pattern from the line's start; each pixel
        // the share of a 16 x 16 grid of points inside one.
        let [on, off] = [f64::from(dashed.dashes[0]), f64::from(dashed.dashes[1])];
        let length = (to[0] - from[0]).hypot(to[1] - from[1]);
        let along = [(to[0] - from[0]) / length, (to[1] - from[1]) / length];
        let at = |t: f64| [from[0] + along[0] * t, from[1] + along[1] * t];
        let count = (length / (on + off)).ceil() as u32;
        let pieces: Vec<_> = (0..count)
            .map(|k| f64::from(k) * (on + off))
            .map(|start| (at(start), at((start + on).min(length))))
            .collect();
        let inside = |x: f64, y: f64| {
            pieces.iter().any(|&(a, b)| {
                let ab = [b[0] - a[0], b[1] - a[1]];
                let t = (((x - a[0]) * ab[0] + (y - a[1]) * ab[1])
                    / (ab[0] * ab[0] + ab[1] * ab[1]))
                    .clamp(0.0, 1.0);
                (x - a[0] - t * ab[0]).hypot(y - a[1] - t * ab[1]) <= 1.0
            })
        };
        const GRID: u32 = 16;
        let exact = |x: i32, y: i32| {
            let hits = (0..GRID * GRID)
                .filter(|i| {
                    let (i, j) = (f64::from(i % GRID), f64::from(i / GRID));
                    let step = 1.0 / f64::from(GRID);
                    inside(
                        f64::from(x) + (i + 0.5) * step,
                        f64::from(y) + (j + 0.5) * step,
                    )
                })
                .count();
            hits as f64 / f64::from(GRID * GRID)
        };
        // Ink and its centre (x, y): exact, fine, native.
        let (mut ink, mut moment) = ([0.0f64; 3], [[0.0f64; 2]; 3]);
        for y in 0..frame.bottom {
            for x in 0..frame.right {
                let values = [
                    exact(x, y),
                    f64::from(fine.at(x, y)),
                    f64::from(native.at(x, y)),
                ];
                for (k, v) in values.into_iter().enumerate() {
                    ink[k] += v;
                    moment[k][0] += v * (f64::from(x) + 0.5);
                    moment[k][1] += v * (f64::from(y) + 0.5);
                }
            }
        }
        let centre = |k: usize| [moment[k][0] / ink[k], moment[k][1] / ink[k]];
        let (e, f, n) = (centre(0), centre(1), centre(2));
        println!(
            "dashed line: ink exact {:.3}, fine {:.3}, native {:.3} px; centre exact \
             ({:.4}, {:.4}), fine ({:.4}, {:.4}), native ({:.4}, {:.4})",
            ink[0], ink[1], ink[2], e[0], e[1], f[0], f[1], n[0], n[1]
        );
        assert_eq!(pieces.len(), 5, "five dashes, the last cut by the end");
        assert!((ink[0] - ink[1]).abs() <= 0.01 * ink[0], "{ink:?}");
        // A dash pattern or texel shift of 1/8 px would read about 0.12;
        // the exact grid's own error is about 0.005 (calibration: fine
        // 0.004 from it, native 0.076 on x).
        for axis in 0..2 {
            assert!((e[axis] - f[axis]).abs() <= 0.02, "{e:?} {f:?}");
        }
    }

    #[test]
    fn dashes_are_in_widths_and_each_dash_is_capped() {
        let identity = RowResolved::IDENTITY;
        let dashed = line([0.0, 5.0], [24.0, 5.0], 2.0).with_dash(1);
        let dashed = shape(&dashed, &identity, &TABLE, 1.0).expect("drawn");
        assert_eq!(dashed.dashes, vec![8.0, 4.0]);
        let coverage = dashed.coverage(PixelRect::frame(30, 10), Sampling::Native);
        // On 0-8, off 8-12, on 12-20, off 20-24.
        assert_eq!(coverage.at(4, 4), 1.0);
        assert_eq!(coverage.at(9, 4), 0.0);
        assert_eq!(coverage.at(13, 4), 1.0);
        assert_eq!(coverage.at(22, 4), 0.0);
        let mut squared = dashed.clone();
        squared.cap = LineCap::Square;
        // A square cap grows each dash by half the width, one pixel.
        assert_eq!(
            squared
                .coverage(PixelRect::frame(30, 10), Sampling::Native)
                .at(8, 4),
            1.0
        );
    }

    #[test]
    fn a_line_whose_ends_meet_draws_its_cap_alone() {
        let mut dot = LineShape {
            a: [5.0, 5.0],
            b: [5.0, 5.0],
            width: 4.0,
            cap: LineCap::Butt,
            dashes: Vec::new(),
            to_device: Transform::identity(),
        };
        let frame = PixelRect::frame(10, 10);
        assert_eq!(
            dot.coverage(frame, Sampling::Native).at(5, 5),
            0.0,
            "a butt dot draws nothing"
        );
        dot.cap = LineCap::Square;
        let square = dot.coverage(frame, Sampling::Native);
        assert_eq!(
            (square.at(3, 3), square.at(6, 6), square.at(7, 7)),
            (1.0, 1.0, 0.0)
        );
        dot.cap = LineCap::Round;
        let disc = dot.coverage(frame, Sampling::Native);
        assert_eq!(disc.at(4, 4), 1.0);
        assert!(disc.at(3, 3) < 0.5, "the disc's corner pixel is mostly out");
    }

    /// `LINE_SNAP_ON_SCALE` snaps a line only under a row on the window's
    /// scale; `LINE_BASELINE` strokes it at b's height, its baseline (a's
    /// height) snapped and its width exact.
    #[test]
    fn decoration_flags_follow_the_glyph_rules() {
        let on_scale = row([[2.0, 0.0], [0.0, 2.0], [0.3, 7.49]]);
        let zoomed = row([[2.2, 0.0], [0.0, 2.2], [0.0, 0.0]]);
        let snapping = line([1.0, 5.3], [9.0, 5.3], 1.0)
            .with_common_flags(flags::SNAP)
            .with_line_flags(flags::LINE_SNAP_ON_SCALE);
        let snapped = shape(&snapping, &on_scale, &TABLE, 2.0).expect("drawn");
        assert_eq!(snapped.width, 2.0, "snapped to whole pixels");
        assert_eq!(snapped.to_device, Transform::identity());
        let free = shape(&snapping, &zoomed, &TABLE, 2.0).expect("drawn");
        assert_eq!(free.width, 1.0, "the local stroke");
        assert_ne!(free.to_device, Transform::identity());
        // With no window scale no row is on scale.
        let unscaled = shape(&snapping, &on_scale, &TABLE, 0.0).expect("drawn");
        assert_eq!(unscaled.width, 1.0);

        let hung = line([1.0, 20.0], [9.0, 21.4169], 0.3174)
            .with_common_flags(flags::SNAP)
            .with_line_flags(flags::LINE_SNAP_ON_SCALE | flags::LINE_BASELINE);
        let hairline = shape(&hung, &on_scale, &TABLE, 2.0).expect("drawn");
        // The baseline 47.49 snaps to 47; the stroke stays 2.8338 below.
        assert!(
            (hairline.a[1] - (47.0 + 2.8338)).abs() < 1e-3,
            "{hairline:?}"
        );
        assert_eq!(hairline.a[1], hairline.b[1]);
        assert!((hairline.width - 0.6348).abs() < 1e-5, "{hairline:?}");
        assert_eq!([hairline.a[0], hairline.b[0]], [2.0, 18.0]);
        // Off scale it is the local stroke at b's height.
        let free = shape(&hung, &zoomed, &TABLE, 2.0).expect("drawn");
        assert_eq!((free.a, free.b), ([1.0, 21.4169], [9.0, 21.4169]));
    }
}
