//! Quads against tiny-skia through `kui-oracle`: radii, borders, snapping,
//! shadows, turned and stretched rows, and painter's order with lines.
//! Every scene runs at 1x and 2x. Needs the Metal adapter; never skipped.

mod common;

use common::{OracleScene, differing, quarter_turn_row, root_row, turned_row};
use kui_oracle::{Item, OracleReport, OracleTolerance};
use kui_records::{
    Footprint, LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex, RowKind, RowLocal, flags,
};
use kui_render::SLIM_MIN;
use kui_types::Color;

const SCALES: [f32; 2] = [1.0, 2.0];

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(0, 0, 0),
        Color::rgb(30, 90, 200),
        Color::rgb(250, 200, 10),
        Color::rgba(200, 40, 160, 140),
        Color::rgb(240, 240, 240),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

fn scene(width: u32, height: u32, scale: f32, dx: f32, dy: f32) -> OracleScene {
    OracleScene::new(
        (width as f32 * scale) as u32,
        (height as f32 * scale) as u32,
        root_row(scale, dx, dy),
        palette(),
    )
}

fn quad(rect: [f32; 4], fill: Paint) -> QuadRec {
    QuadRec::new(rect, fill, RowIndex::ZERO)
}

fn row(index: u32) -> RowIndex {
    RowIndex::new(index).expect("a small index")
}

/// Every scale's report folded into one, failing on the first that fails.
fn check(name: &str, tolerance: OracleTolerance, scenes: impl Fn(f32) -> OracleScene) {
    let mut all = OracleReport {
        passed: true,
        ..OracleReport::default()
    };
    for scale in SCALES {
        let report = scenes(scale).compare(&format!("{name} at {scale}x"), tolerance);
        all.merge(&report);
    }
    println!("{name}, both scales: {all}");
    assert!(all.passed, "{name}: {all}");
}

#[test]
fn quad_fill_and_radii() {
    check("quad_fill_and_radii", OracleTolerance::SDF_EDGES, |scale| {
        let mut scene = scene(160, 120, scale, 0.0, 0.0);
        scene.push(
            [
                // Asymmetric radii: a mix-up of any two corners shows.
                quad([4.3, 5.7, 60.2, 40.9], Paint::slot(1)).with_radii([14.0, 3.0, 0.0, 7.5]),
                quad(
                    [70.6, 8.25, 150.1, 30.4],
                    Paint::Literal(Color::rgb(20, 160, 90)),
                )
                .with_radii([0.0, 10.0, 2.0, 0.0]),
                // Radii past half the short side clamp: a pill.
                quad([10.0, 50.0, 30.0, 110.0], Paint::slot(2)).with_radii([20.0; 4]),
                // Sub-pixel rects.
                quad([40.2, 60.6, 41.1, 61.3], Paint::slot(4)).with_radii([0.3; 4]),
                quad([44.7, 60.1, 45.2, 66.8], Paint::slot(4)),
                // Translucent over others, a corner each.
                quad([50.5, 70.5, 140.5, 112.25], Paint::slot(3))
                    .with_radii([1.0, 30.0, 5.0, 15.0]),
                // The 145k scene's cell: 2 x 2.4 pt, radius 1 pt.
                quad([100.25, 40.5, 102.27, 42.89], Paint::slot(1)).with_radii([1.0; 4]),
                // Thin pills: their ends are arcs under a pixel across.
                quad([60.0, 114.3, 80.0, 115.1], Paint::slot(4)).with_radii([0.4; 4]),
                quad([85.17, 116.6, 110.3, 117.2], Paint::slot(1)).with_radii([0.3; 4]),
            ]
            .map(Item::Quad),
        );
        // Dots and sub-pixel rounded rects at eight fractional offsets: a
        // shape under a pixel covers less than its arcs' half planes.
        scene.push((0..8).flat_map(|i| {
            let f = i as f32 * 0.125 + 0.06;
            let x = 4.0 + i as f32 * 5.0 + f;
            [
                quad([x, 113.0 + f, x + 0.6, 113.6 + f], Paint::slot(4)).with_radii([0.3; 4]),
                quad([x, 116.3 - f, x + 0.9, 117.0 - f], Paint::slot(1)).with_radii([0.3; 4]),
            ]
            .map(Item::Quad)
        }));
        scene
    });
}

#[test]
fn quad_border_ring() {
    check("quad_border_ring", OracleTolerance::SDF_EDGES, |scale| {
        let mut scene = scene(200, 130, scale, 0.0, 0.0);
        let rings = [
            (1.0, 0.0),
            (2.0, 4.0),
            (3.0, 8.0),
            (5.0, 20.0),
            (8.0, 12.0),
            (1.5, 6.0),
        ];
        let mut items = Vec::new();
        for (index, &(border, radius)) in rings.iter().enumerate() {
            let x = 4.0 + index as f32 * 32.0 + 0.3;
            let y = 6.0 + (index % 2) as f32 * 0.45;
            items.push(Item::Quad(
                quad([x, y, x + 28.0, y + 44.0], Paint::slot(1))
                    .with_radii([radius, radius * 0.5, radius, 0.0])
                    .with_border(Paint::slot(2), border),
            ));
        }
        items.extend(
            [
                // A translucent border over its fill, and over what is below.
                quad([10.4, 60.2, 90.8, 120.6], Paint::slot(4))
                    .with_radii([10.0; 4])
                    .with_border(Paint::slot(3), 6.0),
                // A border wider than half the rect: no inside left.
                quad([100.3, 62.1, 110.9, 90.4], Paint::slot(1))
                    .with_radii([3.0; 4])
                    .with_border(Paint::slot(2), 7.0),
                // A pixel-fixed border keeps 2 px at any scale.
                quad([120.6, 64.2, 190.1, 118.7], Paint::slot(4))
                    .with_radii([12.0, 0.0, 12.0, 0.0])
                    .with_border(Paint::Literal(Color::rgb(200, 30, 40)), 2.0)
                    .with_common_flags(flags::PIXEL_FIXED),
            ]
            .map(Item::Quad),
        );
        scene.push(items);
        scene
    });
}

#[test]
fn quad_snap_exact() {
    // Half-pixel origins: every edge below lands on a half pixel (a tie,
    // which rounds up) or a quarter. Dyadic values keep the GPU's arithmetic
    // and the oracle's exact.
    check("quad_snap_exact", OracleTolerance::EXACT, |scale| {
        let mut scene = scene(120, 90, scale, 0.5, 0.5);
        scene.push(
            [
                quad(
                    [0.0, 0.0, 40.0, 30.0],
                    Paint::Literal(Color::rgb(200, 30, 40)),
                ),
                quad([5.25, 4.75, 17.5, 12.0], Paint::slot(1)),
                quad([10.5, 8.25, 30.0, 20.75], Paint::slot(3)),
                quad([24.0, 2.0, 24.25, 9.5], Paint::slot(2)),
                // Borders round to whole pixels, halves up, at least one.
                quad([40.0, 30.0, 70.5, 60.0], Paint::slot(4)).with_border(Paint::slot(1), 0.25),
                quad([75.25, 35.5, 110.0, 80.25], Paint::slot(4)).with_border(Paint::slot(3), 2.5),
                quad([-4.0, 60.0, 20.0, 100.0], Paint::slot(2)),
            ]
            .map(|q| Item::Quad(q.with_common_flags(flags::SNAP))),
        );
        scene
    });
}

/// The hairline rule: a snapped quad under a pixel across still draws,
/// exactly one device pixel on that axis, at 1x and at 2x.
#[test]
fn quad_snap_keeps_a_hairline() {
    // Device rects 0.3 px across, each of which snaps to nothing, and the
    // pixels each must keep: a vertical divider, one across a pixel edge, a
    // horizontal divider and a dot.
    const HAIRLINES: [([f32; 4], [u32; 4]); 4] = [
        ([10.1, 4.0, 10.4, 20.0], [10, 4, 11, 20]),
        ([29.9, 4.0, 30.2, 20.0], [30, 4, 31, 20]),
        ([4.0, 24.6, 20.0, 24.9], [4, 24, 20, 25]),
        ([34.6, 26.1, 34.9, 26.4], [34, 26, 35, 27]),
    ];
    let build = |scale: f32| {
        let mut scene = scene(40, 30, scale, 0.0, 0.0);
        scene.push(HAIRLINES.map(|(device, _)| {
            let local = device.map(|v| v / scale);
            Item::Quad(quad(local, Paint::slot(1)).with_common_flags(flags::SNAP))
        }));
        scene
    };
    let kept = |x: u32, y: u32| {
        HAIRLINES
            .iter()
            .any(|&(_, [x0, y0, x1, y1])| (x0..x1).contains(&x) && (y0..y1).contains(&y))
    };
    for scale in SCALES {
        for (x, y, pixel) in build(scale).render().enumerate_pixels() {
            let expected = if kept(x, y) { 255 } else { 0 };
            assert_eq!(pixel.0[3], expected, "{scale}x: the alpha at ({x}, {y})");
        }
    }
    // Each kept pixel lies inside the record's footprint, which damage
    // regions are built from.
    for (device, kept) in HAIRLINES {
        let pad = quad(device, Paint::slot(1))
            .with_common_flags(flags::SNAP)
            .device_pad();
        let [x0, y0, x1, y1] = kept.map(|v| v as f32);
        assert!(
            device[0] - pad <= x0
                && device[1] - pad <= y0
                && x1 <= device[2] + pad
                && y1 <= device[3] + pad,
            "{device:?}: the kept pixel lies inside the footprint"
        );
    }
    check("quad_snap_keeps_a_hairline", OracleTolerance::EXACT, build);
}

#[test]
fn quad_shadow() {
    check("quad_shadow", OracleTolerance::SHADOW, |scale| {
        let mut scene = scene(220, 240, scale, 0.0, 0.0);
        let shadow = |rect, sigma, spread| {
            QuadRec::shadow(rect, Paint::slot(1), sigma, spread, RowIndex::ZERO)
        };
        scene.push(
            [
                shadow([20.0, 20.0, 80.0, 60.0], 3.0, 0.0),
                shadow([110.3, 15.6, 170.8, 55.2], 6.0, 2.0).with_radii([12.0; 4]),
                shadow([20.0, 90.0, 60.0, 120.0], 1.5, 0.0).with_radii([4.0, 0.0, 8.0, 0.0]),
                // Pixel-fixed: 4 px of blur and 1 px of spread at any scale.
                shadow([100.0, 85.0, 180.0, 125.0], 4.0, 1.0)
                    .with_radii([6.0; 4])
                    .with_common_flags(flags::PIXEL_FIXED),
                // Rounded on top only, by half the height, under a blur of
                // a third of it: each half of the box keeps its own radii.
                shadow([30.0, 165.0, 90.0, 195.0], 10.0, 0.0).with_radii([15.0, 15.0, 0.0, 0.0]),
                // Rounded on one side only.
                shadow([120.0, 160.0, 190.0, 205.0], 8.0, 0.0).with_radii([0.0, 22.0, 22.0, 0.0]),
            ]
            .map(Item::Quad),
        );
        scene
    });
}

fn shadow(rect: [f32; 4], sigma: f32) -> QuadRec {
    QuadRec::shadow(rect, Paint::slot(1), sigma, 0.0, RowIndex::ZERO)
}

#[test]
fn quad_shadow_wide_radii() {
    // Radii of 12 and 24 sigma, where a corner's arc changes the box's
    // reach fastest within a band of the vertical integral.
    check("quad_shadow_wide_radii", OracleTolerance::SHADOW, |scale| {
        let mut scene = scene(250, 80, scale, 0.0, 0.0);
        scene.push(
            [
                shadow([10.0, 10.0, 110.0, 70.0], 2.0).with_radii([24.0; 4]),
                shadow([130.0, 10.0, 230.0, 70.0], 1.0).with_radii([24.0; 4]),
            ]
            .map(Item::Quad),
        );
        scene
    });
}

#[test]
fn quad_shadow_small_sigma() {
    // Blurs under a pixel at fractional offsets, where the pixel's own
    // filter is a large share of the blur.
    check(
        "quad_shadow_small_sigma",
        OracleTolerance::SHADOW,
        |scale| {
            let mut scene = scene(250, 60, scale, 0.0, 0.0);
            let mut items = Vec::new();
            for (i, sigma) in [0.3, 0.5, 0.8].into_iter().enumerate() {
                let x = 10.3 + i as f32 * 80.0;
                items.push(shadow([x, 10.6, x + 30.5, 40.2], sigma));
                items.push(shadow([x + 38.4, 15.1, x + 70.7, 55.8], sigma).with_radii([6.0; 4]));
            }
            scene.push(items.into_iter().map(Item::Quad));
            scene
        },
    );
}

#[test]
fn quad_turned_and_stretched() {
    // Rows that turn and stretch: the frame's axes, the arc kernel off the
    // device's axes, and radii and borders scaled by the smaller axis scale.
    check(
        "quad_turned_and_stretched",
        OracleTolerance::SDF_EDGES,
        |scale| {
            let mut scene = scene(300, 210, scale, 0.0, 0.0);
            scene.rows.extend([
                turned_row(scale, scale, 30.0, 60.0 * scale, 8.0 * scale),
                turned_row(1.5 * scale, scale, 0.0, 150.0 * scale, 8.0 * scale),
                turned_row(
                    1.25 * scale,
                    0.8 * scale,
                    -20.0,
                    160.0 * scale,
                    140.0 * scale,
                ),
            ]);
            let mut items = Vec::new();
            for index in 1..=3 {
                let under = |rect, fill| QuadRec::new(rect, fill, row(index));
                items.extend([
                    under([0.0, 0.0, 50.0, 30.0], Paint::slot(1)).with_radii([10.0, 2.0, 6.0, 0.0]),
                    under([5.3, 40.6, 60.1, 70.2], Paint::slot(4))
                        .with_radii([8.0; 4])
                        .with_border(Paint::slot(3), 3.0),
                    under([66.0, 4.0, 90.5, 64.0], Paint::slot(2))
                        .with_radii([4.0, 12.0, 0.0, 12.0])
                        .with_border(Paint::slot(1), 2.0)
                        .with_common_flags(flags::PIXEL_FIXED),
                    under([20.2, 75.4, 21.1, 76.2], Paint::slot(2)).with_radii([0.3; 4]),
                    // Snapped: hard under the unturned row, soft under the
                    // turned ones.
                    under([30.3, 78.6, 80.8, 96.2], Paint::slot(3))
                        .with_border(Paint::slot(1), 1.6)
                        .with_common_flags(flags::SNAP),
                ]);
            }
            scene.push(items.into_iter().map(Item::Quad));
            scene
        },
    );
}

/// A root row that turns by `degrees`, then stretches x by `sx` and y by
/// `sy` (the stretch after the turn: its columns are not perpendicular),
/// then translates.
fn turned_then_stretched(sx: f32, sy: f32, degrees: f32, dx: f32, dy: f32) -> RowLocal {
    let (sin, cos) = degrees.to_radians().sin_cos();
    RowLocal::new(None, RowKind::Affine).with_affine([
        [cos * sx, sin * sy],
        [-sin * sx, cos * sy],
        [dx, dy],
    ])
}

/// The rows the sheared tests draw under: two turn and then stretch one
/// axis, so their columns meet at about 32 and 63 degrees; the third is a
/// pure shear, its x column on the device's x and its y column slanted (a
/// snapped rect under it is not snapped: one of its axes is off).
fn sheared_rows(scale: f32) -> [RowLocal; 3] {
    [
        turned_then_stretched(2.0 * scale, 0.5 * scale, 30.0, 110.0 * scale, 20.0 * scale),
        turned_then_stretched(0.6 * scale, 1.8 * scale, -25.0, 200.0 * scale, 90.0 * scale),
        RowLocal::new(None, RowKind::Affine).with_affine([
            [scale, 0.0],
            [0.5 * scale, scale],
            [20.0 * scale, 150.0 * scale],
        ]),
    ]
}

/// A root row that shears hard, `slant` local x per local y (3: its
/// columns meet at about 18 degrees), at `(dx, dy)` before the scale.
fn heavy_shear(scale: f32, slant: f32, dx: f32, dy: f32) -> RowLocal {
    RowLocal::new(None, RowKind::Affine).with_affine([
        [scale, 0.0],
        [slant * scale, scale],
        [dx * scale, dy * scale],
    ])
}

/// F-231: rects under rows that turn and then stretch one axis are
/// sheared parallelograms on the device: plain, rounded, bordered (also
/// pixel-fixed), under a pixel, and snapped (which draws soft: the rows'
/// axes are off the device's). One more row mirrors as well, and its
/// rect's four radii stay at their corners.
#[test]
fn quad_turned_then_stretched() {
    check(
        "quad_turned_then_stretched",
        OracleTolerance::SDF_EDGES,
        |scale| {
            let mut scene = scene(300, 320, scale, 0.0, 0.0);
            scene.rows.extend(sheared_rows(scale));
            let mut items = Vec::new();
            for index in 1..=3 {
                let under = |rect, fill| QuadRec::new(rect, fill, row(index));
                items.extend([
                    under([0.0, 0.0, 40.0, 30.0], Paint::slot(1)),
                    under([0.0, 40.0, 40.0, 70.0], Paint::slot(1))
                        .with_radii([10.0, 2.0, 6.0, 0.0]),
                    under([50.0, 0.0, 90.0, 30.0], Paint::slot(4))
                        .with_radii([8.0; 4])
                        .with_border(Paint::slot(3), 3.0),
                    // Its rows start half a unit down: at 40, one pixel on
                    // its steep left edge holds a sliver of 35 levels (by
                    // a 48 x 48 sample) that tiny-skia's four rows a pixel
                    // miss, where the renderer (38 levels of fill) draws the
                    // border over the fill, so the two are 71 apart.
                    under([50.0, 40.5, 90.0, 70.0], Paint::slot(2))
                        .with_radii([4.0, 12.0, 0.0, 12.0])
                        .with_border(Paint::slot(1), 2.0)
                        .with_common_flags(flags::PIXEL_FIXED),
                    under([42.2, 33.4, 43.1, 34.2], Paint::slot(2)).with_radii([0.3; 4]),
                    under([5.3, 76.6, 80.8, 92.2], Paint::slot(3))
                        .with_border(Paint::slot(1), 1.6)
                        .with_common_flags(flags::SNAP),
                ]);
            }
            scene.rows.push(turned_then_stretched(
                scale,
                -0.8 * scale,
                20.0,
                60.0 * scale,
                300.0 * scale,
            ));
            items.push(
                QuadRec::new([0.0, 0.0, 40.0, 30.0], Paint::slot(1), row(4))
                    .with_radii([1.0, 4.0, 9.0, 14.0]),
            );
            scene.push(items.into_iter().map(Item::Quad));
            scene
        },
    );
}

/// Shadows under the sheared rows: blurred, spread, rounded and
/// pixel-fixed. The blur is isotropic in the frame of the row's unit
/// columns, so across the sides it is the sigma times the sine of the
/// columns' angle.
#[test]
fn quad_shadow_turned_then_stretched() {
    check(
        "quad_shadow_turned_then_stretched",
        OracleTolerance::SHADOW,
        |scale| {
            let mut scene = scene(300, 300, scale, 0.0, 0.0);
            scene.rows.extend(sheared_rows(scale));
            let mut items = Vec::new();
            for index in 1..=3 {
                let under = |rect, sigma, spread| {
                    QuadRec::shadow(rect, Paint::slot(1), sigma, spread, row(index))
                };
                items.extend([
                    under([0.0, 0.0, 40.0, 25.0], 3.0, 0.0),
                    under([50.3, 0.6, 89.8, 30.2], 6.0, 2.0).with_radii([8.0; 4]),
                    under([0.0, 45.0, 40.0, 70.0], 1.5, 0.0).with_radii([4.0, 0.0, 8.0, 0.0]),
                    under([50.0, 45.0, 90.0, 70.0], 4.0, 1.0)
                        .with_radii([6.0; 4])
                        .with_common_flags(flags::PIXEL_FIXED),
                ]);
            }
            // A pixel-fixed shadow, mostly spread, under a heavy shear: its
            // acute corners reach about a pixel past the box its footprint
            // holds (its reach, the spread and three sigma, times the
            // square root of 2 on each axis), which cuts them by tens of
            // levels. Sigma 2 is 0.63 across: at 1 (0.32 across), the
            // bands' pixel filter is 15 levels off at the sharp corners
            // (quad.wgsl), a bound `quad_thin_shadow_under_a_heavy_shear`
            // holds.
            scene.rows.push(heavy_shear(scale, 3.0, 170.0, 250.0));
            items.push(
                QuadRec::shadow([0.0, 0.0, 20.0, 15.0], Paint::slot(1), 2.0, 18.0, row(4))
                    .with_common_flags(flags::PIXEL_FIXED),
            );
            scene.push(items.into_iter().map(Item::Quad));
            scene
        },
    );
}

/// The heavy shear's pixel-fixed shadow at sigma 1, 0.32 px across. The
/// bands' pixel filter takes the two coordinates across as independent,
/// which under a pixel of blur at the sharp corners is off by up to about
/// 15 levels (quad.wgsl), past the shadows' tolerance: this holds that
/// bound, so it cannot grow unseen.
#[test]
fn quad_thin_shadow_under_a_heavy_shear() {
    check(
        "quad_thin_shadow_under_a_heavy_shear",
        OracleTolerance {
            edge: 16,
            ..OracleTolerance::SHADOW
        },
        |scale| {
            let mut scene = scene(300, 260, scale, 0.0, 0.0);
            scene.rows.push(heavy_shear(scale, 3.0, 170.0, 215.0));
            scene.push([Item::Quad(
                QuadRec::shadow([0.0, 0.0, 20.0, 15.0], Paint::slot(1), 1.0, 6.0, row(1))
                    .with_common_flags(flags::PIXEL_FIXED),
            )]);
            scene
        },
    );
}

/// Shadows with no blur under the sheared rows: the spread shape alone,
/// drawn as a soft quad is (so at its tolerance). Under a heavy shear a
/// pixel-fixed one reaches past the box its footprint holds, which cuts
/// its acute corners, and one that is not pixel-fixed is cut at its own
/// device box; so are a blur under a quarter pixel across and a spread
/// that shrinks the rect.
#[test]
fn quad_sharp_shadow_turned_then_stretched() {
    check(
        "quad_sharp_shadow_turned_then_stretched",
        OracleTolerance::SDF_EDGES,
        |scale| {
            let mut scene = scene(300, 320, scale, 0.0, 0.0);
            scene.rows.extend(sheared_rows(scale));
            scene.rows.extend([
                heavy_shear(scale, 3.0, 170.0, 215.0),
                heavy_shear(scale, 3.0, 20.0, 255.0),
                heavy_shear(scale, 3.0, 20.0, 290.0),
                heavy_shear(scale, 3.0, 170.0, 290.0),
            ]);
            let mut items = Vec::new();
            for index in 1..=3 {
                let under =
                    |rect, spread| QuadRec::shadow(rect, Paint::slot(1), 0.0, spread, row(index));
                items.extend([
                    under([0.0, 0.0, 40.0, 25.0], 4.0),
                    under([50.0, 0.0, 90.0, 30.0], 3.0).with_common_flags(flags::PIXEL_FIXED),
                ]);
            }
            items.extend([
                QuadRec::shadow([0.0, 0.0, 20.0, 15.0], Paint::slot(1), 0.0, 6.0, row(4))
                    .with_common_flags(flags::PIXEL_FIXED),
                QuadRec::shadow([0.0, 0.0, 20.0, 15.0], Paint::slot(1), 0.0, 2.0, row(5)),
                // 0.16 across.
                QuadRec::shadow([0.0, 0.0, 20.0, 15.0], Paint::slot(1), 0.5, 0.0, row(6)),
                QuadRec::shadow([0.0, 0.0, 24.0, 15.0], Paint::slot(1), 0.0, -2.0, row(7)),
            ]);
            scene.push(items.into_iter().map(Item::Quad));
            scene
        },
    );
}

/// Under a row that shears, a soft quad and a shadow with no blur draw
/// nothing at a pixel whose square misses the shape's device box: past an
/// acute corner both of the shape's spans are positive, and the box cuts
/// what they would draw. The box comes from the shape's corners, each
/// grown along the unit columns by the spread, not from the renderer.
#[test]
fn a_sheared_quad_draws_nothing_past_its_device_box() {
    // The last turns and then squashes nearly flat: its columns meet at
    // under 3 degrees, so its strip is the cut box, which it also checks
    // against the oracle.
    let rows = [
        heavy_shear(1.0, 3.0, 40.3, 30.7),
        heavy_shear(1.0, -3.0, 140.3, 70.7),
        turned_then_stretched(2.0, 0.5, 30.0, 100.3, 20.7),
        turned_then_stretched(1.0, 0.02, 30.0, 60.3, 100.7),
    ];
    for (r, row_local) in rows.into_iter().enumerate() {
        let [ex, ey, t] = row_local.affine;
        let len = |v: [f32; 2]| v[0].hypot(v[1]);
        let (sx, sy) = (len(ex), len(ey));
        let rect = [0.0, 0.0, 20.0, 15.0];
        let kinds = [
            ("plain", QuadRec::new(rect, Paint::slot(1), row(1)), 0.0),
            (
                "rounded",
                QuadRec::new(rect, Paint::slot(1), row(1)).with_radii([2.0; 4]),
                0.0,
            ),
            (
                "sharp shadow",
                QuadRec::shadow(rect, Paint::slot(1), 0.0, 3.0, row(1)),
                3.0 * sx.min(sy),
            ),
            (
                "sharp pixel-fixed shadow",
                QuadRec::shadow(rect, Paint::slot(1), 0.0, 3.0, row(1))
                    .with_common_flags(flags::PIXEL_FIXED),
                3.0,
            ),
        ];
        for (name, quad, grow) in kinds {
            let mut scene = scene(200, 120, 1.0, 0.0, 0.0);
            scene.rows.push(row_local);
            scene.push([Item::Quad(quad)]);
            let image = scene.render();
            // The corners, from the centre along the unit columns.
            let centre = [
                ex[0] * 10.0 + ey[0] * 7.5 + t[0],
                ex[1] * 10.0 + ey[1] * 7.5 + t[1],
            ];
            let (hx, hy) = (10.0 * sx + grow, 7.5 * sy + grow);
            let ext = [
                (ex[0] / sx).abs() * hx + (ey[0] / sy).abs() * hy,
                (ex[1] / sx).abs() * hx + (ey[1] / sy).abs() * hy,
            ];
            let [x0, y0] = [centre[0] - ext[0], centre[1] - ext[1]];
            let [x1, y1] = [centre[0] + ext[0], centre[1] + ext[1]];
            let mut drawn = 0;
            for (x, y, pixel) in image.enumerate_pixels() {
                let (x, y) = (x as f32, y as f32);
                let misses = x + 1.0 <= x0 || x >= x1 || y + 1.0 <= y0 || y >= y1;
                if pixel.0[3] > 0 {
                    drawn += 1;
                    assert!(
                        !misses,
                        "row {r}, {name}: ({x}, {y}) draws {:?} past the box \
                         [{x0}, {y0}, {x1}, {y1}]",
                        pixel.0
                    );
                }
            }
            assert!(drawn > 0, "row {r}, {name}: draws");
            if r == 3 {
                // A sliver under half a pixel tall: where it thins under a
                // quarter pixel near its tips, tiny-skia's four rows a pixel
                // miss it and leave pixels bare that the renderer covers by
                // up to 21 levels, so those count as interior. A strip that
                // missed part of the sliver would leave pixels of 60 levels
                // and more bare.
                let mut sliver = OracleTolerance {
                    interior: 24,
                    ..OracleTolerance::SDF_EDGES
                };
                // The pixel-fixed shadow's spread makes a sliver 1.1 px
                // across one pair of sides and 0.6 px across the other,
                // whose sides meet at 2.6 degrees. There the
                // renderer's product of the two shares is off by up to a
                // quarter pixel and the oracle's four rows by as much
                // (measured 80 levels apart), so its edges are held only to
                // 96; a strip that missed the sliver would leave about 190
                // levels bare.
                if name == "sharp pixel-fixed shadow" {
                    sliver.edge = 96;
                }
                let report = scene.compare(&format!("squashed, {name}"), sliver);
                assert!(report.passed, "squashed, {name}: {report}");
            }
        }
    }
}

/// A snapped quad under a row turned by other than whole quarter turns
/// draws as the same quad unsnapped: its device box is larger than the
/// quad, and snapping that box would grow it. Renderer against renderer,
/// so the oracle's own shape rules play no part.
#[test]
fn quad_snap_off_axes_draws_unsnapped() {
    let draw = |row_local, snap: bool| {
        let mut scene = scene(160, 130, 1.0, 0.0, 0.0);
        scene.rows.push(row_local);
        let quad = QuadRec::new([0.0, 0.0, 50.0, 30.0], Paint::slot(1), row(1))
            .with_border(Paint::slot(2), 2.0);
        let quad = if snap {
            quad.with_common_flags(flags::SNAP)
        } else {
            quad
        };
        scene.push([Item::Quad(quad)]);
        scene.render()
    };
    for degrees in [1.0, 30.0, 45.0] {
        let turned = turned_row(1.0, 1.0, degrees, 70.3, 20.6);
        let snapped = draw(turned, true);
        assert!(snapped.pixels().any(|p| p.0[3] > 0), "{degrees}: draws");
        assert!(
            snapped == draw(turned, false),
            "{degrees} degrees: the snapped quad differs from the unsnapped one"
        );
    }
    // A row that shears, and one whose columns both lie on the device's x
    // (all but collinear: the quad is 0.0015 px tall, and its snapped
    // device box would be a whole pixel): the snapped quad draws as
    // unsnapped.
    for (y_column, draws) in [([0.5, 1.0], true), ([1.0, 5.0e-5], false)] {
        let sheared =
            RowLocal::new(None, RowKind::Affine).with_affine([[1.0, 0.0], y_column, [70.3, 20.6]]);
        let snapped = draw(sheared, true);
        if draws {
            assert!(snapped.pixels().any(|p| p.0[3] > 0), "{y_column:?}: draws");
        }
        assert!(
            snapped == draw(sheared, false),
            "{y_column:?}: the snapped quad differs from the unsnapped one"
        );
    }
    // The positive control: under a quarter turn the same offsets snap.
    let quarter = quarter_turn_row(1, 1.0, 70.3, 20.6);
    assert!(
        draw(quarter, true) != draw(quarter, false),
        "a quarter turn snaps"
    );
}

#[test]
fn quad_snap_quarter_turns() {
    // Snapped quads under a quarter, a half and a three-quarter turn: the
    // device box's extents swap with the frame's axes, and the result is
    // exact. Dyadic values keep both sides' arithmetic exact.
    check("quad_snap_quarter_turns", OracleTolerance::EXACT, |scale| {
        let mut scene = scene(200, 140, scale, 0.0, 0.0);
        scene.rows.extend([
            quarter_turn_row(1, scale, 60.5 * scale, 4.25 * scale),
            quarter_turn_row(2, scale, 130.25 * scale, 64.5 * scale),
            quarter_turn_row(3, scale, 140.5 * scale, 70.75 * scale),
        ]);
        let mut items = Vec::new();
        for index in 1..=3 {
            let under = |rect, fill| QuadRec::new(rect, fill, row(index));
            items.extend(
                [
                    under([0.0, 0.0, 50.0, 30.0], Paint::slot(1)),
                    under([5.25, 4.75, 17.5, 12.0], Paint::slot(3)),
                    under([20.5, 8.25, 44.0, 26.75], Paint::slot(4))
                        .with_border(Paint::slot(2), 2.5),
                ]
                .map(|q| Item::Quad(q.with_common_flags(flags::SNAP))),
            );
        }
        scene.push(items);
        scene
    });
}

#[test]
fn painter_order_translucent() {
    // Translucent quads and lines overlapping, mixed within a segment and
    // across two. Every shape covers whole pixels (snapped quads, lines on
    // pixel edges), so the composite is exact.
    check(
        "painter_order_translucent",
        OracleTolerance::COMPOSITE,
        |scale| {
            let mut scene = scene(100, 80, scale, 0.0, 0.0);
            let snapped = |rect, fill| Item::Quad(quad(rect, fill).with_common_flags(flags::SNAP));
            let line = |a, b, width, color| {
                Item::Line(LineRec::new(a, b, width, color, RowIndex::ZERO).with_cap(LineCap::Butt))
            };
            let red = Paint::Literal(Color::rgba(220, 30, 40, 128));
            let green = Paint::Literal(Color::rgba(30, 200, 80, 100));
            scene.push([
                snapped([5.0, 5.0, 60.0, 50.0], Paint::slot(1)),
                line([0.0, 20.0], [90.0, 20.0], 6.0, red),
                snapped([30.0, 10.0, 80.0, 40.0], Paint::slot(3)),
                line([50.0, 0.0], [50.0, 70.0], 4.0, green),
                line([10.0, 30.0], [95.0, 30.0], 2.0, Paint::slot(3)),
            ]);
            scene.push([
                snapped(
                    [20.0, 25.0, 70.0, 75.0],
                    Paint::Literal(Color::rgba(40, 40, 230, 90)),
                ),
                line([0.0, 60.0], [100.0, 60.0], 8.0, red),
            ]);
            scene
        },
    );
}

/// Fold a GPU-vs-CPU oracle check across 1x, 1.5x, and 2x device scales.
fn check_three_scales(name: &str, tolerance: OracleTolerance, scenes: impl Fn(f32) -> OracleScene) {
    let mut all = OracleReport {
        passed: true,
        ..OracleReport::default()
    };
    for scale in [1.0_f32, 1.5, 2.0] {
        let report = scenes(scale).compare(&format!("{name} at {scale}x"), tolerance);
        all.merge(&report);
    }
    println!("{name}, 1x/1.5x/2x: {all}");
    assert!(all.passed, "{name}: {all}");
}

#[test]
fn quad_gradient_angles_and_borders() {
    check_three_scales(
        "quad_gradient_angles_and_borders",
        OracleTolerance::SDF_EDGES,
        |scale| {
            let mut scene = scene(260, 180, scale, 0.0, 0.0);
            scene.rows.extend([
                turned_row(scale, scale, 22.0, 165.0 * scale, 110.0 * scale),
                turned_then_stretched(
                    1.4 * scale,
                    0.8 * scale,
                    -18.0,
                    215.0 * scale,
                    115.0 * scale,
                ),
            ]);
            let angles = [0.0, 45.0, 90.0, 135.0, 145.0, 155.0, 160.0, 180.0, 270.0];
            let mut items = Vec::new();
            for (i, &deg) in angles.iter().enumerate() {
                let col = (i % 5) as f32;
                let r = (i / 5) as f32;
                let x = 6.0 + col * 50.0;
                let y = 6.0 + r * 44.0;
                let mut q = quad([x, y, x + 42.0, y + 34.0], Paint::slot(1))
                    .with_gradient(Paint::slot(2), deg)
                    .with_radii([8.0; 4])
                    .with_common_flags(flags::SNAP);
                if i % 2 == 1 {
                    q = q.with_border(Paint::slot(4), 1.5);
                }
                items.push(Item::Quad(q));
            }
            // Literal end colour + translucent gradient over opaque backdrop.
            items.push(Item::Quad(
                quad([6.0, 102.0, 96.0, 168.0], Paint::slot(4))
                    .with_radii([10.0; 4])
                    .with_common_flags(flags::SNAP),
            ));
            items.push(Item::Quad(
                quad(
                    [14.0, 110.0, 88.0, 160.0],
                    Paint::Literal(Color::rgba(30, 200, 120, 180)),
                )
                .with_gradient(Paint::Literal(Color::rgba(220, 40, 90, 90)), 145.0)
                .with_radii([8.0; 4])
                .with_border(Paint::slot(3), 2.0),
            ));
            // Turned and sheared gradients.
            items.push(Item::Quad(
                QuadRec::new([-26.0, -16.0, 26.0, 16.0], Paint::slot(1), row(1))
                    .with_gradient(Paint::slot(2), 145.0)
                    .with_radii([6.0; 4]),
            ));
            items.push(Item::Quad(
                QuadRec::new([-20.0, -14.0, 20.0, 14.0], Paint::slot(4), row(2))
                    .with_gradient(Paint::slot(1), 180.0)
                    .with_radii([5.0; 4]),
            ));
            scene.push(items);
            scene
        },
    );
}

#[test]
fn quad_gradient_snapped_strip_exact() {
    // Square snapped gradient strips stay on the exact-run (QUAD_HARD) path,
    // and +-0.5 sRGB LSB dither stays within 1 code of the undithered oracle.
    check(
        "quad_gradient_snapped_strip_exact",
        OracleTolerance::EXACT,
        |scale| {
            let mut scene = scene(160, 100, scale, 0.5, 0.5);
            scene.push(
                [
                    quad([4.0, 4.0, 74.0, 42.0], Paint::slot(1))
                        .with_gradient(Paint::slot(2), 180.0)
                        .with_common_flags(flags::SNAP),
                    quad([82.0, 4.0, 152.0, 42.0], Paint::slot(2))
                        .with_gradient(Paint::slot(4), 90.0)
                        .with_border(Paint::slot(1), 2.0)
                        .with_common_flags(flags::SNAP),
                    quad([10.5, 52.25, 148.0, 92.5], Paint::slot(1))
                        .with_gradient(Paint::slot(4), 135.0)
                        .with_common_flags(flags::SNAP),
                ]
                .map(Item::Quad),
            );
            scene
        },
    );
}

#[test]
fn quad_gradient_dither_breaks_dark_banding() {
    // A shallow dark neumorphic gradient (#1d2027 -> #17191f, Soft Rubber's
    // RubFaceHi -> RubFaceLo) across 200 px spans only 8 sRGB blue steps.
    // Undithered rendering produces constant horizontal scanlines (zero
    // variation along X at any fixed Y); 1-LSB IGN dithering breaks the bands
    // with 1-LSB variation along X at intermediate rows while staying within
    // 1 sRGB code of the undithered CPU oracle.
    let mut s = OracleScene::new(
        200,
        200,
        root_row(1.0, 0.0, 0.0),
        vec![
            PaletteEntry::from_color(Color::rgb(0x14, 0x16, 0x1a)),
            PaletteEntry::from_color(Color::rgb(0x1d, 0x20, 0x27)),
            PaletteEntry::from_color(Color::rgb(0x17, 0x19, 0x1f)),
        ],
    );
    s.push([Item::Quad(
        QuadRec::new([0.0, 0.0, 200.0, 200.0], Paint::slot(1), RowIndex::ZERO)
            .with_gradient(Paint::slot(2), 180.0)
            .with_common_flags(flags::SNAP),
    )]);
    let gpu = s.render();
    let report = s.compare("quad_gradient_dither_dark", OracleTolerance::EXACT);
    assert!(
        report.passed,
        "dither stays within 1 LSB of oracle: {report}"
    );

    let mut dithered_rows = 0usize;
    let mut max_row_span = 0u8;
    let mut worst_row = (0u32, 0u8, 0u8);
    for y in 4..196 {
        let mut lo = 255u8;
        let mut hi = 0u8;
        for x in 4..196 {
            let b = gpu.get_pixel(x, y).0[2];
            lo = lo.min(b);
            hi = hi.max(b);
        }
        let span = hi - lo;
        if span > max_row_span {
            max_row_span = span;
            worst_row = (y, lo, hi);
        }
        if span >= 1 {
            dithered_rows += 1;
        }
    }
    assert!(
        dithered_rows >= 40,
        "IGN dither must break horizontal bands across dark gradient (dithered_rows={dithered_rows})"
    );
    assert!(
        max_row_span <= 2,
        "1-LSB dither must stay within +-1 sRGB step of the row value (span={max_row_span} at y={}, lo={}, hi={})",
        worst_row.0,
        worst_row.1,
        worst_row.2
    );
}

#[test]
fn quad_inset_shadow_blurred_and_spread() {
    // An inset shadow is clipped strictly by the outer rounded rect's sharp
    // SDF edge, so its outer corner perimeter follows SDF_EDGES while its
    // interior stays exact (interior tolerance 0).
    check_three_scales(
        "quad_inset_shadow_blurred_and_spread",
        OracleTolerance::SDF_EDGES,
        |scale| {
            let mut scene = scene(280, 200, scale, 0.0, 0.0);
            scene.rows.extend([
                turned_row(scale, scale, 18.0, 215.0 * scale, 145.0 * scale),
                turned_then_stretched(
                    1.3 * scale,
                    0.85 * scale,
                    -15.0,
                    125.0 * scale,
                    150.0 * scale,
                ),
            ]);
            let items = [
                // 1. Soft Rubber pressed cushion (two inset shadows over gradient face).
                quad([10.0, 10.0, 110.0, 62.0], Paint::slot(4))
                    .with_radii([13.0; 4])
                    .with_common_flags(flags::SNAP),
                QuadRec::inset_shadow(
                    [10.0, 10.0, 110.0, 62.0],
                    Paint::Literal(Color::rgba(0, 0, 0, 190)),
                    [5.0, 6.0],
                    6.5,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii([13.0; 4])
                .with_common_flags(flags::SNAP),
                QuadRec::inset_shadow(
                    [10.0, 10.0, 110.0, 62.0],
                    Paint::Literal(Color::rgba(255, 255, 255, 110)),
                    [-3.5, -3.5],
                    4.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii([13.0; 4])
                .with_common_flags(flags::SNAP),
                // 2. Positive spread thickens inset shadow inward; negative spread thins it.
                QuadRec::inset_shadow(
                    [126.0, 10.0, 206.0, 62.0],
                    Paint::slot(1),
                    [2.0, 3.0],
                    4.0,
                    3.0,
                    RowIndex::ZERO,
                )
                .with_radii([10.0; 4]),
                QuadRec::inset_shadow(
                    [216.0, 10.0, 272.0, 62.0],
                    Paint::slot(2),
                    [4.0, 4.0],
                    3.0,
                    -2.0,
                    RowIndex::ZERO,
                )
                .with_radii([12.0; 4]),
                // 3. Large spread collapsing the inner hole completely fills the outer rrect.
                QuadRec::inset_shadow(
                    [10.0, 76.0, 74.0, 116.0],
                    Paint::slot(3),
                    [0.0, 0.0],
                    3.0,
                    25.0,
                    RowIndex::ZERO,
                )
                .with_radii([10.0; 4]),
                // 4. Pixel-fixed inset shadow + turned and sheared rows.
                QuadRec::inset_shadow(
                    [10.0, 130.0, 78.0, 182.0],
                    Paint::slot(1),
                    [4.0, 5.0],
                    3.5,
                    1.0,
                    RowIndex::ZERO,
                )
                .with_radii([8.0; 4])
                .with_common_flags(flags::PIXEL_FIXED),
                QuadRec::inset_shadow(
                    [-30.0, -20.0, 30.0, 20.0],
                    Paint::slot(1),
                    [3.0, 4.0],
                    4.0,
                    0.0,
                    row(1),
                )
                .with_radii([8.0; 4]),
                QuadRec::inset_shadow(
                    [-26.0, -18.0, 26.0, 18.0],
                    Paint::slot(2),
                    [3.0, 3.5],
                    3.0,
                    0.0,
                    row(2),
                )
                .with_radii([6.0; 4]),
            ];
            scene.push(items.map(Item::Quad));
            scene
        },
    );
}

#[test]
fn quad_inset_shadow_bevel_catchlight_sigma_zero() {
    // Sigma == 0 draws a crisp 1 px directional bevel catchlight (CNC Trough /
    // Soft Rubber top specular rim) without side AA fringes even at unsnapped
    // fractional coordinates and 1.5x scale. At 2x with r = 20 and pure
    // horizontal offset, the 0.025 px arc-tangent sliver has true area
    // 1 / 120 = 2.1 / 255 (which quad_cover hits at 2/255), whereas tiny-skia's
    // 4-row scan converter (first sample at y = 0.125) reads 0 and classifies
    // that boundary pixel as interior.
    check_three_scales(
        "quad_inset_shadow_bevel_catchlight_sigma_zero",
        OracleTolerance {
            interior: 2,
            ..OracleTolerance::SDF_EDGES
        },
        |scale| {
            let mut scene = scene(220, 110, scale, 0.0, 0.0);
            let items = [
                // Snapped rounded top bevel (dy = +1.0, sigma = 0).
                quad([10.0, 10.0, 96.0, 46.0], Paint::slot(1))
                    .with_radii([10.0; 4])
                    .with_common_flags(flags::SNAP),
                QuadRec::inset_shadow(
                    [11.0, 11.0, 95.0, 45.0],
                    Paint::slot(4),
                    [0.0, 1.0],
                    0.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii([9.0; 4])
                .with_common_flags(flags::SNAP),
                // Unsnapped fractional rect with top bevel (verifies zero vertical side fringe).
                QuadRec::inset_shadow(
                    [112.3, 12.4, 206.7, 48.6],
                    Paint::slot(4),
                    [0.0, 1.0],
                    0.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii([8.0; 4]),
                // Bottom-right directional catchlight (negative offset, square & rounded).
                QuadRec::inset_shadow(
                    [10.0, 60.0, 96.0, 96.0],
                    Paint::slot(2),
                    [-1.0, -1.0],
                    0.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_common_flags(flags::SNAP),
                // Left bevel catchlight (dx = +1.0, dy = 0.0 -> subnormal f32 bits in border_bits!).
                QuadRec::inset_shadow(
                    [112.0, 60.0, 206.0, 96.0],
                    Paint::slot(4),
                    [1.0, 0.0],
                    0.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii([10.0; 4])
                .with_common_flags(flags::SNAP),
            ];
            scene.push(items.map(Item::Quad));
            scene
        },
    );
}

#[test]
fn quad_inset_shadow_interior_early_out_is_clean() {
    // High-contrast bright inset shadow on a large dark OLED card: the
    // untouched interior is skipped by the early-out, with zero seam along the
    // 4*sigma + 1 boundary and exact zero in the middle.
    let mut s = OracleScene::new(
        180,
        140,
        root_row(1.0, 0.0, 0.0),
        vec![
            PaletteEntry::from_color(Color::rgb(0x09, 0x0b, 0x0e)),
            PaletteEntry::from_color(Color::rgb(0xff, 0xff, 0xff)),
        ],
    );
    s.push([
        Item::Quad(
            QuadRec::new([0.0, 0.0, 180.0, 140.0], Paint::slot(0), RowIndex::ZERO)
                .with_common_flags(flags::SNAP),
        ),
        Item::Quad(
            QuadRec::inset_shadow(
                [10.0, 10.0, 170.0, 130.0],
                Paint::slot(1),
                [4.0, 5.0],
                4.0,
                0.0,
                RowIndex::ZERO,
            )
            .with_radii([14.0; 4])
            .with_common_flags(flags::SNAP),
        ),
    ]);
    let gpu = s.render();
    let report = s.compare(
        "quad_inset_shadow_interior_early_out",
        OracleTolerance::SDF_EDGES,
    );
    assert!(
        report.passed,
        "interior early-out must be seamless: {report}"
    );
    // Centre pixel is deep inside the untouched interior: untouched clear ground.
    assert_eq!(gpu.get_pixel(90, 70).0, [0x09, 0x0b, 0x0e, 0xff]);
    // Top straight edge pixel inside the card (past the r=14 corner) is
    // strongly lit by the inset shadow.
    assert!(
        gpu.get_pixel(90, 11).0[0] > 180,
        "top edge must be lit: {:?}",
        gpu.get_pixel(90, 11).0
    );
}

/// Inset shadows on square, snapped rects: the outer edge lies on the pixel
/// grid, so no rounded-edge error stands in for the blur's, and the falloff
/// is held to the outer shadows' `SHADOW` tolerance (10 levels), not the
/// rounded edges' 63. Offsets, spreads, two sigmas, a pixel-fixed one and
/// two mirrored pairs (the second at the negated offset, in word 1).
#[test]
fn quad_inset_shadow_square_snapped_holds_shadow_tolerance() {
    check_three_scales(
        "quad_inset_shadow_square_snapped",
        OracleTolerance::SHADOW,
        |scale| {
            let mut scene = scene(260, 150, scale, 0.0, 0.0);
            let snapped = |q: QuadRec| q.with_common_flags(flags::SNAP);
            let items = [
                snapped(quad([4.0, 4.0, 256.0, 146.0], Paint::slot(4))),
                // Offset, no spread, sigma 2.
                snapped(QuadRec::inset_shadow(
                    [10.0, 10.0, 70.0, 60.0],
                    Paint::Literal(Color::rgba(0, 0, 0, 200)),
                    [2.0, 3.0],
                    2.0,
                    0.0,
                    RowIndex::ZERO,
                )),
                // Negative offset, positive spread, sigma 1.5.
                snapped(QuadRec::inset_shadow(
                    [80.0, 10.0, 140.0, 60.0],
                    Paint::slot(1),
                    [-1.5, -1.5],
                    1.5,
                    1.0,
                    RowIndex::ZERO,
                )),
                // Wide blur, mixed offset, negative spread.
                snapped(QuadRec::inset_shadow(
                    [150.0, 10.0, 250.0, 70.0],
                    Paint::slot(3),
                    [3.0, -2.0],
                    4.0,
                    -1.0,
                    RowIndex::ZERO,
                )),
                // Pixel-fixed: offset, sigma and spread in device pixels.
                snapped(
                    QuadRec::inset_shadow(
                        [10.0, 76.0, 70.0, 140.0],
                        Paint::slot(1),
                        [4.0, 2.0],
                        3.0,
                        1.0,
                        RowIndex::ZERO,
                    )
                    .with_common_flags(flags::PIXEL_FIXED),
                ),
                // Soft Rubber's idle lift and shade as one mirrored pair.
                snapped(QuadRec::inset_shadow_pair(
                    [80.0, 76.0, 160.0, 140.0],
                    Paint::Literal(Color::rgba(255, 255, 255, 60)),
                    Paint::Literal(Color::rgba(0, 0, 0, 150)),
                    [1.5, 1.5],
                    1.5,
                    0.0,
                    RowIndex::ZERO,
                )),
                // A wider pair with spread over a translucent palette colour.
                snapped(QuadRec::inset_shadow_pair(
                    [170.0, 80.0, 250.0, 140.0],
                    Paint::slot(2),
                    Paint::slot(3),
                    [3.0, -4.0],
                    3.0,
                    1.0,
                    RowIndex::ZERO,
                )),
            ];
            scene.push(items.map(Item::Quad));
            scene
        },
    );
}

/// The rounded mirrored pairs a neumorphic key draws (blurred, and crisp
/// sigma-0 bevels under a pixel), against the oracle, which paints the
/// second shadow as a second record would.
#[test]
fn quad_inset_shadow_mirrored_pairs() {
    check_three_scales(
        "quad_inset_shadow_mirrored_pairs",
        OracleTolerance::SDF_EDGES,
        |scale| {
            let mut scene = scene(240, 120, scale, 0.0, 0.0);
            scene
                .rows
                .push(turned_row(scale, scale, 14.0, 190.0 * scale, 80.0 * scale));
            let items = [
                quad([6.0, 6.0, 234.0, 114.0], Paint::slot(4)).with_common_flags(flags::SNAP),
                QuadRec::inset_shadow_pair(
                    [12.0, 12.0, 112.0, 58.0],
                    Paint::Literal(Color::rgba(255, 255, 255, 70)),
                    Paint::Literal(Color::rgba(0, 0, 0, 160)),
                    [1.5, 1.5],
                    1.5,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii([13.0; 4])
                .with_common_flags(flags::SNAP),
                // Crisp sigma-0 bevels on both sides.
                QuadRec::inset_shadow_pair(
                    [122.0, 12.0, 228.0, 58.0],
                    Paint::slot(2),
                    Paint::slot(1),
                    [0.0, 1.0],
                    0.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii([10.0; 4])
                .with_common_flags(flags::SNAP),
                // A pair whose cutouts collapse: both fill the shape.
                QuadRec::inset_shadow_pair(
                    [12.0, 66.0, 60.0, 108.0],
                    Paint::slot(3),
                    Paint::Literal(Color::rgba(30, 200, 120, 90)),
                    [2.0, 1.0],
                    2.0,
                    30.0,
                    RowIndex::ZERO,
                )
                .with_radii([8.0; 4]),
                // Unsnapped, and under a turned row.
                QuadRec::inset_shadow_pair(
                    [70.0, 66.0, 150.5, 108.25],
                    Paint::slot(1),
                    Paint::slot(2),
                    [-2.5, 2.0],
                    2.5,
                    0.5,
                    RowIndex::ZERO,
                )
                .with_radii([9.0, 4.0, 12.0, 0.0]),
                QuadRec::inset_shadow_pair(
                    [-28.0, -18.0, 28.0, 18.0],
                    Paint::slot(2),
                    Paint::slot(3),
                    [2.0, 2.0],
                    2.0,
                    0.0,
                    row(1),
                )
                .with_radii([7.0; 4]),
            ];
            scene.push(items.map(Item::Quad));
            scene
        },
    );
}

/// A mirrored pair draws what its two inset records draw, to the 8-bit
/// rounding of the second blend: GPU against GPU, every pixel within one
/// code, and the pair's second colour visibly drawn.
///
/// The last pair's offset ((6, -4) pt at sigma 1) is longer than half its
/// early-out margin, so pixels deep inside one cutout lie outside the
/// other: each shadow's skip must test its own cutout.
#[test]
fn quad_inset_pair_matches_two_records_on_the_gpu() {
    // Rect, offset, sigma, spread and radius.
    type Pair = ([f32; 4], [f32; 2], f32, f32, f32);
    for scale in [1.0_f32, 1.5, 2.0] {
        let lift = Paint::Literal(Color::rgba(255, 255, 255, 70));
        let shade = Paint::Literal(Color::rgba(0, 0, 0, 160));
        let rects: [Pair; 5] = [
            ([10.0, 10.0, 110.0, 56.0], [1.5, 1.5], 1.5, 0.0, 13.0),
            ([120.0, 10.0, 226.0, 56.0], [0.0, 1.0], 0.0, 0.0, 10.0),
            ([10.0, 66.0, 110.0, 110.0], [3.0, -2.5], 3.0, 1.0, 0.0),
            ([120.5, 66.25, 226.0, 110.75], [-2.0, 2.0], 2.5, -0.5, 9.0),
            ([10.0, 120.0, 226.0, 164.0], [6.0, -4.0], 1.0, 0.0, 8.0),
        ];
        let base = || {
            let mut s = scene(236, 170, scale, 0.0, 0.0);
            s.push([Item::Quad(
                quad([4.0, 4.0, 232.0, 166.0], Paint::slot(1)).with_common_flags(flags::SNAP),
            )]);
            s
        };
        let mut paired = base();
        let mut split = base();
        for (rect, offset, sigma, spread, radius) in rects {
            paired.push([Item::Quad(
                QuadRec::inset_shadow_pair(
                    rect,
                    lift,
                    shade,
                    offset,
                    sigma,
                    spread,
                    RowIndex::ZERO,
                )
                .with_radii([radius; 4])
                .with_common_flags(flags::SNAP),
            )]);
            split.push(
                [
                    QuadRec::inset_shadow(rect, lift, offset, sigma, spread, RowIndex::ZERO),
                    QuadRec::inset_shadow(
                        rect,
                        shade,
                        [-offset[0], -offset[1]],
                        sigma,
                        spread,
                        RowIndex::ZERO,
                    ),
                ]
                .map(|q| Item::Quad(q.with_radii([radius; 4]).with_common_flags(flags::SNAP))),
            );
        }
        let one = paired.render();
        let two = split.render();
        let worst = one
            .pixels()
            .zip(two.pixels())
            .flat_map(|(a, b)| a.0.iter().zip(b.0).map(|(x, y)| x.abs_diff(y)))
            .max()
            .unwrap_or(0);
        assert!(
            worst <= 1,
            "pair against two records at {scale}x: worst {worst}"
        );
        // The second shadow is drawn: the shade's cutout, moved up and left,
        // uncovers the first key's right edge, which darkens below the plain
        // ground (its blue channel).
        let ground = base().render();
        let (x, y) = ((108.5 * scale) as u32, (33.0 * scale) as u32);
        assert!(
            one.get_pixel(x, y).0[2] + 8 < ground.get_pixel(x, y).0[2],
            "the shade side draws at {scale}x: {:?} vs {:?}",
            one.get_pixel(x, y).0,
            ground.get_pixel(x, y).0
        );
    }
}

/// A record gives the same pixels whichever quad pipeline draws it, byte
/// for byte. The slim paths (rects soft, hard and sheared, rounded or not,
/// bordered or not, a hairline; outer shadows blurred, sharp and
/// pixel-fixed; a translucent rect over the others) under the root, a
/// turned and a sheared row, drawn by the slim pipeline (every run is slim)
/// and by the full one. Then slim records between gradient and inset ones,
/// each its own run: with every slim block cut out to draw slim
/// (`slim_min` 0), with the short blocks left in the full draw (the
/// default), and all full.
#[test]
fn a_slim_record_draws_the_same_with_either_pipeline() {
    for scale in SCALES {
        let mut slim = scene(260, 200, scale, 0.0, 0.0);
        slim.rows.extend([
            turned_row(scale, scale, 30.0, 150.0 * scale, 10.0 * scale),
            heavy_shear(scale, 0.5, 40.0, 110.0),
        ]);
        let mut items = Vec::new();
        for index in 0..=2 {
            let under = |rect, fill| QuadRec::new(rect, fill, row(index));
            let shadow =
                |rect, fill, sigma, spread| QuadRec::shadow(rect, fill, sigma, spread, row(index));
            items.extend([
                under([4.0, 4.0, 60.0, 40.0], Paint::slot(1)).with_radii([10.0, 2.0, 6.0, 0.0]),
                under([10.3, 46.6, 70.1, 70.2], Paint::slot(4))
                    .with_radii([8.0; 4])
                    .with_border(Paint::slot(3), 3.0),
                under([4.0, 74.0, 64.0, 77.0], Paint::slot(2))
                    .with_border(Paint::slot(1), 1.0)
                    .with_common_flags(flags::SNAP),
                under([66.0, 4.0, 66.4, 60.0], Paint::slot(4)).with_common_flags(flags::SNAP),
                shadow([70.0, 40.0, 100.0, 70.0], Paint::slot(1), 3.0, 1.0).with_radii([6.0; 4]),
                shadow([20.0, 80.0, 50.0, 95.0], Paint::slot(2), 0.1, 0.0),
                shadow([60.0, 80.0, 95.0, 100.0], Paint::slot(2), 2.0, 0.5)
                    .with_common_flags(flags::PIXEL_FIXED),
                under([30.0, 20.0, 90.0, 60.0], Paint::slot(3)).with_radii([4.0; 4]),
            ]);
        }
        slim.push(items.into_iter().map(Item::Quad));
        let (drawn, report) = slim.render_split(SLIM_MIN, true);
        let (full, full_report) = slim.render_split(SLIM_MIN, false);
        assert!(
            report.draws > 0 && report.full_draws == 0,
            "every run is slim at {scale}x: {report:?}"
        );
        assert_eq!(
            full_report.full_draws, full_report.draws,
            "slim off draws every quad full at {scale}x"
        );
        assert!(drawn.pixels().any(|p| p.0[3] > 0), "the scene draws");
        let differ = differing(drawn.as_raw(), full.as_raw());
        assert_eq!(
            differ, 0,
            "slim against full at {scale}x: {differ} pixels differ"
        );

        let mut mixed = scene(260, 120, scale, 0.0, 0.0);
        let lift = Paint::Literal(Color::rgba(255, 255, 255, 70));
        let shade = Paint::Literal(Color::rgba(0, 0, 0, 160));
        for (at, x) in [4.0f32, 64.0, 124.0, 184.0].into_iter().enumerate() {
            let rect = [x, 10.0, x + 52.0, 60.0];
            let quads = [
                QuadRec::shadow(rect, Paint::slot(1), 3.0, 1.0, RowIndex::ZERO)
                    .with_radii([8.0; 4]),
                quad(rect, Paint::slot(4)).with_radii([8.0; 4]),
                quad(rect, Paint::slot(2))
                    .with_radii([8.0; 4])
                    .with_gradient(Paint::slot(3), 90.0 * at as f32),
                quad([x + 6.0, 66.0, x + 46.0, 76.0], Paint::slot(3))
                    .with_border(Paint::slot(1), 1.0),
                QuadRec::inset_shadow_pair(rect, lift, shade, [1.5, 1.5], 1.5, 0.0, RowIndex::ZERO)
                    .with_radii([8.0; 4]),
                quad([x, 82.0, x + 52.0, 110.0], Paint::slot(1)).with_radii([3.0; 4]),
            ];
            // Each record its own run, so each run is one record's class.
            for quad in quads {
                mixed.push([Item::Quad(quad)]);
            }
        }
        let (cut, cut_report) = mixed.render_split(0, true);
        let (kept, kept_report) = mixed.render_split(SLIM_MIN, true);
        let (full, _) = mixed.render_split(SLIM_MIN, false);
        assert!(
            cut_report.full_draws > 0 && cut_report.full_draws < cut_report.draws,
            "the slim blocks cut out draw slim at {scale}x: {cut_report:?}"
        );
        assert_eq!(
            kept_report.full_draws, kept_report.draws,
            "short slim blocks join the full draw at {scale}x: {kept_report:?}"
        );
        for (what, image) in [("cut out", &cut), ("kept", &kept)] {
            let differ = differing(image.as_raw(), full.as_raw());
            assert_eq!(
                differ, 0,
                "slim blocks {what} at {scale}x: {differ} pixels differ"
            );
        }
    }
}

/// The sRGB encode of a linear value (IEC 61966-2-1), in codes (0 to 255).
fn srgb_code(linear: f64) -> f64 {
    let c = linear.clamp(0.0, 1.0);
    255.0
        * if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
}

/// `quad.wgsl`'s gradient dither constants, read from its source: the
/// noise's width in codes (`QUAD_DITHER` is it over 255) and the factor on
/// the slope's `sqrt`.
fn shader_dither_constants() -> (f64, f64) {
    const SOURCE: &str = include_str!("../src/shaders/quad.wgsl");
    let width = SOURCE
        .lines()
        .find_map(|line| line.trim().strip_prefix("const QUAD_DITHER: f32 = "))
        .and_then(|rest| rest.strip_suffix(" / 255.0;"))
        .and_then(|n| n.parse().ok())
        .expect("`const QUAD_DITHER: f32 = <width> / 255.0;` in quad.wgsl");
    let slope = SOURCE
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("let slope = max(vec3(c.a * (1.0 / 12.92)), ")
        })
        .and_then(|rest| rest.strip_suffix(" * sqrt(c.rgb * c.a));"))
        .and_then(|n| n.parse().ok())
        .expect("`max(vec3(c.a * (1.0 / 12.92)), <k> * sqrt(c.rgb * c.a))` in quad.wgsl");
    (width, slope)
}

/// The gradient dither's bound, on the CPU over every straight colour and
/// alpha: `quad.wgsl`'s `quad_dither_gradient` adds its noise in linear
/// light scaled by `max(a / 12.92, 1.9 sqrt(c a))`, and the colour it gives
/// must stay under one sRGB code from the undithered one (what
/// `quad_gradient_dither_full_range` and the snapped-strip scenes hold the
/// GPU to), as the form it replaced (noise added in sRGB, 6 pow) did at
/// +-0.475 of a code; and it must still move a code by more than a third,
/// so it still breaks the bands.
///
/// The sweep runs on the constants the shader states, read from its
/// source, and pins them: the GPU checks hold a pixel to one code, so a
/// slope factor that drifts by less than that passes them unseen. Changing
/// either constant means rerunning this sweep's bounds and the shader
/// comment's (the slope within -17 % and +38 % of the decode's, the noise
/// 0.39 to 0.66 of a code).
#[test]
fn gradient_dither_slope_form_stays_within_a_code() {
    let (width, k) = shader_dither_constants();
    assert!(
        (k - 1.9).abs() < 1e-12,
        "quad.wgsl's dither slope factor is {k}, not 1.9: recheck its bounds"
    );
    assert!(
        (width - 0.95).abs() < 1e-12,
        "quad.wgsl's dither is {width} codes wide, not 0.95: recheck its bounds"
    );
    let dither = width / 255.0;
    let mut most = 0.0_f64;
    let mut least = f64::MAX;
    let mut most_at = (0.0, 0.0);
    for a_step in [255_u32, 200, 128, 64, 16] {
        let alpha = f64::from(a_step) / 255.0;
        // Every straight colour on a grid 16 times finer than 8-bit linear,
        // and the knee (linear 0.0031308) and its neighbours exactly.
        let grid = (0..=4096).map(|i| f64::from(i) / 4096.0);
        let knee = [0.003_130_8, 0.003_13, 0.003_131_5, 0.001_66, 0.0];
        for u in grid.chain(knee) {
            let c = u * alpha;
            for noise in [-0.5, 0.5] {
                let d = noise * dither;
                // As the shader computes it (premultiplied), in f64.
                let slope = (alpha / 12.92).max(k * (c * alpha).sqrt());
                let dithered = (c + d * slope).clamp(0.0, alpha);
                // The visible step: the straight colour's sRGB code moves by
                // this much (an opaque ground shows the premultiplied value
                // divided back by alpha).
                let step = (srgb_code(dithered / alpha) - srgb_code(u)).abs();
                assert!(
                    step < 0.67,
                    "noise {noise} at u {u}, alpha {alpha}: {step} of a code"
                );
                if step > most {
                    most = step;
                    most_at = (u, alpha);
                }
                // Away from the clamp, the dither moves the colour.
                if u > 0.0 && u < 0.99 {
                    least = least.min(step);
                }
            }
        }
    }
    println!("dither slope form: {least:.3} to {most:.3} of a code (worst at {most_at:?})");
    assert!(least > 0.35, "the dither still moves every colour: {least}");
}

/// Gradients across the whole sRGB curve, its knee (linear 0.0031308, about
/// code 10) included, opaque and translucent over a ground, on snapped
/// square strips: every pixel within one code of the undithered oracle
/// (`EXACT`). The dither moves a colour by up to 0.66 of a code at the knee.
#[test]
fn quad_gradient_dither_full_range() {
    check_three_scales(
        "quad_gradient_dither_full_range",
        OracleTolerance::EXACT,
        |scale| {
            let mut s = OracleScene::new(
                (260.0 * scale) as u32,
                (150.0 * scale) as u32,
                root_row(scale, 0.0, 0.0),
                vec![
                    PaletteEntry::from_color(Color::rgb(0x14, 0x16, 0x1a)),
                    PaletteEntry::from_color(Color::rgb(0, 0, 0)),
                    PaletteEntry::from_color(Color::rgb(255, 255, 255)),
                    PaletteEntry::from_color(Color::rgb(24, 26, 30)),
                    PaletteEntry::from_color(Color::rgba(255, 255, 255, 128)),
                    PaletteEntry::from_color(Color::rgba(0, 0, 0, 128)),
                    PaletteEntry::from_color(Color::rgb(30, 90, 200)),
                ],
            );
            let strip = |rect: [f32; 4], from: u16, to: u16, angle: f32| {
                Item::Quad(
                    quad(rect, Paint::slot(from))
                        .with_gradient(Paint::slot(to), angle)
                        .with_common_flags(flags::SNAP),
                )
            };
            s.push([
                Item::Quad(
                    quad([0.0, 0.0, 260.0, 150.0], Paint::slot(0)).with_common_flags(flags::SNAP),
                ),
                // Black to white, across and down.
                strip([4.0, 4.0, 256.0, 34.0], 1, 2, 90.0),
                strip([4.0, 38.0, 64.0, 146.0], 2, 1, 180.0),
                // Black to code 24: the knee and the curve's darkest steps.
                strip([68.0, 38.0, 256.0, 66.0], 1, 3, 90.0),
                // Translucent white to translucent black over the ground.
                strip([68.0, 70.0, 256.0, 104.0], 4, 5, 270.0),
                // A colour to translucent white, on a diagonal.
                strip([68.0, 108.0, 256.0, 146.0], 6, 4, 135.0),
            ]);
            s
        },
    );
}
