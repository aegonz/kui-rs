//! Series draws against the series rule through `kui-oracle`: lines of
//! every width at many slopes and scales, noise and spikes at up to 4
//! points a px, gaps, one blend a pixel for a translucent line, a plot
//! row's opacity, the first column under a fractional and a scrolled box,
//! whole-pixel moves, areas with and without a line on top (above and
//! below their baseline), a record that reads no points, uneven x, dense
//! series at 80 to 700 points a px, and columns past the shader's column
//! walk cap against a model of it. Needs the Metal adapter; never skipped.

mod common;

use common::{OracleScene, root_row};
use image::RgbaImage;
use kui_oracle::{Item, OracleReport, OracleTolerance};
use kui_records::{Paint, PaletteEntry, RowIndex, RowKind, RowLocal, SeriesDrawRec};
use kui_types::Color;

/// Noise and spikes: the design's bars (1.13 §10, tests 2 and 3).
const NOISE: OracleTolerance = OracleTolerance {
    interior: 48,
    edge: 48,
    edge_outliers: 0,
    edge_mean: 5.0,
};

/// Lines with no gap (tests 1, 4, 5 and the target's edge): calibrated on
/// Apple M4 Pro at worst 10 levels and a mean of 0.05, with room for
/// another GPU's arithmetic.
const LINES: OracleTolerance = OracleTolerance {
    interior: 24,
    edge: 24,
    edge_outliers: 0,
    edge_mean: 1.0,
};

/// Gaps and areas (tests 6 and 17): a piece a marker cuts draws nothing, a
/// notch of at most 1/8 px the rule allows (1.13 §4.2: 32 levels at worst
/// simulated); areas measured at worst 31, mean 0.22; interior pixels stay
/// exact (0 leaked ink in empty gaps or solid fills).
const SERIES: OracleTolerance = OracleTolerance {
    interior: 0,
    edge: 48,
    edge_outliers: 0,
    edge_mean: 5.0,
};

fn palette() -> Vec<PaletteEntry> {
    [
        Color::rgb(0, 0, 0),
        Color::rgb(30, 90, 200),
        Color::rgb(250, 200, 10),
        Color::rgba(200, 40, 160, 128),
        Color::rgba(20, 160, 90, 110),
    ]
    .map(PaletteEntry::from_color)
    .to_vec()
}

/// A `width` × `height` (points) scene at `scale`.
fn scene(width: u32, height: u32, scale: f32) -> OracleScene {
    OracleScene::new(
        (width as f32 * scale).ceil() as u32,
        (height as f32 * scale).ceil() as u32,
        root_row(scale, 0.0, 0.0),
        palette(),
    )
}

/// A plot row under the root over `rect` (points), whose points are in
/// the root's units shifted by `(dx, dy)` and scaled by `(kx, ky)` (y up
/// when `ky` is negative): returns its index.
fn plot(scene: &mut OracleScene, rect: [f32; 4], affine: [[f32; 2]; 3]) -> usize {
    let mut row = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip).with_affine(affine);
    row.params = rect;
    scene.rows.push(row);
    scene.rows.len() - 1
}

/// A plot row whose points are the root's units: the identity map.
fn flat_plot(scene: &mut OracleScene, rect: [f32; 4]) -> usize {
    plot(scene, rect, [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]])
}

/// The chunks of a plot `width` device pixels wide.
fn chunks(width: f32) -> u32 {
    ((width + 1.0) / 16.0).ceil() as u32
}

/// A row index.
fn row(index: usize) -> RowIndex {
    RowIndex::new(index as u32).expect("small index")
}

/// Range `range` as a line `width` device pixels wide in `paint`, over a
/// plot `px` device pixels wide: its segment.
fn line(
    scene: &mut OracleScene,
    range: u32,
    plot: usize,
    px: f32,
    width: f32,
    paint: Paint,
    points: Vec<[f32; 2]>,
) {
    scene.set_range(range as usize, plot, 0.0, points);
    scene.push(
        (0..chunks(px))
            .map(|chunk| Item::Series(SeriesDrawRec::line(range, chunk, paint, width, row(plot)))),
    );
}

/// The same as an area down to `baseline` (data units), with a line on
/// top when `on_top` is given.
#[allow(clippy::too_many_arguments)]
fn area(
    scene: &mut OracleScene,
    range: u32,
    plot: usize,
    px: f32,
    base_y: f32,
    baseline: f32,
    fill: Paint,
    on_top: Option<(Paint, f32)>,
    points: Vec<[f32; 2]>,
) {
    scene.set_range(range as usize, plot, base_y, points);
    scene.push((0..chunks(px)).map(|chunk| {
        let draw = SeriesDrawRec::area(range, chunk, fill, baseline, row(plot));
        Item::Series(match on_top {
            Some((paint, width)) => draw.with_line(paint, width),
            None => draw,
        })
    }));
}

/// A small generator, the same on every machine.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 40) as f32) / (1u64 << 24) as f32
    }
}

fn check(name: &str, tolerance: OracleTolerance, scenes: impl IntoIterator<Item = OracleScene>) {
    let mut all = OracleReport {
        passed: true,
        ..OracleReport::default()
    };
    for (index, scene) in scenes.into_iter().enumerate() {
        // With KUI_SERIES_DUMP=<folder>, each scene's frames go there as
        // PNGs (drawn, the oracle's), to look at a failure.
        if let Some(folder) = std::env::var_os("KUI_SERIES_DUMP") {
            let folder = std::path::PathBuf::from(folder);
            scene
                .render()
                .save(folder.join(format!("{name}-{index}-gpu.png")))
                .expect("saved");
            scene
                .oracle()
                .image()
                .save(folder.join(format!("{name}-{index}-oracle.png")))
                .expect("saved");
        }
        let report = scene.compare(&format!("{name} #{index}"), tolerance);
        all.merge(&report);
        if index == 0 {
            // The positive control: the same frame moved 1 px right fails.
            let drawn = scene.render();
            let moved = RgbaImage::from_fn(drawn.width(), drawn.height(), |x, y| {
                if x == 0 {
                    image::Rgba([0; 4])
                } else {
                    *drawn.get_pixel(x - 1, y)
                }
            });
            let control = scene.oracle().compare(&moved, tolerance);
            assert!(
                !control.passed,
                "{name}: moved 1 px, it still passes: {control}"
            );
        }
    }
    println!("{name}, every scene: {all}");
    assert!(all.passed, "{name}: {all}");
}

/// Test 1: straight two-point lines 0.5 to 6 px wide, at slopes from 0 to
/// 80 degrees, with their round ends, at scales 1 to 2.
#[test]
fn series_line_widths_slopes_and_scales() {
    let scenes = [1.0, 1.25, 1.5, 2.0].map(|scale| {
        let mut scene = scene(200, 160, scale);
        let p = flat_plot(&mut scene, [0.0, 0.0, 200.0, 160.0]);
        let mut range = 0;
        for (i, width) in [0.5f32, 1.0, 1.5, 2.0, 6.0].into_iter().enumerate() {
            for (j, degrees) in [0.0f32, 10.0, 30.0, 45.0, 60.0, 80.0]
                .into_iter()
                .enumerate()
            {
                let (sin, cos) = degrees.to_radians().sin_cos();
                let a = [8.3 + j as f32 * 31.0, 20.6 + i as f32 * 30.0];
                let b = [a[0] + 18.0 * cos, a[1] - 18.0 * sin];
                let (a, b) = if b[0] >= a[0] { (a, b) } else { (b, a) };
                line(
                    &mut scene,
                    range,
                    p,
                    200.0 * scale,
                    width * scale,
                    Paint::slot(1),
                    vec![a, b],
                );
                range += 1;
            }
        }
        scene
    });
    check("series_line_widths_slopes_and_scales", LINES, scenes);
}

/// Test 2: noise at 1, 2 and 4 points a px, lines 1 and 2 px wide, 20
/// seeds each.
#[test]
fn series_noise_at_up_to_four_points_a_px() {
    let mut scenes = Vec::new();
    for density in [1u32, 2, 4] {
        for seed in 0..20u64 {
            let mut noise = Noise(seed * 977 + u64::from(density));
            let mut scene = scene(96, 64, 1.0);
            let p = flat_plot(&mut scene, [0.0, 0.0, 96.0, 64.0]);
            let n = 80 * density as usize;
            let points: Vec<[f32; 2]> = (0..n)
                .map(|i| {
                    let x = 8.0 + i as f32 / density as f32;
                    [x, 32.0 + 22.0 * (noise.next() - 0.5) * 2.0]
                })
                .collect();
            let width = if seed % 2 == 0 { 1.0 } else { 2.0 };
            line(&mut scene, 0, p, 96.0, width, Paint::slot(1), points);
            scenes.push(scene);
        }
    }
    check("series_noise_at_up_to_four_points_a_px", NOISE, scenes);
}

/// Test 3: a spike up and back down within 0.6 px, among flat points.
#[test]
fn series_spike_inside_a_column() {
    let scenes = [1.0f32, 2.0].map(|scale| {
        let mut scene = scene(64, 64, scale);
        let p = flat_plot(&mut scene, [0.0, 0.0, 64.0, 64.0]);
        let mut points = Vec::new();
        for i in 0..20 {
            points.push([4.0 + i as f32, 50.0]);
        }
        points.push([24.2, 8.0]);
        points.push([24.6, 50.0]);
        for i in 0..20 {
            points.push([25.0 + i as f32 * 1.5, 50.0]);
        }
        line(
            &mut scene,
            0,
            p,
            64.0 * scale,
            1.5 * scale,
            Paint::slot(1),
            points,
        );
        scene
    });
    check("series_spike_inside_a_column", NOISE, scenes);
}

/// The zigzag of tests 4 and 5: sharp joins, every pixel's ink from one
/// blend.
fn zigzag(x0: f32, y0: f32) -> Vec<[f32; 2]> {
    (0..24)
        .map(|i| {
            [
                x0 + i as f32 * 4.3,
                y0 + if i % 2 == 0 { 0.0 } else { 26.0 },
            ]
        })
        .collect()
}

/// Test 4: a 50 % line with sharp joins blends once a pixel: no pixel's
/// alpha is above the line's.
#[test]
fn series_translucent_line_blends_once_a_pixel() {
    let mut scene = scene(120, 48, 1.0);
    let p = flat_plot(&mut scene, [0.0, 0.0, 120.0, 48.0]);
    line(
        &mut scene,
        0,
        p,
        120.0,
        3.0,
        Paint::slot(3),
        zigzag(6.0, 10.0),
    );
    let frame = scene.render();
    let most = frame.pixels().map(|px| px.0[3]).max().unwrap_or(0);
    assert!(
        most > 120 && most <= 128,
        "the line's alpha is 128 at most: {most}"
    );
    check(
        "series_translucent_line_blends_once_a_pixel",
        LINES,
        [scene],
    );
}

/// A plot row at 60 % opacity: an opaque line, and beside it an area with
/// a line on top, take the row's opacity, once.
#[test]
fn series_take_their_plot_row_s_opacity() {
    let mut scene = scene(240, 64, 1.0);
    let p = flat_plot(&mut scene, [0.0, 0.0, 240.0, 64.0]);
    scene.rows[p].opacity = 0.6;
    line(
        &mut scene,
        0,
        p,
        240.0,
        2.0,
        Paint::slot(1),
        zigzag(6.0, 10.0),
    );
    area(
        &mut scene,
        1,
        p,
        240.0,
        0.0,
        60.0,
        Paint::slot(2),
        Some((Paint::slot(1), 2.0)),
        zigzag(126.0, 30.0),
    );
    let frame = scene.render();
    let most = frame.pixels().map(|px| px.0[3]).max().unwrap_or(0);
    assert!(
        most > 140 && most <= 154,
        "an opaque series under a 60 % row: alpha 153 at most: {most}"
    );
    check("series_take_their_plot_row_s_opacity", SERIES, [scene]);
}

/// Test 5: test 4's line in a plot at a fractional x, at scale 1.25, half
/// scrolled out of a clipping page: the first column sits on the visible
/// edge's pixel, and no pixel blends twice.
#[test]
fn series_first_column_under_a_fractional_clipped_box() {
    let scale = 1.25;
    let mut scene = scene(120, 64, scale);
    // The page: a clip row under the root, its box from x 30.3 (points).
    let mut page = RowLocal::new(Some(RowIndex::ZERO), RowKind::Clip).with_affine([
        [1.0, 0.0],
        [0.0, 1.0],
        [0.0, 0.0],
    ]);
    page.params = [30.3, 0.0, 120.0, 64.0];
    scene.rows.push(page);
    let page = row(scene.rows.len() - 1);
    // The plot at x 7.37 under the page, the page's left part cut away.
    let mut plot_row =
        RowLocal::new(Some(page), RowKind::Clip).with_affine([[1.0, 0.0], [0.0, 1.0], [7.37, 3.0]]);
    plot_row.params = [7.37, 3.0, 110.37, 60.0];
    scene.rows.push(plot_row);
    let p = scene.rows.len() - 1;
    line(
        &mut scene,
        0,
        p,
        103.0 * scale,
        3.0 * scale,
        Paint::slot(3),
        zigzag(0.0, 10.0),
    );
    let frame = scene.render();
    let most = frame.pixels().map(|px| px.0[3]).max().unwrap_or(0);
    assert!(most <= 128, "one blend a pixel: {most}");
    let left = (30.3f32 * scale).floor() as u32;
    let before = frame
        .enumerate_pixels()
        .filter(|(x, _, px)| *x < left && px.0[3] > 0)
        .count();
    assert_eq!(before, 0, "nothing left of the page's edge");
    check(
        "series_first_column_under_a_fractional_clipped_box",
        LINES,
        [scene],
    );
}

/// Test 6: one missing value at 2 and 4 points a px, with a 56 px jump
/// across it; widths 1, 2 and 6 px; gaps at the start, at the end, two in a
/// row, and a lone point between two gaps.
#[test]
fn series_gaps_split_the_runs() {
    let mut scenes = Vec::new();
    for density in [2.0f32, 4.0] {
        for width in [1.0f32, 2.0, 6.0] {
            let mut scene = scene(128, 96, 1.0);
            let p = flat_plot(&mut scene, [0.0, 0.0, 128.0, 96.0]);
            let step = 1.0 / density;
            let mut points = Vec::new();
            // A gap first: the marker before any point.
            points.push([2.0, f32::NAN]);
            let mut x = 4.0;
            loop {
                if x >= 40.0 {
                    break;
                }
                points.push([x, 20.0 + (x * 0.7).sin() * 4.0]);
                x += step;
            }
            // One missing value: the marker at the gap's middle, then a
            // jump of 56 px.
            points.push([x, f32::NAN]);
            x += step;
            loop {
                if x >= 70.0 {
                    break;
                }
                points.push([x, 76.0 + (x * 0.5).cos() * 3.0]);
                x += step;
            }
            // Two missing values in a row, one marker; then a lone point.
            points.push([x + step * 0.5, f32::NAN]);
            x += step * 3.0;
            points.push([x, 40.0]);
            points.push([x + step * 3.0, f32::NAN]);
            x += step * 6.0;
            loop {
                if x >= 118.0 {
                    break;
                }
                points.push([x, 50.0 + (x * 0.9).sin() * 6.0]);
                x += step;
            }
            // A gap at the end.
            points.push([x + 1.0, f32::NAN]);
            line(&mut scene, 0, p, 128.0, width, Paint::slot(1), points);
            scenes.push(scene);
        }
    }
    // Lone last points: one after a trailing marker, and a single-point
    // range (both hit the post-walk lone-last-point branch).
    for points in [
        vec![[10.0, 30.0], [30.0, 30.0], [45.0, f32::NAN], [56.0, 48.0]],
        vec![[64.0, 32.0]],
    ] {
        let mut scene = scene(128, 96, 1.0);
        let p = flat_plot(&mut scene, [0.0, 0.0, 128.0, 96.0]);
        line(&mut scene, 0, p, 128.0, 4.0, Paint::slot(1), points);
        scenes.push(scene);
    }
    // Fractional markers inside one column (x = 40): each cuts a 1/8-px
    // piece straddling two runs at distinct y, exercising both rule 3
    // (cut piece draws nothing) and the inside-row shortcut (`w.full`).
    {
        let mut scene = scene(128, 96, 1.0);
        let p = flat_plot(&mut scene, [0.0, 0.0, 128.0, 96.0]);
        let points = vec![
            [20.0, 48.0],
            [40.125, 48.0],
            [40.24, f32::NAN],
            [40.25, 16.0],
            [40.375, 16.0],
            [40.38, f32::NAN],
            [40.5, 62.0],
            [40.625, 62.0],
            [40.63, f32::NAN],
            [40.75, 78.0],
            [60.0, 78.0],
        ];
        line(&mut scene, 0, p, 128.0, 6.0, Paint::slot(1), points);
        scenes.push(scene);
    }
    // A single fractional marker with a 12 px vertical gap (y = 20 -> 32)
    // in bright yellow: an uncut bridge piece across the empty rows
    // y = 24..28 would ink ~70 sRGB levels over transparent (rule 3).
    {
        let mut scene = scene(128, 96, 1.0);
        let p = flat_plot(&mut scene, [0.0, 0.0, 128.0, 96.0]);
        let points = vec![
            [20.0, 20.0],
            [40.125, 20.0],
            [40.24, f32::NAN],
            [40.25, 32.0],
            [60.0, 32.0],
        ];
        line(&mut scene, 0, p, 128.0, 6.0, Paint::slot(2), points);
        scenes.push(scene);
    }
    check("series_gaps_split_the_runs", SERIES, scenes);
}

/// Test 7: a plot moved by whole pixels draws the same pixels, moved, to
/// within a level (x is mapped in f32).
#[test]
fn series_whole_pixel_moves_do_not_shimmer() {
    let mut noise = Noise(7);
    let points: Vec<[f32; 2]> = (0..200)
        .map(|i| [i as f32 * 0.35, 30.0 + 20.0 * (noise.next() - 0.5)])
        .collect();
    let draw = |dx: f32| {
        let mut scene = scene(120, 64, 1.0);
        let p = plot(
            &mut scene,
            [4.0 + dx, 2.0, 76.0 + dx, 62.0],
            [[1.0, 0.0], [0.0, 1.0], [4.0 + dx, 2.0]],
        );
        line(&mut scene, 0, p, 72.0, 1.5, Paint::slot(1), points.clone());
        scene.render()
    };
    let base = draw(0.0);
    for shift in [1u32, 7, 13] {
        let moved = draw(shift as f32);
        let mut worst = 0;
        for (x, y, px) in base.enumerate_pixels() {
            if x + shift >= moved.width() {
                continue;
            }
            let other = moved.get_pixel(x + shift, y);
            for c in 0..4 {
                worst = worst.max(px.0[c].abs_diff(other.0[c]));
            }
        }
        assert!(
            worst <= 1,
            "moved {shift} px, the pixels differ by {worst} levels"
        );
    }
}

/// Test 17: areas against the rule; one with its line on top, one blend,
/// over a translucent fill; an area below its baseline; a base taken off
/// the points and the baseline leaves the baseline where it was.
#[test]
fn series_areas_with_and_without_a_line() {
    let mut scenes = Vec::new();
    for scale in [1.0f32, 1.5] {
        let mut scene = scene(160, 120, scale);
        let mut noise = Noise(11);
        // Data y up: the plot maps y to 100 - y.
        let up = [[1.0, 0.0], [0.0, -1.0], [0.0, 100.0]];
        let p = plot(&mut scene, [0.0, 0.0, 160.0, 120.0], up);
        let wave: Vec<[f32; 2]> = (0..140)
            .map(|i| {
                let x = 6.0 + i as f32 * 1.05;
                [
                    x,
                    50.0 + 30.0 * (x * 0.05).sin() + 8.0 * (noise.next() - 0.5),
                ]
            })
            .collect();
        // A flat area, its baseline at y 20 (row 80).
        area(
            &mut scene,
            0,
            p,
            160.0 * scale,
            0.0,
            20.0,
            Paint::slot(4),
            None,
            wave.clone(),
        );
        // The same shape 30 lower, with a line on top, in data 1,000 higher
        // with that base taken off its points (the plot's map takes it
        // off): the shader takes the base off the baseline too, so the
        // baseline (1,010) sits at points' 10, row 90.
        let based: Vec<[f32; 2]> = wave.iter().map(|&[x, y]| [x, y - 30.0]).collect();
        area(
            &mut scene,
            1,
            p,
            160.0 * scale,
            1000.0,
            1010.0,
            Paint::slot(2),
            Some((Paint::slot(3), 2.0 * scale)),
            based,
        );
        scenes.push(scene);
        // An area that crosses its baseline: filled on both sides.
        let mut crossing = self::scene(160, 120, scale);
        let p = plot(&mut crossing, [0.0, 0.0, 160.0, 120.0], up);
        let cross: Vec<[f32; 2]> = (0..80)
            .map(|i| {
                let x = 4.0 + i as f32 * 1.9;
                [x, 50.0 + 40.0 * (x * 0.04).sin()]
            })
            .collect();
        area(
            &mut crossing,
            0,
            p,
            160.0 * scale,
            0.0,
            50.0,
            Paint::slot(1),
            Some((Paint::slot(2), 1.5 * scale)),
            cross,
        );
        scenes.push(crossing);
    }
    check("series_areas_with_and_without_a_line", SERIES, scenes);
}

/// F-1125: a record whose range index is past the headers slab, one whose
/// range was never written (a zeroed header), and one whose points all lie
/// outside its plot draw nothing.
#[test]
fn series_records_with_no_points_draw_nothing() {
    let mut scene = scene(64, 64, 1.0);
    let p = flat_plot(&mut scene, [0.0, 0.0, 64.0, 64.0]);
    let blank = scene.render();
    assert!(blank.pixels().all(|px| px.0[3] == 0));
    // Range 0 (visible in-plot point at points[0]) and range 63 (last slot
    // of the first headers slab, visible in-plot) are written but never
    // drawn, so reading a zeroed header or past the headers slab draws ink;
    // range 1 holds off-plot points and IS drawn; range 3 was never
    // written; range 100_000 is past any slab.
    scene.set_range(0, p, 0.0, vec![[4.0, 32.0], [60.0, 32.0]]);
    scene.set_range(1, p, 0.0, vec![[0.0, 70.0], [64.0, 70.0]]);
    scene.set_range(63, p, 0.0, vec![[4.0, 32.0], [60.0, 32.0]]);
    scene.push(
        [3u32, 100_000]
            .map(|range| Item::Series(SeriesDrawRec::line(range, 0, Paint::slot(1), 4.0, row(p)))),
    );
    scene.push([Item::Series(SeriesDrawRec::line(
        1,
        0,
        Paint::slot(1),
        4.0,
        row(p),
    ))]);
    let frame = scene.render();
    assert!(
        frame.pixels().all(|px| px.0[3] == 0),
        "no points, or points outside the plot, draw nothing"
    );
}

/// F-1125: a plot far wider than the target, its left edge far off it, and
/// no clipping ancestor: the columns start at the target's left edge, so
/// the chunks a target-wide plot needs draw its visible part.
#[test]
fn series_columns_start_at_the_targets_edge() {
    let mut scene = scene(128, 48, 1.0);
    let p = plot(
        &mut scene,
        [-50_000.0, 0.0, 400.0, 48.0],
        [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]],
    );
    let points: Vec<[f32; 2]> = (0..40)
        .map(|i| {
            [
                -40.0 + i as f32 * 5.0,
                24.0 + if i % 2 == 0 { -8.0 } else { 8.0 },
            ]
        })
        .collect();
    line(&mut scene, 0, p, 128.0, 2.0, Paint::slot(1), points);
    check("series_columns_start_at_the_targets_edge", LINES, [scene]);
}

/// Uneven x: 4 points a px for 40 px, one every 9 px for the next 40, then
/// 4 a px again. The first guess from the range's extent misses each
/// column's first point by about 30 points, so the binary search finds it.
#[test]
fn series_uneven_x_finds_its_points() {
    let scenes = [1.0f32, 2.0].map(|scale| {
        let mut scene = scene(128, 64, scale);
        let p = flat_plot(&mut scene, [0.0, 0.0, 128.0, 64.0]);
        let mut noise = Noise(31 + scale as u64);
        let mut points = Vec::new();
        let mut x = 4.0f32;
        loop {
            if x >= 124.0 {
                break;
            }
            points.push([x, 32.0 + 20.0 * (noise.next() - 0.5) * 2.0]);
            x += if (44.0..84.0).contains(&x) { 9.0 } else { 0.25 };
        }
        line(
            &mut scene,
            0,
            p,
            128.0 * scale,
            2.0 * scale,
            Paint::slot(1),
            points,
        );
        scene
    });
    check("series_uneven_x_finds_its_points", NOISE, scenes);
}

/// `n` points evenly from x `x0` to `x1`, their y from `y`.
fn spread(n: usize, x0: f32, x1: f32, mut y: impl FnMut(f32) -> f32) -> Vec<[f32; 2]> {
    let step = (x1 - x0) / (n - 1) as f32;
    (0..n)
        .map(|i| {
            let x = x0 + i as f32 * step;
            [x, y(x)]
        })
        .collect()
}

/// A `width` × 48 scene at scale 1 holding one line `line_width` px wide
/// along `points` (a plot over the whole scene, its map the identity).
fn dense_line(width: u32, line_width: f32, points: Vec<[f32; 2]>) -> OracleScene {
    let mut scene = scene(width, 48, 1.0);
    let p = flat_plot(&mut scene, [0.0, 0.0, width as f32, 48.0]);
    line(
        &mut scene,
        0,
        p,
        width as f32,
        line_width,
        Paint::slot(1),
        points,
    );
    scene
}

/// Dense series against the rule, where a column's reach holds hundreds of
/// segments (1.13's density cap is 4 a px; a chart that does not thin, or
/// a zoom-out, comes here): 80 points a px under flat, noisy and spiked 2
/// and 6 px lines (480 and 800 segments a column's walk). The column walk
/// reads up to `SeriesDrawRec::COLUMN_SEGMENTS` (4,096): each scene fails
/// with the walk cut at 160 (a broken copy proves it, test by test).
#[test]
fn series_dense_lines_at_80_points_a_px() {
    let n = 56 * 80;
    let mut scenes = Vec::new();
    for width in [2.0f32, 6.0] {
        scenes.push(dense_line(64, width, spread(n, 4.0, 60.0, |_| 24.0)));
        let mut noise = Noise(41 + width as u64);
        scenes.push(dense_line(
            64,
            width,
            spread(n, 4.0, 60.0, |_| 24.0 + 24.0 * (noise.next() - 0.5)),
        ));
        // A spike up 28 px and back within 0.6 px, among flat points.
        scenes.push(dense_line(
            64,
            width,
            spread(n, 4.0, 60.0, |x| {
                let d = (x - 30.3).abs();
                if d < 0.3 {
                    36.0 - 28.0 * (1.0 - d / 0.3)
                } else {
                    36.0
                }
            }),
        ));
    }
    check("series_dense_lines_at_80_points_a_px", NOISE, scenes);
}

/// 6 px noise at 400 points a px: 4,000 segments in a column's walk, just
/// under the cap. Flat and on a slope.
#[test]
fn series_dense_noise_at_400_points_a_px() {
    let n = 32 * 400;
    let mut noise = Noise(43);
    let flat = spread(n, 8.0, 40.0, |_| 24.0 + 20.0 * (noise.next() - 0.5));
    let mut noise = Noise(47);
    let slope = spread(n, 8.0, 40.0, |x| {
        10.0 + 0.8 * (x - 8.0) + 8.0 * (noise.next() - 0.5)
    });
    check(
        "series_dense_noise_at_400_points_a_px",
        NOISE,
        [dense_line(48, 6.0, flat), dense_line(48, 6.0, slope)],
    );
}

/// A whole series sent unthinned to a narrow plot: 4 times a 3,456 px
/// display's width in points (13,824) over 44 points of x, about 314 a px
/// at scale 1 and 157 at scale 2, a 2 px line (1.14's whole-series case).
#[test]
fn series_dense_whole_series_in_a_narrow_plot() {
    let scenes = [1.0f32, 2.0].map(|scale| {
        let mut scene = scene(48, 48, scale);
        let p = flat_plot(&mut scene, [0.0, 0.0, 48.0, 48.0]);
        let mut noise = Noise(53);
        let points = spread(4 * 3456, 2.0, 46.0, |x| {
            24.0 + 14.0 * (x * 0.3).sin() + 6.0 * (noise.next() - 0.5)
        });
        line(
            &mut scene,
            0,
            p,
            48.0 * scale,
            2.0 * scale,
            Paint::slot(1),
            points,
        );
        scene
    });
    check("series_dense_whole_series_in_a_narrow_plot", NOISE, scenes);
}

/// Dense areas at 80 points a px, with and without a line: the walk for a
/// chunk's solid quad stops at its own cap (160), so these chunks have no
/// quad and their columns draw the fill. The rule's frame all the same.
#[test]
fn series_dense_areas_draw_without_their_quad() {
    let scenes = [None, Some((Paint::slot(2), 2.0))].map(|on_top| {
        let mut scene = scene(96, 64, 1.0);
        let p = flat_plot(&mut scene, [0.0, 0.0, 96.0, 64.0]);
        let mut noise = Noise(59);
        let points = spread(88 * 80, 4.0, 92.0, |x| {
            20.0 + 6.0 * (x * 0.1).sin() + 4.0 * (noise.next() - 0.5)
        });
        area(
            &mut scene,
            0,
            p,
            96.0,
            0.0,
            56.0,
            Paint::slot(4),
            on_top,
            points,
        );
        scene
    });
    check("series_dense_areas_draw_without_their_quad", SERIES, scenes);
}

/// Past the column walk's cap: about 700 points a px over a 32 px plot
/// (22,400 points) on a 45 degree slope. A 2 px line's walk needs 5 px
/// (3,500 segments) and draws as the rule says; a 6 px line's needs 9 px
/// (6,300), so each column stops reading at 4,096 and draws without the
/// ink of the rest. Both match the oracle's model of the walk (each column
/// reads the cap's segments from where its walk starts); the 6 px line
/// does not match the rule, so the cut is real. kui-core counts such a
/// series (a debug build panics); F-1300 removes the cut.
#[test]
fn series_dense_cut_at_the_column_walk_cap() {
    let slope = |width| dense_line(40, width, spread(22_400, 4.0, 36.0, |x| 40.0 - (x - 4.0)));
    let scenes = [2.0f32, 6.0].map(|width| {
        let mut scene = slope(width);
        scene.walk = Some(SeriesDrawRec::COLUMN_SEGMENTS as usize);
        scene
    });
    check("series_dense_cut_at_the_column_walk_cap", NOISE, scenes);
    let cut = slope(6.0);
    let rule = cut.oracle().compare(&cut.render(), NOISE);
    println!("6 px line past the cap, against the rule: {rule}");
    assert!(
        !rule.passed,
        "past the cap, the drawn line is not the rule's"
    );
}
