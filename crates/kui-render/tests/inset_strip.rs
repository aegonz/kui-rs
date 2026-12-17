//! The inset strip: a full quad draw that holds an inset shadow draws ten
//! vertices a record ([`WindowRenderer::set_quad_hollow`]). An inset on the
//! device's axes whose untouched interior holds whole pixels draws the ring
//! around them, and they run no fragment; any other record draws its
//! 4-vertex strip and six vertices of no area. Either way a record gives
//! the same pixels.
//!
//! The footprint: on a device whose full quad pipelines count fragments
//! ([`DeviceOptions::quad_cover`]), each case's ring covers no pixel twice
//! and leaves out of the 4-vertex strip's pixels exactly the hole box
//! worked out here on its own (in f64), each of whose pixels the
//! fragment's early-out skips. Then the pixels: insets of every form (off
//! the axes too, where no hole is made: a hole there would fold the ring
//! into the shaded band), a seeded fuzz and the overlay band, dimmed under
//! a modal or not, draw the same bytes with the inset strip, without it,
//! and with every full draw taking it; a merged draw takes it when any
//! item it joins holds an inset, and a scene with none never does. Needs
//! the Metal adapter; never skipped.

mod common;

use std::sync::{Arc, OnceLock};

use common::{
    OracleScene, Rng, differing, quarter_turn_row, read_composited, read_image, resolve_rows,
    root_row, turned_row,
};
use image::RgbaImage;
use kui_oracle::Item;
use kui_records::{
    LineRec, Paint, PaletteEntry, QuadRec, RowIndex, RowKind, RowLocal, SegmentId, flags,
};
use kui_render::{DeviceOptions, DeviceShared, SLIM_MIN};
use kui_types::Color;

const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(12, 14, 18),
        Color::rgb(30, 90, 200),
        Color::rgb(250, 200, 10),
        Color::rgba(200, 40, 160, 140),
        Color::rgb(240, 240, 240),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

fn row(index: u32) -> RowIndex {
    RowIndex::new(index).expect("a small index")
}

/// An inset shadow's parameters, in its row's units.
#[derive(Clone, Copy, Debug)]
struct Inset {
    rect: [f32; 4],
    radii: [f32; 4],
    offset: [f32; 2],
    sigma: f32,
    spread: f32,
    mirror: bool,
}

impl Inset {
    /// A Rubber card's catch line: 59 x 61, radius 9, a crisp line a
    /// point down.
    const CATCH: Self = Self {
        rect: [20.3, 15.4, 79.3, 76.4],
        radii: [9.0; 4],
        offset: [0.0, 1.0],
        sigma: 0.0,
        spread: 0.0,
        mirror: false,
    };

    fn record(&self, on: RowIndex) -> QuadRec {
        self.painted(Paint::Literal(Color::rgba(0, 0, 0, 170)), on)
    }

    /// [`Self::record`] in `shade`.
    fn painted(&self, shade: Paint, on: RowIndex) -> QuadRec {
        let quad = if self.mirror {
            QuadRec::inset_shadow_pair(
                self.rect,
                shade,
                Paint::Literal(Color::rgba(255, 255, 255, 90)),
                self.offset,
                self.sigma,
                self.spread,
                on,
            )
        } else {
            QuadRec::inset_shadow(self.rect, shade, self.offset, self.sigma, self.spread, on)
        };
        quad.with_radii(self.radii)
    }

    /// The record on the device as the vertex shader takes it (not
    /// pixel-fixed) under the world affine `affine`, in f64. `snap`: the
    /// record is flagged to snap ([`flags::SNAP`]); on the device's axes
    /// each corner snaps to the nearest pixel edge, and an axis the quad
    /// spans thinner than a pixel keeps the pixel its centre lies in (the
    /// hairline rule).
    fn frame(&self, affine: [[f32; 2]; 3], snap: bool) -> Frame {
        let f = f64::from;
        let (ex, ey, t) = (affine[0].map(f), affine[1].map(f), affine[2].map(f));
        let scale = [ex[0].hypot(ex[1]), ey[0].hypot(ey[1])];
        let ux = [ex[0] / scale[0], ex[1] / scale[0]];
        let uy = [ey[0] / scale[1], ey[1] / scale[1]];
        let flip = if ux[0] * uy[1] - ux[1] * uy[0] < 0.0 {
            -1.0
        } else {
            1.0
        };
        let s = scale[0].min(scale[1]);
        let [x0, y0, x1, y1] = self.rect.map(f);
        let (lo, hi) = ([x0.min(x1), y0.min(y1)], [x0.max(x1), y0.max(y1)]);
        let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
        let device = |p: [f64; 2]| {
            [
                ex[0] * p[0] + ey[0] * p[1] + t[0],
                ex[1] * p[0] + ey[1] * p[1] + t[1],
            ]
        };
        let mut centre = device(c);
        let mut half = [
            (hi[0] - lo[0]) * 0.5 * scale[0],
            (hi[1] - lo[1]) * 0.5 * scale[1],
        ];
        // `quad.wgsl`'s QUAD_AXIS_EPSILON.
        let on_axes = |u: [f64; 2]| u[0].abs().min(u[1].abs()) <= 1.0e-4;
        if snap && on_axes(ux) && on_axes(uy) {
            let ext = [
                half[0] * ux[0].abs() + half[1] * uy[0].abs(),
                half[0] * ux[1].abs() + half[1] * uy[1].abs(),
            ];
            let (from, to) = (device(lo), device(hi));
            let mut box_lo = [0.0; 2];
            let mut box_hi = [0.0; 2];
            for axis in 0..2 {
                box_lo[axis] = (from[axis].min(to[axis]) + 0.5).floor();
                box_hi[axis] = (from[axis].max(to[axis]) + 0.5).floor();
                if ext[axis] > 0.0 && box_hi[axis] <= box_lo[axis] {
                    box_lo[axis] = centre[axis].floor();
                    box_hi[axis] = box_lo[axis] + 1.0;
                }
            }
            centre = [0, 1].map(|axis| (box_lo[axis] + box_hi[axis]) * 0.5);
            let snapped = [0, 1].map(|axis| (box_hi[axis] - box_lo[axis]) * 0.5);
            half = [
                snapped[0] * ux[0].abs() + snapped[1] * ux[1].abs(),
                snapped[0] * uy[0].abs() + snapped[1] * uy[1].abs(),
            ];
        }
        // The strip reaches a pixel past the quad.
        let strip = [half[0] + 1.0, half[1] + 1.0];
        let reach = [
            ux[0].abs() * strip[0] + uy[0].abs() * strip[1],
            ux[1].abs() * strip[0] + uy[1].abs() * strip[1],
        ];
        Frame {
            centre,
            half,
            radii: self.radii.map(|r| f(r).max(0.0) * s),
            sigma: f(self.sigma).abs() * s,
            offset: [f(self.offset[0]) * scale[0], f(self.offset[1]) * scale[1]],
            spread: f(self.spread) * s,
            mirror: self.mirror,
            nx: [uy[1] * flip, -uy[0] * flip],
            ny: [-ux[1] * flip, ux[0] * flip],
            outer: [
                centre[0] - reach[0],
                centre[1] - reach[1],
                centre[0] + reach[0],
                centre[1] + reach[1],
            ],
        }
    }
}

/// An inset record on the device, in the frame the fragment shader works
/// in: lengths across the sides, the sides' unit normals.
#[derive(Clone, Copy, Debug)]
struct Frame {
    centre: [f64; 2],
    half: [f64; 2],
    radii: [f64; 4],
    sigma: f64,
    offset: [f64; 2],
    spread: f64,
    mirror: bool,
    nx: [f64; 2],
    ny: [f64; 2],
    /// The 4-vertex strip's device box.
    outer: [f64; 4],
}

impl Frame {
    /// The early-out's margin.
    fn margin(&self) -> f64 {
        if self.sigma >= 0.25 {
            4.0 * (self.sigma * self.sigma + 1.0 / 12.0).sqrt() + 1.0
        } else {
            1.0
        }
    }

    fn hole_half(&self) -> [f64; 2] {
        self.half.map(|h| (h - self.spread).max(0.0))
    }

    fn hole_radii(&self) -> [f64; 4] {
        self.radii.map(|r| {
            if r > 0.0 {
                (r - self.spread).max(0.0)
            } else {
                0.0
            }
        })
    }

    /// The hole box's pixels (x0, y0, x1, y1, half-open), and the four
    /// values its edges were rounded from: none when it holds no pixel.
    fn hole(&self) -> Option<([i64; 4], [f64; 4])> {
        let margin = self.margin();
        let hh = self.hole_half();
        let largest = self.hole_radii().into_iter().fold(0.0, f64::max);
        let keep = margin.max(largest.clamp(0.0, hh[0].min(hh[1])));
        let tall = [(hh[0] - margin).max(0.0), (hh[1] - keep).max(0.0)];
        let wide = [(hh[0] - keep).max(0.0), (hh[1] - margin).max(0.0)];
        let mut b = if tall[0] * tall[1] >= wide[0] * wide[1] {
            tall
        } else {
            wide
        };
        let mut at = self.offset;
        if self.mirror {
            b = [b[0] - self.offset[0].abs(), b[1] - self.offset[1].abs()];
            at = [0.0; 2];
        }
        if !(b[0] > 0.0 && b[1] > 0.0) {
            return None;
        }
        let dh = if self.nx[0].abs() < self.nx[1].abs() {
            [b[1], b[0]]
        } else {
            b
        };
        let dc = [
            self.centre[0] + self.nx[0] * at[0] + self.ny[0] * at[1],
            self.centre[1] + self.nx[1] * at[0] + self.ny[1] * at[1],
        ];
        let off_axes =
            self.nx[0].abs().min(self.nx[1].abs()) + self.ny[0].abs().min(self.ny[1].abs());
        let slack = [
            1.0 / 16.0 + off_axes * ((dc[1] - self.centre[1]).abs() + dh[1]),
            1.0 / 16.0 + off_axes * ((dc[0] - self.centre[0]).abs() + dh[0]),
        ];
        let edges = [
            dc[0] - dh[0] + slack[0] - 0.5,
            dc[1] - dh[1] + slack[1] - 0.5,
            dc[0] + dh[0] - slack[0] + 0.5,
            dc[1] + dh[1] - slack[1] + 0.5,
        ];
        let px = [
            edges[0].ceil() as i64,
            edges[1].ceil() as i64,
            edges[2].floor() as i64,
            edges[3].floor() as i64,
        ];
        (px[0] < px[2] && px[1] < px[3]).then_some((px, edges))
    }

    /// Whether the fragment's early-out skips the pixel centred at `p`:
    /// deeper than the margin inside its cutout (both cutouts, for a
    /// mirrored pair).
    fn skips(&self, p: [f64; 2]) -> bool {
        let d = [p[0] - self.centre[0], p[1] - self.centre[1]];
        let q = [
            d[0] * self.nx[0] + d[1] * self.nx[1],
            d[0] * self.ny[0] + d[1] * self.ny[1],
        ];
        let (hh, hr, margin) = (self.hole_half(), self.hole_radii(), self.margin());
        if !(hh[0] > 0.0 && hh[1] > 0.0) {
            return false;
        }
        let first = hole_sdf([q[0] - self.offset[0], q[1] - self.offset[1]], hh, hr) < -margin;
        let second = !self.mirror
            || hole_sdf([q[0] + self.offset[0], q[1] + self.offset[1]], hh, hr) < -margin;
        first && second
    }
}

/// The signed distance from `q` to a cutout's rounded edge, as the shader
/// takes it: negative inside.
fn hole_sdf(q: [f64; 2], half: [f64; 2], radii: [f64; 4]) -> f64 {
    let top = if q[0] < 0.0 { radii[0] } else { radii[1] };
    let bottom = if q[0] < 0.0 { radii[3] } else { radii[2] };
    let r = (if q[1] < 0.0 { top } else { bottom }).clamp(0.0, half[0].min(half[1]));
    let d = [q[0].abs() - (half[0] - r), q[1].abs() - (half[1] - r)];
    if d[0] > 0.0 && d[1] > 0.0 {
        d[0].hypot(d[1]) - r
    } else {
        d[0].max(d[1]) - r
    }
}

/// A footprint case: its rows (row 0 the root), the inset on row `on`,
/// records drawn in its run beside it, the window's size in points, and
/// whether its inset is on the device's axes with a hole box (else the
/// strip leaves no pixel out). `modelled`: the f64 frame is the shader's
/// (not pixel-fixed; a snapped record's snap is modelled).
struct Case {
    name: &'static str,
    rows: Vec<RowLocal>,
    on: u32,
    inset: Inset,
    beside: Vec<QuadRec>,
    size: [f32; 2],
    holed: bool,
    modelled: bool,
    flags: u32,
}

impl Case {
    fn new(name: &'static str, inset: Inset, holed: bool) -> Self {
        Self {
            name,
            rows: Vec::new(),
            on: 0,
            inset,
            beside: Vec::new(),
            size: [200.0, 140.0],
            holed,
            modelled: true,
            flags: 0,
        }
    }

    /// The case's scene at `scale`: its rows (root at `scale`, moved by a
    /// fraction of a pixel unless given), the inset then the records
    /// beside it, one run.
    fn scene(&self, scale: f32) -> OracleScene {
        let size = self.size.map(|v| (v * scale).ceil() as u32);
        let mut scene = OracleScene::new(size[0], size[1], root_row(scale, 0.3, 0.6), palette());
        if !self.rows.is_empty() {
            scene.rows.clone_from(&self.rows);
        }
        scene.scale = scale;
        let mut items = vec![Item::Quad(
            self.inset
                .record(row(self.on))
                .with_common_flags(self.flags),
        )];
        items.extend(self.beside.iter().copied().map(Item::Quad));
        scene.push(items);
        scene
    }
}

/// The footprint cases at `scale`.
#[allow(
    clippy::too_many_lines,
    reason = "one table of footprint cases, one entry per shape"
)]
fn cases(scale: f32) -> Vec<Case> {
    let catch = Inset::CATCH;
    let wide = Inset {
        rect: [20.3, 15.4, 130.3, 96.4],
        radii: [3.0, 14.0, 0.0, 7.5],
        offset: [1.0, 0.5],
        sigma: 1.0,
        ..catch
    };
    let mut out = vec![
        Case::new("catch line", catch, true),
        Case::new(
            "lifted",
            Inset {
                offset: [0.0, -1.5],
                sigma: 2.5,
                ..catch
            },
            true,
        ),
        Case::new(
            "pressed",
            Inset {
                offset: [3.5, 4.5],
                sigma: 5.0,
                ..catch
            },
            true,
        ),
        Case::new(
            "pressed pair",
            Inset {
                radii: [8.0; 4],
                offset: [1.5, 1.5],
                sigma: 1.5,
                mirror: true,
                ..catch
            },
            true,
        ),
        Case::new("uneven radii", wide, true),
        Case::new(
            "uneven radii, turned",
            Inset {
                radii: [0.0, 3.0, 14.0, 7.5],
                ..wide
            },
            true,
        ),
        Case::new(
            "spread in",
            Inset {
                radii: [6.0; 4],
                offset: [0.5, 0.5],
                sigma: 2.0,
                spread: 3.0,
                ..catch
            },
            true,
        ),
        Case::new(
            "spread out",
            Inset {
                radii: [6.0; 4],
                offset: [0.5, 0.5],
                sigma: 2.0,
                spread: -2.0,
                ..catch
            },
            true,
        ),
        Case::new(
            "far offset",
            Inset {
                radii: [4.0; 4],
                offset: [40.0, -8.0],
                ..catch
            },
            true,
        ),
        Case::new(
            "no room",
            Inset {
                rect: [20.3, 15.4, 28.3, 23.4],
                radii: [0.0; 4],
                sigma: 2.0,
                ..catch
            },
            false,
        ),
        Case::new(
            "spread past half",
            Inset {
                spread: 40.0,
                ..catch
            },
            false,
        ),
        // Either side of the blur the margin starts at.
        Case::new(
            "sigma 0.2",
            Inset {
                sigma: 0.2,
                ..catch
            },
            true,
        ),
        Case::new(
            "sigma 0.25",
            Inset {
                sigma: 0.25,
                ..catch
            },
            true,
        ),
        Case::new(
            "a pill",
            Inset {
                rect: [20.3, 15.4, 150.3, 55.4],
                radii: [20.0; 4],
                offset: [0.0, 1.5],
                sigma: 1.5,
                ..catch
            },
            true,
        ),
        Case::new(
            "a hairline",
            Inset {
                rect: [20.3, 15.4, 150.3, 15.9],
                radii: [0.0; 4],
                ..catch
            },
            false,
        ),
    ];
    // Its edge on a pixel centre at 1x: the pixel there is not skipped.
    let mut edge = Case::new(
        "edge on a pixel centre",
        Inset {
            rect: [10.5, 10.0, 70.5, 70.0],
            radii: [0.0; 4],
            offset: [0.0; 2],
            ..catch
        },
        true,
    );
    edge.rows = vec![root_row(scale, 0.0, 0.0)];
    out.push(edge);
    for (name, turns) in [("quarter turn", 1), ("three quarters, a pair", 3)] {
        let mut case = Case::new(
            name,
            Inset {
                mirror: turns == 3,
                offset: if turns == 3 { [1.5, 1.5] } else { [3.5, 4.5] },
                sigma: if turns == 3 { 1.5 } else { 5.0 },
                ..catch
            },
            true,
        );
        // Points (20, 15)..(80, 77) land on the device's first 140 x 100.
        let (dx, dy) = match turns {
            1 => (100.3 * scale, 0.6),
            _ => (0.3, 100.6 * scale),
        };
        case.rows = vec![quarter_turn_row(turns, scale, dx, dy)];
        out.push(case);
    }
    // A viewport that cuts through the hole box on three sides.
    let mut clipped = Case::new("clipped", catch, true);
    let mut view = RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll);
    view.params = [30.2, 20.7, 70.4, 50.3];
    clipped.rows = vec![root_row(scale, 0.3, 0.6), view];
    clipped.on = 1;
    out.push(clipped);
    // Off the axes no hole is made, either way: turned 30 degrees, the
    // off-axis term alone grows the slack past the box; turned 1 degree it
    // would leave a box (55 x 41 pixels at 1x) were the hole made off the
    // axes, and the ring would fold into the band (Test 1's 1-degree rows).
    let mut turned = Case::new("turned 30 degrees", catch, false);
    turned.rows = vec![turned_row(scale, scale, 30.0, 60.0 * scale, -10.0 * scale)];
    out.push(turned);
    let mut slight = Case::new("turned 1 degree", catch, false);
    slight.rows = vec![turned_row(scale, scale, 1.0, 10.3 * scale, 5.6 * scale)];
    out.push(slight);
    // Reflected across the y axis, the offset not symmetric: the hole box
    // moves along the frame's flipped x normal.
    let mut reflected = Case::new(
        "reflected",
        Inset {
            offset: [3.5, 1.0],
            sigma: 2.0,
            ..catch
        },
        true,
    );
    reflected.rows = vec![RowLocal::new(None, RowKind::Affine).with_affine([
        [-scale, 0.0],
        [0.0, scale],
        [100.3 * scale, 0.6],
    ])];
    out.push(reflected);
    // Viewports: one wholly inside the hole box, one that cuts the band
    // above and below it alone (the hole box whole inside it).
    for (name, params) in [
        ("a clip inside the hole box", [40.2, 35.7, 60.4, 55.3]),
        ("a clip cutting the band", [0.0, 20.7, 200.0, 74.3]),
    ] {
        let mut case = Case::new(name, catch, true);
        let mut view = RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll);
        view.params = params;
        case.rows = vec![root_row(scale, 0.3, 0.6), view];
        case.on = 1;
        out.push(case);
    }
    // A box a point thick, and one under a pixel: no hole.
    for (name, rect) in [
        ("a point thick", [20.3, 15.4, 150.3, 16.4]),
        ("under a pixel", [20.3, 15.4, 20.8, 15.9]),
    ] {
        out.push(Case::new(
            name,
            Inset {
                rect,
                radii: [0.0; 4],
                ..catch
            },
            false,
        ));
    }
    // In one run: a gradient and a bordered rect draw their 4-vertex strip
    // in the inset strip's draw.
    let mut mixed = Case::new("mixed run", catch, true);
    mixed.beside = vec![
        QuadRec::new([110.2, 10.3, 150.6, 60.1], Paint::slot(1), RowIndex::ZERO)
            .with_radii([6.0; 4])
            .with_gradient(Paint::slot(2), 45.0),
        QuadRec::new([110.2, 70.3, 180.6, 120.1], Paint::slot(3), RowIndex::ZERO)
            .with_border(Paint::slot(4), 2.0),
    ];
    out.push(mixed);
    // Snapped (modelled, as every product inset is) and pixel-fixed (not
    // modelled: the strip is only checked to leave out pixels the 4-vertex
    // strip covers, none twice).
    for (name, bits) in [
        ("snapped", flags::SNAP),
        ("pixel-fixed", flags::PIXEL_FIXED),
    ] {
        let mut case = Case::new(
            name,
            Inset {
                sigma: 2.5,
                offset: [1.0, 2.0],
                ..catch
            },
            true,
        );
        case.flags = bits;
        case.modelled = bits != flags::PIXEL_FIXED;
        out.push(case);
    }
    if scale == 2.0 {
        // The Rubber float at 2x: 231 x 1928 px, radius 26 px, the line 2 px
        // down. Its hole is 229 x 1876 px.
        let mut float = Case::new(
            "the float",
            Inset {
                rect: [81.0, 9.0, 196.5, 973.0],
                radii: [13.0; 4],
                ..catch
            },
            true,
        );
        float.rows = vec![root_row(scale, 0.0, 0.0)];
        float.size = [220.0, 990.0];
        out.push(float);
    }
    if scale == 1.0 {
        // Sheared 2e-4 (a sine of 1, but off the axes): no hole.
        let mut sheared = Case::new("sheared 2e-4", catch, false);
        sheared.rows = vec![RowLocal::new(None, RowKind::Affine).with_affine([
            [1.0, 0.0],
            [2.0e-4, 1.0],
            [0.3, 0.6],
        ])];
        out.push(sheared);
        // Near 7,900 px.
        let mut far = Case::new(
            "near 7,900 px",
            Inset {
                rect: [7850.3, 10.4, 7930.3, 50.4],
                ..catch
            },
            true,
        );
        far.size = [7960.0, 64.0];
        out.push(far);
        // Turned by 3e-5 of a radian, 2,000 pixels wide.
        let mut turned = Case::new(
            "turned 3e-5, 2,000 px",
            Inset {
                rect: [-1000.0, -20.0, 1000.0, 20.0],
                radii: [0.0; 4],
                offset: [0.0; 2],
                sigma: 1.5,
                ..catch
            },
            true,
        );
        turned.rows = vec![turned_row(1.0, 1.0, 3.0e-5f32.to_degrees(), 1010.0, 32.3)];
        turned.size = [2020.0, 64.0];
        out.push(turned);
        // Turned by 9e-5 of a radian (on the axes within their epsilon),
        // 2,000 pixels wide: at its ends the hole box's top edge moves by
        // 0.09 of a pixel, past the 1/16 of slack, so the slack takes the
        // turn. Its first row's centre sits 0.07 inside the unturned edge.
        let mut tilted = Case::new(
            "tilted, 2,000 px",
            Inset {
                rect: [-1000.0, -20.0, 1000.0, 20.0],
                radii: [0.0; 4],
                offset: [0.0; 2],
                ..catch
            },
            true,
        );
        tilted.rows = vec![turned_row(1.0, 1.0, 9.0e-5f32.to_degrees(), 1010.0, 30.43)];
        tilted.size = [2020.0, 64.0];
        out.push(tilted);
    }
    out
}

/// The device whose full quad pipelines count fragments.
fn cover_device() -> Arc<DeviceShared> {
    static DEVICE: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(DEVICE.get_or_init(|| {
        common::device(&DeviceOptions {
            quad_cover: true,
            ..DeviceOptions::default()
        })
    }))
}

/// Each pixel's fragments in a counting frame: a quarter of red each,
/// read back sRGB-encoded.
fn counts(image: &RgbaImage) -> Vec<u8> {
    // The sRGB codes of 0, 0.25, 0.5, 0.75 and 1.
    const CODES: [i32; 5] = [0, 137, 188, 225, 255];
    image
        .pixels()
        .map(|pixel| {
            let red = i32::from(pixel.0[0]);
            let count = (0..CODES.len())
                .min_by_key(|&n| (CODES[n] - red).abs())
                .expect("codes");
            assert!((CODES[count] - red).abs() <= 2, "red {red} is no count");
            count as u8
        })
        .collect()
}

/// `scene` drawn on the counting device, its full draws with the inset
/// strip or not: each pixel's fragments, and the draws that took it.
fn counted(device: &Arc<DeviceShared>, scene: &OracleScene, hollow: bool) -> (Vec<u8>, u64) {
    let (mut window, target) = common::window(device, scene.width, scene.height);
    window.set_scale(scene.scale);
    window.set_quad_hollow(hollow);
    window.apply(&scene.full());
    window.render_full(&target);
    let hollow_draws = window.counters().encode.hollow_draws;
    (counts(&read_image(device, &target)), hollow_draws)
}

/// Each case's inset strip covers no pixel twice and leaves out of the
/// 4-vertex strip's pixels exactly its hole box: the box worked out here
/// (each edge's value 0.001 or more from a whole number, so f32 and f64
/// round it alike), cut to the strip's box and the row's clip grown by a
/// pixel. Every pixel it leaves out is one the early-out skips (in f64,
/// strictly past the margin), and a case with a hole leaves some out. A
/// record beside the inset in its draw draws its whole strip.
#[test]
fn the_inset_strip_leaves_out_exactly_the_hole_box() {
    let device = cover_device();
    for scale in SCALES {
        for case in cases(scale) {
            let name = format!("{} at {scale}x", case.name);
            let scene = case.scene(scale);
            let (whole, none) = counted(&device, &scene, false);
            let (hollow, draws) = counted(&device, &scene, true);
            assert_eq!(none, 0, "{name}: the strip off takes it in no draw");
            assert!(draws > 0, "{name}: the inset's draw takes the strip");
            assert!(whole.iter().any(|&n| n > 0), "{name}: the strip draws");
            assert!(
                whole.iter().chain(&hollow).all(|&n| n <= 1),
                "{name}: a pixel run twice"
            );
            let width = scene.width as usize;
            let mut left = Vec::new();
            for (at, (&w, &h)) in whole.iter().zip(&hollow).enumerate() {
                assert!(h <= w, "{name}: the ring covers pixel {at} past the strip");
                if w > h {
                    left.push(((at % width) as i64, (at / width) as i64));
                }
            }
            println!("{name}: {} pixels left out", left.len());
            if !case.holed {
                assert!(
                    left.is_empty(),
                    "{name}: a strip with no hole left {left:?}"
                );
                continue;
            }
            assert!(!left.is_empty(), "{name}: the hole holds no pixel");
            if !case.modelled {
                continue;
            }
            let rows = resolve_rows(&scene.rows);
            let resolved = rows[case.on as usize];
            let frame = case
                .inset
                .frame(resolved.affine, case.flags & flags::SNAP != 0);
            let (pixels, edges) = frame.hole().expect("a hole box");
            for edge in edges {
                let off = (edge - edge.round()).abs();
                assert!(off >= 1.0e-3, "{name}: an edge's value {edge} is ill-posed");
            }
            let clip = resolved.clip_box.map(f64::from);
            let lo = [
                frame.outer[0].max(clip[0] - 1.0),
                frame.outer[1].max(clip[1] - 1.0),
            ];
            let hi = [
                frame.outer[2].min(clip[2] + 1.0),
                frame.outer[3].min(clip[3] + 1.0),
            ];
            // A pixel centre on the box's left or top edge is the strip's
            // (the rasterizer's top-left rule), on its right or bottom edge
            // not; a centre within 0.001 of an edge may go either way (the
            // renderer resolves the clip box in its own order).
            let (mut surely, mut maybe) = (Vec::new(), Vec::new());
            for y in pixels[1]..pixels[3] {
                for x in pixels[0]..pixels[2] {
                    let c = [x as f64 + 0.5, y as f64 + 0.5];
                    let inside = |slack: f64| {
                        (0..2).all(|axis| lo[axis] + slack <= c[axis] && c[axis] < hi[axis] - slack)
                    };
                    if inside(1.0e-3) {
                        surely.push((x, y));
                    }
                    if inside(-1.0e-3) {
                        maybe.push((x, y));
                    }
                }
            }
            let held = |set: &[(i64, i64)], pixel: &(i64, i64)| {
                set.binary_search_by_key(&(pixel.1, pixel.0), |&(x, y)| (y, x))
                    .is_ok()
            };
            assert!(
                surely.iter().all(|p| held(&left, p)) && left.iter().all(|p| held(&maybe, p)),
                "{name}: the hole's pixels: {} left out, {} to {} wanted",
                left.len(),
                surely.len(),
                maybe.len()
            );
            if case.name == "the float" {
                assert_eq!(left.len(), 229 * 1876, "{name}: the float's hole");
            }
            for &(x, y) in &left {
                assert!(
                    frame.skips([x as f64 + 0.5, y as f64 + 0.5]),
                    "{name}: pixel ({x}, {y}) left out is not skipped"
                );
            }
        }
    }
}

/// A scene drawn four ways gives the same bytes: the default (slim on,
/// full draws holding an inset take the strip), the strip off, the slim
/// split off (every full quad draw takes it), and every slim block cut
/// out. The draws that take it are counted: some unless the strip is off
/// or the scene holds no inset. Returns the default frame.
fn same_four_ways(name: &str, scene: &OracleScene, insets: bool) -> RgbaImage {
    let (drawn, report, taken) = scene.render_with(SLIM_MIN, true, true);
    assert!(
        drawn.pixels().any(|p| p.0[3] > 0),
        "{name}: the scene draws"
    );
    assert_eq!(
        taken > 0,
        insets,
        "{name}: draws with the strip, {report:?}"
    );
    for (what, slim_min, slim, hollow) in [
        ("the strip off", SLIM_MIN, true, false),
        ("the slim split off", SLIM_MIN, false, true),
        ("every slim block cut out", 0, true, true),
    ] {
        let (other, _, taken) = scene.render_with(slim_min, slim, hollow);
        let differ = differing(drawn.as_raw(), other.as_raw());
        assert_eq!(differ, 0, "{name}: {differ} pixels differ with {what}");
        assert_eq!(
            taken > 0,
            insets && hollow,
            "{name}: draws with the strip, {what}"
        );
    }
    drawn
}

/// Insets of every form draw the same bytes with the inset strip or
/// without: each footprint case (in the colours, over a card), with
/// translucent and opaque fills, under a row of 0.6 opacity and a heavy
/// shear. A half-point move of the catch line changes the frame, so the
/// comparison sees one.
#[test]
fn an_inset_draws_the_same_hollow_or_whole() {
    for scale in SCALES {
        for case in cases(scale) {
            let name = format!("{} at {scale}x", case.name);
            let mut scene = case.scene(scale);
            // In its run, a translucent gradient face under the inset and a
            // translucent highlight over it; a card under all, its own
            // segment.
            let inset = case.inset;
            let on = row(case.on);
            let face = QuadRec::new(
                inset.rect,
                Paint::Literal(Color::rgba(90, 120, 200, 200)),
                on,
            )
            .with_radii(inset.radii)
            .with_gradient(Paint::Literal(Color::rgba(200, 90, 60, 160)), 60.0);
            let [x0, y0, x1, _] = inset.rect;
            let highlight = QuadRec::new(
                [x0 + 4.0, y0 + 2.0, x1 - 4.0, y0 + 12.0],
                Paint::Literal(Color::rgba(255, 255, 255, 60)),
                on,
            )
            .with_radii([4.0; 4]);
            scene.segments[0].insert(0, Item::Quad(face));
            scene.segments[0].push(Item::Quad(highlight));
            let size = case.size;
            let card = QuadRec::new(
                [2.0, 2.0, size[0] - 2.0, size[1] - 2.0],
                Paint::slot(0),
                RowIndex::ZERO,
            )
            .with_radii([12.0; 4]);
            scene.segments.insert(0, vec![Item::Quad(card)]);
            same_four_ways(&name, &scene, true);
        }
        // An opacity row and a heavy shear (no hole), beside a catch line.
        let mut scene = OracleScene::new(
            (260.0 * scale) as u32,
            (160.0 * scale) as u32,
            root_row(scale, 0.3, 0.6),
            palette(),
        );
        scene.scale = scale;
        let mut faded = RowLocal::new(Some(RowIndex::ZERO), RowKind::Opacity);
        faded.opacity = 0.6;
        scene.rows.push(faded);
        scene
            .rows
            .push(RowLocal::new(None, RowKind::Affine).with_affine([
                [scale, 0.0],
                [0.5 * scale, scale],
                [130.0 * scale, 20.0 * scale],
            ]));
        let lit = Inset {
            offset: [-1.0, -1.0],
            sigma: 1.5,
            ..Inset::CATCH
        };
        scene.push([
            Item::Quad(Inset::CATCH.record(row(1))),
            Item::Quad(lit.record(row(1))),
            Item::Quad(Inset::CATCH.record(row(2))),
            Item::Quad(
                QuadRec::new([90.0, 90.0, 120.0, 150.0], Paint::slot(2), RowIndex::ZERO)
                    .with_gradient(Paint::slot(4), 90.0),
            ),
        ]);
        same_four_ways(&format!("opacity and shear at {scale}x"), &scene, true);
    }
    let catch = |offset: [f32; 2]| {
        let mut scene = OracleScene::new(100, 90, root_row(1.0, 0.3, 0.6), palette());
        scene.push([Item::Quad(
            Inset {
                offset,
                ..Inset::CATCH
            }
            .record(RowIndex::ZERO),
        )]);
        scene
    };
    let at = same_four_ways("the catch line", &catch([0.0, 1.0]), true);
    let moved = same_four_ways("the catch line moved", &catch([0.0, 1.5]), true);
    assert!(
        differing(at.as_raw(), moved.as_raw()) > 0,
        "a half-point move changes the frame"
    );
    // Turned 1 degree, a wide crisp inset whose cutout sits up and left, in
    // a translucent shade over a card: no hole off the axes, so the same
    // bytes. Were the hole made, its top edge would lie between the heights
    // of the strip's top corners, the ring's triangles would fold over each
    // other, and band pixels beside the hole box would blend three times
    // (modelled: 6 or more pixels at every sub-pixel position).
    for (scale, rect, offset) in [
        (1.0, [-250.0, -30.0, 250.0, 30.0], [-100.0, -10.0]),
        (2.0, [-125.0, -20.0, 125.0, 20.0], [-50.0, -5.0]),
    ] {
        let mut scene = OracleScene::new(
            800,
            400,
            turned_row(scale, scale, 1.0, 400.3, 200.6),
            palette(),
        );
        scene.scale = scale;
        scene.rows.push(root_row(1.0, 0.0, 0.0));
        scene.push([Item::Quad(QuadRec::new(
            [0.0, 0.0, 800.0, 400.0],
            Paint::slot(4),
            row(1),
        ))]);
        let wide = Inset {
            rect,
            radii: [0.0; 4],
            offset,
            sigma: 0.0,
            spread: 0.0,
            mirror: false,
        };
        scene.push([Item::Quad(wide.painted(
            Paint::Literal(Color::rgba(20, 30, 120, 128)),
            RowIndex::ZERO,
        ))]);
        same_four_ways(&format!("turned 1 degree at {scale}x"), &scene, true);
    }
}

/// A scene with no inset takes the inset strip in no draw, though it draws
/// full; two segments of full quads, an inset in the second, share a layer
/// and join in one sub-list, whose draw takes it (the build counts the
/// inset; draws joined as they are recorded are `patch.rs`'s case). With
/// the slim split off every full quad draw takes it, and a line's draw
/// over an inset never does.
#[test]
fn only_a_draw_holding_an_inset_takes_the_inset_strip() {
    let mut plain = OracleScene::new(160, 120, root_row(1.0, 0.0, 0.0), palette());
    plain.push([
        Item::Quad(
            QuadRec::new([10.0, 10.0, 90.0, 70.0], Paint::slot(1), RowIndex::ZERO)
                .with_gradient(Paint::slot(2), 30.0),
        ),
        Item::Quad(
            QuadRec::new([20.0, 60.0, 150.0, 110.0], Paint::slot(3), RowIndex::ZERO)
                .with_border(Paint::slot(4), 2.0)
                .with_radii([5.0; 4]),
        ),
    ]);
    let (_, report, taken) = plain.render_with(SLIM_MIN, true, true);
    assert!(report.full_draws > 0, "full draws: {report:?}");
    assert_eq!(taken, 0, "no inset, no strip: {report:?}");

    let mut merged = OracleScene::new(160, 120, root_row(1.0, 0.0, 0.0), palette());
    merged.push([Item::Quad(
        QuadRec::new([10.0, 10.0, 110.0, 100.0], Paint::slot(1), RowIndex::ZERO)
            .with_gradient(Paint::slot(2), 30.0),
    )]);
    merged.push([Item::Quad(Inset::CATCH.record(RowIndex::ZERO))]);
    let (_, report, taken) = merged.render_with(SLIM_MIN, true, true);
    assert_eq!(
        (report.draws, report.full_draws, taken),
        (1, 1, 1),
        "one draw joins both segments and takes the strip: {report:?}"
    );
    same_four_ways("merged", &merged, true);

    let mut lined = OracleScene::new(160, 120, root_row(1.0, 0.0, 0.0), palette());
    lined.push([
        Item::Quad(Inset::CATCH.record(RowIndex::ZERO)),
        Item::Line(LineRec::new(
            [10.0, 20.0],
            [150.0, 100.0],
            3.0,
            Paint::slot(4),
            RowIndex::ZERO,
        )),
    ]);
    let (_, report, taken) = lined.render_with(SLIM_MIN, false, true);
    assert_eq!(
        (report.draws, report.full_draws, taken),
        (2, 1, 1),
        "slim off: the inset's draw takes the strip, the line's does not: {report:?}"
    );
    same_four_ways("an inset under a line", &lined, true);
}

/// Seeded insets of any shape, blur, spread, offset and radii (pairs,
/// snapped and pixel-fixed among them) under rows on and off the axes,
/// clipped and faded, between gradients, bordered rects and slim records
/// in runs of mixed classes: the same bytes every way.
#[test]
fn random_insets_draw_the_same_hollow_or_whole() {
    for (seed, scale) in [
        (0x9e37_79b9_7f4a_7c15u64, 1.0f32),
        (0x2545_f491_4f6c_dd1d, 1.5),
        (0x3c6e_f372_fe94_f82b, 2.0),
    ] {
        let scene = random_scene(seed, scale);
        same_four_ways(&format!("seed {seed:#x} at {scale}x"), &scene, true);
    }
}

fn random_scene(seed: u64, scale: f32) -> OracleScene {
    let mut rng = Rng(seed);
    let (width, height) = (480.0f32, 360.0f32);
    let mut scene = OracleScene::new(
        (width * scale) as u32,
        (height * scale) as u32,
        root_row(scale, 0.3, 0.6),
        palette(),
    );
    scene.scale = scale;
    let mut view = RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll);
    view.params = [40.3, 30.7, 400.2, 300.4];
    let mut faded = RowLocal::new(Some(RowIndex::ZERO), RowKind::Opacity);
    faded.opacity = 0.7;
    scene.rows.extend([
        quarter_turn_row(1, scale, 420.3 * scale, -40.0 * scale),
        quarter_turn_row(2, scale, 470.0 * scale, 350.6 * scale),
        quarter_turn_row(3, scale, 30.3 * scale, 440.0 * scale),
        turned_row(scale, scale, 20.0, 90.0 * scale, -20.0 * scale),
        view,
        faded,
    ]);
    let rows = scene.rows.len() as u64;
    let quantum = |rng: &mut Rng, steps: u64, step: f32, from: i64| {
        (rng.below(steps) as i64 + from) as f32 * step
    };
    let mut records = Vec::new();
    for index in 0..2_600 {
        let on = row(rng.below(rows) as u32);
        let (w, h) = (
            1.0 + 140.0 * rng.unit() * rng.unit(),
            1.0 + 110.0 * rng.unit() * rng.unit(),
        );
        let (x, y) = (rng.unit() * (width - w), rng.unit() * (height - h));
        let rect = [x, y, x + w, y + h].map(|v| (v * 10.0).round() / 10.0);
        let radii = if rng.below(4) == 0 {
            [0.0; 4]
        } else if rng.below(3) == 0 {
            [0, 1, 2, 3].map(|_| quantum(&mut rng, 41, 0.5, 0))
        } else {
            [quantum(&mut rng, 41, 0.5, 0); 4]
        };
        let colour = Paint::Literal(Color::rgba(
            rng.below(256) as u8,
            rng.below(256) as u8,
            rng.below(256) as u8,
            40 + rng.below(216) as u8,
        ));
        let quad = if index < 2_000 {
            let inset = Inset {
                rect,
                radii,
                offset: [
                    quantum(&mut rng, 49, 0.25, -24),
                    quantum(&mut rng, 49, 0.25, -24),
                ],
                sigma: if rng.below(3) == 0 {
                    0.0
                } else {
                    quantum(&mut rng, 33, 0.25, 0)
                },
                spread: quantum(&mut rng, 49, 0.25, -8),
                mirror: rng.below(5) < 2,
            };
            let quad = inset.painted(colour, on);
            match rng.below(10) {
                0 => quad.with_common_flags(flags::PIXEL_FIXED),
                1 | 2 => quad.with_common_flags(flags::SNAP),
                _ => quad,
            }
        } else {
            let quad = QuadRec::new(rect, colour, on).with_radii(radii);
            match rng.below(4) {
                0 => quad.with_gradient(Paint::slot(2), quantum(&mut rng, 24, 15.0, 0)),
                1 => quad.with_border(Paint::slot(4), quantum(&mut rng, 8, 0.5, 1)),
                2 => QuadRec::shadow(rect, colour, quantum(&mut rng, 16, 0.5, 0), 1.0, on),
                _ => quad,
            }
        };
        records.push(quad);
    }
    let mut at = 0;
    while at < records.len() {
        let count = (1 + rng.below(24) as usize).min(records.len() - at);
        scene.push(records[at..at + count].iter().copied().map(Item::Quad));
        at += count;
    }
    scene
}

/// A damaged frame (one inset moved and reshaped, the rest kept) draws the
/// same bytes with the inset strip or without: the damage lists count the
/// insets as the main lists do.
#[test]
fn a_damaged_frame_draws_the_same_hollow_or_whole() {
    let shared = common::shared();
    let mut scene = OracleScene::new(220, 160, root_row(1.0, 0.3, 0.6), palette());
    scene.push([Item::Quad(
        QuadRec::new([0.0, 0.0, 220.0, 160.0], Paint::slot(1), RowIndex::ZERO)
            .with_gradient(Paint::slot(2), 30.0),
    )]);
    scene.push([Item::Quad(Inset::CATCH.record(RowIndex::ZERO))]);
    let pressed = Inset {
        rect: [120.3, 15.4, 179.3, 76.4],
        offset: [2.5, 3.5],
        sigma: 4.0,
        ..Inset::CATCH
    };
    scene.push([Item::Quad(pressed.record(RowIndex::ZERO))]);
    let after = vec![Item::Quad(
        Inset {
            rect: [122.3, 20.4, 181.3, 90.4],
            mirror: true,
            ..pressed
        }
        .record(RowIndex::ZERO),
    )];
    let mut frames = Vec::new();
    for hollow in [true, false] {
        let (mut window, target) = common::window(&shared, scene.width, scene.height);
        window.set_quad_hollow(hollow);
        window.apply(&scene.full());
        window.render(&target);
        let before = std::mem::replace(&mut scene.segments[2], after.clone());
        let mut delta = kui_records::FrameDelta::new();
        scene.write_segment(&mut delta, 2);
        scene.segments[2] = before;
        let taken = window.counters().encode.hollow_draws;
        window.apply(&delta);
        let report = window.render(&target);
        assert!(
            matches!(report.outcome, kui_render::Outcome::Damaged(_)),
            "a damaged frame: {report:?}"
        );
        let damaged_taken = window.counters().encode.hollow_draws > taken;
        assert_eq!(damaged_taken, hollow, "the damaged pass takes the strip");
        frames.push(read_image(&shared, &target));
    }
    let differ = differing(frames[0].as_raw(), frames[1].as_raw());
    assert_eq!(differ, 0, "damaged: {differ} pixels differ");
}

/// The overlay band's insets draw the same composited bytes with the
/// inset strip or without, and its items holding one take it: as drawn,
/// and dimmed under a modal (the band's dimmed pipelines).
#[test]
fn an_inset_in_the_overlay_band_draws_the_same_hollow_or_whole() {
    let shared = common::shared();
    for (scale, dimmed) in SCALES
        .into_iter()
        .flat_map(|scale| [(scale, false), (scale, true)])
    {
        let what = if dimmed { "band under a modal" } else { "band" };
        let mut scene = OracleScene::new(
            (200.0 * scale) as u32,
            (140.0 * scale) as u32,
            root_row(scale, 0.3, 0.6),
            palette(),
        );
        scene.scale = scale;
        scene.push([Item::Quad(
            QuadRec::new([0.0, 0.0, 200.0, 140.0], Paint::slot(1), RowIndex::ZERO)
                .with_gradient(Paint::slot(2), 120.0),
        )]);
        let pressed = Inset {
            offset: [3.5, 4.5],
            sigma: 5.0,
            ..Inset::CATCH
        };
        scene.push([
            Item::Quad(
                QuadRec::new(Inset::CATCH.rect, Paint::slot(4), RowIndex::ZERO)
                    .with_radii([9.0; 4]),
            ),
            Item::Quad(Inset::CATCH.record(RowIndex::ZERO)),
            Item::Quad(pressed.record(RowIndex::ZERO)),
        ]);
        if dimmed {
            // The modal, a band segment over the insets: what is under it
            // draws dimmed.
            scene.push([Item::Quad(
                QuadRec::new(
                    [60.0, 40.0, 180.0, 120.0],
                    Paint::Literal(Color::rgba(250, 250, 250, 200)),
                    RowIndex::ZERO,
                )
                .with_radii([10.0; 4]),
            )]);
        }
        let mut delta = scene.full_with_band(1);
        if dimmed {
            delta.set_base_dim(0.4, Some(SegmentId::new(2, 0).expect("a small index")));
        }
        let mut frames = Vec::new();
        for hollow in [true, false] {
            let (mut window, target) = common::window(&shared, scene.width, scene.height);
            window.set_scale(scale);
            window.set_quad_hollow(hollow);
            window.apply(&delta);
            window.render(&target);
            let image = read_composited(&shared, &mut window, &target);
            let taken = window.counters().encode.hollow_draws;
            assert_eq!(taken > 0, hollow, "{what} draws with the strip at {scale}x");
            frames.push(image);
        }
        assert!(frames[0].pixels().any(|p| p.0[3] > 0), "the {what} draws");
        let differ = differing(frames[0].as_raw(), frames[1].as_raw());
        assert_eq!(differ, 0, "{what} at {scale}x: {differ} pixels differ");
    }
}
