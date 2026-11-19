//! What moving must not change: a scene shifted by whole device pixels
//! draws the same pixels shifted, and a row that moves re-uploads no
//! record. At 1x and 2x. Needs the Metal adapter; never skipped.

mod common;

use common::{OracleScene, root_row};
use image::RgbaImage;
use kui_oracle::{Item, OracleTolerance};
use kui_records::{FrameDelta, LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex, flags};
use kui_types::Color;

const SCALES: [f32; 2] = [1.0, 2.0];

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(0, 0, 0),
        Color::rgb(30, 90, 200),
        Color::rgb(250, 200, 10),
        Color::rgba(200, 40, 160, 140),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

/// Rounded and bordered quads with small corners, and lines at angles, on
/// dyadic coordinates (multiples of 1/8) so that every shift is exact
/// arithmetic.
fn items(row: RowIndex) -> Vec<Item> {
    let quad = |rect, radii, fill| Item::Quad(QuadRec::new(rect, fill, row).with_radii(radii));
    let mut items = vec![
        quad(
            [4.125, 5.5, 30.75, 22.25],
            [3.0, 1.5, 6.0, 0.75],
            Paint::slot(1),
        ),
        quad([34.375, 4.875, 36.625, 7.25], [1.0; 4], Paint::slot(2)),
        quad(
            [40.5, 6.25, 70.125, 30.0],
            [12.0, 0.0, 4.5, 2.0],
            Paint::slot(3),
        ),
        quad([8.25, 28.625, 44.0, 52.5], [5.0; 4], Paint::slot(2)),
    ];
    if let Some(Item::Quad(bordered)) = items.pop() {
        items.push(Item::Quad(bordered.with_border(Paint::slot(1), 1.75)));
    }
    for (index, end) in [[60.375, 50.5], [52.0, 58.625], [75.25, 40.125]]
        .into_iter()
        .enumerate()
    {
        let cap = [LineCap::Butt, LineCap::Square, LineCap::Round][index];
        let line = LineRec::new([48.5, 34.25], end, 1.5 + index as f32, Paint::slot(1), row);
        items.push(Item::Line(line.with_cap(cap)));
    }
    items
}

/// The frame of `items` drawn under a root row shifted by `shift` device
/// pixels.
fn frame(scale: f32, shift: [f32; 2]) -> RgbaImage {
    let mut scene = OracleScene::new(
        (90.0 * scale) as u32,
        (70.0 * scale) as u32,
        root_row(scale, shift[0], shift[1]),
        palette(),
    );
    scene.push(items(RowIndex::ZERO));
    scene.render()
}

/// Pixels of `moved` that are not `base`'s moved by `shift`, over the
/// region both frames hold.
fn moved_differences(base: &RgbaImage, moved: &RgbaImage, shift: [u32; 2]) -> usize {
    let (width, height) = base.dimensions();
    let mut differences = 0;
    for y in 0..height - shift[1] {
        for x in 0..width - shift[0] {
            if base.get_pixel(x, y) != moved.get_pixel(x + shift[0], y + shift[1]) {
                differences += 1;
            }
        }
    }
    differences
}

#[test]
fn quad_translation_invariance() {
    for scale in SCALES {
        let base = frame(scale, [0.0, 0.0]);
        assert!(base.pixels().any(|p| p.0[3] > 0), "the scene draws");
        for shift in [[1, 0], [0, 2], [3, 3], [1, 2]] {
            let moved = frame(scale, shift.map(|v| v as f32));
            assert_eq!(
                moved_differences(&base, &moved, shift),
                0,
                "at {scale}x a shift of {shift:?} px changed pixels"
            );
            // The positive control: unshifted, the frames do differ.
            assert!(
                moved_differences(&base, &moved, [0, 0]) > 0,
                "at {scale}x the shift of {shift:?} moved nothing"
            );
        }
    }
}

#[test]
fn rows_move_without_rewrite() {
    for scale in SCALES {
        // Everything under row 1, a root row the second frame moves.
        let mut scene = OracleScene::new(
            (90.0 * scale) as u32,
            (70.0 * scale) as u32,
            root_row(scale, 0.0, 0.0),
            palette(),
        );
        scene.rows.push(root_row(scale, 0.0, 0.0));
        let row = RowIndex::new(1).expect("a small index");
        scene.push(items(row));
        scene.push([Item::Quad(
            QuadRec::new([60.0, 50.0, 80.0, 60.0], Paint::slot(2), row)
                .with_common_flags(flags::SNAP),
        )]);
        let (mut window, target, first) = scene.drawn();
        assert!(
            first.record_bytes > 0,
            "the first frame uploads its records"
        );
        let shared = common::shared();
        let before = common::read_image(&shared, &target);

        scene.rows[1] = root_row(scale, 5.0, -3.0);
        let mut delta = FrameDelta::new();
        scene.write_row(&mut delta, 1);
        let report = window.apply(&delta);
        window.render_full(&target);
        let after = common::read_image(&shared, &target);
        assert_eq!(report.record_bytes, 0, "a moved row rewrites no record");
        assert!(report.row_bytes > 0, "the moved row is uploaded");
        assert!(
            common::differing(before.as_raw(), after.as_raw()) > 0,
            "at {scale}x the pixels moved"
        );
        let oracle = scene.oracle().compare(&after, OracleTolerance::SDF_EDGES);
        println!("rows_move_without_rewrite at {scale}x: {oracle}");
        assert!(oracle.passed, "at {scale}x the moved frame: {oracle}");
    }
}
