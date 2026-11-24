//! Row clips against `kui-oracle`: quads, shadows and lines under a
//! viewport's device box (a Scroll row's `params`), at 1x and 2x, in the
//! cases of `common::clip_rows`: a box whose edges fall a fraction into
//! pixels, a scrolled viewport (its content moves, its box does not), a
//! viewport inside another (the boxes intersected), a viewport under a
//! turned row, two viewports that share no point, and a box away from
//! every record. Records sit on the clipped row and on a row turned under
//! it, and cross the box's edges.
//!
//! Each clipped frame matches the oracle's under its kind's tolerance, and
//! each of its texels is the open frame's (the same scene with no
//! viewport) times the pixel's share of the box: the clip changes no pixel
//! wholly inside the box, scales each pixel it crosses by the area inside
//! (to the byte), and leaves every pixel outside clear. Needs the Metal
//! adapter; never skipped.

mod common;

use common::{
    CLIPS, Clip, OracleScene, assert_cut, clip_rows, clip_targets, resolve_rows, root_row,
};
use kui_oracle::{Item, OracleReport, OracleTolerance};
use kui_records::{LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex, flags};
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

/// A 100 x 64 point scene at `scale` on [`clip_rows`]: `items` takes the
/// rows [`clip_targets`] names.
fn scene(
    scale: f32,
    clip: Clip,
    cut: bool,
    items: &dyn Fn([RowIndex; 2]) -> Vec<Item>,
) -> OracleScene {
    let mut scene = OracleScene::new(
        (100.0 * scale) as u32,
        (64.0 * scale) as u32,
        root_row(scale, 0.0, 0.0),
        palette(),
    );
    scene.rows.extend(clip_rows(clip, cut));
    scene.push(items(clip_targets(clip)));
    scene
}

/// `items` at each scale and clip: the clipped frame against the oracle's
/// under `tolerance` and against the open frame cut by the box.
fn clipped(name: &str, tolerance: OracleTolerance, items: &dyn Fn([RowIndex; 2]) -> Vec<Item>) {
    let mut all = OracleReport {
        passed: true,
        ..OracleReport::default()
    };
    for scale in SCALES {
        for clip in CLIPS {
            let label = format!("{name}, {clip:?} at {scale}x");
            let cut = scene(scale, clip, true, items);
            let frame = cut.render();
            let open = scene(scale, clip, false, items).render();
            let oracle = cut.oracle();
            let report = oracle.compare(&frame, tolerance);
            println!("{label}: {report}");
            all.merge(&report);
            assert_eq!(
                oracle.image().pixels().any(|p| p.0[3] > 0),
                clip.draws(),
                "{label}: the oracle's frame"
            );
            let clip_box = resolve_rows(&cut.rows)[3].clip_box;
            assert_cut(&label, &open, &frame, clip_box, clip.draws());
        }
    }
    println!("{name}, every case: {all}");
    assert!(all.passed, "{name}: {all}");
}

#[test]
fn quads_are_cut_to_their_rows_clip() {
    clipped("clipped quads", OracleTolerance::SDF_EDGES, &|[
        plain,
        turned,
    ]| {
        let quad = |rect, fill, row| QuadRec::new(rect, Paint::slot(fill), row);
        [
            // Across the left, top and bottom edges; wholly inside; wholly
            // outside; turned across the right edge.
            quad([4.0, 14.0, 30.0, 30.0], 1, plain).with_radii([4.0; 4]),
            quad([36.0, 4.0, 60.0, 20.0], 2, plain)
                .with_radii([3.0; 4])
                .with_border(Paint::slot(1), 2.5),
            quad([40.0, 44.0, 64.0, 58.0], 3, plain).with_common_flags(flags::SNAP),
            quad([20.0, 36.0, 30.0, 46.0], 2, plain),
            quad([92.0, 55.0, 98.0, 62.0], 1, plain),
            quad([-12.0, -8.0, 8.0, 8.0], 1, turned).with_radii([2.0; 4]),
        ]
        .map(Item::Quad)
        .to_vec()
    });
}

#[test]
fn shadows_are_cut_to_their_rows_clip() {
    clipped("clipped shadows", OracleTolerance::SHADOW, &|[
        plain,
        turned,
    ]| {
        let shadow = |rect, sigma, row| QuadRec::shadow(rect, Paint::slot(1), sigma, 0.0, row);
        [
            shadow([2.0, 16.0, 26.0, 32.0], 3.0, plain),
            shadow([44.0, 2.0, 70.0, 18.0], 2.0, plain).with_radii([4.0; 4]),
            shadow([36.0, 47.0, 58.0, 60.0], 1.5, plain),
            shadow([-8.0, -6.0, 10.0, 6.0], 2.5, turned),
        ]
        .map(Item::Quad)
        .to_vec()
    });
}

#[test]
fn lines_are_cut_to_their_rows_clip() {
    clipped("clipped lines", OracleTolerance::LINE_ENDS, &|[
        plain,
        turned,
    ]| {
        let line =
            |a, b, width, cap, row| LineRec::new(a, b, width, Paint::slot(1), row).with_cap(cap);
        [
            line([2.0, 50.0], [30.0, 20.0], 2.0, LineCap::Round, plain),
            line([62.0, 44.0], [96.0, 44.0], 3.0, LineCap::Square, plain),
            line([50.0, 2.0], [50.0, 24.0], 1.5, LineCap::Butt, plain),
            line([20.0, 47.0], [70.0, 61.0], 2.0, LineCap::Butt, plain).with_dash(1),
            line([-10.0, 0.0], [10.0, 0.0], 2.5, LineCap::Round, turned),
        ]
        .map(Item::Line)
        .to_vec()
    });
}
