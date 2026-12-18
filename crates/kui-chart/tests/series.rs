//! Series, their windows and the base: the 1.13 design's tests 25-28, the
//! whole-series rule, and the count bars of the `chart/*` rows.

use std::ops::RangeInclusive;

use kui_chart::series::{BASE_REACH_PX, Base, POINTS_PER_PX, PlotMap, Refused, Series, Window};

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

/// 60,000 points, five at each x, on 20 values, so ties are everywhere.
fn same_x(rng: &mut Rng) -> Series {
    series((0..60_000).map(|i| (f(i / 5) * 10.0, f(rng.below(20)))))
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
/// power of two wide (half a px to 1 px) from x = 0; each bucket's
/// lowest and highest (the earlier on a tie) or all of a bucket of one or
/// two; the point beyond each side; the newest. Values only, less the base.
fn reference(s: &Series, map: &PlotMap) -> Vec<[f32; 2]> {
    let (xs, ys) = (s.xs(), s.ys());
    let span = map.x.end - map.x.start;
    let per_px = span / f64::from(map.rect[2] - map.rect[0]);
    let w = (-60..60)
        .map(|k| 2.0_f64.powi(k))
        .rfind(|&w| w <= per_px)
        .unwrap();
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
        let view = s.window(&mut window, &map);
        let (points, revision) = (view.points.to_vec(), view.revision);
        let stats = window.stats();
        assert!(!stats.whole, "{name}: thinned");
        assert_eq!(
            values(&points),
            reference(s, &map),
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
        let again = s.window(&mut window, &panned);
        assert_eq!(
            again.revision, revision,
            "{name}: a pan inside the margin keeps the points"
        );
        assert_eq!(window.stats().writes, stats.writes);

        // Thinned afresh at the panned view, the buckets both covers hold
        // whole are the same.
        let mut fresh = Window::for_series(s, 2_000.0);
        let moved = values(s.window(&mut fresh, &panned).points);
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
        let shown = values(s.window(&mut live, &tail).points);
        assert_eq!(shown, reference(s, &tail), "{name}: at the end");
    }

    // The newest point ends the line though its bucket's extremes are
    // older: the last bucket holds 0, 2, 1, 0, and the earlier 0 wins.
    let s = series((0..10_000).map(|i| (f(i), [0.0, 2.0, 1.0][i % 3])));
    let map = Base::new().follow([0.0, 0.0, 2_000.0, 400.0], 0.0..9_999.0, 0.0..2.0);
    let mut window = Window::for_series(&s, 2_000.0);
    let points = s.window(&mut window, &map).points.to_vec();
    assert_eq!(points.last(), Some(&[9_999.0, 0.0]));
    assert_eq!(values(&points), reference(&s, &map));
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
    let view = s.window(&mut window, &map);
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

    // Dense: buckets of 8; one value missing inside a bucket, and 100 in a
    // row, which empty whole buckets.
    let s = series((0..10_000).map(|i| {
        let missing = i == 4_005 || (6_000..6_100).contains(&i);
        (f(i), if missing { nan } else { f(i % 97) })
    }));
    let map = Base::new().follow([0.0, 0.0, 1_000.0, 100.0], 0.0..10_000.0, 0.0..100.0);
    let mut window = Window::for_series(&s, 1_000.0);
    let points = s.window(&mut window, &map).points.to_vec();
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
    assert!(before[0] < 6_000.0 && after[0] >= 6_100.0);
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
    let points = s.window(&mut window, map).points.to_vec();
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
    let points: Vec<(f64, f64)> = (0..20_000).map(|i| (f(i), rng.unit())).collect();
    let mut s = series(points.iter().copied());
    let mut base = Base::new();
    let rect = [0.0, 0.0, 1_000.0, 100.0];
    let mut window = Window::for_series(&s, 1_000.0);
    let mut write = |s: &Series, map: &PlotMap| {
        let view = s.window(&mut window, map);
        assert_eq!(view.base, map.base);
        (view.revision, window.stats().writes)
    };
    let first = base.follow(rect, 5_000.0..10_000.0, 0.0..1.0);
    let (r1, _) = write(&s, &first);
    let inside = base.follow(rect, 5_500.0..10_500.0, 0.0..1.0);
    assert_eq!(write(&s, &inside), (r1, 1), "a pan inside the margin");
    let past = base.follow(rect, 8_000.0..13_000.0, 0.0..1.0);
    assert_eq!(write(&s, &past).1, 2, "a pan past the margin");
    let zoom = base.follow(rect, 8_000.0..9_000.0, 0.0..1.0);
    assert_eq!(write(&s, &zoom).1, 3, "a zoom to another bucket width");
    let moved = PlotMap {
        base: [zoom.base[0] + 512.0, zoom.base[1]],
        ..zoom.clone()
    };
    let (r4, w4) = write(&s, &moved);
    assert_eq!(w4, 4, "a new base");
    assert_eq!(write(&s, &moved), (r4, 4), "the same map again");

    s.clear();
    for &(x, y) in &points {
        s.push(x, y).unwrap();
    }
    let (r5, w5) = write(&s, &moved);
    assert_eq!(w5, 5, "new data");
    assert_ne!(r5, r4);
    let mut fresh = Window::for_series(&s, 1_000.0);
    assert_eq!(
        s.window(&mut fresh, &moved).points,
        s.window(&mut window, &moved).points,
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
        dense.window(&mut window, &map);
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
        sparse.window(&mut window, &map);
    }
    let stats = window.stats();
    assert!(stats.whole && stats.smoothed);
    assert_eq!((stats.writes, stats.kept), (2, 1));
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
    let out = s.window(&mut window, &map).points.to_vec();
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
    assert_eq!(s.window(&mut window, &map).points.len(), 3_000);
    assert!(!window.stats().smoothed);
}

/// The whole-series rule (O2): at most 4 points a px of the widest the
/// plot draws goes out whole, once; a resize, a pan or a zoom then writes
/// nothing. One point more is thinned.
#[test]
fn a_series_within_four_points_a_px_goes_whole_and_a_resize_writes_nothing() {
    let mut rng = Rng(2);
    let mut s = series((0..4_000).map(|i| (f(i), rng.unit())));
    let mut base = Base::new();
    let mut window = Window::for_series(&s, 1_000.0);
    let map = base.follow([0.0, 0.0, 800.0, 300.0], 1_000.0..2_000.0, 0.0..1.0);
    let first = s.window(&mut window, &map);
    assert_eq!(first.points.len(), 4_000);
    let revision = first.revision;
    assert!(window.stats().whole);
    for (width, x) in [
        (600.0, 1_000.0..2_000.0),
        (1_000.0, 0.0..4_000.0),
        (40.0, 3_000.0..3_010.0),
    ] {
        let resized = base.follow([0.0, 0.0, width, 300.0], x, 0.0..1.0);
        assert_eq!(s.window(&mut window, &resized).revision, revision);
    }
    assert_eq!(window.stats().writes, 1);
    assert_eq!(window.stats().kept, 3);

    s.push(4_000.0, 0.5).unwrap();
    s.window(&mut window, &map);
    assert!(!window.stats().whole, "4,001 points thin");
}

/// The count bars of `chart/window_1m`, `chart/window_bursty` and
/// `chart/append_1m`: about 30 reads a bucket on even data (at most 40),
/// at most 4 points a px of bursty data, and an append writing at most 5
/// tree nodes.
#[test]
fn the_chart_rows_count_bars_hold() {
    let mut rng = Rng(9);
    let mut s = Series::with_capacity(1_000_001);
    for i in 0..1_000_000 {
        s.push(f(i) * 1.37 + rng.unit(), rng.unit()).unwrap();
    }
    let all = s.x_range().unwrap();
    let span = all.end - all.start;
    let map = Base::new().follow(
        [0.0, 0.0, 2_000.0, 400.0],
        all.start + span / 6.0..all.end - span / 6.0,
        0.0..1.0,
    );
    let mut window = Window::for_series(&s, 2_000.0);
    s.window(&mut window, &map);
    let stats = window.stats();
    assert!(stats.buckets > 4_000);
    let per_bucket =
        f(usize::try_from(stats.reads).unwrap()) / f(usize::try_from(stats.buckets).unwrap());
    assert!(per_bucket <= 40.0, "{per_bucket} reads a bucket");

    assert_eq!(s.stats().tree_nodes, 66_669);
    s.push(all.end + 1.0, 0.5).unwrap();
    assert!(s.stats().push_nodes <= 5, "{:?}", s.stats());

    let b = bursty(&mut rng);
    let x = b.x_range().unwrap();
    let map = Base::new().follow([0.0, 0.0, 2_000.0, 400.0], x, 0.0..1.0);
    let mut window = Window::for_series(&b, 2_000.0);
    let sent = f(b.window(&mut window, &map).points.len());
    assert!(
        sent <= POINTS_PER_PX * 2_000.0,
        "{sent} points for 2,000 px"
    );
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
