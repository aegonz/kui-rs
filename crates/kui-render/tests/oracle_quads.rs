//! Quads against tiny-skia through `kui-oracle`: radii, borders, snapping,
//! shadows, and painter's order with lines. Every scene runs at 1x and 2x.
//! Needs the Metal adapter; never skipped.

mod common;

use common::{OracleScene, root_row};
use kui_oracle::{Item, OracleReport, OracleTolerance};
use kui_records::{LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex, flags};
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
            ]
            .map(Item::Quad),
        );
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

#[test]
fn quad_shadow() {
    check("quad_shadow", OracleTolerance::SHADOW, |scale| {
        let mut scene = scene(200, 140, scale, 0.0, 0.0);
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
            ]
            .map(Item::Quad),
        );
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
