//! The pixels a series' strip reaches, counted on a device whose series
//! pipelines add a fixed quarter of red at each fragment in place of the
//! ink ([`DeviceOptions::series_cover`]). Every pixel the strip's triangles
//! cover runs a fragment, ink or none, so these tests pin what no picture
//! shows. A strip covers every pixel the oracle inks, none twice (an area's
//! columns and its solid quad among them), and it hugs its line's ink (a
//! sparse, steep line's strip is not as tall as each whole segment at every
//! column edge). The pictures themselves stay the oracle's. Needs the Metal
//! adapter; never skipped.

mod common;

use std::sync::{Arc, OnceLock};

use common::{OracleScene, read_image, root_row};
use image::RgbaImage;
use kui_oracle::{Item, OracleTolerance};
use kui_records::{Paint, PaletteEntry, RowIndex, RowKind, RowLocal, SeriesDrawRec};
use kui_render::{DeviceOptions, DeviceShared};
use kui_types::Color;

/// Lines with no gap: `oracle_series`' bar for them.
const LINES: OracleTolerance = OracleTolerance {
    interior: 24,
    edge: 24,
    edge_outliers: 0,
    edge_mean: 1.0,
};

/// Near-vertical segments under a pixel apart: [`LINES`], but for the
/// joins, where the fragment's eight pieces a column ink a few pixels past
/// the oracle's: measured on Apple M4 Pro at worst 31 levels, mean 0.10,
/// with room for another GPU's arithmetic.
const STEEP: OracleTolerance = OracleTolerance {
    edge: 40,
    edge_mean: 0.5,
    ..LINES
};

/// Areas, tighter than `oracle_series`' bar for them: exact inside, and at
/// the edges measured at worst 32 levels where one crosses its baseline
/// (29 on the last pixel of one that ends on that pixel's left edge), mean
/// 0.17.
const AREAS: OracleTolerance = OracleTolerance {
    interior: 0,
    ..STEEP
};

/// FNV-1a over the renderer's frame of `scene`: printed, so a change that
/// means to move only the strip shows the same frame before and after.
fn frame_hash(scene: &OracleScene) -> u64 {
    scene
        .render()
        .as_raw()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        })
}

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(0, 0, 0),
        Color::rgb(30, 90, 200),
        Color::rgb(250, 200, 10),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

/// The device whose series pipelines count fragments.
fn cover_device() -> Arc<DeviceShared> {
    static DEVICE: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(DEVICE.get_or_init(|| {
        common::device(&DeviceOptions {
            series_cover: true,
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

/// `scene` drawn on the counting device: each pixel's fragments.
fn counted(scene: &OracleScene) -> Vec<u8> {
    let device = cover_device();
    let (mut window, target) = common::window(&device, scene.width, scene.height);
    window.set_scale(scene.scale);
    window.apply(&scene.full());
    window.render_full(&target);
    counts(&read_image(&device, &target))
}

/// A plot row over `rect` whose points are the root's units.
fn flat_plot(scene: &mut OracleScene, rect: [f32; 4]) -> usize {
    let mut row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip).with_affine([
        [1.0, 0.0],
        [0.0, 1.0],
        [0.0, 0.0],
    ]);
    row.params = rect;
    scene.rows.push(row);
    scene.rows.len() - 1
}

/// The chunks of 16 columns a plot `px` wide holds.
fn chunks(px: u32) -> std::ops::Range<u32> {
    0..((px as f32 + 1.0) / 16.0).ceil() as u32
}

/// `points` over a plot `px` x `height` at (0, 0), scale 1, each of
/// `chunks` drawn by `draw` (its chunk, its plot row).
fn series_scene(
    [px, height]: [u32; 2],
    chunks: std::ops::Range<u32>,
    points: Vec<[f32; 2]>,
    draw: impl Fn(u32, RowIndex) -> SeriesDrawRec,
) -> OracleScene {
    let mut scene = OracleScene::new(px, height, root_row(1.0, 0.0, 0.0), palette());
    let plot = flat_plot(&mut scene, [0.0, 0.0, px as f32, height as f32]);
    let row = RowIndex::new(plot as u32).expect("small index");
    scene.set_range(0, plot, 0.0, points);
    scene.push(chunks.map(|chunk| Item::Series(draw(chunk, row))));
    scene
}

/// `points` as one line `width` px wide over the whole plot.
fn line_scene(px: u32, height: u32, width: f32, points: Vec<[f32; 2]>) -> OracleScene {
    series_scene([px, height], chunks(px), points, |chunk, row| {
        SeriesDrawRec::line(0, chunk, Paint::slot(1), width, row)
    })
}

/// The pixels the strip covers in each column. It covers none twice, and
/// every pixel the oracle inks at all: ink outside the strip is ink cut
/// off, however faint, and a picture's tolerance would let it go.
fn covered(name: &str, scene: &OracleScene) -> Vec<u64> {
    let counts = counted(scene);
    let twice = counts.iter().filter(|&&n| n > 1).count();
    assert_eq!(twice, 0, "{name}: the strip covers {twice} pixels twice");
    let oracle = scene.oracle();
    let cut: Vec<_> = oracle
        .image()
        .enumerate_pixels()
        .zip(&counts)
        .filter(|((_, _, ink), n)| ink.0[3] > 0 && **n == 0)
        .map(|((x, y, ink), _)| (x, y, ink.0[3]))
        .collect();
    assert!(
        cut.is_empty(),
        "{name}: {} inked pixels outside the strip, as (x, y, alpha): {:?}",
        cut.len(),
        &cut[..cut.len().min(12)]
    );
    let mut columns = vec![0; scene.width as usize];
    for (at, &n) in counts.iter().enumerate() {
        columns[at % scene.width as usize] += u64::from(n);
    }
    columns
}

/// The most pixels a strip that hugs a line of slope at most `steepest`
/// and `width` px may cover in a column. Each column edge spans the ink of
/// the two columns beside it: the centre line's points within half the
/// width of them (two columns, half the width each side and a 64th of a
/// pixel of slack, times the slope), half the width above and below, and
/// the edge's whole-pixel rounding and pixel of room each way (4). A pixel
/// more is the trapezoid's own rounding.
fn hugging_bound(steepest: f32, width: f32) -> f32 {
    let travel = steepest * (2.0 + width + 1.0 / 64.0);
    travel + width + 5.0
}

/// Twelve points over a plot 640 px wide: each segment about 58 px across
/// and 220 px tall, from row 10 to row 230.
fn sparse_steep() -> (Vec<[f32; 2]>, f32) {
    let points = (0..12)
        .map(|i| {
            let x = i as f32 * 639.0 / 11.0;
            [x, if i % 2 == 0 { 10.0 } else { 230.0 }]
        })
        .collect();
    (points, 220.0 / (639.0 / 11.0))
}

/// The control: a flat line's strip covers its two rows of ink and one more
/// each side, on every column, so the count sees the fragments with no ink;
/// and a line drawn twice (two ranges) covers its pixels twice, which the
/// count sees too.
#[test]
fn the_count_sees_a_strip_and_its_overdraw() {
    let flat = line_scene(256, 64, 2.0, vec![[0.0, 32.0], [255.0, 32.0]]);
    let once = covered("flat line", &flat);
    assert_eq!(once, [4; 256], "rows 30 to 33 of every column");

    let mut twice = line_scene(256, 64, 2.0, vec![[0.0, 32.0], [255.0, 32.0]]);
    let plot = twice.ranges[0].plot;
    let row = RowIndex::new(plot as u32).expect("small index");
    twice.set_range(1, plot, 0.0, vec![[0.0, 32.0], [255.0, 32.0]]);
    twice.push(
        chunks(256)
            .map(|chunk| Item::Series(SeriesDrawRec::line(1, chunk, Paint::slot(1), 2.0, row))),
    );
    let doubled: usize = (counted(&twice).iter()).map(|&n| usize::from(n == 2)).sum();
    assert_eq!(
        doubled,
        4 * 256,
        "the same strip drawn twice counts 2 on each of its pixels"
    );
}

/// A sparse, steep line, thin and wide. Its strip holds the ink and hugs
/// it, under the bound above in every column, where a strip as tall as each
/// whole segment at every column edge covers about 640 x 220 pixels. Its
/// picture is the oracle's.
#[test]
fn a_sparse_steep_lines_strip_hugs_its_ink() {
    let (points, steepest) = sparse_steep();
    for width in [2.0, 8.0] {
        let name = format!("sparse steep line, {width} px");
        let scene = line_scene(640, 240, width, points.clone());
        println!("{name}: frame {:016x}", frame_hash(&scene));
        let report = scene.compare(&name, LINES);
        let columns = covered(&name, &scene);
        let bound = hugging_bound(steepest, width);
        let (all, tallest) = (
            columns.iter().sum::<u64>(),
            columns.iter().max().expect("columns"),
        );
        println!("{name}: {all} pixels covered, a column's most {tallest}, bound {bound:.2}");
        assert!(report.passed, "{report}");
        assert!(
            *tallest as f32 <= bound,
            "{name}: a column's strip covers {tallest} pixels, over the {bound:.2} of one that \
             hugs the line"
        );
    }
}

/// The same points as an area, alone and with its line on top, down to a
/// baseline under every point and across one through their middle: the
/// strip holds the fill and the line, and meets the solid quad below it
/// without covering a pixel twice. The pictures are the oracle's.
#[test]
fn a_sparse_steep_areas_strip_holds_its_fill() {
    let (points, _) = sparse_steep();
    for (baseline, line) in [
        (236.0, None),
        (236.0, Some(3.0)),
        (120.0, None),
        (120.0, Some(3.0)),
    ] {
        let name = format!("sparse steep area to {baseline}, line {line:?}");
        let scene = series_scene([640, 240], chunks(640), points.clone(), |chunk, row| {
            let area = SeriesDrawRec::area(0, chunk, Paint::slot(1), baseline, row);
            match line {
                Some(width) => area.with_line(Paint::slot(2), width),
                None => area,
            }
        });
        println!("{name}: frame {:016x}", frame_hash(&scene));
        let report = scene.compare(&name, AREAS);
        let columns = covered(&name, &scene);
        let all: u64 = columns.iter().sum();
        println!("{name}: {all} pixels covered");
        assert!(report.passed, "{report}");
        // Strips as tall as each whole segment cover 138,840 or more.
        assert!(all <= 90_000, "{name}: the strip covers {all} pixels");
    }
}

/// Steep and near-vertical segments, 700 px from the origin and 16,000,
/// where a pixel is 1,024 steps of f32 and a clipped segment's ends, worked
/// out from its slope, round the most: the strip holds the ink and stays
/// near it, where one as tall as each whole segment covers 38,081 pixels.
#[test]
fn near_vertical_segments_keep_their_ink() {
    let points = [
        [0.0, 10.0],
        [0.25, 230.0],
        [1.0, 12.0],
        [3.5, 228.0],
        [60.0, 20.0],
        [61.0, 220.0],
        [300.0, 120.0],
    ];
    for (px, from, first) in [(1024, 700.0, 0), (16_384, 16_000.0, 990)] {
        let name = format!("near-vertical segments at {from}");
        let points = points.iter().map(|&[x, y]| [from + x, y]).collect();
        let scene = series_scene(
            [px, 240],
            first..chunks(px).end.min(1024),
            points,
            |chunk, row| SeriesDrawRec::line(0, chunk, Paint::slot(1), 1.5, row),
        );
        println!("{name}: frame {:016x}", frame_hash(&scene));
        let report = scene.compare(&name, STEEP);
        println!("{report}");
        let all: u64 = covered(&name, &scene).iter().sum();
        println!("{name}: {all} pixels covered");
        assert!(report.passed, "{report}");
        assert!(all <= 6_000, "{name}: the strip covers {all} pixels");
    }
}

/// Segments that start or end far off the target, so nearly every column
/// takes a clipped part: the strip still holds the oracle's ink.
#[test]
fn segments_from_far_off_the_target_keep_their_ink() {
    for (name, points) in [
        (
            "from far left to far right",
            vec![
                [-100_000.0, -30_000.0],
                [300.0, 200.0],
                [90_000.0, 20_000.0],
            ],
        ),
        (
            "past the top and the bottom",
            vec![
                [20.0, 200.0],
                [120.0, -40_000.0],
                [130.0, 60_000.0],
                [420.0, -50_000.0],
                [600.0, 30.0],
            ],
        ),
    ] {
        let scene = line_scene(640, 240, 2.0, points);
        println!("{name}: frame {:016x}", frame_hash(&scene));
        let report = scene.compare(name, LINES);
        println!("{report}");
        let all: u64 = covered(name, &scene).iter().sum();
        println!("{name}: {all} pixels covered");
        assert!(report.passed, "{report}");
        // Strips as tall as each whole segment cover 73,169 or more.
        assert!(all <= 4_000, "{name}: the strip covers {all} pixels");
    }
}
