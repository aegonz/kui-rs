//! The pixels a series' strip reaches, counted on a device whose series
//! pipelines add a fixed quarter of red at each fragment in place of the
//! ink ([`DeviceOptions::series_cover`]). Every pixel the strip's triangles
//! cover runs a fragment, ink or none, so these tests pin overdraw that no
//! picture shows: a strip covers no pixel twice, and it hugs its line's ink
//! (a sparse, steep line's strip is not as tall as each whole segment at
//! every column edge). The pictures themselves stay the oracle's. Needs the
//! Metal adapter; never skipped.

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

/// Spikes: `oracle_series`' bar for noise and spikes (1.13 §10).
const NOISE: OracleTolerance = OracleTolerance {
    interior: 48,
    edge: 48,
    edge_outliers: 0,
    edge_mean: 5.0,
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
    [Color::rgb(0, 0, 0), Color::rgb(30, 90, 200)]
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

/// `points` as one line `width` px wide over a plot `px` x `height` at
/// (0, 0), scale 1.
fn line_scene(px: u32, height: u32, width: f32, points: Vec<[f32; 2]>) -> OracleScene {
    let mut scene = OracleScene::new(px, height, root_row(1.0, 0.0, 0.0), palette());
    let plot = flat_plot(&mut scene, [0.0, 0.0, px as f32, height as f32]);
    let row = RowIndex::new(plot as u32).expect("small index");
    scene.set_range(0, plot, 0.0, points);
    let chunks = ((px as f32 + 1.0) / 16.0).ceil() as u32;
    scene.push(
        (0..chunks)
            .map(|chunk| Item::Series(SeriesDrawRec::line(0, chunk, Paint::slot(1), width, row))),
    );
    scene
}

/// The pixels the strip covers, checking it covers none twice.
fn covered(name: &str, scene: &OracleScene) -> u64 {
    let counts = counted(scene);
    let twice = counts.iter().filter(|&&n| n > 1).count();
    assert_eq!(twice, 0, "{name}: the strip covers {twice} pixels twice");
    counts.iter().filter(|&&n| n == 1).count() as u64
}

/// The most pixels a strip that hugs a line of slope at most `steepest`
/// and `width` px may cover over a plot `px` wide. Each column edge spans
/// the ink of the two columns beside it: the centre line's points within
/// half the width of them (two columns, half the width each side and a
/// 64th of a pixel of slack, times the slope), half the width above and
/// below, the edge's whole-pixel rounding and pixel of room each way (4),
/// and a pixel for the trapezoid's own rounding, a column.
fn hugging_bound(px: u32, steepest: f32, width: f32) -> u64 {
    let travel = steepest * (2.0 + width + 1.0 / 64.0);
    (px as f32 * (travel + width + 5.0)).ceil() as u64
}

/// The control: a flat line's strip covers its ink's rows and a few more,
/// on every column, and a line drawn twice (two ranges) covers its pixels
/// twice, which the count sees.
#[test]
fn the_count_sees_a_strip_and_its_overdraw() {
    let flat = line_scene(256, 64, 2.0, vec![[0.0, 32.0], [255.0, 32.0]]);
    let once = covered("flat line", &flat);
    println!("flat line: {once} pixels covered");
    assert!(
        once >= 256 * 2,
        "a 2 px line's strip covers its ink: {once}"
    );
    assert!(once <= 256 * 8, "and a few rows more: {once}");

    let mut twice = line_scene(256, 64, 2.0, vec![[0.0, 32.0], [255.0, 32.0]]);
    let plot = twice.ranges[0].plot;
    let row = RowIndex::new(plot as u32).expect("small index");
    twice.set_range(1, plot, 0.0, vec![[0.0, 32.0], [255.0, 32.0]]);
    twice.push(
        (0..17).map(|chunk| Item::Series(SeriesDrawRec::line(1, chunk, Paint::slot(1), 2.0, row))),
    );
    let doubled = counted(&twice);
    assert_eq!(
        doubled.iter().filter(|&&n| n == 2).count() as u64,
        once,
        "the same strip drawn twice counts 2 on each of its pixels"
    );
}

/// A sparse, steep line: 12 points over a plot 640 px wide, each segment
/// about 58 px across and 220 px tall. Its strip hugs the ink, under the
/// bound above, where a strip as tall as each whole segment at every
/// column edge covers about 640 x 220 pixels. Its picture is the oracle's.
#[test]
fn a_sparse_steep_lines_strip_hugs_its_ink() {
    let px = 640;
    let points: Vec<[f32; 2]> = (0..12)
        .map(|i| {
            let x = i as f32 * 639.0 / 11.0;
            [x, if i % 2 == 0 { 10.0 } else { 230.0 }]
        })
        .collect();
    let steepest = 220.0 / (639.0 / 11.0);
    let scene = line_scene(px, 240, 2.0, points);
    println!("sparse steep line: frame {:016x}", frame_hash(&scene));
    let report = scene.compare("sparse steep line", LINES);
    let covered = covered("sparse steep line", &scene);
    let bound = hugging_bound(px, steepest, 2.0);
    println!("sparse steep line: {covered} pixels covered, bound {bound}");
    assert!(report.passed, "{report}");
    assert!(
        covered <= bound,
        "the strip covers {covered} pixels, over the {bound} a strip that hugs the line may"
    );
}

/// Steep and near-vertical segments far from the origin, where a clipped
/// segment's ends are worked out from its slope: the picture is still the
/// oracle's (under the spikes' bar: a zigzag this steep is one), and the
/// strip covers no pixel twice.
#[test]
fn near_vertical_segments_keep_their_ink() {
    let px = 1024;
    let points = vec![
        [700.0, 10.0],
        [700.25, 230.0],
        [701.0, 12.0],
        [703.5, 228.0],
        [760.0, 20.0],
        [761.0, 220.0],
        [1000.0, 120.0],
    ];
    let scene = line_scene(px, 240, 1.5, points);
    println!("near-vertical segments: frame {:016x}", frame_hash(&scene));
    let report = scene.compare("near-vertical segments", NOISE);
    let covered = covered("near-vertical segments", &scene);
    println!("near-vertical segments: {covered} pixels covered");
    assert!(report.passed, "{report}");
}
