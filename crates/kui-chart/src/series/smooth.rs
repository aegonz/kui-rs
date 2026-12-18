//! The smooth line: a monotone cubic (Fritsch-Carlson) through each run of
//! points, flattened into straight pieces within [`TOLERANCE`] px. It never
//! overshoots: a piece between two points stays between their values, so a
//! smoothed line never shows a value that did not occur.
//!
//! Pieces are no narrower than one px of the rounded-up scale (half a px
//! at the least), which the drawing's columns could not show, and at most
//! [`MAX_PIECES`] a segment. Past either cap the tolerance gives: in a
//! near-vertical stretch the distance across the line stays small though
//! the vertical one does not.

/// How far, in px, a piece may stray from the curve.
pub(crate) const TOLERANCE: f64 = 0.1;

/// The most pieces one segment is cut into.
pub(crate) const MAX_PIECES: u32 = 64;

/// The slope of segment `k` of `run`; 0 when its two x are equal.
fn slope(run: &[[f32; 2]], k: usize) -> f64 {
    let [x0, y0] = run[k].map(f64::from);
    let [x1, y1] = run[k + 1].map(f64::from);
    let h = x1 - x0;
    if h > 0.0 { (y1 - y0) / h } else { 0.0 }
}

/// The run's tangents (dy/dx at each point), Fritsch-Carlson: the mean of
/// the two slopes, 0 at a turn, then each segment's pair scaled into the
/// circle of radius 3 that keeps its cubic monotone.
pub(crate) fn tangents(run: &[[f32; 2]], out: &mut Vec<f64>) {
    out.clear();
    let points = run.len();
    if points < 2 {
        out.resize(points, 0.0);
        return;
    }
    out.push(slope(run, 0));
    for seg in 1..points - 1 {
        let (before, after) = (slope(run, seg - 1), slope(run, seg));
        out.push(if before * after > 0.0 {
            (before + after) / 2.0
        } else {
            0.0
        });
    }
    out.push(slope(run, points - 2));
    for seg in 0..points - 1 {
        let secant = slope(run, seg);
        if secant == 0.0 {
            out[seg] = 0.0;
            out[seg + 1] = 0.0;
            continue;
        }
        let (alpha, beta) = (out[seg] / secant, out[seg + 1] / secant);
        let radius = alpha.hypot(beta);
        if radius > 3.0 {
            let shrink = 3.0 / radius * secant;
            out[seg] = shrink * alpha;
            out[seg + 1] = shrink * beta;
        }
    }
}

/// The cubic Hermite value at `at` (0 to 1) from `y0` to `y1`, with the
/// tangents already scaled by the segment's width.
fn hermite(at: f64, [y0, y1]: [f64; 2], [m0, m1]: [f64; 2]) -> f64 {
    let sq = at * at;
    let start = sq.mul_add(2.0f64.mul_add(at, -3.0), 1.0);
    let lean0 = at * (at - 1.0) * (at - 1.0);
    let end = sq * 2.0f64.mul_add(-at, 3.0);
    let lean1 = sq * (at - 1.0);
    y0.mul_add(start, m0.mul_add(lean0, y1.mul_add(end, m1 * lean1)))
}

/// Pieces for a segment `wide` px wide whose cubic bends `bend` px at most
/// (the larger second difference of its control points): Wang's bound for
/// a cubic, within [`TOLERANCE`], no more than one a px of width and
/// [`MAX_PIECES`].
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturates, then clamped"
)]
fn pieces(bend: f64, wide: f64) -> u32 {
    let wang = (0.75 * bend / TOLERANCE).sqrt().ceil() as u32;
    wang.min(wide.floor() as u32).clamp(1, MAX_PIECES)
}

/// Appends `src` to `out` smoothed: each run between gap markers (NaN y)
/// through its own curve, the markers as they are. `px_per_unit` is px a
/// unit of x and of y; `slopes` is room for the tangents. x stays in
/// order: it runs straight along each segment.
pub(crate) fn flatten(
    src: &[[f32; 2]],
    px_per_unit: [f64; 2],
    slopes: &mut Vec<f64>,
    out: &mut Vec<[f32; 2]>,
) {
    for chunk in src.split_inclusive(|p| p[1].is_nan()) {
        let (run, marker) = match chunk.split_last() {
            Some((last, run)) if last[1].is_nan() => (run, Some(*last)),
            _ => (chunk, None),
        };
        smooth_run(run, px_per_unit, slopes, out);
        out.extend(marker);
    }
}

#[expect(clippy::cast_possible_truncation, reason = "points are f32 by design")]
fn smooth_run(
    run: &[[f32; 2]],
    px_per_unit: [f64; 2],
    slopes: &mut Vec<f64>,
    out: &mut Vec<[f32; 2]>,
) {
    tangents(run, slopes);
    out.extend(run.first());
    for seg in 0..run.len().saturating_sub(1) {
        let [x0, y0] = run[seg].map(f64::from);
        let [x1, y1] = run[seg + 1].map(f64::from);
        let width = x1 - x0;
        let lean = [slopes[seg] * width, slopes[seg + 1] * width];
        let cuts = if width > 0.0 {
            let (c1, c2) = (y0 + lean[0] / 3.0, y1 - lean[1] / 3.0);
            let bend = (2.0f64.mul_add(-c1, y0) + c2)
                .abs()
                .max((2.0f64.mul_add(-c2, c1) + y1).abs());
            pieces(bend * px_per_unit[1], width * px_per_unit[0])
        } else {
            1
        };
        for cut in 1..cuts {
            let at = f64::from(cut) / f64::from(cuts);
            out.push([
                width.mul_add(at, x0) as f32,
                hermite(at, [y0, y1], lean) as f32,
            ]);
        }
        out.push(run[seg + 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_straight_run_stays_one_piece_a_segment() {
        let run = [[0.0, 0.0], [1.0, 2.0], [2.0, 4.0], [3.0, 6.0]];
        let mut out = Vec::new();
        flatten(&run, [100.0; 2], &mut Vec::new(), &mut out);
        assert_eq!(out, run);
    }

    #[test]
    fn a_turn_takes_a_flat_tangent() {
        let run = [[0.0, 0.0], [1.0, 5.0], [2.0, 0.0]];
        let mut slopes = Vec::new();
        tangents(&run, &mut slopes);
        assert_eq!(slopes[1], 0.0);
    }

    #[test]
    fn markers_split_the_runs_and_stay() {
        let src = [
            [0.0, 0.0],
            [1.0, 3.0],
            [1.5, f32::NAN],
            [2.0, 1.0],
            [3.0, 2.0],
        ];
        let mut out = Vec::new();
        flatten(&src, [10.0; 2], &mut Vec::new(), &mut out);
        let marker = out.iter().position(|p| p[1].is_nan()).unwrap();
        assert_eq!(out[marker - 1], [1.0, 3.0]);
        assert_eq!(out[marker + 1], [2.0, 1.0]);
        assert_eq!(out.iter().filter(|p| p[1].is_nan()).count(), 1);
    }

    #[test]
    fn pieces_follow_the_bend_and_the_width() {
        assert_eq!(pieces(0.0, 100.0), 1);
        assert_eq!(pieces(0.1, 100.0), 1);
        assert_eq!(pieces(100.0, 100.0), 28);
        assert_eq!(pieces(100.0, 10.9), 10, "one a px of width");
        assert_eq!(pieces(100.0, 0.3), 1);
        assert_eq!(pieces(1e12, 1e12), MAX_PIECES);
        assert_eq!(pieces(f64::NAN, f64::NAN), 1);
    }

    /// The pieces stay within 0.1 px of the curve, sampled between them,
    /// on segments no cap binds.
    #[test]
    fn the_pieces_stay_within_a_tenth_of_a_px() {
        let run = [
            [0.0, 0.0],
            [40.0, 30.0],
            [55.0, 5.0],
            [90.0, 6.0],
            [130.0, 40.0],
        ];
        let px = [2.0, 3.0];
        let mut slopes = Vec::new();
        let mut out = Vec::new();
        flatten(&run, px, &mut slopes, &mut out);
        tangents(&run, &mut slopes);
        let mut worst = 0.0_f64;
        for seg in 0..run.len() - 1 {
            let [x0, y0] = run[seg].map(f64::from);
            let [x1, y1] = run[seg + 1].map(f64::from);
            let width = x1 - x0;
            let lean = [slopes[seg] * width, slopes[seg + 1] * width];
            for step in 0..=1_000 {
                let at = f64::from(step) / 1_000.0;
                let (x, y) = (width.mul_add(at, x0), hermite(at, [y0, y1], lean));
                // The polyline's y at x, from the pieces either side.
                let after = out.iter().position(|p| f64::from(p[0]) >= x).unwrap();
                let [ax, ay] = out[after.saturating_sub(1)].map(f64::from);
                let [bx, by] = out[after].map(f64::from);
                let line = if bx > ax {
                    ay + (by - ay) * (x - ax) / (bx - ax)
                } else {
                    by
                };
                worst = worst.max((line - y).abs() * px[1]);
            }
        }
        assert!(worst <= TOLERANCE, "{worst} px");
        assert!(out.len() > run.len() * 3, "cut into pieces: {}", out.len());
    }
}
