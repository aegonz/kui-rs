//! A quad record as tiny-skia covers it: the rounded rect, its inset
//! border ring, or its blurred shadow, in device pixels under its row.
//!
//! The device-space shape is derived as the renderer's vertex shader
//! derives it (`kui-render/src/shaders/quad.wgsl`): the row's affine moves
//! the rect's centre, its columns give the quad's axes (perpendicular or
//! not: under a row that shears the quad is a parallelogram) and their
//! lengths the scale; radii and borders scale by the smaller of the two,
//! unless the record is pixel-fixed, and are drawn along the axes. A
//! shadow is the row's image of the shape blurred in the quad's frame,
//! whose axes are the unit columns: across a side its blur is its sigma so
//! scaled times the sine of the axes' angle. Under a row that shears, a
//! shadow draws only inside the box its footprint holds, as the renderer
//! cuts it. A snapped record under a row whose axes both lie on the
//! device's axes has its corners go each to the nearest pixel edge (halves
//! up), keeping at least the pixel its centre lies in on each axis it
//! spans, and its border to whole pixels (halves up, at least one).

use kui_records::{
    AA_PAD_PX, Footprint, QuadRec, QuadVariant, RowResolved, SNAP_PAD_PX, f16, flags,
};
use resvg::tiny_skia::{FillRule, Mask, Path, PathBuilder, Transform};

use crate::canvas::{Coverage, PixelRect};

/// The control-point distance of a cubic that draws a quarter circle, per
/// unit of radius.
const KAPPA: f32 = 0.552_284_8;

/// How a quad's edge is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Edge {
    /// Anti-aliased.
    Soft,
    /// On the pixel grid, no anti-aliasing: a snapped quad without radii.
    Hard,
    /// Blurred outer shadow of this sigma, in device pixels across sides.
    Shadow(f32),
    /// Inset shadow clipped inside the rounded rect.
    InsetShadow {
        /// Blur sigma in device pixels across sides (`< 0.25` draws a crisp
        /// directional bevel catchlight).
        sigma: f32,
        /// Inner cutout shift along the quad's unit axes, in device pixels.
        offset: [f32; 2],
        /// Inner cutout inward shrink along the quad's unit axes, in device
        /// pixels.
        spread: f32,
    },
}

/// A quad in device pixels: its frame and what is drawn in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QuadShape {
    /// The centre.
    pub(crate) centre: [f32; 2],
    /// The quad's unit x and y axes.
    pub(crate) axes: [[f32; 2]; 2],
    /// Half the width and height along those axes.
    pub(crate) half: [f32; 2],
    /// The sine of the axes' angle: 1 unless the row shears.
    pub(crate) sine: f32,
    /// A shadow's device box under a row that shears, x0, y0, x1, y1: a
    /// pixel whose square misses it draws nothing. It is the box the
    /// record's footprint holds, less the footprint's anti-aliasing pad.
    pub(crate) cut: Option<[f32; 4]>,
    /// Corner radii: top left, top right, bottom right, bottom left.
    pub(crate) radii: [f32; 4],
    /// The border's width; 0 is none.
    pub(crate) border: f32,
    pub(crate) edge: Edge,
    /// CSS linear-gradient projection vector in quad-axis coordinates
    /// (`t = (0.5 + fx * g[0] + fy * g[1]).clamp(0.0, 1.0)`), if this is a
    /// gradient rect.
    pub(crate) gradient: Option<[f32; 2]>,
}

fn snap(v: f32) -> f32 {
    (v + 0.5).floor()
}

/// Snap an axis-aligned quad's device box corners (halves up, hairlines kept
/// at 1 px) and update `centre` and `half` in place.
fn snap_box(
    row: &RowResolved,
    axes: [[f32; 2]; 2],
    lo: [f32; 2],
    hi: [f32; 2],
    centre: &mut [f32; 2],
    half: &mut [f32; 2],
) {
    let [ex, ey, t] = row.affine;
    let [ux, uy] = axes;
    let ext = [
        half[0] * ux[0].abs() + half[1] * uy[0].abs(),
        half[0] * ux[1].abs() + half[1] * uy[1].abs(),
    ];
    let device = |at: [f32; 2]| {
        [
            ex[0] * at[0] + ey[0] * at[1] + t[0],
            ex[1] * at[0] + ey[1] * at[1] + t[1],
        ]
    };
    let (low, high) = (device(lo), device(hi));
    let mut a = [snap(low[0].min(high[0])), snap(low[1].min(high[1]))];
    let mut b = [snap(low[0].max(high[0])), snap(low[1].max(high[1]))];
    for axis in 0..2 {
        if ext[axis] > 0.0 && b[axis] <= a[axis] {
            a[axis] = centre[axis].floor();
            b[axis] = a[axis] + 1.0;
        }
    }
    *centre = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
    let snapped = [(b[0] - a[0]) * 0.5, (b[1] - a[1]) * 0.5];
    *half = [
        snapped[0] * ux[0].abs() + snapped[1] * ux[1].abs(),
        snapped[0] * uy[0].abs() + snapped[1] * uy[1].abs(),
    ];
}

/// The footprint cut box for a sheared outer shadow.
fn shadow_cut_box(quad: &QuadRec, row: &RowResolved) -> [f32; 4] {
    let [ex, ey, t] = row.affine;
    let [x0, y0, x1, y1] = quad.local_bounds();
    let fringe = if quad.flags() & flags::SNAP != 0 {
        AA_PAD_PX + SNAP_PAD_PX
    } else {
        AA_PAD_PX
    };
    let pad = quad.device_pad() - fringe;
    let (mid, span) = (
        [(x0 + x1) * 0.5, (y0 + y1) * 0.5],
        [(x1 - x0) * 0.5, (y1 - y0) * 0.5],
    );
    let at = [
        ex[0] * mid[0] + ey[0] * mid[1] + t[0],
        ex[1] * mid[0] + ey[1] * mid[1] + t[1],
    ];
    let ext = [
        ex[0].abs() * span[0] + ey[0].abs() * span[1] + pad,
        ex[1].abs() * span[0] + ey[1].abs() * span[1] + pad,
    ];
    [
        at[0] - ext[0],
        at[1] - ext[1],
        at[0] + ext[0],
        at[1] + ext[1],
    ]
}

/// The shape `quad` draws under `row`, or `None` for one that draws
/// nothing (a reserved variant, no area, or a row that collapses it).
pub(crate) fn shape(quad: &QuadRec, row: &RowResolved) -> Option<QuadShape> {
    let variant = quad.variant()?;
    let [ex, ey, t] = row.affine;
    let scale = [ex[0].hypot(ex[1]), ey[0].hypot(ey[1])];
    if !(scale[0] > 0.0 && scale[1] > 0.0) {
        return None;
    }
    let axes = [
        [ex[0] / scale[0], ex[1] / scale[0]],
        [ey[0] / scale[1], ey[1] / scale[1]],
    ];
    // As the renderer's: the cross product, exactly 1 for a cosine within
    // its bound (which holds every pair of columns that snap).
    let cosine = axes[0][0] * axes[1][0] + axes[0][1] * axes[1][1];
    let sine = if cosine.abs() <= 2.5e-4 {
        1.0
    } else {
        (axes[0][0] * axes[1][1] - axes[0][1] * axes[1][0]).abs()
    };
    // A NaN sine (from a NaN column) draws nothing too.
    if sine.is_nan() || sine <= 0.0 {
        return None;
    }
    let s = scale[0].min(scale[1]);
    let fixed = quad.flags() & flags::PIXEL_FIXED != 0;
    let local = |v: f32| if fixed { v } else { v * s };
    let [x0, y0, x1, y1] = quad.rect;
    let (lo, hi) = ([x0.min(x1), y0.min(y1)], [x0.max(x1), y0.max(y1)]);
    let mid = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
    let mut centre = [
        ex[0] * mid[0] + ey[0] * mid[1] + t[0],
        ex[1] * mid[0] + ey[1] * mid[1] + t[1],
    ];
    let mut half = [
        (hi[0] - lo[0]) * 0.5 * scale[0],
        (hi[1] - lo[1]) * 0.5 * scale[1],
    ];
    let mut radii = quad.radii_f32().map(|r| r.max(0.0) * s);
    let mut border = 0.0;
    let mut edge = Edge::Soft;
    let mut cut = None;
    let can_snap =
        quad.flags() & flags::SNAP != 0 && sine == 1.0 && on_axes(axes[0]) && on_axes(axes[1]);
    match variant {
        QuadVariant::Shadow => {
            let (sigma, spread) = f16::unpack2(quad.aux);
            if sine < 1.0 {
                cut = Some(shadow_cut_box(quad, row));
            }
            let spread = local(spread);
            half = half.map(|h| (h + spread).max(0.0));
            radii = radii.map(|r| if r > 0.0 { (r + spread).max(0.0) } else { 0.0 });
            edge = Edge::Shadow(local(sigma.abs()) * sine);
        }
        QuadVariant::InsetShadow => {
            let (sigma, spread) = quad.shadow_params();
            let [dx, dy] = quad.inset_offset();
            let offset = if fixed {
                [dx, dy]
            } else {
                [dx * scale[0], dy * scale[1]]
            };
            if can_snap {
                snap_box(row, axes, lo, hi, &mut centre, &mut half);
            }
            edge = Edge::InsetShadow {
                sigma: local(sigma.abs()) * sine,
                offset,
                spread: local(spread),
            };
        }
        QuadVariant::Rect => {
            let raw_w = quad.border_width();
            border = local(if raw_w > 0.0 { raw_w } else { 0.0 });
            if can_snap {
                snap_box(row, axes, lo, hi, &mut centre, &mut half);
                if border > 0.0 {
                    border = snap(border).max(1.0);
                }
                if radii == [0.0; 4] {
                    edge = Edge::Hard;
                }
            }
        }
    }
    if !(half[0] > 0.0 && half[1] > 0.0) {
        return None;
    }
    let gradient = if quad.is_gradient() {
        let theta = quad.gradient_angle_rad();
        let (gx, gy) = (theta.sin(), -theta.cos());
        let span = 2.0 * (gx.abs() * half[0] + gy.abs() * half[1]);
        Some(if span > 0.0 {
            [gx / span, gy / span]
        } else {
            [0.0, 0.0]
        })
    } else {
        None
    };
    Some(QuadShape {
        centre,
        axes,
        half,
        sine,
        cut,
        radii,
        border,
        edge,
        gradient,
    })
}

impl QuadShape {
    /// The map from the quad's frame (centred, along its axes) to device
    /// pixels.
    fn transform(&self) -> Transform {
        let [ux, uy] = self.axes;
        Transform::from_row(ux[0], ux[1], uy[0], uy[1], self.centre[0], self.centre[1])
    }

    /// The device box the quad's frame, grown by `reach` along its axes,
    /// covers.
    fn bounds(&self, reach: f32) -> [f32; 4] {
        let [ux, uy] = self.axes;
        let ext = [
            (self.half[0] + reach) * ux[0].abs() + (self.half[1] + reach) * uy[0].abs(),
            (self.half[0] + reach) * ux[1].abs() + (self.half[1] + reach) * uy[1].abs(),
        ];
        [
            self.centre[0] - ext[0],
            self.centre[1] - ext[1],
            self.centre[0] + ext[0],
            self.centre[1] + ext[1],
        ]
    }

    /// Whether the border leaves an inside to fill.
    fn has_inside(&self) -> bool {
        self.half[0] > self.border && self.half[1] > self.border
    }

    /// The outline's coverage, and the inside's (the outline less the
    /// border ring), within `frame`.
    pub(crate) fn coverages(&self, frame: PixelRect) -> (Coverage, Coverage) {
        let area = PixelRect::touched_by(self.bounds(1.0)).outset(1);
        // A hard edge is sampled at pixel centres, as the shader tests it.
        let smooth = self.edge != Edge::Hard;
        let cover = |path: &Path| fill(path, self.transform(), area, frame, smooth);
        let outer = rounded_rect(self.half, self.radii).map_or_else(Coverage::empty, |p| cover(&p));
        if self.border <= 0.0 {
            return (outer.clone(), outer);
        }
        let inner = if self.has_inside() {
            let half = self.half.map(|h| h - self.border);
            let radii = self.radii.map(|r| (r - self.border).max(0.0));
            rounded_rect(half, radii).map_or_else(Coverage::empty, |p| cover(&p))
        } else {
            Coverage::empty()
        };
        (outer, inner)
    }

    /// The linear-gradient stop coordinate `t in [0.0, 1.0]` at the centre of
    /// device pixel `(x, y)`.
    pub(crate) fn gradient_t(&self, x: i32, y: i32, grad: [f32; 2]) -> f32 {
        let [ux, uy] = self.axes;
        let det = ux[0] * uy[1] - ux[1] * uy[0];
        let px = x as f32 + 0.5 - self.centre[0];
        let py = y as f32 + 0.5 - self.centre[1];
        let fx = (px * uy[1] - py * uy[0]) / det;
        let fy = (ux[0] * py - ux[1] * px) / det;
        (0.5 + fx * grad[0] + fy * grad[1]).clamp(0.0, 1.0)
    }

    /// The inset shadow's coverage: the outer rounded rect clipped against the
    /// complement of the shifted, spread-shrunk inner cutout (blurred by
    /// `sigma`, or crisp directional bevel when `sigma < 0.25`).
    pub(crate) fn inset_shadow(
        &self,
        sigma: f32,
        offset: [f32; 2],
        spread: f32,
        frame: PixelRect,
    ) -> Coverage {
        let area = PixelRect::touched_by(self.bounds(1.0)).outset(1);
        let outer = rounded_rect(self.half, self.radii).map_or_else(Coverage::empty, |p| {
            fill(&p, self.transform(), area, frame, true)
        });
        let out_area = outer.area();
        if out_area.is_empty() {
            return outer;
        }
        let hole_half = self.half.map(|h| (h - spread).max(0.0));
        if !(hole_half[0] > 0.0 && hole_half[1] > 0.0) {
            return outer;
        }
        let hole_radii = self
            .radii
            .map(|r| if r > 0.0 { (r - spread).max(0.0) } else { 0.0 });
        let [ux, uy] = self.axes;
        let hole_centre = [
            self.centre[0] + ux[0] * offset[0] + uy[0] * offset[1],
            self.centre[1] + ux[1] * offset[0] + uy[1] * offset[1],
        ];
        let hole_shape = Self {
            centre: hole_centre,
            axes: self.axes,
            half: hole_half,
            sine: self.sine,
            cut: None,
            radii: hole_radii,
            border: 0.0,
            edge: Edge::Shadow(sigma),
            gradient: None,
        };
        let mut out = Coverage::zeroed(out_area);
        if sigma < 0.25 {
            let hole_cov = rounded_rect(hole_half, hole_radii).map_or_else(Coverage::empty, |p| {
                fill(&p, hole_shape.transform(), out_area, frame, true)
            });
            let det = ux[0] * uy[1] - ux[1] * uy[0];
            for y in out_area.top..out_area.bottom {
                for x in out_area.left..out_area.right {
                    let o = outer.at(x, y);
                    if o <= 0.0 {
                        continue;
                    }
                    let h = hole_cov.at(x, y);
                    let value = if h >= 1.0 {
                        0.0
                    } else if o >= 1.0 {
                        1.0 - h
                    } else if h <= 0.0 {
                        o
                    } else {
                        // Coincident or crossing AA edge: exact 8x8 geometric
                        // share of (outer \ hole) inside the pixel square.
                        const N: i32 = 8;
                        let step = 1.0 / N as f32;
                        let mut hits = 0u32;
                        for j in 0..N {
                            let py = y as f32 + (j as f32 + 0.5) * step;
                            for i in 0..N {
                                let px = x as f32 + (i as f32 + 0.5) * step;
                                let dx = px - self.centre[0];
                                let dy = py - self.centre[1];
                                let fx = (dx * uy[1] - dy * uy[0]) / det;
                                let fy = (ux[0] * dy - ux[1] * dx) / det;
                                if point_in_rrect(fx, fy, self.half, self.radii)
                                    && !point_in_rrect(
                                        fx - offset[0],
                                        fy - offset[1],
                                        hole_half,
                                        hole_radii,
                                    )
                                {
                                    hits += 1;
                                }
                            }
                        }
                        hits as f32 / (N * N) as f32
                    };
                    out.set(x, y, value);
                }
            }
            return out;
        }
        let hole_cov = hole_shape.shadow(sigma, frame);
        for y in out_area.top..out_area.bottom {
            for x in out_area.left..out_area.right {
                let o = outer.at(x, y);
                if o <= 0.0 {
                    continue;
                }
                let value = o * (1.0 - hole_cov.at(x, y)).clamp(0.0, 1.0);
                out.set(x, y, value);
            }
        }
        out
    }

    /// The shadow's coverage: the shape blurred by `sigma`, averaged over
    /// each pixel, as a display pixel shows it.
    ///
    /// At 2 px of sigma or more one sample a pixel does that: tiny-skia's
    /// coverage is the shape's pixel average, and its blur is the blur's.
    /// Under 2 px, whole-pixel weights cannot sample the Gaussian, so the
    /// shape is drawn and blurred at `n` samples a pixel across, sigma
    /// spanning at least two, and each pixel takes the mean of its n × n.
    pub(crate) fn shadow(&self, sigma: f32, frame: PixelRect) -> Coverage {
        let mut coverage = if self.sine < 1.0 && sigma >= 0.25 {
            self.sheared_shadow(sigma, frame)
        } else {
            self.upright_shadow(sigma, frame)
        };
        if let Some([x0, y0, x1, y1]) = self.cut {
            let area = coverage.area();
            for y in area.top..area.bottom {
                for x in area.left..area.right {
                    // The pixel's square lies wholly past the box.
                    let misses = x as f32 + 1.0 <= x0
                        || x as f32 >= x1
                        || y as f32 + 1.0 <= y0
                        || y as f32 >= y1;
                    if misses {
                        coverage.set(x, y, 0.0);
                    }
                }
            }
        }
        coverage
    }

    /// [`Self::shadow`] under a row that does not shear (or a sigma under a
    /// quarter pixel, which draws the shape alone).
    fn upright_shadow(&self, sigma: f32, frame: PixelRect) -> Coverage {
        let reach = (4.0 * sigma).ceil().max(1.0);
        let area = PixelRect::touched_by(self.bounds(reach)).outset(2);
        let n = if (0.25..2.0).contains(&sigma) {
            (2.0 / sigma).ceil() as i32
        } else {
            1
        };
        let fine = PixelRect::new(area.left * n, area.top * n, area.right * n, area.bottom * n);
        let transform = self.transform().post_scale(n as f32, n as f32);
        let sharp = rounded_rect(self.half, self.radii)
            .map_or_else(Coverage::empty, |p| fill(&p, transform, fine, fine, true));
        let blurred = blur(&sharp, sigma * n as f32, fine);
        if n == 1 {
            return blurred.clipped(frame);
        }
        let mut out = Coverage::zeroed(area.intersect(frame));
        let samples = (n * n) as f32;
        for y in out.area().top..out.area().bottom {
            for x in out.area().left..out.area().right {
                let mut sum = 0.0;
                for j in 0..n {
                    for i in 0..n {
                        sum += blurred.at(x * n + i, y * n + j);
                    }
                }
                out.set(x, y, sum / samples);
            }
        }
        out
    }
}

impl QuadShape {
    /// The shadow under a row that shears: the row's image of the shape
    /// blurred in its own frame, whose axes are the row's unit columns
    /// (`sigma`, a length across the sides, is `sigma / sine` there). The
    /// shape is drawn and blurred in the frame at `n` samples a unit, sigma
    /// spanning at least two, and each device pixel takes the mean of
    /// 4 × 4 points of it, each read bilinearly.
    fn sheared_shadow(&self, sigma: f32, frame: PixelRect) -> Coverage {
        const POINTS: i32 = 4;
        let blur_sigma = sigma / self.sine;
        let reach = (4.0 * blur_sigma).ceil().max(1.0);
        let n = (2.0 / blur_sigma).ceil().max(1.0);
        let fine = PixelRect::touched_by([
            -(self.half[0] + reach + 1.0) * n,
            -(self.half[1] + reach + 1.0) * n,
            (self.half[0] + reach + 1.0) * n,
            (self.half[1] + reach + 1.0) * n,
        ]);
        let sharp = rounded_rect(self.half, self.radii).map_or_else(Coverage::empty, |p| {
            fill(&p, Transform::from_scale(n, n), fine, fine, true)
        });
        let blurred = blur(&sharp, blur_sigma * n, fine);
        let read = |u: f32, v: f32| {
            let (left, top) = (u.floor(), v.floor());
            let (wx, wy) = (u - left, v - top);
            let (ix, iy) = (left as i32, top as i32);
            (1.0 - wy) * ((1.0 - wx) * blurred.at(ix, iy) + wx * blurred.at(ix + 1, iy))
                + wy * ((1.0 - wx) * blurred.at(ix, iy + 1) + wx * blurred.at(ix + 1, iy + 1))
        };
        let [ux, uy] = self.axes;
        let det = ux[0] * uy[1] - ux[1] * uy[0];
        let area = PixelRect::touched_by(self.bounds(reach))
            .outset(2)
            .intersect(frame);
        let mut out = Coverage::zeroed(area);
        let step = 1.0 / POINTS as f32;
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let mut sum = 0.0;
                for j in 0..POINTS {
                    for i in 0..POINTS {
                        let px = x as f32 + (i as f32 + 0.5) * step - self.centre[0];
                        let py = y as f32 + (j as f32 + 0.5) * step - self.centre[1];
                        // The point in the frame: the inverse of the axes.
                        let fx = (px * uy[1] - py * uy[0]) / det;
                        let fy = (ux[0] * py - ux[1] * px) / det;
                        sum += read(fx * n - 0.5, fy * n - 0.5);
                    }
                }
                out.set(x, y, sum / (POINTS * POINTS) as f32);
            }
        }
        out
    }
}

impl Coverage {
    fn clipped(&self, frame: PixelRect) -> Self {
        let area = self.area().intersect(frame);
        let mut out = Self::zeroed(area);
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                out.set(x, y, self.at(x, y));
            }
        }
        out
    }
}

/// Whether `(fx, fy)` lies inside the origin-centred rounded rect of half
/// extents `half` and corner radii `radii`.
fn point_in_rrect(fx: f32, fy: f32, half: [f32; 2], radii: [f32; 4]) -> bool {
    let ax = fx.abs();
    let ay = fy.abs();
    if ax > half[0] || ay > half[1] {
        return false;
    }
    let limit = half[0].min(half[1]).max(0.0);
    let r = match (fx < 0.0, fy < 0.0) {
        (true, true) => radii[0],
        (false, true) => radii[1],
        (false, false) => radii[2],
        (true, false) => radii[3],
    }
    .clamp(0.0, limit);
    let dx = ax - (half[0] - r);
    let dy = ay - (half[1] - r);
    !(dx > 0.0 && dy > 0.0 && dx * dx + dy * dy > r * r)
}

/// Whether a frame's axis lies on a device axis: with both, and a sine of
/// 1, the row is a whole number of quarter turns, the only rows a quad
/// snaps under (the renderer's rule, with its bound).
fn on_axes(ux: [f32; 2]) -> bool {
    ux[0].abs().min(ux[1].abs()) <= 1.0e-4
}

/// tiny-skia's coverage of `path` under `transform`, over `area` cut to
/// `frame`: anti-aliased when `smooth`, else 0 or 1 by pixel centre.
fn fill(
    path: &Path,
    transform: Transform,
    area: PixelRect,
    frame: PixelRect,
    smooth: bool,
) -> Coverage {
    let area = area.intersect(frame);
    if area.is_empty() {
        return Coverage::empty();
    }
    let Some(mut mask) = Mask::new(area.width() as u32, area.height() as u32) else {
        return Coverage::empty();
    };
    let shifted = transform.post_translate(-area.left as f32, -area.top as f32);
    mask.fill_path(path, FillRule::Winding, smooth, shifted);
    let mut coverage = Coverage::zeroed(area);
    for (index, value) in mask.data().iter().enumerate() {
        let x = area.left + index as i32 % area.width();
        let y = area.top + index as i32 / area.width();
        coverage.set(x, y, f32::from(*value) / 255.0);
    }
    coverage
}

/// A separable Gaussian of `sigma` over `source`, its weights sampled at
/// whole pixels to four sigma and normalised.
fn blur(source: &Coverage, sigma: f32, area: PixelRect) -> Coverage {
    if sigma < 0.25 {
        return source.clone();
    }
    let reach = (4.0 * sigma).ceil() as i32;
    let raw: Vec<f32> = (-reach..=reach)
        .map(|k| (-(k * k) as f32 / (2.0 * sigma * sigma)).exp())
        .collect();
    let sum: f32 = raw.iter().sum();
    let weights: Vec<f32> = raw.iter().map(|w| w / sum).collect();
    let pass = |from: &Coverage, step: [i32; 2]| {
        let mut out = Coverage::zeroed(area);
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let value: f32 = (-reach..=reach)
                    .zip(&weights)
                    .map(|(k, w)| from.at(x + k * step[0], y + k * step[1]) * w)
                    .sum();
                out.set(x, y, value);
            }
        }
        out
    };
    pass(&pass(source, [1, 0]), [0, 1])
}

/// A rounded rect centred on the origin, `half` its half size; each radius
/// clamped to half the shorter side, as the renderer clamps it.
pub(crate) fn rounded_rect(half: [f32; 2], radii: [f32; 4]) -> Option<Path> {
    let limit = half[0].min(half[1]).max(0.0);
    let [tl, tr, br, bl] = radii.map(|r| r.clamp(0.0, limit));
    let (left, top, right, bottom) = (-half[0], -half[1], half[0], half[1]);
    let short = |radius: f32| radius * (1.0 - KAPPA);
    let mut builder = PathBuilder::new();
    builder.move_to(left + tl, top);
    builder.line_to(right - tr, top);
    if tr > 0.0 {
        builder.cubic_to(
            right - short(tr),
            top,
            right,
            top + short(tr),
            right,
            top + tr,
        );
    }
    builder.line_to(right, bottom - br);
    if br > 0.0 {
        builder.cubic_to(
            right,
            bottom - short(br),
            right - short(br),
            bottom,
            right - br,
            bottom,
        );
    }
    builder.line_to(left + bl, bottom);
    if bl > 0.0 {
        builder.cubic_to(
            left + short(bl),
            bottom,
            left,
            bottom - short(bl),
            left,
            bottom - bl,
        );
    }
    builder.line_to(left, top + tl);
    if tl > 0.0 {
        builder.cubic_to(left, top + short(tl), left + short(tl), top, left + tl, top);
    }
    builder.close();
    builder.finish()
}

#[cfg(test)]
mod tests {
    use kui_records::{Paint, RowIndex, RowLocal};

    use super::*;

    fn row(scale: f32, dx: f32, dy: f32) -> RowResolved {
        RowResolved::new(
            [[scale, 0.0], [0.0, scale], [dx, dy]],
            1.0,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        )
    }

    #[test]
    fn a_snapped_quad_without_radii_is_hard_and_rounds_halves_up() {
        let quad = QuadRec::new([0.5, 1.25, 4.5, 3.0], Paint::slot(1), RowIndex::ZERO)
            .with_border(Paint::slot(2), 0.4)
            .with_common_flags(flags::SNAP);
        let snapped = shape(&quad, &row(1.0, 0.0, 0.0)).expect("drawn");
        assert_eq!(snapped.edge, Edge::Hard);
        // Edges 0.5 -> 1, 1.25 -> 1, 4.5 -> 5, 3 -> 3.
        assert_eq!((snapped.centre, snapped.half), ([3.0, 2.0], [2.0, 1.0]));
        assert_eq!(snapped.border, 1.0, "a thin snapped border is one pixel");
        let rounded = shape_of(quad.with_radii([1.0; 4]));
        assert_eq!(rounded.edge, Edge::Soft);
        let wide = quad.with_border(Paint::slot(2), 2.5);
        assert_eq!(
            shape(&wide, &row(1.0, 0.0, 0.0)).expect("drawn").border,
            3.0
        );
        // A quarter turn: the frame's x axis is the device's y. The device
        // box x 7..8.75, y 0.5..4.5 snaps to 7..9, 1..5.
        let turned = RowResolved::new(
            [[0.0, 1.0], [-1.0, 0.0], [10.0, 0.0]],
            1.0,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        );
        let turned = shape(&quad, &turned).expect("drawn");
        assert_eq!((turned.centre, turned.half), ([8.0, 3.0], [2.0, 1.0]));
        let empty = QuadRec::new([1.0, 1.0, 1.0, 4.0], Paint::slot(1), RowIndex::ZERO);
        assert!(shape(&empty, &row(1.0, 0.0, 0.0)).is_none(), "no area");
        let empty = empty.with_common_flags(flags::SNAP);
        assert!(
            shape(&empty, &row(1.0, 0.0, 0.0)).is_none(),
            "snapped, no area"
        );
    }

    #[test]
    fn a_snapped_hairline_keeps_the_pixel_its_centre_lies_in() {
        // x 2.6..2.9 and y 1.9..2.2 both snap to nothing; each keeps the
        // pixel of its centre, 2.75 and 2.05.
        let hairline = QuadRec::new([2.6, 1.9, 2.9, 2.2], Paint::slot(1), RowIndex::ZERO)
            .with_common_flags(flags::SNAP);
        let snapped = shape(&hairline, &row(1.0, 0.0, 0.0)).expect("drawn");
        assert_eq!((snapped.centre, snapped.half), ([2.5, 2.5], [0.5, 0.5]));
        // A span already a pixel or more keeps its snapped edges.
        let wide = QuadRec::new([2.6, 1.9, 4.0, 2.2], Paint::slot(1), RowIndex::ZERO)
            .with_common_flags(flags::SNAP);
        let snapped = shape(&wide, &row(1.0, 0.0, 0.0)).expect("drawn");
        assert_eq!((snapped.centre, snapped.half), ([3.5, 2.5], [0.5, 0.5]));
    }

    fn shape_of(quad: QuadRec) -> QuadShape {
        shape(&quad, &row(2.0, 1.0, 0.0)).expect("drawn")
    }

    #[test]
    fn scale_moves_the_centre_and_grows_everything_but_fixed_widths() {
        let quad = QuadRec::new([0.0, 0.0, 10.0, 4.0], Paint::slot(1), RowIndex::ZERO)
            .with_radii([1.0, 2.0, 3.0, 4.0])
            .with_border(Paint::slot(2), 1.5);
        let shape = shape_of(quad);
        assert_eq!((shape.centre, shape.half), ([11.0, 4.0], [10.0, 4.0]));
        assert_eq!(shape.radii, [2.0, 4.0, 6.0, 8.0]);
        assert_eq!(shape.border, 3.0);
        assert_eq!(
            shape_of(quad.with_common_flags(flags::PIXEL_FIXED)).border,
            1.5
        );
        let shadow = QuadRec::shadow(
            [0.0, 0.0, 10.0, 4.0],
            Paint::slot(1),
            2.0,
            1.0,
            RowIndex::ZERO,
        );
        let shadow = shape_of(shadow.with_radii([1.0, 0.0, 0.0, 0.0]));
        assert_eq!(shadow.edge, Edge::Shadow(4.0));
        assert_eq!(
            (shadow.half, shadow.radii),
            ([12.0, 6.0], [4.0, 0.0, 0.0, 0.0])
        );
    }

    /// Under a row that shears (x along the device's x, y at 45 degrees),
    /// the axes are the columns, the blur shrinks by the sine across the
    /// sides, and a snapped rect is not snapped: one of its axes is off
    /// the device's.
    #[test]
    fn a_row_that_shears_gives_a_parallelogram() {
        let sheared = RowResolved::new(
            [[1.0, 0.0], [1.0, 1.0], [5.0, 5.0]],
            1.0,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        );
        let sine = std::f32::consts::FRAC_1_SQRT_2;
        let quad = QuadRec::new([0.0, 0.0, 10.0, 4.0], Paint::slot(1), RowIndex::ZERO)
            .with_common_flags(flags::SNAP);
        let drawn = shape(&quad, &sheared).expect("drawn");
        assert_eq!(drawn.centre, [12.0, 7.0]);
        assert_eq!(drawn.axes[0], [1.0, 0.0]);
        assert!(
            (drawn.axes[1][0] - sine).abs() < 1.0e-6 && (drawn.axes[1][1] - sine).abs() < 1.0e-6
        );
        assert!((drawn.sine - sine).abs() < 1.0e-6, "{}", drawn.sine);
        assert_eq!(drawn.edge, Edge::Soft, "not snapped");
        let shadow = QuadRec::shadow(
            [0.0, 0.0, 10.0, 4.0],
            Paint::slot(1),
            4.0,
            0.0,
            RowIndex::ZERO,
        );
        let drawn = shape(&shadow, &sheared).expect("drawn");
        let Edge::Shadow(sigma) = drawn.edge else {
            panic!("a shadow");
        };
        assert!((sigma - 4.0 * sine).abs() < 1.0e-5, "{sigma}");
        // Its box: the footprint's local bounds, the rect grown by three
        // sigma ([-12, -12, 22, 16]), mapped: half sizes (17 + 14, 14)
        // about the centre.
        let box_ = drawn.cut.expect("cut under shear");
        let want = [-19.0, -7.0, 43.0, 21.0];
        assert!(
            box_.iter().zip(want).all(|(a, b)| (a - b).abs() < 1.0e-4),
            "{box_:?}"
        );
        let upright = RowResolved::new(
            [[1.0, 0.0], [0.0, 1.0], [5.0, 5.0]],
            1.0,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        );
        assert!(shape(&shadow, &upright).expect("drawn").cut.is_none());
        // Parallel columns collapse the quad.
        let flat = RowResolved::new(
            [[1.0, 1.0], [2.0, 2.0], [0.0, 0.0]],
            1.0,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        );
        assert!(shape(&quad, &flat).is_none());
    }

    #[test]
    fn a_ring_and_its_inside_split_the_outline() {
        let quad = QuadRec::new([0.0, 0.0, 10.0, 10.0], Paint::slot(1), RowIndex::ZERO)
            .with_border(Paint::slot(2), 2.0);
        let frame = PixelRect::frame(12, 12);
        let (outer, inner) = shape(&quad, &row(1.0, 0.0, 0.0))
            .expect("drawn")
            .coverages(frame);
        assert_eq!((outer.at(1, 5), inner.at(1, 5)), (1.0, 0.0));
        assert_eq!((outer.at(5, 5), inner.at(5, 5)), (1.0, 1.0));
        assert_eq!(outer.at(10, 5), 0.0);
    }

    #[test]
    fn a_shadow_spreads_past_its_rect_and_halves_at_its_edge() {
        let quad = QuadRec::shadow(
            [10.0, 10.0, 30.0, 30.0],
            Paint::slot(1),
            3.0,
            0.0,
            RowIndex::ZERO,
        );
        let shape = shape(&quad, &row(1.0, 0.0, 0.0)).expect("drawn");
        let coverage = shape.shadow(3.0, PixelRect::frame(40, 40));
        assert!(
            (coverage.at(20, 20) - 1.0).abs() < 0.01,
            "{}",
            coverage.at(20, 20)
        );
        // The pixel straddling the edge at x = 10 sits at about half.
        let edge = (coverage.at(9, 20) + coverage.at(10, 20)) * 0.5;
        assert!((edge - 0.5).abs() < 0.02, "{edge}");
        assert!(coverage.at(2, 20) > 0.0 && coverage.at(2, 20) < 0.05);
    }

    #[test]
    fn each_radius_rounds_its_own_corner() {
        let corners = [(0, 0), (9, 0), (9, 9), (0, 9)];
        for (rounded, corner) in corners.iter().enumerate() {
            let mut radii = [0.0; 4];
            radii[rounded] = 4.0;
            let path = rounded_rect([5.0, 5.0], radii).expect("a path");
            let coverage = fill(
                &path,
                Transform::from_translate(5.0, 5.0),
                PixelRect::frame(10, 10),
                PixelRect::frame(10, 10),
                true,
            );
            for pixel in &corners {
                let expected = if pixel == corner { 0.0 } else { 1.0 };
                assert_eq!(
                    coverage.at(pixel.0, pixel.1),
                    expected,
                    "{radii:?} {pixel:?}"
                );
            }
        }
    }

    #[test]
    fn gradient_t_follows_css_angle_conventions() {
        // 180deg points down: top is t=0, bottom is t=1.
        let down = QuadRec::new([0.0, 0.0, 40.0, 20.0], Paint::slot(1), RowIndex::ZERO)
            .with_gradient(Paint::slot(2), 180.0);
        let s = shape(&down, &row(1.0, 0.0, 0.0)).expect("drawn");
        let g = s.gradient.expect("gradient");
        assert!(s.gradient_t(20, 0, g) < 0.05);
        assert!((s.gradient_t(20, 10, g) - 0.525).abs() < 0.05);
        assert!(s.gradient_t(20, 19, g) > 0.95);

        // 0deg points up: bottom is t=0, top is t=1.
        let up = down.with_gradient(Paint::slot(2), 0.0);
        let s = shape(&up, &row(1.0, 0.0, 0.0)).expect("drawn");
        let g = s.gradient.expect("gradient");
        assert!(s.gradient_t(20, 0, g) > 0.95);
        assert!(s.gradient_t(20, 19, g) < 0.05);

        // 90deg points right: left is t=0, right is t=1.
        let right = down.with_gradient(Paint::slot(2), 90.0);
        let s = shape(&right, &row(1.0, 0.0, 0.0)).expect("drawn");
        let g = s.gradient.expect("gradient");
        assert!(s.gradient_t(0, 10, g) < 0.05);
        assert!(s.gradient_t(39, 10, g) > 0.95);
    }

    #[test]
    fn inset_shadow_clips_to_rect_and_sigma_zero_draws_bevel() {
        let bevel = QuadRec::inset_shadow(
            [10.0, 10.0, 30.0, 20.0],
            Paint::slot(1),
            [0.0, 1.0],
            0.0,
            0.0,
            RowIndex::ZERO,
        )
        .with_common_flags(flags::SNAP);
        let s = shape(&bevel, &row(1.0, 0.0, 0.0)).expect("drawn");
        let Edge::InsetShadow {
            sigma,
            offset,
            spread,
        } = s.edge
        else {
            panic!("inset shadow");
        };
        let cov = s.inset_shadow(sigma, offset, spread, PixelRect::frame(40, 30));
        // Outside rect: strictly 0.
        assert_eq!(cov.at(20, 9), 0.0);
        assert_eq!(cov.at(9, 10), 0.0);
        // Top 1 px strip: 1.0.
        assert_eq!(cov.at(20, 10), 1.0);
        // Below top strip: 0.0.
        assert_eq!(cov.at(20, 11), 0.0);
        assert_eq!(cov.at(20, 19), 0.0);
    }
}
