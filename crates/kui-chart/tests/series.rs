//! Series, their windows and the base: the 1.13 design's tests 25-28, the
//! whole-series rule, and the count bars of the `chart/*` rows.

use std::ops::RangeInclusive;

use kui_chart::series::{
    BASE_REACH_PX, Base, COLUMN_SEGMENTS, DrawSpec, POINTS_PER_PX, PlotMap, Refused, Series, Window,
};
use kui_oracle::{Glyphs, Item, Sampling, Scene, SeriesRange};
use kui_records::{Paint, RowIndex, RowResolved, SeriesDrawRec};
use kui_types::Color;

const DRAW_1X: DrawSpec = DrawSpec {
    scale: 1.0,
    stroke_pt: 2.0,
};

/// A seeded generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// In 0..1.
    fn unit(&mut self) -> f64 {
        f64::from(u32::try_from(self.next() >> 32).unwrap()) / 4_294_967_296.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() >> 33).unwrap() % n
    }
}

fn f(i: usize) -> f64 {
    f64::from(u32::try_from(i).unwrap())
}

#[expect(clippy::cast_possible_truncation, reason = "points are f32")]
fn narrow(v: f64) -> f32 {
    v as f32
}

fn series(points: impl IntoIterator<Item = (f64, f64)>) -> Series {
    let points: Vec<_> = points.into_iter().collect();
    let mut s = Series::with_capacity(points.len());
    for (x, y) in points {
        s.push(x, y).unwrap();
    }
    s
}

/// 100,000 evenly spaced points.
fn even(rng: &mut Rng) -> Series {
    series((0..100_000).map(|i| (f(i) * 1.37, rng.unit() * 100.0)))
}

/// 100,000 timestamps in seconds over a year, 99 % of them in 12 days.
fn bursty(rng: &mut Rng) -> Series {
    let day = 86_400.0;
    let mut xs: Vec<f64> = (0..100_000)
        .map(|i| {
            let at = if i % 100 == 0 {
                rng.unit() * 365.0
            } else {
                100.0 + rng.unit() * 12.0
            };
            1.7e9 + at * day
        })
        .collect();
    xs.sort_by(f64::total_cmp);
    let mut y = 0.0;
    series(xs.into_iter().map(|x| {
        y += rng.unit() - 0.5;
        (x, y)
    }))
}

/// 70,000 points, five at each x, on 20 values, so ties are everywhere.
fn same_x(rng: &mut Rng) -> Series {
    series((0..70_000).map(|i| (f(i / 5) * 10.0, f(rng.below(20)))))
}

/// 100,000 points, a twentieth missing alone and runs of 40 missing.
fn gappy(rng: &mut Rng) -> Series {
    series((0..100_000).map(|i| {
        let missing = rng.below(20) == 0 || (1_000..1_040).contains(&(i % 3_000));
        (
            f(i),
            if missing {
                f64::NAN
            } else {
                rng.unit() * 100.0
            },
        )
    }))
}

/// The middle half of a series' x, over `px` px.
fn middle(base: &mut Base, s: &Series, px: f32) -> PlotMap {
    let all = s.x_range().unwrap();
    let span = all.end - all.start;
    base.follow(
        [0.0, 0.0, px, 400.0],
        all.start + span / 4.0..all.end - span / 4.0,
        0.0..100.0,
    )
}

/// What thinning must keep, worked out plainly: the points with x in the
/// view and a quarter more each side, grouped by a scan into buckets a
/// power of two wide (at most 1/16 device px, widened if needed for the
/// column limit) from x = 0; each bucket's lowest and highest (the earlier
/// on a tie) or all of a bucket of one or two; the point beyond each side;
/// the newest. Values only, less the base.
fn reference(s: &Series, map: &PlotMap, draw: DrawSpec) -> Vec<[f32; 2]> {
    let (xs, ys) = (s.xs(), s.ys());
    let scale = f64::from(draw.scale);
    let stroke_dev = f64::from(draw.stroke_pt) * scale;
    let span = map.x.end - map.x.start;
    let per_px = span / (f64::from(map.rect[2] - map.rect[0]) * scale);
    let quality = (-60..60)
        .map(|k| 2.0_f64.powi(k))
        .rfind(|&w| w <= per_px / 16.0)
        .unwrap();
    let min_w = per_px * (stroke_dev + 5.0) / f64::from((COLUMN_SEGMENTS - 8) / 2);
    let cap = (-60..60)
        .map(|k| 2.0_f64.powi(k))
        .find(|&w| w >= min_w)
        .unwrap();
    let w = quality.max(cap);
    let (c0, c1) = (map.x.start - span / 4.0, map.x.end + span / 4.0);
    let inside: Vec<usize> = (0..xs.len())
        .filter(|&i| xs[i] >= c0 && xs[i] <= c1)
        .collect();
    let mut keep = Vec::new();
    keep.extend(inside[0].checked_sub(1));
    for group in inside.chunk_by(|&a, &b| (xs[a] / w).floor() == (xs[b] / w).floor()) {
        if group.len() <= 2 {
            keep.extend(group);
        } else {
            let values: Vec<usize> = group.iter().copied().filter(|&i| !ys[i].is_nan()).collect();
            if let Some(&first) = values.first() {
                let (mut lo, mut hi) = (first, first);
                for &i in &values {
                    if ys[i] < ys[lo] {
                        lo = i;
                    }
                    if ys[i] > ys[hi] {
                        hi = i;
                    }
                }
                keep.push(lo.min(hi));
                if lo != hi {
                    keep.push(lo.max(hi));
                }
            }
        }
    }
    let newest = xs.len() - 1;
    if inside.last() == Some(&newest) && !keep.contains(&newest) {
        keep.push(newest);
    }
    if let Some(&last) = inside.last()
        && last + 1 < xs.len()
    {
        keep.push(last + 1);
    }
    let [bx, by] = map.base.map(f64::from);
    keep.into_iter()
        .filter(|&i| !ys[i].is_nan())
        .map(|i| [narrow(xs[i] - bx), narrow(ys[i] - by)])
        .collect()
}

fn values(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    points.iter().copied().filter(|p| !p[1].is_nan()).collect()
}

/// Test 25: every bucket's extremes, in time order, on even, bursty and
/// same-x data and around gaps; a pan inside the margin keeps the points,
/// and a window thinned afresh after a pan regroups nothing.
#[test]
fn buckets_keep_every_extreme_in_time_order() {
    let mut rng = Rng(25);
    let sets = [
        ("even", even(&mut rng)),
        ("bursty", bursty(&mut rng)),
        ("same x", same_x(&mut rng)),
        ("gappy", gappy(&mut rng)),
    ];
    for (name, s) in &sets {
        let mut base = Base::new();
        let mut window = Window::for_series(s, 2_000.0);
        let map = middle(&mut base, s, 2_000.0);
        let view = s.window(&mut window, &map, DRAW_1X);
        let (points, revision) = (view.points.to_vec(), view.revision);
        let stats = window.stats();
        assert!(!stats.whole, "{name}: thinned");
        assert_eq!(
            values(&points),
            reference(s, &map, DRAW_1X),
            "{name}: the buckets' extremes"
        );
        assert!(
            points.windows(2).all(|p| p[1][0] >= p[0][0]),
            "{name}: x runs forward"
        );
        let most = POINTS_PER_PX * 2_000.0 * 1.5 + 8.0;
        assert!(f(points.len()) <= most, "{name}: {} points", points.len());

        // A pan of an eighth of the view stays inside the margin.
        let span = map.x.end - map.x.start;
        let panned = base.follow(
            map.rect,
            map.x.start + span / 8.0..map.x.end + span / 8.0,
            map.y.clone(),
        );
        assert_eq!(panned.base, map.base);
        let again = s.window(&mut window, &panned, DRAW_1X);
        assert_eq!(
            again.revision, revision,
            "{name}: a pan inside the margin keeps the points"
        );
        assert_eq!(window.stats().writes, stats.writes);

        // Thinned afresh at the panned view, the buckets both covers hold
        // whole are the same.
        let mut fresh = Window::for_series(s, 2_000.0);
        let moved = values(s.window(&mut fresh, &panned, DRAW_1X).points);
        let per_px = span / 2_000.0;
        let (lo, hi) = (
            narrow(panned.x.start - span / 4.0 + 2.0 * per_px - f64::from(map.base[0])),
            narrow(map.x.end + span / 4.0 - 2.0 * per_px - f64::from(map.base[0])),
        );
        let shared = |p: &Vec<[f32; 2]>| -> Vec<[f32; 2]> {
            p.iter()
                .copied()
                .filter(|q| q[0] >= lo && q[0] <= hi)
                .collect()
        };
        let before = shared(&values(&points));
        assert!(before.len() > 100, "{name}: an overlap to compare");
        assert_eq!(shared(&moved), before, "{name}: a pan never regroups");

        // A view at the data's end keeps the newest point.
        let all = s.x_range().unwrap();
        let tail = Base::new().follow(
            [0.0, 0.0, 2_000.0, 400.0],
            all.end - (all.end - all.start) / 10.0..all.end,
            0.0..100.0,
        );
        let mut live = Window::for_series(s, 2_000.0);
        let shown = values(s.window(&mut live, &tail, DRAW_1X).points);
        assert_eq!(shown, reference(s, &tail, DRAW_1X), "{name}: at the end");
    }

    // The newest point ends the line though its bucket's extremes are
    // older: the last bucket (99_996..100_000, width 4) holds 0, 2, 1, 0,
    // and the earlier 0 wins.
    let s = series((0..100_000).map(|i| (f(i), [0.0, 2.0, 1.0][i % 3])));
    let map = Base::new().follow([0.0, 0.0, 1_000.0, 400.0], 0.0..99_999.0, 0.0..2.0);
    let mut window = Window::for_series(&s, 1_000.0);
    let points = s.window(&mut window, &map, DRAW_1X).points.to_vec();
    assert!(!window.stats().whole);
    assert_eq!(points.last(), Some(&[99_999.0, 0.0]));
    assert_eq!(values(&points), reference(&s, &map, DRAW_1X));
}

/// Test 25, gaps: one marker a gap, at its middle, none at the ends, none
/// inside a bucket that holds values.
#[test]
fn a_gap_is_one_marker_at_its_middle() {
    let nan = f64::NAN;
    let ys = [nan, 1.0, nan, nan, 4.0, 5.0, nan, 7.0, 8.0, nan];
    let s = series(ys.iter().enumerate().map(|(i, &y)| (f(i), y)));
    let map = Base::new().follow([0.0, 0.0, 100.0, 100.0], 0.0..9.0, 0.0..10.0);
    let mut window = Window::for_series(&s, 100.0);
    let view = s.window(&mut window, &map, DRAW_1X);
    let shown: Vec<[f32; 2]> = view.points.to_vec();
    assert_eq!(shown.len(), 7);
    assert_eq!(
        values(&shown),
        [[1.0, 1.0], [4.0, 4.0], [5.0, 5.0], [7.0, 7.0], [8.0, 8.0]]
    );
    let gaps: Vec<f32> = shown
        .iter()
        .filter(|p| p[1].is_nan())
        .map(|p| p[0])
        .collect();
    assert_eq!(gaps, [2.5, 6.0]);

    // Dense: buckets of 8 (100,000 pts / 500 px = 200 pts/px -> 200/16 = 12.5
    // -> bucket width 8); one value missing inside a bucket, and 100 in a
    // row, which empty whole buckets.
    let s = series((0..100_000).map(|i| {
        let missing = i == 40_005 || (60_000..60_100).contains(&i);
        (f(i), if missing { nan } else { f(i % 97) })
    }));
    let map = Base::new().follow([0.0, 0.0, 500.0, 100.0], 0.0..100_000.0, 0.0..100.0);
    let mut window = Window::for_series(&s, 500.0);
    let points = s.window(&mut window, &map, DRAW_1X).points.to_vec();
    assert!(!window.stats().whole);
    let at: Vec<usize> = (0..points.len())
        .filter(|&i| points[i][1].is_nan())
        .collect();
    assert_eq!(
        at.len(),
        1,
        "one marker for the run, none for the lone value"
    );
    let [before, gap, after] = [points[at[0] - 1], points[at[0]], points[at[0] + 1]];
    assert!(before[0] < 60_000.0 && after[0] >= 60_100.0);
    assert_eq!(gap[0], (before[0] + after[0]) / 2.0);
}

/// Test 26: the min/max tree against a plain scan on 10,000 random
/// queries, with missing values, on a series grown one push at a time.
#[test]
fn the_tree_matches_a_scan_on_ten_thousand_queries() {
    let mut rng = Rng(26);
    let s = series((0..20_000).map(|i| {
        let y = if rng.below(10) == 0 {
            f64::NAN
        } else {
            rng.unit() * 1e6 - 5e5
        };
        (f(i), y)
    }));
    assert!(
        s.stats().tree_nodes > 0,
        "past 4,096 points it keeps a tree"
    );
    for _ in 0..10_000 {
        let (a, b) = (rng.below(20_000), rng.below(20_000));
        let (lo, hi) = (a.min(b), a.max(b));
        // x = i, so the range holds points lo..=hi.
        let x = f(lo) - 0.5..f(hi) + 0.5;
        let mut want: Option<RangeInclusive<f64>> = None;
        for &y in s.ys()[lo..=hi].iter().filter(|y| !y.is_nan()) {
            want = Some(want.map_or(y..=y, |r| r.start().min(y)..=r.end().max(y)));
        }
        assert_eq!(s.y_range(x.clone()), want, "{x:?}");
    }
}

/// Where the GPU places a point: the plot's affine in `f32`.
fn placed(map: &PlotMap, p: [f32; 2]) -> [f32; 2] {
    let a = map.affine().unwrap();
    [p[0] * a[0][0] + a[2][0], p[1] * a[1][1] + a[2][1]]
}

/// Where the point belongs, worked in `f64`.
fn exact(map: &PlotMap, x: f64, y: f64) -> [f64; 2] {
    let [x0, y0, x1, y1] = map.rect.map(f64::from);
    [
        x0 + (x - map.x.start) * (x1 - x0) / (map.x.end - map.x.start),
        y1 - (y - map.y.start) * (y1 - y0) / (map.y.end - map.y.start),
    ]
}

/// The worst distance, in px, between where the GPU places a window's
/// points in the view and where they belong.
fn worst(s: &Series, map: &PlotMap) -> f64 {
    let mut window = Window::for_series(s, 800.0);
    let points = s.window(&mut window, map, DRAW_1X).points.to_vec();
    assert_eq!(points.len(), s.len(), "sent whole");
    let mut worst = 0.0_f64;
    let mut seen = 0;
    for (p, (&x, &y)) in points.iter().zip(s.xs().iter().zip(s.ys())) {
        if x < map.x.start || x > map.x.end {
            continue;
        }
        seen += 1;
        let (got, want) = (placed(map, *p), exact(map, x, y));
        for axis in 0..2 {
            worst = worst.max((f64::from(got[axis]) - want[axis]).abs());
        }
    }
    assert!(seen > 0, "points in the view");
    worst
}

/// Test 27: values of 1,250,000 ± 50 at times in seconds land within
/// 0.01 px. The control takes the y base off: an `f32` at 1,250,000 steps
/// by 0.125, a whole px here, and it misses by a quarter px or more.
#[test]
fn values_near_a_million_land_within_a_hundredth_of_a_px() {
    let s = series((0..1_000).map(|i| {
        let x = 1.7e9 + f(i) * 3_600.0;
        (x, 1_250_000.0 + 50.0 * (f(i) * 0.37).sin())
    }));
    let x = s.x_range().unwrap();
    let mut base = Base::new();
    let map = base.follow(
        [10.0, 20.0, 810.0, 820.0],
        x.clone(),
        1_249_950.0..1_250_050.0,
    );
    let error = worst(&s, &map);
    assert!(error <= 0.01, "{error} px");

    let x_only = PlotMap {
        base: [map.base[0], 0.0],
        ..map.clone()
    };
    let control = worst(&s, &x_only);
    assert!(control >= 0.25, "control: without the y base, {control} px");

    // At the edge of the reach the base stays, and the composed f32 error
    // (the point, the scale and the offset) is still within 0.02 px.
    let near = base.follow(
        [10.0, 20.0, 810.0, 820.0],
        x.start..x.start + 36_000.0,
        1_249_950.0..1_250_050.0,
    );
    let far_x = x.start + 2.6e6..x.start + 2.6e6 + 36_000.0;
    let far = base.follow([10.0, 20.0, 810.0, 820.0], far_x, 1_249_950.0..1_250_050.0);
    assert_eq!(
        far.base, near.base,
        "about 58,600 px away: within the reach"
    );
    let error = worst(&s, &far);
    assert!(error <= 0.02, "{error} px at the reach's edge");
}

/// A window writes again when its map moves past what it holds: a pan
/// past the margin, a zoom to another bucket width, a new base, new data;
/// and keeps its points otherwise.
#[test]
fn a_window_writes_again_only_when_its_map_or_data_moves() {
    let mut rng = Rng(7);
    let points: Vec<(f64, f64)> = (0..40_000).map(|i| (f(i), rng.unit())).collect();
    let mut s = series(points.iter().copied());
    let mut base = Base::new();
    let rect = [0.0, 0.0, 1_000.0, 100.0];
    let mut window = Window::for_series(&s, 1_000.0);
    let mut write = |s: &Series, map: &PlotMap| {
        let view = s.window(&mut window, map, DRAW_1X);
        assert_eq!(view.base, map.base);
        (view.revision, window.stats().writes, window.stats().whole)
    };
    let first = base.follow(rect, 10_000.0..20_000.0, 0.0..1.0);
    let (r1, _, whole) = write(&s, &first);
    assert!(!whole);
    let inside = base.follow(rect, 11_000.0..21_000.0, 0.0..1.0);
    assert_eq!(
        write(&s, &inside),
        (r1, 1, false),
        "a pan inside the margin"
    );
    let past = base.follow(rect, 16_000.0..26_000.0, 0.0..1.0);
    assert_eq!(write(&s, &past).1, 2, "a pan past the margin");
    let zoom = base.follow(rect, 16_000.0..18_000.0, 0.0..1.0);
    assert_eq!(write(&s, &zoom).1, 3, "a zoom to another bucket width");
    let moved = PlotMap {
        base: [zoom.base[0] + 512.0, zoom.base[1]],
        ..zoom.clone()
    };
    let (r4, w4, _) = write(&s, &moved);
    assert_eq!(w4, 4, "a new base");
    assert_eq!(write(&s, &moved), (r4, 4, false), "the same map again");

    s.clear();
    for &(x, y) in &points {
        s.push(x, y).unwrap();
    }
    let (r5, w5, _) = write(&s, &moved);
    assert_eq!(w5, 5, "new data");
    assert_ne!(r5, r4);
    let mut fresh = Window::for_series(&s, 1_000.0);
    assert_eq!(
        s.window(&mut fresh, &moved, DRAW_1X).points,
        s.window(&mut window, &moved, DRAW_1X).points,
        "refilled, the same points as a fresh window"
    );
}

/// A smooth window sent whole keeps its points through a resize when the
/// line is too dense to smooth, and when it is smoothed, until the scale
/// crosses a power of two.
#[test]
fn a_smooth_window_keeps_its_points_through_a_resize() {
    let mut rng = Rng(8);
    let dense = series((0..3_000).map(|i| (f(i), rng.unit())));
    let mut base = Base::new();
    let mut window = Window::for_series(&dense, 1_000.0).smooth(true);
    for width in [800.0, 300.0, 1_000.0, 120.0, 513.0] {
        let map = base.follow([0.0, 0.0, width, 100.0], 0.0..2_999.0, 0.0..1.0);
        dense.window(&mut window, &map, DRAW_1X);
    }
    let stats = window.stats();
    assert!(stats.whole && !stats.smoothed);
    assert_eq!((stats.writes, stats.kept), (1, 4));

    let sparse = series((0..100).map(|i| (f(i), rng.unit())));
    let mut window = Window::for_series(&sparse, 1_000.0).smooth(true);
    let mut base = Base::new();
    // 99 units: 10.1, 9.1 and 4.0 px a unit (powers 16, 16, 8).
    for width in [1_000.0, 900.0, 400.0] {
        let map = base.follow([0.0, 0.0, width, 100.0], 0.0..99.0, 0.0..1.0);
        sparse.window(&mut window, &map, DRAW_1X);
    }
    let stats = window.stats();
    assert!(stats.whole && stats.smoothed);
    assert_eq!((stats.writes, stats.kept), (2, 1));
}

/// A zoom inside a thinned window's margin moves its density across the
/// smoothing limit and keeps its buckets: the line is smoothed, or straight,
/// as a window that holds nothing yet draws it, whatever it showed before.
#[test]
fn a_zoom_inside_the_margin_smooths_as_a_fresh_window_does() {
    // One point every 0.7 units, and a plot 1,000 px wide: a view of 420
    // units holds 0.6 points a px, one of 320 units 0.46. Buckets are 2^-6
    // units wide for both.
    let mut rng = Rng(12);
    let s = series((0..10_000).map(|i| (f(i) * 0.7, rng.unit())));
    let view = |base: &mut Base, units: f64| {
        let x = 3_000.0 - units / 2.0..3_000.0 + units / 2.0;
        base.follow([0.0, 0.0, 1_000.0, 100.0], x, 0.0..1.0)
    };
    for (from, to) in [(420.0, 320.0), (320.0, 420.0)] {
        let mut base = Base::new();
        let mut live = Window::for_series(&s, 1_000.0).smooth(true);
        s.window(&mut live, &view(&mut base, from), DRAW_1X);
        assert!(!live.stats().whole);
        assert_eq!(live.stats().smoothed, from < 350.0, "{from} units");
        let map = view(&mut base, to);
        s.window(&mut live, &map, DRAW_1X);
        assert_eq!(live.stats().smoothed, to < 350.0, "{from} to {to} units");
        let mut fresh = Window::for_series(&s, 1_000.0).smooth(true);
        s.window(&mut fresh, &map, DRAW_1X);
        assert_eq!(live.stats().smoothed, fresh.stats().smoothed);
        // The same view again writes nothing.
        let writes = live.stats().writes;
        s.window(&mut live, &map, DRAW_1X);
        assert_eq!(live.stats().writes, writes, "{from} to {to}, again");
    }
}

/// The same where points are unevenly spaced, on a zoom and on a pan that
/// keep their buckets: the part of the series in view decides, not the
/// points the window holds from the last view, nor a point far beyond it.
#[test]
fn uneven_points_smooth_by_the_view_alone() {
    // From an x, so many points so far apart.
    let steps = |parts: &[(f64, f64, u32)]| {
        let mut rng = Rng(14);
        let mut out = Vec::new();
        for &(from, step, points) in parts {
            out.extend((0..points).map(|i| (f64::from(i).mul_add(step, from), rng.unit())));
        }
        series(out)
    };
    let sparse_then_dense = steps(&[(0.0, 5.0, 331), (1_700.0, 0.5, 2_601)]);
    let then_denser = steps(&[(0.0, 5.0, 331), (1_700.0, 0.1, 6_001)]);
    let one_far = steps(&[(-1e6, 1.0, 1), (1_000.0, 1.5, 12_667)]);
    let cases = [
        (
            &sparse_then_dense,
            0.0..1_900.0,
            false,
            400.0..1_400.0,
            true,
        ),
        (&then_denser, 300.0..1_300.0, true, 500.0..1_500.0, false),
        (&one_far, 1_000.0..2_900.0, false, 1_500.0..2_600.0, false),
    ];
    for (n, (s, from, first, to, then)) in cases.into_iter().enumerate() {
        let mut base = Base::new();
        let mut view =
            |x: std::ops::Range<f64>| base.follow([0.0, 0.0, 1_000.0, 100.0], x, 0.0..1.0);
        let mut live = Window::for_series(s, 1_000.0).smooth(true);
        s.window(&mut live, &view(from), DRAW_1X);
        assert!(!live.stats().whole, "case {n}");
        assert_eq!(live.stats().smoothed, first, "case {n}, at first");
        let map = view(to);
        s.window(&mut live, &map, DRAW_1X);
        assert_eq!(live.stats().smoothed, then, "case {n}, then");
        let mut fresh = Window::for_series(s, 1_000.0).smooth(true);
        s.window(&mut fresh, &map, DRAW_1X);
        assert_eq!(fresh.stats().smoothed, then, "case {n}, a fresh window");
    }
}

/// A line of a point a month stays a curve however far the view is zoomed
/// in, wherever a pan puts it, while the view and its margins hold a point:
/// the points sent beyond each side bend it.
#[test]
fn a_smooth_line_zoomed_past_its_points_stays_a_curve() {
    let s = series((0..12).map(|i| (f(i), f(i % 3))));
    let mut window = Window::for_series(&s, 1_000.0).smooth(true);
    for step in 0..60 {
        let from = 2.0 + 0.1 * f(step);
        let map = Base::new().follow([0.0, 0.0, 1_000.0, 100.0], from..from + 1.3, 0.0..2.0);
        s.window(&mut window, &map, DRAW_1X);
        assert!(!window.stats().whole, "from {from}");
        assert!(window.stats().smoothed, "from {from}");
    }
}

/// A short series sent whole while its far end is a year off screen: 600
/// points a minute apart, then 4,096 within 7 s. As `f32` from the base that
/// burst would close up under what a pixel column reads, so it is thinned.
#[test]
fn a_burst_far_from_the_view_is_not_sent_whole() {
    let far = 400.0 * 86_400.0;
    let points = (0..600)
        .map(|i| (f(i) * 60.0, 0.5))
        .chain((0..4_096).map(|i| (far + f(i) * 7.02 / 4_095.0, 0.5)));
    let s = series(points);
    let mut window = Window::for_series(&s, 1_000.0);
    let map = Base::new().follow([0.0, 0.0, 1_000.0, 100.0], 0.0..1_000.0, 0.0..1.0);
    s.window(&mut window, &map, DRAW_1X);
    assert!(!window.stats().whole);
    // The same burst eleven hours off goes whole.
    let points = (0..600)
        .map(|i| (f(i) * 60.0, 0.5))
        .chain((0..4_096).map(|i| (40_000.0 + f(i) * 7.02 / 4_095.0, 0.5)));
    let s = series(points);
    let mut window = Window::for_series(&s, 1_000.0);
    s.window(&mut window, &map, DRAW_1X);
    assert!(window.stats().whole);
}

/// The base stays within reach of a pan and moves past it.
#[test]
fn the_base_moves_only_past_its_reach() {
    let mut base = Base::new();
    let day = 86_400.0;
    let first = base.follow([0.0, 0.0, 1_000.0, 100.0], 1.7e9..1.7e9 + day, 0.0..1.0);
    // 86.4 s a px: the reach is about 5.66 million s.
    let reach = BASE_REACH_PX * 86.4;
    let near = base.follow(
        [0.0, 0.0, 1_000.0, 100.0],
        1.7e9 + reach - 2.0 * day..1.7e9 + reach - day,
        0.0..1.0,
    );
    assert_eq!(near.base, first.base);
    let far = base.follow(
        [0.0, 0.0, 1_000.0, 100.0],
        1.7e9 + reach..1.7e9 + reach + day,
        0.0..1.0,
    );
    assert_ne!(far.base[0], first.base[0]);
    assert!((f64::from(far.base[0]) - (1.7e9 + reach)).abs() <= 128.0);
}

/// Test 28: the smooth line never leaves its two points' range.
#[test]
fn the_smooth_line_never_leaves_its_two_points_range() {
    let mut rng = Rng(28);
    let mut x = 0.0;
    let s = series((0..300).map(|i| {
        // Uneven steps, a repeated x now and then, sharp turns, gaps.
        if i % 37 != 0 {
            x += 1.0 + rng.unit() * 20.0;
        }
        let y = if rng.below(25) == 0 {
            f64::NAN
        } else {
            rng.unit() * 100.0
        };
        (x, y)
    }));
    let all = s.x_range().unwrap();
    let map = Base::new().follow([0.0, 0.0, 2_000.0, 400.0], all.clone(), 0.0..100.0);
    let mut window = Window::for_series(&s, 2_000.0).smooth(true);
    let out = s.window(&mut window, &map, DRAW_1X).points.to_vec();
    assert!(window.stats().smoothed);
    let [bx, by] = map.base.map(f64::from);
    let given: Vec<[f32; 2]> = s
        .xs()
        .iter()
        .zip(s.ys())
        .filter(|(_, y)| !y.is_nan())
        .map(|(&x, &y)| [narrow(x - bx), narrow(y - by)])
        .collect();
    assert!(
        out.len() > given.len() * 2,
        "smoothed: {} pieces",
        out.len()
    );
    let mut at: Option<usize> = None;
    let mut between = 0;
    for p in &out {
        if p[1].is_nan() {
            continue;
        }
        let next = at.map_or(0, |k| k + 1);
        if given.get(next) == Some(p) {
            at = Some(next);
            continue;
        }
        let k = at.expect("the line starts on its first point");
        let ([x0, y0], [x1, y1]) = (given[k], given[k + 1]);
        assert!(p[0] >= x0 && p[0] <= x1, "{p:?} outside {x0}..{x1}");
        assert!(
            p[1] >= y0.min(y1) && p[1] <= y0.max(y1),
            "{p:?} outside {y0}, {y1}"
        );
        between += 1;
    }
    assert_eq!(at, Some(given.len() - 1), "every point is on the line");
    assert!(between > 0);
}

/// Dense data is not smoothed: above half a point a px it adds nothing.
#[test]
fn a_dense_line_is_not_smoothed() {
    let mut rng = Rng(5);
    let s = series((0..3_000).map(|i| (f(i), rng.unit())));
    let map = Base::new().follow([0.0, 0.0, 2_000.0, 400.0], 0.0..3_000.0, 0.0..1.0);
    let mut window = Window::for_series(&s, 2_000.0).smooth(true);
    assert_eq!(s.window(&mut window, &map, DRAW_1X).points.len(), 3_000);
    assert!(!window.stats().smoothed);
}

/// The whole-series rule keys on the plot's own device width and column
/// limit: a series within 32 points a device px of the plot's width goes
/// whole once and keeps its revision across resizes while it still fits;
/// shrinking the plot past that density thins it.
#[test]
fn a_series_within_its_plots_density_goes_whole_and_a_resize_writes_nothing() {
    let mut rng = Rng(2);
    let s = series((0..4_000).map(|i| (f(i), rng.unit())));
    let mut base = Base::new();
    let mut window = Window::for_series(&s, 2_000.0);
    let map = base.follow([0.0, 0.0, 800.0, 300.0], 1_000.0..2_000.0, 0.0..1.0);
    let first = s.window(&mut window, &map, DRAW_1X);
    assert_eq!(first.points.len(), 4_000);
    let revision = first.revision;
    assert!(window.stats().whole);
    for (width, x) in [
        (600.0, 1_000.0..2_000.0),
        (1_000.0, 0.0..4_000.0),
        (150.0, 3_000.0..3_010.0),
    ] {
        let resized = base.follow([0.0, 0.0, width, 300.0], x, 0.0..1.0);
        assert_eq!(s.window(&mut window, &resized, DRAW_1X).revision, revision);
    }
    assert_eq!(window.stats().writes, 1);
    assert_eq!(window.stats().kept, 3);

    // Narrower than 4,000 / 32 = 125 device px: keys on the plot's own width
    // (not max_px = 2,000) and thins.
    let narrow_plot = base.follow([0.0, 0.0, 100.0, 300.0], 0.0..4_000.0, 0.0..1.0);
    s.window(&mut window, &narrow_plot, DRAW_1X);
    assert!(!window.stats().whole, "100 px plot thins 4,000 points");
}

/// What a window costs by count. Over 2/3 of 1,000,000 even points: at most
/// 40 reads a bucket on a 200 px plot (about 180 points a bucket, which a
/// plain scan reads whole). On a 2,000 px one (about 12 a bucket, too few for
/// the tree to save a read) at most 32 buckets a px of the view and its
/// margins, and two points a bucket. An append writes at most 5 tree nodes.
/// 100,000 bursty points over 2,000 px send two a bucket at most, under a
/// tenth of the series.
#[test]
fn a_window_reads_and_sends_a_few_points_a_bucket() {
    let mut rng = Rng(9);
    let mut s = Series::with_capacity(1_000_001);
    for i in 0..1_000_000 {
        s.push(f(i) * 1.37 + rng.unit(), rng.unit()).unwrap();
    }
    let all = s.x_range().unwrap();
    let span = all.end - all.start;
    // 200 px wide over 2/3 of 1,000,000 points -> ~187 points per 1/16 px
    // bucket: the 16-ary tree answers in ~28 reads a bucket (<= 40), whereas
    // a plain scan reads ~187.
    let map = Base::new().follow(
        [0.0, 0.0, 200.0, 400.0],
        all.start + span / 6.0..all.end - span / 6.0,
        0.0..1.0,
    );
    let mut window = Window::for_series(&s, 200.0);
    s.window(&mut window, &map, DRAW_1X);
    let stats = window.stats();
    assert!(stats.buckets > 4_000);
    let per_bucket =
        f(usize::try_from(stats.reads).unwrap()) / f(usize::try_from(stats.buckets).unwrap());
    assert!(per_bucket <= 40.0, "{per_bucket} reads a bucket");

    let wide = PlotMap {
        rect: [0.0, 0.0, 2_000.0, 400.0],
        ..map
    };
    let mut window = Window::for_series(&s, 2_000.0);
    let sent = s.window(&mut window, &wide, DRAW_1X).points.len();
    let stats = window.stats();
    assert!(!stats.whole && stats.buckets > 40_000);
    // The view and a quarter of it on each side: 3,000 px.
    let buckets = usize::try_from(stats.buckets).unwrap();
    assert!(buckets <= 32 * 3_000 + 2, "{buckets} buckets");
    assert!(
        sent <= 64 * 3_000 + 8,
        "{sent} points of {} in {buckets} buckets",
        s.len()
    );

    assert_eq!(s.stats().tree_nodes, 66_669);
    s.push(all.end + 1.0, 0.5).unwrap();
    assert!(s.stats().push_nodes <= 5, "{:?}", s.stats());

    let b = bursty(&mut rng);
    let x = b.x_range().unwrap();
    let map = Base::new().follow([0.0, 0.0, 2_000.0, 400.0], x, 0.0..1.0);
    let mut window = Window::for_series(&b, 2_000.0);
    let sent = b.window(&mut window, &map, DRAW_1X).points.len();
    let buckets = usize::try_from(window.stats().buckets).unwrap();
    assert!(
        sent <= 2 * buckets + 3,
        "{sent} points of {buckets} buckets"
    );
    assert!(sent < b.len() / 10, "{sent} of {} points", b.len());
}

/// A push keeps x running forward and refuses what cannot be drawn.
#[test]
fn a_push_refuses_backwards_and_infinite_points() {
    let mut s = Series::new();
    s.push(1.0, 2.0).unwrap();
    assert_eq!(s.push(0.5, 1.0), Err(Refused::Backwards));
    assert_eq!(s.push(f64::NAN, 1.0), Err(Refused::NotFinite));
    assert_eq!(s.push(2.0, f64::INFINITY), Err(Refused::NotFinite));
    assert_eq!(
        s.push(1.0, f64::NAN),
        Ok(()),
        "a missing value at the same x"
    );
    assert_eq!(s.len(), 2);
    assert_eq!(s.y_range(0.0..10.0), Some(2.0..=2.0));
    s.clear();
    assert!(s.is_empty());
    assert_eq!(s.y_range(0.0..10.0), None);
}

/// A series after [`Series::set_last`] answers and draws as one pushed with
/// that value from the start: with a tree and without, when the old value
/// was the lowest or the highest, and when the value goes missing and comes
/// back. An equal value, and an empty series, change nothing.
#[test]
fn a_new_last_value_reads_as_if_it_had_been_pushed() {
    let mut rng = Rng(21);
    for n in [1, 2, 300, 4_096, 4_097, 70_000] {
        let mut ys: Vec<f64> = (0..n).map(|_| rng.unit() * 100.0).collect();
        let build = |ys: &[f64]| series(ys.iter().enumerate().map(|(i, &y)| (f(i), y)));
        let mut live = build(&ys);
        for y in [-5.0, 250.0, 50.0, f64::NAN, 50.0, -5.0] {
            assert_eq!(live.set_last(y), Ok(true), "{n}: {y}");
            *ys.last_mut().unwrap() = y;
            assert!(live.stats().push_nodes <= 5, "{:?}", live.stats());
            let fresh = build(&ys);
            for from in [0, n / 2, n - 1] {
                let x = f(from)..f(n);
                assert_eq!(
                    live.y_range(x.clone()),
                    fresh.y_range(x),
                    "{n}: {y} from {from}"
                );
            }
            // Whole and zoomed in on the last tenth.
            for x in [0.0..f(n), f(n) * 0.9..f(n)] {
                let map = Base::new().follow([0.0, 0.0, 200.0, 100.0], x, -10.0..260.0);
                let mut a = Window::for_series(&live, 200.0);
                let mut b = Window::for_series(&fresh, 200.0);
                let shown = live.window(&mut a, &map, DRAW_1X).points.to_vec();
                assert_eq!(
                    values(&shown),
                    values(fresh.window(&mut b, &map, DRAW_1X).points),
                    "{n}: {y}"
                );
            }
        }
        assert_eq!(live.set_last(-5.0), Ok(false), "the value it has");
        assert_eq!(live.set_last(f64::INFINITY), Err(Refused::NotFinite));
        assert_eq!(live.ys().last(), Some(&-5.0), "refused, so kept");
        // The next point goes on from it.
        live.push(f(n), 1.0).unwrap();
        ys.push(1.0);
        let all = 0.0..f(n + 1);
        assert_eq!(live.y_range(all.clone()), build(&ys).y_range(all));
    }
    let mut empty = Series::new();
    assert_eq!(empty.set_last(1.0), Ok(false), "no point to give it to");
    assert!(empty.is_empty());
}

/// A window on a view zoomed in at the series' end shows a new last value;
/// one that lies far from the end holds the same points as before. Either
/// writes again: a window keeps its points only while the series is as it
/// was.
#[test]
fn a_new_last_value_shows_where_the_view_holds_it() {
    let mut rng = Rng(22);
    let mut s = series((0..100_000).map(|i| (f(i), rng.unit())));
    let mut base = Base::new();
    let view = |base: &mut Base, x| base.follow([0.0, 0.0, 400.0, 100.0], x, 0.0..10.0);
    let near = view(&mut base, 99_000.0..99_999.0);
    let far = view(&mut Base::new(), 10_000.0..11_000.0);
    let mut windows = [near, far].map(|map| (Window::for_series(&s, 400.0), map));
    let show = |s: &Series, windows: &mut [(Window, PlotMap); 2]| {
        let [a, b] = windows;
        [a, b].map(|(window, map)| s.window(window, map, DRAW_1X).points.to_vec())
    };
    let before = show(&s, &mut windows);
    assert_eq!(s.set_last(9.0), Ok(true));
    let after = show(&s, &mut windows);
    let last = after[0].last().unwrap();
    assert_eq!(last[1] + windows[0].1.base[1], 9.0, "the line's end");
    assert_ne!(after[0], before[0]);
    assert_eq!(
        after[1], before[1],
        "off screen, the points are as they were"
    );
    assert!(windows.iter().all(|(window, _)| window.stats().writes == 2));
}

/// Deterministic random walk with day-to-day noise and occasional spikes
/// (matching the thinning experiment's generator), y in `0..=100`, x = index.
fn noisy_series(n: usize, seed: u64) -> Series {
    let mut state = seed;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        f64::from((state >> 40) as u32) / f64::from(1u32 << 24)
    };
    let mut level = 50.0_f64;
    let mut s = Series::with_capacity(n);
    for i in 0..n {
        level = (level + (next() - 0.5) * 2.0).clamp(15.0, 85.0);
        let mut y = level + (next() - 0.5) * 12.0;
        if next() < 0.0015 {
            y += if next() < 0.5 { -30.0 } else { 30.0 };
        }
        s.push(f(i), y.clamp(0.0, 100.0)).unwrap();
    }
    s
}

/// The narrowest x extent of `k` consecutive points (matching kui-core's
/// column-density check), or infinity with fewer than `k` points.
fn narrowest_span(points: &[[f32; 2]], k: usize) -> f64 {
    points
        .windows(k)
        .map(|run| f64::from(run[k - 1][0]) - f64::from(run[0][0]))
        .fold(f64::INFINITY, f64::min)
}

/// Maximum segments whose horizontal footprint enters any device pixel
/// column's reach (`stroke_dev + 4` device px).
fn max_column_segments(points: &[[f32; 2]], map: &PlotMap, draw: DrawSpec) -> usize {
    let a = map.affine().unwrap();
    let scale = f64::from(draw.scale);
    let ax = f64::from(a[0][0]) * scale;
    let bx = f64::from(a[2][0]) * scale;
    let width_dev = (f64::from(map.rect[2] - map.rect[0]) * scale).ceil() as usize;
    let half_reach = (f64::from(draw.stroke_pt) * scale + 4.0) * 0.5;
    let mut segs: Vec<[f64; 2]> = Vec::new();
    for pair in points.windows(2) {
        if pair[0][1].is_nan() || pair[1][1].is_nan() {
            continue;
        }
        let x0 = ax * f64::from(pair[0][0]) + bx;
        let x1 = ax * f64::from(pair[1][0]) + bx;
        segs.push([x0.min(x1), x0.max(x1)]);
    }
    let mut left = 0;
    let mut worst = 0;
    for px in 0..width_dev {
        let centre = px as f64 + 0.5;
        let lo = centre - half_reach;
        let hi = centre + half_reach;
        while left < segs.len() && segs[left][1] < lo {
            left += 1;
        }
        let mut count = 0;
        let mut i = left;
        while i < segs.len() && segs[i][0] <= hi {
            if segs[i][1] >= lo {
                count += 1;
            }
            i += 1;
        }
        worst = worst.max(count);
    }
    worst
}

/// A series line as the series rule draws it, over white: 64 thin columns a
/// pixel, the exact union of the round-ended strokes down each, in linear
/// light, encoded to sRGB8. `kui-oracle`'s rule, sorting each column's
/// strokes once and not once a row, so a test can draw 40,000 points;
/// `the_tests_rasterizer_draws_as_the_oracle` holds it to the oracle's
/// bytes.
fn rasterize_line(
    width: u32,
    height: u32,
    affine: [[f32; 2]; 3],
    points: &[[f32; 2]],
    stroke_dev: f32,
) -> Vec<u8> {
    const SUBCOLUMNS: usize = 64;
    let [[ax, _], [_, ay], [bx, by]] = affine.map(|c| c.map(f64::from));
    let mut runs: Vec<(Vec<[f64; 2]>, f64, f64)> = Vec::new();
    let mut cur: Vec<[f64; 2]> = Vec::new();
    let mut from = f64::NEG_INFINITY;
    for &[x, y] in points {
        let px = ax * f64::from(x) + bx;
        if y.is_nan() {
            if !cur.is_empty() {
                runs.push((std::mem::take(&mut cur), from, px));
            }
            from = px;
        } else {
            cur.push([px, ay * f64::from(y) + by]);
        }
    }
    if !cur.is_empty() {
        runs.push((cur, from, f64::INFINITY));
    }

    let half = f64::from(stroke_dev) * 0.5;
    let fg = [30u8, 90, 200].map(kui_types::srgb8_to_linear);
    let cols = width as usize;
    let rows = height as usize;
    let mut out = vec![255u8; cols * rows * 4];
    let mut line_sum = vec![0.0_f64; rows];
    let mut spans: Vec<[f64; 2]> = Vec::new();
    let mut cursors = vec![0usize; runs.len()];

    for px in 0..cols {
        line_sum.fill(0.0);
        for col in 0..SUBCOLUMNS {
            let sample_x = px as f64 + (col as f64 + 0.5) / SUBCOLUMNS as f64;
            let Some((r_idx, (pts, _, _))) = runs
                .iter()
                .enumerate()
                .find(|(_, (_, r_from, r_to))| sample_x >= *r_from && sample_x < *r_to)
            else {
                continue;
            };
            spans.clear();
            if pts.len() == 1 {
                spans.extend(stroke_span(pts[0], pts[0], half, sample_x));
            } else {
                let cursor = &mut cursors[r_idx];
                while *cursor + 1 < pts.len() && pts[*cursor + 1][0] < sample_x - half {
                    *cursor += 1;
                }
                let mut seg = *cursor;
                while seg + 1 < pts.len() && pts[seg][0] <= sample_x + half {
                    if sample_x >= pts[seg][0] - half && sample_x <= pts[seg + 1][0] + half {
                        spans.extend(stroke_span(pts[seg], pts[seg + 1], half, sample_x));
                    }
                    seg += 1;
                }
            }
            if !spans.is_empty() {
                spans.sort_by(|a, b| a[0].total_cmp(&b[0]));
                let y_lo = spans[0][0];
                let y_hi = spans.iter().map(|s| s[1]).fold(f64::NEG_INFINITY, f64::max);
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped to image rows"
                )]
                let r_lo = (y_lo.floor().clamp(0.0, rows as f64)) as usize;
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped to image rows"
                )]
                let r_hi = (y_hi.ceil().clamp(0.0, rows as f64)) as usize;
                for (row, sum) in line_sum[r_lo..r_hi].iter_mut().enumerate() {
                    *sum += union_in_sorted(&spans, (r_lo + row) as f64);
                }
            }
        }
        for (row, &sum) in line_sum.iter().enumerate() {
            #[expect(clippy::cast_possible_truncation, reason = "coverage is f32")]
            let cov = (sum / SUBCOLUMNS as f64) as f32;
            if cov <= 0.0 {
                continue;
            }
            let keep = 1.0 - cov.clamp(0.0, 1.0);
            let idx = (row * cols + px) * 4;
            out[idx] = srgb_encode(fg[0] * cov + keep);
            out[idx + 1] = srgb_encode(fg[1] * cov + keep);
            out[idx + 2] = srgb_encode(fg[2] * cov + keep);
            out[idx + 3] = unorm(cov + keep);
        }
    }
    out
}

fn stroke_span(start: [f64; 2], end: [f64; 2], half: f64, sample_x: f64) -> Option<[f64; 2]> {
    let mut span: Option<[f64; 2]> = None;
    let mut take = |y: f64| {
        span = Some(match span {
            Some([lo, hi]) => [lo.min(y), hi.max(y)],
            None => [y, y],
        });
    };
    for center in [start, end] {
        let dist = sample_x - center[0];
        if dist.abs() <= half {
            let rad = (half * half - dist * dist).max(0.0).sqrt();
            take(center[1] - rad);
            take(center[1] + rad);
        }
    }
    let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
    let len = dx.hypot(dy);
    if len > 0.0 {
        let normal = [-dy / len * half, dx / len * half];
        for side in [1.0, -1.0] {
            let (edge0, edge1) = (
                [start[0] + side * normal[0], start[1] + side * normal[1]],
                [end[0] + side * normal[0], end[1] + side * normal[1]],
            );
            let (lo, hi) = (edge0[0].min(edge1[0]), edge0[0].max(edge1[0]));
            if edge1[0] != edge0[0] && sample_x >= lo && sample_x <= hi {
                take(
                    edge0[1]
                        + (sample_x - edge0[0]) / (edge1[0] - edge0[0]) * (edge1[1] - edge0[1]),
                );
            }
        }
    }
    span
}

fn union_in_sorted(spans: &[[f64; 2]], r: f64) -> f64 {
    let (mut total, mut reach) = (0.0, f64::NEG_INFINITY);
    for &[lo, hi] in spans {
        let lo = lo.max(reach).max(r);
        let hi = hi.min(r + 1.0);
        if hi > lo {
            total += hi - lo;
        }
        reach = reach.max(hi);
    }
    total
}

fn srgb_encode(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let encoded = if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    unorm(encoded)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255"
)]
fn unorm(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// [`rasterize_line`]'s picture, drawn by `kui-oracle`.
fn oracle_line(
    width: u32,
    height: u32,
    affine: [[f32; 2]; 3],
    points: &[[f32; 2]],
    stroke_dev: f32,
) -> Vec<u8> {
    let [w, h] = [width, height].map(|v| narrow(f64::from(v)));
    let rows = [RowResolved::new(affine, 1.0, 0, [0.0, 0.0, w, h])];
    let row = RowIndex::new(0).unwrap();
    let ink = Paint::Literal(Color::rgb(30, 90, 200));
    let items: Vec<Item> = (0..width.div_ceil(16))
        .map(|chunk| SeriesDrawRec::line(0, chunk, ink, stroke_dev, row).into())
        .collect();
    let range = SeriesRange {
        points,
        base_y: 0.0,
        walk: None,
    };
    let scene = Scene {
        width,
        height,
        clear: [1.0; 4],
        palette: &[],
        rows: &rows,
        dashes: &[],
    };
    let frame = kui_oracle::render_with_ranges(
        &scene,
        &Glyphs::default(),
        &[range],
        &items,
        Sampling::Native,
    );
    frame.image().as_raw().clone()
}

/// [`rasterize_line`], which the thinning proof below judges by, draws what
/// the oracle draws, byte for byte: noise at three strokes and two scales,
/// gaps, a lone point, points at one x.
#[test]
fn the_tests_rasterizer_draws_as_the_oracle() {
    let noise = noisy_series(900, 7);
    let nan = f64::NAN;
    let gaps = series(
        [2.0, 7.0, nan, 3.0, nan, nan, 9.0, 1.0, 1.5, nan]
            .into_iter()
            .enumerate()
            .map(|(i, y)| (f(i) * 100.0, y * 10.0)),
    );
    let steep = series((0..300).map(|i| (f(i / 3) * 9.0, f((i * 37) % 100))));
    for (name, s) in [("noise", &noise), ("gaps", &gaps), ("steep", &steep)] {
        for (scale, stroke_pt) in [(1.0_f32, 0.5_f32), (1.0, 6.0), (2.0, 1.5)] {
            let mut base = Base::new();
            let map = base.follow([0.0, 0.0, 90.0, 40.0], 0.0..900.0, -10.0..110.0);
            let points = unthinned_points(s, &map);
            let [w, h] = [90, 40].map(|v| v * if scale > 1.0 { 2 } else { 1 });
            let affine = device_affine(&map, scale);
            let ours = rasterize_line(w, h, affine, &points, stroke_pt * scale);
            let oracle = oracle_line(w, h, affine, &points, stroke_pt * scale);
            assert_eq!(ours.len(), oracle.len());
            let differ = ours.iter().zip(&oracle).filter(|(a, b)| a != b).count();
            assert_eq!(differ, 0, "{name} at {scale}x, {stroke_pt} pt: bytes");
            assert!(ours.iter().any(|&b| b != 255), "{name}: it draws");
            // Control: a stroke a tenth of a px wider is another picture.
            let wider = oracle_line(w, h, affine, &points, stroke_pt * scale + 0.1);
            assert_ne!(ours, wider, "{name} at {scale}x, {stroke_pt} pt");
        }
    }
}

/// Compare two RGBA images: worst channel delta and mean delta over inked pixels.
fn image_diff(a: &[u8], b: &[u8]) -> (u8, f64) {
    let (mut max, mut sum, mut inked) = (0u8, 0u64, 0usize);
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let d = pa
            .iter()
            .zip(pb)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        max = max.max(d);
        if pa.iter().take(3).any(|&c| c != 255) || pb.iter().take(3).any(|&c| c != 255) {
            inked += 1;
            sum += u64::from(d);
        }
    }
    (max, sum as f64 / inked.max(1) as f64)
}

fn device_affine(map: &PlotMap, scale: f32) -> [[f32; 2]; 3] {
    let a = map.affine().unwrap();
    [
        [a[0][0] * scale, 0.0],
        [0.0, a[1][1] * scale],
        [a[2][0] * scale, a[2][1] * scale],
    ]
}

fn unthinned_points(s: &Series, map: &PlotMap) -> Vec<[f32; 2]> {
    let [bx, by] = map.base.map(f64::from);
    s.xs()
        .iter()
        .zip(s.ys())
        .map(|(&x, &y)| [narrow(x - bx), narrow(y - by)])
        .collect()
}

/// A series that only a gap's marker brings under a column's reach is thinned
/// too.
#[test]
fn a_gap_just_before_a_burst_holds_the_column_limit() {
    // A value missing just before a burst: 4,096 points of the series in a
    // row span 8 units or more, but the marker, at the gap's middle (103.5),
    // and the 4,095 values after it span 4.5, under a 2 pt line's 6 px.
    let mut gap = Series::with_capacity(4_200);
    for i in 0..=50 {
        gap.push(f(i) * 2.0, 50.0).unwrap();
    }
    gap.push(100.001, f64::NAN).unwrap();
    for i in 0..4_095 {
        gap.push(107.0 + f(i) / 4_094.0, 50.0).unwrap();
    }
    for i in 0..50 {
        gap.push(116.0 + f(i) * 3.0, 50.0).unwrap();
    }
    let k = COLUMN_SEGMENTS as usize;
    let narrowest = (gap.xs().windows(k))
        .map(|run| run[k - 1] - run[0])
        .fold(f64::INFINITY, f64::min);
    assert!(narrowest >= 7.0, "the series alone passes: {narrowest}");
    let mut base = Base::new();
    let map = base.follow([0.0, 0.0, 300.0, 120.0], 0.0..300.0, 0.0..100.0);
    let mut window = Window::for_series(&gap, 2_000.0);
    let view = gap.window(&mut window, &map, DRAW_1X);
    let span = narrowest_span(view.points, k) * f64::from(map.affine().unwrap()[0][0]);
    assert!(span >= 6.0, "a gap before a burst: {span:.3} px under 6");
}

/// Thinning holds every pixel column inside the shader's segment limit and
/// preserves the series' min and max across:
/// - 3,650 points on a 300 pt plot at 6 pt stroke (`<= 160` segs/col at 1x & 2x);
/// - a bursty 8,000-point series fitting the plot's width rule where only the
///   column-span guard forces thinning (`<= COLUMN_SEGMENTS`);
/// - a 100,000-point series under a 120 pt stroke where `cap_bucket` widens
///   past 1/16 px (`<= COLUMN_SEGMENTS`).
#[test]
fn thinning_holds_the_column_limit_and_keeps_extremes() {
    // 1. 3,650 points, 300 pt wide, 6 pt stroke at 1x and 2x: <= 160 segs/col,
    //    global min and max kept.
    let daily = noisy_series(3_650, 7);
    let y_ext = daily.y_range(0.0..3_650.0).unwrap();
    for scale in [1.0_f32, 2.0] {
        let draw = DrawSpec {
            scale,
            stroke_pt: 6.0,
        };
        let mut base = Base::new();
        let map = base.follow([0.0, 0.0, 300.0, 120.0], 0.0..3_650.0, -10.0..110.0);
        let mut window = Window::for_series(&daily, 2_000.0);
        let view = daily.window(&mut window, &map, draw);
        let segs = max_column_segments(view.points, &map, draw);
        assert!(segs <= 160, "3650 @ {scale}x 6pt: {segs} > 160 segs/col");
        let kx_dev = f64::from(map.affine().unwrap()[0][0]) * f64::from(scale);
        let span160 = narrowest_span(view.points, 160) * kx_dev;
        assert!(
            span160 >= f64::from(6.0 * scale + 4.0),
            "3650 @ {scale}x: 160-point span {span160:.3} px under reach"
        );
        let ys: Vec<f32> = view.points.iter().map(|p| p[1] + view.base[1]).collect();
        let lo = ys.iter().copied().fold(f32::INFINITY, f32::min);
        let hi = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(lo, narrow(*y_ext.start()));
        assert_eq!(hi, narrow(*y_ext.end()));
    }

    // 2. Bursty 8,000-point series (<= 32 * 300 = 9,600, so fits_own_width is
    //    true): 5,000 points packed into x in 100..110 on a 300 pt plot. Only
    //    the column-span guard forces thinning to keep <= COLUMN_SEGMENTS.
    let mut burst = Series::with_capacity(8_000);
    for i in 0..1_500 {
        burst.push(f(i) * (100.0 / 1_500.0), 50.0).unwrap();
    }
    for i in 0..5_000 {
        let y = if i == 1_234 {
            1.0
        } else if i == 3_456 {
            99.0
        } else {
            50.0 + ((i % 7) as f64 - 3.0)
        };
        burst.push(100.0 + f(i) * (10.0 / 5_000.0), y).unwrap();
    }
    for i in 0..1_500 {
        burst.push(110.0 + f(i) * (190.0 / 1_500.0), 50.0).unwrap();
    }
    let draw = DrawSpec {
        scale: 1.0,
        stroke_pt: 6.0,
    };
    let mut base = Base::new();
    let map = base.follow([0.0, 0.0, 300.0, 120.0], 0.0..300.0, 0.0..100.0);
    let mut window = Window::for_series(&burst, 2_000.0);
    let view = burst.window(&mut window, &map, draw);
    let points = view.points.to_vec();
    let base_y = view.base[1];
    assert!(
        !window.stats().whole,
        "bursty series breaching column span must thin"
    );
    let segs = max_column_segments(&points, &map, draw);
    assert!(
        segs <= COLUMN_SEGMENTS as usize,
        "bursty: {segs} > {COLUMN_SEGMENTS}"
    );
    let kx_dev = f64::from(map.affine().unwrap()[0][0]);
    let span = narrowest_span(&points, COLUMN_SEGMENTS as usize) * kx_dev;
    assert!(
        span >= 10.0,
        "bursty: {COLUMN_SEGMENTS}-point span {span:.3} px under 10 px reach"
    );
    let lo = points
        .iter()
        .map(|p| p[1] + base_y)
        .fold(f32::INFINITY, f32::min);
    let hi = points
        .iter()
        .map(|p| p[1] + base_y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert_eq!((lo, hi), (1.0, 99.0), "bursty spikes survive");

    // 3. Thick 120 pt stroke on 100,000 points: 1/16 px buckets alone would put
    //    up to 64 * 124 = 7,936 segments in a column; cap_bucket widens the
    //    buckets so every column stays inside COLUMN_SEGMENTS.
    let dense = noisy_series(100_000, 19);
    let dense_ext = dense.y_range(0.0..100_000.0).unwrap();
    let thick = DrawSpec {
        scale: 1.0,
        stroke_pt: 120.0,
    };
    let mut base = Base::new();
    let map = base.follow([0.0, 0.0, 300.0, 120.0], 0.0..100_000.0, 0.0..100.0);
    let mut window = Window::for_series(&dense, 2_000.0);
    let view = dense.window(&mut window, &map, thick);
    let points = view.points.to_vec();
    let base_y = view.base[1];
    assert!(!window.stats().whole);
    let segs = max_column_segments(&points, &map, thick);
    assert!(
        segs <= COLUMN_SEGMENTS as usize,
        "thick stroke: {segs} > {COLUMN_SEGMENTS}"
    );
    let kx_dev = f64::from(map.affine().unwrap()[0][0]);
    let span = narrowest_span(&points, COLUMN_SEGMENTS as usize) * kx_dev;
    assert!(
        span >= 124.0,
        "thick stroke: {COLUMN_SEGMENTS}-point span {span:.3} px under 124 px reach"
    );
    let lo = points
        .iter()
        .map(|p| p[1] + base_y)
        .fold(f32::INFINITY, f32::min);
    let hi = points
        .iter()
        .map(|p| p[1] + base_y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert_eq!(lo, narrow(*dense_ext.start()));
    assert_eq!(hi, narrow(*dense_ext.end()));
}

/// Quality proof: a thinned series renders pixel-identical or within the
/// renderer's `NOISE` tolerance (`max <= 48`, `mean_inked <= 5.0`) to the
/// unthinned series under the 64-subcolumn series rule:
/// - 3,650 points, 300 × 120 pt, 6 pt stroke at 1x and 2x (`<= 160` segs/col,
///   exact `max == 0`);
/// - 36,500 points, 300 × 120 pt, 0.5 / 1.0 / 6.0 pt strokes at 1x (thinned)
///   and 2x (`<= COLUMN_SEGMENTS`);
/// - 40,000 points, 300 × 120 pt, 0.5 / 1.0 / 6.0 pt strokes at 2x (genuinely
///   thinned right at the 1/16 device px bucket edge, `<= COLUMN_SEGMENTS`).
#[test]
fn thinned_series_matches_unthinned_within_pixel_tolerance() {
    // 1. 3,650 points / 300 pt / 6 pt at 1x and 2x: pixel-identical, <= 160 segs/col.
    let daily = noisy_series(3_650, 7);
    for scale in [1.0_f32, 2.0] {
        let draw = DrawSpec {
            scale,
            stroke_pt: 6.0,
        };
        let mut base = Base::new();
        let map = base.follow([0.0, 0.0, 300.0, 120.0], 0.0..3_650.0, -10.0..110.0);
        let mut window = Window::for_series(&daily, 600.0);
        let view = daily.window(&mut window, &map, draw);
        assert!(max_column_segments(view.points, &map, draw) <= 160);
        let w = (300.0 * scale) as u32;
        let h = (120.0 * scale) as u32;
        let aff = device_affine(&map, scale);
        let raw = unthinned_points(&daily, &map);
        let whole_img = rasterize_line(w, h, aff, &raw, 6.0 * scale);
        let thin_img = rasterize_line(w, h, aff, view.points, 6.0 * scale);
        let (max, mean) = image_diff(&whole_img, &thin_img);
        assert_eq!(
            (max, mean),
            (0, 0.0),
            "3650 @ {scale}x 6pt must be pixel-identical"
        );
    }

    // 2. 36,500 points (1x genuinely thinned; 2x) and 40,000 points (2x
    //    genuinely thinned right at the 1/16 device px edge) across 0.5, 1.0
    //    and 6.0 pt strokes.
    let cases = [
        (36_500usize, 11u64, 1.0_f32, true),
        (36_500, 11, 2.0, false),
        (40_000, 13, 2.0, true),
    ];
    for (n, seed, scale, must_thin) in cases {
        let s = noisy_series(n, seed);
        let y_ext = s.y_range(0.0..f(n)).unwrap();
        let mut base = Base::new();
        let map = base.follow([0.0, 0.0, 300.0, 120.0], 0.0..f(n), -10.0..110.0);
        let raw = unthinned_points(&s, &map);
        let w = (300.0 * scale) as u32;
        let h = (120.0 * scale) as u32;
        let aff = device_affine(&map, scale);

        for stroke_pt in [0.5_f32, 1.0, 6.0] {
            let draw = DrawSpec { scale, stroke_pt };
            let mut window = Window::for_series(&s, 2_000.0);
            let view = s.window(&mut window, &map, draw);
            let points = view.points.to_vec();
            let base_y = view.base[1];
            assert!(
                !window.stats().whole,
                "{n} @ {scale}x {stroke_pt}pt must enter thinning"
            );
            if must_thin {
                assert!(
                    points.len() < n,
                    "{n} @ {scale}x {stroke_pt}pt must drop points ({} of {n})",
                    points.len()
                );
            }
            let segs = max_column_segments(&points, &map, draw);
            assert!(
                segs <= COLUMN_SEGMENTS as usize,
                "{n} @ {scale}x {stroke_pt}pt: {segs} > {COLUMN_SEGMENTS}"
            );
            // Global min and max must survive thinning.
            let lo = points
                .iter()
                .map(|p| p[1] + base_y)
                .fold(f32::INFINITY, f32::min);
            let hi = points
                .iter()
                .map(|p| p[1] + base_y)
                .fold(f32::NEG_INFINITY, f32::max);
            assert_eq!(lo, narrow(*y_ext.start()), "{n} @ {scale}x: min preserved");
            assert_eq!(hi, narrow(*y_ext.end()), "{n} @ {scale}x: max preserved");

            let whole_img = rasterize_line(w, h, aff, &raw, stroke_pt * scale);
            let thin_img = rasterize_line(w, h, aff, &points, stroke_pt * scale);
            let (max, mean) = image_diff(&whole_img, &thin_img);
            assert!(
                max <= 48 && mean <= 5.0,
                "{n} @ {scale}x {stroke_pt}pt (kept {}): max={max} (<=48), mean={mean:.3} (<=5.0)",
                points.len()
            );
        }
    }
}
