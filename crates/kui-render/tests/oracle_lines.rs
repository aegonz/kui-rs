//! Lines against tiny-skia through `kui-oracle`: widths, caps, snapping,
//! pixel-fixed widths, dashes, and turned and stretched rows. Every scene
//! runs at 1x and 2x (and the pixel-fixed one at 0.37x and 3.1x too). Needs
//! the Metal adapter; never skipped.

mod common;

use common::{OracleScene, differing, root_row, turned_row};
use kui_oracle::{Item, OracleReport, OracleTolerance};
use kui_records::{LineCap, LineRec, Paint, PaletteEntry, RowIndex, RowKind, RowLocal, flags};
use kui_types::Color;

const SCALES: [f32; 2] = [1.0, 2.0];

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(0, 0, 0),
        Color::rgb(30, 90, 200),
        Color::rgb(250, 200, 10),
        Color::rgba(200, 40, 160, 160),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

fn scene(width: u32, height: u32, scale: f32) -> OracleScene {
    OracleScene::new(
        (width as f32 * scale).ceil() as u32,
        (height as f32 * scale).ceil() as u32,
        root_row(scale, 0.0, 0.0),
        palette(),
    )
}

fn line(a: [f32; 2], b: [f32; 2], width: f32, cap: LineCap) -> LineRec {
    LineRec::new(a, b, width, Paint::slot(1), RowIndex::ZERO).with_cap(cap)
}

fn check(
    name: &str,
    tolerance: OracleTolerance,
    scales: &[f32],
    scenes: impl Fn(f32) -> OracleScene,
) {
    let mut all = OracleReport {
        passed: true,
        ..OracleReport::default()
    };
    for &scale in scales {
        let report = scenes(scale).compare(&format!("{name} at {scale}x"), tolerance);
        all.merge(&report);
    }
    println!("{name}, every scale: {all}");
    assert!(all.passed, "{name}: {all}");
}

#[test]
fn line_f45_two_point_horizontal() {
    for scale in SCALES {
        let mut scene = scene(130, 40, scale);
        scene.push([Item::Line(line(
            [10.0, 20.0],
            [110.0, 20.0],
            10.0,
            LineCap::Butt,
        ))]);
        let frame = scene.render();
        let solid = [30, 90, 200, 255];
        let full = frame.pixels().filter(|p| p.0 == solid).count();
        let drawn = frame.pixels().filter(|p| p.0[3] > 0).count();
        let side = scale as usize;
        assert_eq!(
            (full, drawn),
            (100 * 10 * side * side, 100 * 10 * side * side),
            "at {scale}x the line covers exactly its 100 x 10 pixels"
        );
        let report = scene.oracle().compare(&frame, OracleTolerance::EXACT);
        assert!(report.passed, "at {scale}x: {report}");
    }
}

#[test]
fn line_axis_and_pixel_ends() {
    check(
        "line_axis_and_pixel_ends",
        OracleTolerance::LINE_EDGES,
        &SCALES,
        |scale| {
            let mut scene = scene(160, 120, scale);
            let mut items = Vec::new();
            for (index, width) in [1.0, 2.0, 3.0, 1.5, 2.5, 6.0, 0.6].into_iter().enumerate() {
                let y = 8.0 + index as f32 * 9.0 + 0.3;
                items.push(line([10.0, y], [70.0, y], width, LineCap::Butt));
                let x = 90.0 + index as f32 * 9.0 + 0.7;
                items.push(line([x, 5.0], [x, 60.0], width, LineCap::Butt));
            }
            // Square caps whose ends still land on pixel edges.
            items.push(line([11.0, 80.0], [69.0, 80.0], 2.0, LineCap::Square));
            items.push(line([150.0, 71.0], [150.0, 115.0], 4.0, LineCap::Square));
            // Snapped: whole-pixel widths, centred on pixel centres or edges.
            for (index, width) in [1.0, 2.0, 3.0, 1.4].into_iter().enumerate() {
                let y = 90.0 + index as f32 * 7.0 + 0.4;
                items.push(
                    line([10.2, y], [80.7, y], width, LineCap::Butt).with_common_flags(flags::SNAP),
                );
                let x = 100.0 + index as f32 * 9.0 + 0.6;
                items.push(
                    line([x, 70.3], [x, 118.6], width, LineCap::Butt)
                        .with_common_flags(flags::SNAP),
                );
            }
            scene.push(items.into_iter().map(Item::Line));
            scene
        },
    );
}

/// Segments fanning out at angles that are not multiples of 45 degrees, from
/// off-grid starts, with widths from a hairline to 6.
fn diagonals(scale: f32, cap: LineCap) -> OracleScene {
    let mut scene = scene(200, 150, scale);
    let mut items = Vec::new();
    let widths = [0.7, 1.0, 1.6, 2.3, 3.0, 4.5, 6.0];
    for (index, degrees) in [3.0f32, 17.0, 30.0, 45.0, 52.5, 71.0, 88.0, 112.0, 151.0]
        .into_iter()
        .enumerate()
    {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let start = [
            12.37 + index as f32 * 19.1,
            20.61 + (index % 3) as f32 * 2.3,
        ];
        let length = 60.0 + index as f32 * 3.7;
        let end = [start[0] + cos * length * 0.4, start[1] + sin * length];
        let width = widths[index % widths.len()];
        items.push(Item::Line(line(start, end, width, cap)));
    }
    scene.push(items);
    scene
}

#[test]
fn line_diagonal_and_off_grid_ends() {
    for cap in [LineCap::Butt, LineCap::Square] {
        check(
            &format!("line_diagonal_and_off_grid_ends ({cap:?})"),
            OracleTolerance::LINE_ENDS,
            &SCALES,
            |scale| diagonals(scale, cap),
        );
    }
}

#[test]
fn line_pixel_fixed_under_scale() {
    // The same pixel-fixed 3 px line under each row scale: its device width
    // stays 3, so the summed coverage down one column is 3.
    for scale in [0.37, 1.0, 2.0, 3.1] {
        // The target is 100 x 60 device pixels whatever the scale.
        let mut scene = OracleScene::new(100, 60, root_row(scale, 0.0, 0.0), palette());
        let local = |v: f32| v / scale;
        scene.push([Item::Line(
            line(
                [local(10.0), local(20.3)],
                [local(90.0), local(20.3)],
                3.0,
                LineCap::Butt,
            )
            .with_common_flags(flags::PIXEL_FIXED),
        )]);
        let frame = scene.render();
        let column: f32 = (0..frame.height())
            .map(|y| f32::from(frame.get_pixel(50, y).0[3]) / 255.0)
            .sum();
        assert!(
            (column - 3.0).abs() < 0.02,
            "at {scale}x the device width is {column}, not 3"
        );
        let report = scene.oracle().compare(&frame, OracleTolerance::LINE_EDGES);
        println!("line_pixel_fixed_under_scale at {scale}x: {report}");
        assert!(report.passed, "at {scale}x: {report}");
    }
}

#[test]
fn line_caps_and_dashes() {
    // Axis-aligned dashes whose ends land on pixel edges (butt and square
    // caps, widths of whole pixels, dash lengths whole too): LINE_EDGES.
    check(
        "line_caps_and_dashes (on pixel edges)",
        OracleTolerance::LINE_EDGES,
        &SCALES,
        |scale| {
            let mut scene = scene(180, 100, scale);
            let mut items = Vec::new();
            for (row, cap) in [LineCap::Butt, LineCap::Square].into_iter().enumerate() {
                for dash in 0..4u8 {
                    let y = 10.0 + (row * 4 + usize::from(dash)) as f32 * 10.0;
                    items.push(Item::Line(
                        line([10.0, y], [170.0, y], 2.0, cap).with_dash(dash),
                    ));
                }
            }
            scene.push(items);
            scene
        },
    );
    // Round caps, and dashes at an angle: LINE_ENDS.
    check(
        "line_caps_and_dashes (round and angled)",
        OracleTolerance::LINE_ENDS,
        &SCALES,
        |scale| {
            let mut scene = scene(180, 152, scale);
            let mut items = Vec::new();
            // Round dots and round-capped lines under a pixel wide, at
            // eight fractional offsets: each covers less than its half
            // planes.
            for i in 0..8 {
                let f = i as f32 * 0.125 + 0.06;
                let x = 10.0 + i as f32 * 8.0 + f;
                let (y, dot) = (141.0 + f, 0.6);
                items.push(Item::Line(line([x, y], [x, y], dot, LineCap::Round)));
                items.push(Item::Line(line(
                    [x + 70.0, 144.0 - f],
                    [x + 73.5, 145.2 - f],
                    0.7,
                    LineCap::Round,
                )));
            }
            for dash in 0..4u8 {
                let y = 10.3 + f32::from(dash) * 11.0;
                items.push(Item::Line(
                    line([10.4, y], [170.2, y], 3.0, LineCap::Round).with_dash(dash),
                ));
            }
            for (index, cap) in [LineCap::Butt, LineCap::Square, LineCap::Round]
                .into_iter()
                .enumerate()
            {
                for dash in 1..4u8 {
                    let x = 10.0 + (index * 3 + usize::from(dash) - 1) as f32 * 18.3;
                    items.push(Item::Line(
                        line([x, 60.2], [x + 14.0, 132.7], 2.5, cap).with_dash(dash),
                    ));
                }
            }
            // A line whose ends meet draws its cap: nothing, a square, a disc.
            items.push(Item::Line(line(
                [20.0, 50.0],
                [20.0, 50.0],
                6.0,
                LineCap::Butt,
            )));
            items.push(Item::Line(line(
                [40.5, 50.5],
                [40.5, 50.5],
                6.0,
                LineCap::Square,
            )));
            items.push(Item::Line(line(
                [60.3, 50.2],
                [60.3, 50.2],
                6.0,
                LineCap::Round,
            )));
            scene.push(items);
            scene
        },
    );
}

#[test]
fn line_turned_and_stretched() {
    // Lines without PIXEL_FIXED under a stretched row and a turned one: the
    // stroke is the local stroke mapped by the row (the covectors through
    // the inverse affine). Under the stretch, the snapped horizontal and
    // vertical lines take the width the row gives them across, rounded.
    check(
        "line_turned_and_stretched",
        OracleTolerance::LINE_ENDS,
        &SCALES,
        |scale| {
            let mut scene = scene(260, 110, scale);
            scene.rows.extend([
                turned_row(2.0 * scale, 1.25 * scale, 0.0, 10.0 * scale, 10.0 * scale),
                turned_row(1.5 * scale, scale, 30.0, 170.0 * scale, 10.0 * scale),
            ]);
            let mut items = Vec::new();
            for index in 1..=2 {
                let row = RowIndex::new(index).expect("a small index");
                let under = |a, b, width, cap| {
                    Item::Line(LineRec::new(a, b, width, Paint::slot(1), row).with_cap(cap))
                };
                items.extend([
                    under([2.3, 3.1], [55.7, 20.4], 2.0, LineCap::Butt),
                    under([4.0, 25.2], [40.3, 37.9], 1.5, LineCap::Square),
                    under([45.1, 5.3], [58.2, 34.6], 3.0, LineCap::Round),
                ]);
                let dashed = LineRec::new([3.3, 14.0], [57.0, 14.0], 1.5, Paint::slot(3), row);
                items.push(Item::Line(dashed.with_dash(1)));
                for (a, b, width) in [
                    ([6.0, 30.0], [30.0, 30.0], 1.5),
                    ([50.0, 22.0], [50.0, 39.0], 2.0),
                ] {
                    let snapped = LineRec::new(a, b, width, Paint::slot(2), row)
                        .with_common_flags(flags::SNAP);
                    items.push(Item::Line(snapped));
                }
            }
            scene.push(items);
            scene
        },
    );
}

/// F-231: the same lines under rows that turn and then stretch one axis,
/// whose columns are not perpendicular (at about 32 and 63 degrees), and
/// under a pure shear (x on the device's x, y slanted): the stroke is still
/// the local stroke mapped by the row. Snapped lines draw unsnapped under
/// the first two, the rows' axes being off the device's; under the shear a
/// line along local x lies on the device's x and snaps.
#[test]
fn line_turned_then_stretched() {
    let sheared = |sx: f32, sy: f32, degrees: f32, dx: f32, dy: f32| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        RowLocal::new(None, RowKind::Affine).with_affine([
            [cos * sx, sin * sy],
            [-sin * sx, cos * sy],
            [dx, dy],
        ])
    };
    check(
        "line_turned_then_stretched",
        OracleTolerance::LINE_ENDS,
        &SCALES,
        |scale| {
            let mut scene = scene(260, 150, scale);
            scene.rows.extend([
                sheared(2.0 * scale, 0.5 * scale, 30.0, 40.0 * scale, 10.0 * scale),
                sheared(0.6 * scale, 1.8 * scale, -25.0, 180.0 * scale, 50.0 * scale),
                RowLocal::new(None, RowKind::Affine).with_affine([
                    [scale, 0.0],
                    [0.5 * scale, scale],
                    [20.0 * scale, 90.0 * scale],
                ]),
            ]);
            let mut items = Vec::new();
            for index in 1..=3 {
                let row = RowIndex::new(index).expect("a small index");
                let under = |a, b, width, cap| {
                    Item::Line(LineRec::new(a, b, width, Paint::slot(1), row).with_cap(cap))
                };
                items.extend([
                    under([2.3, 3.1], [55.7, 20.4], 2.0, LineCap::Butt),
                    under([4.0, 25.2], [40.3, 37.9], 1.5, LineCap::Square),
                    under([45.1, 5.3], [58.2, 34.6], 3.0, LineCap::Round),
                ]);
                let dashed = LineRec::new([3.3, 14.0], [57.0, 14.0], 1.5, Paint::slot(3), row);
                items.push(Item::Line(dashed.with_dash(1)));
                for (a, b, width) in [
                    ([6.0, 30.0], [30.0, 30.0], 1.5),
                    ([50.0, 22.0], [50.0, 39.0], 2.0),
                ] {
                    let snapped = LineRec::new(a, b, width, Paint::slot(2), row)
                        .with_common_flags(flags::SNAP);
                    items.push(Item::Line(snapped));
                }
            }
            scene.push(items);
            scene
        },
    );
}

#[test]
fn line_snapped_caps_under_a_one_axis_stretch() {
    // Snapped lines with every cap under rows stretched a quarter along and
    // 4 across (and the other way): 8 px across, so half the snapped width
    // reaches past what the footprint holds along the line (the local half
    // width a quarter as long, plus a pixel). The cap is clamped to it and
    // the frame squashed along, a round cap becoming an ellipse; dashes
    // keep their device lengths. The shader and the oracle squash alike.
    check(
        "line_snapped_caps_under_a_one_axis_stretch",
        OracleTolerance::LINE_ENDS,
        &SCALES,
        |scale| {
            let mut scene = scene(240, 200, scale);
            scene.rows.extend([
                turned_row(0.25 * scale, 4.0 * scale, 0.0, 10.0 * scale, 10.0 * scale),
                turned_row(4.0 * scale, 0.25 * scale, 0.0, 130.0 * scale, 10.0 * scale),
            ]);
            let mut items = Vec::new();
            let (one, two) = (
                RowIndex::new(1).expect("small"),
                RowIndex::new(2).expect("small"),
            );
            for (k, cap) in [LineCap::Butt, LineCap::Square, LineCap::Round]
                .into_iter()
                .enumerate()
            {
                let snapped = |a, b, row, dash: u8| {
                    LineRec::new(a, b, 2.0, Paint::slot(1), row)
                        .with_cap(cap)
                        .with_dash(dash)
                        .with_common_flags(flags::SNAP)
                };
                let k = k as f32;
                // Horizontal under row 1, vertical under row 2, then dashed.
                items.push(Item::Line(snapped(
                    [40.0, 3.0 + 6.0 * k],
                    [300.0, 3.0 + 6.0 * k],
                    one,
                    0,
                )));
                items.push(Item::Line(snapped(
                    [2.0 + 5.0 * k, 40.0],
                    [2.0 + 5.0 * k, 600.0],
                    two,
                    0,
                )));
                items.push(Item::Line(snapped(
                    [60.0, 22.0 + 6.0 * k],
                    [500.0, 22.0 + 6.0 * k],
                    one,
                    1,
                )));
                items.push(Item::Line(snapped(
                    [17.0 + 4.0 * k, 60.0],
                    [17.0 + 4.0 * k, 700.0],
                    two,
                    3,
                )));
            }
            scene.push(items);
            scene
        },
    );
}

/// A loss of the slabs' contents takes the dash table with them: the FULL
/// delta that rebuilds the window writes it again, so dashed lines draw as
/// they did before the loss.
/// `LINE_SNAP_ON_SCALE` (a text decoration's lines): in a 2x window, a
/// snapped line snaps under a row on the window's scale, translated by any
/// fraction, and draws as an unsnapped line under a row off it (a 1.1x
/// zoom), where its glyphs do not snap either.
#[test]
fn a_decoration_line_snaps_only_on_scale() {
    const SCALE: f32 = 2.0;
    let decoration = |a, b, width, row, flags: u32| {
        LineRec::new(a, b, width, Paint::slot(1), row)
            .with_common_flags(flags & flags::SNAP)
            .with_line_flags(flags)
    };
    let draw = |row: RowLocal, flags: u32| {
        let mut scene = scene(70, 40, SCALE);
        scene.scale = SCALE;
        scene.rows[0] = row;
        scene.push(
            [([5.2, 10.3], 1.0), ([5.2, 20.6], 2.0), ([5.2, 30.45], 1.5)].map(|(a, width)| {
                Item::Line(decoration(a, [60.7, a[1]], width, RowIndex::ZERO, flags))
            }),
        );
        scene
    };
    let on_scale = flags::SNAP | flags::LINE_SNAP_ON_SCALE;
    for (name, row) in [
        ("on scale", root_row(SCALE, 0.0, 0.0)),
        ("on scale, translated", root_row(SCALE, 3.37, 5.5)),
        (
            "zoomed",
            turned_row(1.1 * SCALE, 1.1 * SCALE, 0.0, 3.0, 5.0),
        ),
    ] {
        let scene = draw(row, on_scale);
        let report = scene.compare(name, OracleTolerance::LINE_EDGES);
        assert!(report.passed, "{name}: {report}");
        // On scale it draws as a snapped line; off it, as a plain one.
        let like = if name == "zoomed" { 0 } else { flags::SNAP };
        let differ = differing(scene.render().as_raw(), draw(row, like).render().as_raw());
        assert_eq!(
            differ, 0,
            "{name}: {differ} pixels differ from the line it should be"
        );
    }
}

/// `LINE_BASELINE` (a hairline decoration): the line hangs from a baseline
/// that snaps as a glyph origin does (`floor(y + 0.5)` on the device), at
/// its exact device distance below it and its exact width, unrounded. Under
/// a root translated by 7.49, 7.5 and 7.51 device pixels the baseline
/// (40 px down) goes to rows 47, 48 and 48, and the hairline's ink with it.
#[test]
fn a_hairline_hangs_from_its_snapped_baseline() {
    const SCALE: f32 = 2.0;
    const CENTRE: f32 = 1.4169;
    const WIDTH: f32 = 0.3174;
    for (dy, baseline) in [(7.49, 47.0), (7.5, 48.0), (7.51, 48.0)] {
        let mut scene = scene(70, 40, SCALE);
        scene.scale = SCALE;
        scene.rows[0] = root_row(SCALE, 0.0, dy);
        let hairline = LineRec::new(
            [5.0, 20.0],
            [60.0, 20.0 + CENTRE],
            WIDTH,
            Paint::slot(1),
            RowIndex::ZERO,
        )
        .with_common_flags(flags::SNAP)
        .with_line_flags(flags::LINE_SNAP_ON_SCALE | flags::LINE_BASELINE);
        scene.push([Item::Line(hairline)]);
        let name = format!("a hairline under a {dy} px translation");
        let report = scene.compare(&name, OracleTolerance::LINE_EDGES);
        assert!(report.passed, "{name}: {report}");
        // Each row of one column covers what the exact stroke, hung below
        // the snapped baseline, covers of it: no width snap.
        let frame = scene.render();
        let centre = baseline + CENTRE * SCALE;
        let (top, bottom) = (centre - WIDTH * SCALE / 2.0, centre + WIDTH * SCALE / 2.0);
        for y in 0..frame.height() {
            let alpha = f32::from(frame.get_pixel(60, y).0[3]) / 255.0;
            let covered = (bottom.min(y as f32 + 1.0) - top.max(y as f32)).max(0.0);
            assert!(
                (alpha - covered).abs() < 0.01,
                "{name}: row {y} covers {alpha}, not {covered}"
            );
        }
    }
}

#[test]
fn a_content_loss_rewrites_the_dash_table() {
    let mut scene = scene(180, 60, 1.0);
    scene.push((0..4u8).map(|dash| {
        let y = 10.0 + f32::from(dash) * 12.0;
        Item::Line(line([10.0, y], [170.0, y], 3.0, LineCap::Butt).with_dash(dash))
    }));
    let shared = common::shared();
    let (mut window, target, _) = scene.drawn();
    let picture = target.read_pixels(&shared);
    window.simulate_content_loss();
    window.apply(&scene.full());
    let frame = window.render_full(&target);
    assert_eq!(
        common::differing(&target.read_pixels(&shared), &picture),
        0,
        "the dashes draw as before the loss"
    );
    assert_eq!(frame.dash_bytes, 4096, "the table is written again");
    let next = window.render_full(&target);
    assert_eq!(next.dash_bytes, 0, "and only once");
}
