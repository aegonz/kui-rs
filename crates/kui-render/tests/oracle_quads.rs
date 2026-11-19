//! Quads against tiny-skia through `kui-oracle`: radii, borders, snapping,
//! shadows, turned and stretched rows, and painter's order with lines.
//! Every scene runs at 1x and 2x. Needs the Metal adapter; never skipped.

mod common;

use common::{OracleScene, quarter_turn_row, root_row, turned_row};
use kui_oracle::{Item, OracleReport, OracleTolerance};
use kui_records::{Footprint, LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex, flags};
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
