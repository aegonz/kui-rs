//! Bars as rectangles: where each category's bars go in a plot, on the
//! device grid.
//!
//! [`Map`] turns an exact amount into a position along the value axis,
//! once per tick set (the powers of ten are taken when it is made, not per
//! bar): from the plot's top on a vertical chart, from its left on a
//! horizontal one. [`each_bar`] walks a [`Cats`] and gives each bar's
//! rectangle, snapped to whole device pixels:
//! - **stacked**, a category's positive amounts stack away from 0 and its
//!   negative ones the other way, each in stack order. Each edge is the
//!   snapped position of an exact running sum, so two neighbours share
//!   their edge (no gap pixel, no overlap), and the two directions never
//!   meet but at 0;
//! - **grouped**, its amounts stand side by side, each from 0.
//!
//! A hidden stack ([`Bars::hidden`]) draws nothing and adds to no sum; a
//! bar whose snapped length is 0 is left out. A bar with a length is at
//! least one device pixel across, however dense the categories: where a
//! category is under about a pixel and a half, neighbours then touch or
//! overlap (grouped bars of one category first), but no amount vanishes.
//! A bar held to its pixel grows along the category axis, but at the
//! plot's far edge it grows back, so no bar draws past the plot.
//! [`each_target`] gives each category's target line across its group.

use std::ops::Range;

use kui_locale::{Fixed, MAX_SCALE};

use crate::Cats;
use crate::data::shown;
use crate::ticks::NiceTicks;

/// The share of a category's pitch its bars take; the rest is the gap,
/// half on each side.
pub const BAR_SHARE: f32 = 0.7;

/// The map from an exact amount to a position along a plot's value axis.
///
/// The axis is `length` points long at `scale` device pixels a point, for
/// one tick set: the lowest tick at the bottom (or the left,
/// [`Self::rightward`]), the highest at the top (the right).
#[derive(Clone, Copy, Debug)]
pub struct Map {
    /// The lowest tick at the common scale.
    first: i128,
    /// The ticks' span at the common scale, as a float.
    span: f64,
    /// What an amount at the data's scale is multiplied by to reach the
    /// common scale.
    up: i128,
    /// `up` and `first` when both fit `i64`: an amount that fits takes the
    /// narrow path in [`Self::at`].
    narrow: Option<(i64, i64)>,
    length: f64,
    scale: f64,
    /// Whether the lowest tick is at the far end (a vertical axis: its
    /// positions run down from the top).
    flip: bool,
}

impl Map {
    /// The map for `ticks` over data at `scale` decimals on a vertical axis;
    /// `None` when either has no number (a scale past `MAX_SCALE`) or the
    /// ticks have no span.
    #[must_use]
    pub fn new(ticks: &NiceTicks, data_scale: u8, length: f32, px: f32) -> Option<Self> {
        if data_scale > MAX_SCALE || ticks.decimals > MAX_SCALE || ticks.count < 2 {
            return None;
        }
        let common = data_scale.max(ticks.decimals);
        let pow = |n: u8| 10_i128.pow(u32::from(common - n));
        let t = pow(ticks.decimals);
        let first = i128::from(ticks.first.raw).saturating_mul(t);
        let span = (i128::from(ticks.step.raw).saturating_mul(t))
            .saturating_mul(i128::from(ticks.count - 1));
        if span <= 0 {
            return None;
        }
        let up = pow(data_scale);
        Some(Self {
            first,
            span: span as f64,
            up,
            narrow: i64::try_from(up).ok().zip(i64::try_from(first).ok()),
            length: f64::from(length),
            scale: f64::from(px.max(f32::MIN_POSITIVE)),
            flip: true,
        })
    }

    /// The same map on a horizontal axis: the lowest tick at the left.
    #[must_use]
    pub const fn rightward(mut self) -> Self {
        self.flip = false;
        self
    }

    /// The position of amount `raw` (digits at the data's scale) along the
    /// axis, from the plot's top (or left), snapped to the device grid.
    #[must_use]
    pub fn at(&self, raw: i128) -> f32 {
        // Where the amount, scaled, fits `i64`, it is the same integer as in
        // `i128` and rounds to the same `f64`, with no `i128` work.
        let scaled = self
            .narrow
            .and_then(|(up, first)| {
                let r = i64::try_from(raw).ok()?;
                r.checked_mul(up)?.checked_sub(first)
            })
            .map_or_else(
                || raw.saturating_mul(self.up).saturating_sub(self.first) as f64,
                |n| n as f64,
            );
        self.place(scaled)
    }

    /// The position of `scaled`, an amount at the common scale less the
    /// lowest tick.
    fn place(&self, scaled: f64) -> f32 {
        let at = scaled / self.span;
        let pos = self.length * if self.flip { 1.0 - at } else { at };
        ((pos * self.scale).round() / self.scale) as f32
    }

    /// [`Self::at`] for an exact amount at any scale; `None` for one with no
    /// number.
    #[must_use]
    pub fn at_of(&self, v: Fixed, data_scale: u8) -> Option<f32> {
        if v.scale > MAX_SCALE || data_scale > MAX_SCALE {
            return None;
        }
        if v.scale <= data_scale {
            // By the same integers as a bar of that amount.
            let up = 10_i128.pow(u32::from(data_scale - v.scale));
            return Some(self.at(i128::from(v.raw) * up));
        }
        // More decimals than the data's (a target of 1.5 over whole
        // amounts): worked out at its own, so it is not cut to theirs.
        let fine = 10_i128.pow(u32::from(v.scale - data_scale));
        let scaled = (i128::from(v.raw).saturating_mul(self.up))
            .saturating_sub(self.first.saturating_mul(fine));
        Some(self.place(scaled as f64 / fine as f64))
    }
}

/// How [`each_bar`] lays the bars out.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Bars {
    /// Stacked, else grouped.
    pub stacked: bool,
    /// The stacks left out: stack `k` when bit `k` is set (stacks past 15
    /// always show).
    pub hidden: u16,
    /// The value axis runs across (bars grow rightward), else up.
    pub horizontal: bool,
}

/// One bar: its rectangle (`[x0, y0, x1, y1]`, on whole device pixels),
/// its category and its stack.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Bar {
    /// Its rectangle in the plot.
    pub rect: [f32; 4],
    /// Its category.
    pub cat: usize,
    /// Its stack.
    pub stack: usize,
}

/// `x` snapped to the device grid of `px` pixels a point.
fn snap(x: f32, px: f32) -> f32 {
    if px > 0.0 { (x * px).round() / px } else { x }
}

/// The two edges of a bar across from `c0` to `c1`, snapped to the device
/// grid of `px` pixels a point, at least one pixel apart, and never past the
/// plot's last whole pixel before `end`: a bar held to its pixel grows from
/// `c0`, or back from that last pixel where growing would pass it.
fn edges(c0: f32, c1: f32, end: f32, px: f32) -> (f32, f32) {
    if px <= 0.0 {
        return (c0, c1);
    }
    let pixel = 1.0 / px;
    let last = (end * px).floor() / px;
    let (a, b) = (snap(c0, px), snap(c1, px).min(last));
    if b - a >= pixel {
        (a, b)
    } else if a + pixel <= last {
        (a, a + pixel)
    } else {
        ((last - pixel).max(0.0), last)
    }
}

/// Category `cat` of `cats`' group along the cross axis `cross` long (the
/// plot's width, or its height on a horizontal chart): its two ends, not
/// snapped. Categories run left to right, or top to bottom.
#[must_use]
pub fn group(cat: usize, cats: usize, cross: f32) -> (f32, f32) {
    let pitch = cross / cats.max(1) as f32;
    let width = pitch * BAR_SHARE;
    let start = cat as f32 * pitch + (pitch - width) / 2.0;
    (start, start + width)
}

/// The rectangle from `a` to `b` along the value axis and `c0` to `c1`
/// across it.
fn rect(a: f32, b: f32, c0: f32, c1: f32, horizontal: bool) -> [f32; 4] {
    let (v0, v1) = (a.min(b), a.max(b));
    if horizontal {
        [v0, c0, v1, c1]
    } else {
        [c0, v0, c1, v1]
    }
}

/// Gives a [`Bar`] for each bar of `data` laid out as `how` in a plot
/// `cross` points across its categories, through `map`.
///
/// Categories are `cross / categories` apart, their bars [`BAR_SHARE`] of
/// that, centred. Every edge is on whole device pixels at `px` pixels a
/// point, and each bar at least a pixel across and inside the plot.
pub fn each_bar(data: &Cats, how: Bars, map: &Map, cross: f32, px: f32, bar: impl FnMut(Bar)) {
    each_bar_in(data, how, map, (cross, px), 0..data.cats().len(), bar);
}

/// [`each_bar`]'s bars of the categories in `range` alone (those the data
/// has), in a plot `cross` points across at `px` pixels a point.
pub fn each_bar_in(
    data: &Cats,
    how: Bars,
    map: &Map,
    (cross, px): (f32, f32),
    range: Range<usize>,
    bar: impl FnMut(Bar),
) {
    let at = (cross, px);
    match (how.horizontal, how.hidden == 0) {
        (false, true) => walk::<false, true>(data, how, map, at, range, bar),
        (false, false) => walk::<false, false>(data, how, map, at, range, bar),
        (true, true) => walk::<true, true>(data, how, map, at, range, bar),
        (true, false) => walk::<true, false>(data, how, map, at, range, bar),
    }
}

/// [`each_bar_in`] with the bars' direction (`ACROSS`, horizontal) and
/// whether every stack shows (`ALL`) known when it is compiled, so the
/// loop tests neither for each bar.
fn walk<const ACROSS: bool, const ALL: bool>(
    data: &Cats,
    how: Bars,
    map: &Map,
    (cross, px): (f32, f32),
    range: Range<usize>,
    mut bar: impl FnMut(Bar),
) {
    let cats = data.cats().len();
    let stacks = data.stacks().len();
    if cats == 0 || stacks == 0 || cross <= 0.0 {
        return;
    }
    let zero = map.at(0);
    let mut put = |a: f32, b: f32, c0: f32, c1: f32, cat: usize, stack: usize| {
        if a != b {
            let rect = rect(a, b, c0, c1, ACROSS);
            bar(Bar { rect, cat, stack });
        }
    };
    for cat in range.start..range.end.min(cats) {
        let (start, end) = group(cat, cats, cross);
        let row = data.row(cat);
        if how.stacked {
            let (c0, c1) = edges(start, end, cross, px);
            let (mut up, mut down) = (0_i128, 0_i128);
            let (mut far, mut near) = (zero, zero);
            for (stack, &v) in row.iter().enumerate() {
                if !ALL && !shown(stack, how.hidden) {
                    continue;
                }
                if v >= 0 {
                    up += i128::from(v);
                    let to = map.at(up);
                    put(far, to, c0, c1, cat, stack);
                    far = to;
                } else {
                    down += i128::from(v);
                    let to = map.at(down);
                    put(near, to, c0, c1, cat, stack);
                    near = to;
                }
            }
        } else {
            // A hidden stack keeps its slot, so the others stay put.
            let each = (end - start) / stacks as f32;
            for (stack, &v) in row.iter().enumerate() {
                if !ALL && !shown(stack, how.hidden) {
                    continue;
                }
                let (c0, c1) = edges(
                    start + stack as f32 * each,
                    start + (stack + 1) as f32 * each,
                    cross,
                    px,
                );
                put(zero, map.at(i128::from(v)), c0, c1, cat, stack);
            }
        }
    }
}

/// The category under `at` and the bar under it, if any.
///
/// `at` is a point in a plot laid out as [`each_bar`] lays it out; the
/// category is the one whose slot (its whole pitch, gap included) holds
/// it, and the bar the last of that category's drawn there (where dense
/// bars overlap): bars held to a device pixel may reach a neighbour's slot,
/// and are not hit there.
/// `None` past the categories. Without a map (no ticks), no bar.
#[must_use]
pub fn hit(
    data: &Cats,
    how: Bars,
    map: Option<&Map>,
    cross: f32,
    px: f32,
    at: [f32; 2],
) -> Option<(usize, Option<usize>)> {
    let cats = data.cats().len();
    let along = if how.horizontal { at[1] } else { at[0] };
    if cats == 0 || cross <= 0.0 || !(0.0..cross).contains(&along) {
        return None;
    }
    let cat = ((along / (cross / cats as f32)) as usize).min(cats - 1);
    let mut under = None;
    if let Some(map) = map {
        each_bar_in(data, how, map, (cross, px), cat..cat + 1, |bar| {
            let [x0, y0, x1, y1] = bar.rect;
            if (x0..x1).contains(&at[0]) && (y0..y1).contains(&at[1]) {
                under = Some(bar.stack);
            }
        });
    }
    Some((cat, under))
}

/// Gives each category's target line, `line(cat, a, b)`.
///
/// Each runs from end `a` to `b` across its group, at its amount in
/// `target`'s first stack: for the first `cats` categories `target` holds,
/// through `map` (made for data at `data_scale` decimals). The ends are not
/// snapped: a target line is a stroke drawn where it falls.
pub fn each_target(
    target: &Cats,
    data_scale: u8,
    cats: usize,
    map: &Map,
    cross: f32,
    horizontal: bool,
    mut line: impl FnMut(usize, [f32; 2], [f32; 2]),
) {
    let held = target.cats().len().min(cats);
    for cat in 0..held {
        let Some(v) = target.value(cat, 0) else {
            continue;
        };
        let Some(at) = map.at_of(v, data_scale) else {
            continue;
        };
        let (c0, c1) = group(cat, cats, cross);
        if horizontal {
            line(cat, [at, c0], [at, c1]);
        } else {
            line(cat, [c0, at], [c1, at]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CatLabel;
    use crate::ticks::nice;

    fn cats(rows: &[&[i64]], scale: u8) -> Cats {
        let n = rows.len();
        let k = rows[0].len();
        let names: Vec<CatLabel> = (0..n).map(|i| CatLabel::text(&i.to_string())).collect();
        let stacks: Vec<CatLabel> = (0..k).map(|i| CatLabel::text(&i.to_string())).collect();
        let minor: Vec<i64> = rows.iter().flat_map(|r| r.iter().copied()).collect();
        let mut c = Cats::with_capacity(n, k);
        c.set_from(&names, &stacks, &minor, scale);
        c
    }

    fn bars(
        data: &Cats,
        stacked: bool,
        width: f32,
        height: f32,
        px: f32,
    ) -> Vec<([f32; 4], usize)> {
        let (lo, hi) = data.extent(stacked);
        let ticks = nice(lo, hi, 6, true);
        let map = Map::new(&ticks, data.scale(), height, px).unwrap();
        let mut out = Vec::new();
        let how = Bars {
            stacked,
            ..Bars::default()
        };
        each_bar(data, how, &map, width, px, |b| out.push((b.rect, b.stack)));
        out
    }

    /// Test 9: a stack's segments meet on whole device pixels, each
    /// sharing its edge with the next: no gap pixel, no overlap.
    #[test]
    fn stacked_segments_share_whole_pixel_edges() {
        // Amounts chosen so each segment alone rounds differently from the
        // running sums: 3 × 33.33 over a 0..100 axis 97 points tall.
        let data = cats(&[&[3_333, 3_333, 3_334], &[1_111, 2_222, 3_333]], 2);
        for px in [1.0_f32, 2.0, 1.5] {
            let out = bars(&data, true, 200.0, 97.0, px);
            for cat in 0..2 {
                let mut segs: Vec<[f32; 4]> = out
                    .iter()
                    .filter(|(r, _)| (r[0] / 100.0).floor() as usize == cat)
                    .map(|(r, _)| *r)
                    .collect();
                assert_eq!(segs.len(), 3, "{px}: {segs:?}");
                segs.sort_by(|a, b| b[1].total_cmp(&a[1]));
                for r in &segs {
                    for e in r {
                        let d = e * px;
                        assert!(
                            (d - d.round()).abs() < 1e-3,
                            "{px}: an edge off the grid: {r:?}"
                        );
                    }
                }
                for w in segs.windows(2) {
                    assert_eq!(w[0][1], w[1][3], "{px}: a gap or an overlap: {segs:?}");
                }
            }
        }
    }

    /// Test 10: positive and negative amounts of one category stack away
    /// from 0 in opposite directions and never overlap.
    #[test]
    fn positive_and_negative_stacks_do_not_overlap() {
        let data = cats(&[&[500, -300, 400, -200]], 0);
        let out = bars(&data, true, 100.0, 200.0, 1.0);
        let (lo, hi) = data.extent(true);
        let map = Map::new(&nice(lo, hi, 6, true), 0, 200.0, 1.0).unwrap();
        let zero = map.at(0);
        let ups: Vec<_> = out.iter().filter(|(_, s)| s % 2 == 0).collect();
        let downs: Vec<_> = out.iter().filter(|(_, s)| s % 2 == 1).collect();
        assert_eq!((ups.len(), downs.len()), (2, 2));
        assert!(ups.iter().all(|(r, _)| r[3] <= zero), "{ups:?}");
        assert!(downs.iter().all(|(r, _)| r[1] >= zero), "{downs:?}");
        // The two positives stack: 500 then 400 on top, 900 in all.
        assert_eq!(ups[0].0[3], zero);
        assert_eq!(ups[1].0[3], ups[0].0[1]);
        assert_eq!(ups[1].0[1], map.at(900));
        assert_eq!(downs[1].0[1], downs[0].0[3]);
        assert_eq!(downs[1].0[3], map.at(-500));
    }

    #[test]
    fn grouped_bars_stand_side_by_side_from_zero() {
        let data = cats(&[&[100, -50, 0]], 0);
        let out = bars(&data, false, 100.0, 100.0, 1.0);
        assert_eq!(out.len(), 2, "a zero bar is left out: {out:?}");
        assert!(out[0].0[2] <= out[1].0[0], "side by side: {out:?}");
        assert_eq!(out[0].1, 0);
        assert_eq!(out[1].1, 1);
    }

    #[test]
    fn the_map_takes_the_ticks_ends_to_the_plot_s_edges() {
        let t = nice(Fixed::new(0, 2), Fixed::new(123_456, 2), 5, true);
        let map = Map::new(&t, 2, 100.0, 2.0).unwrap();
        assert_eq!(map.at(0), 100.0, "the first tick, 0, at the bottom");
        assert_eq!(t.first.raw, 0);
        let top = i128::from(t.last().raw) * 10_i128.pow(u32::from(2 - t.decimals));
        assert_eq!(map.at(top), 0.0);
        assert_eq!(map.at_of(t.last(), 2), Some(0.0));
        // An amount with more decimals than the data's lies between the
        // data's own.
        let whole = nice(Fixed::ZERO, Fixed::new(3, 0), 3, true);
        let map = Map::new(&whole, 0, 300.0, 1.0).unwrap();
        assert_eq!([map.at(1), map.at(2)], [200.0, 100.0]);
        assert_eq!(map.at_of(Fixed::new(15, 1), 0), Some(150.0));
        assert_eq!(map.at_of(Fixed::new(-5, 1), 0), Some(350.0), "below zero");
        assert_eq!(
            map.at_of(Fixed::new(2_000, 3), 0),
            Some(100.0),
            "2.000 is 2"
        );
        assert_eq!(map.at_of(Fixed::new(1, 19), 2), None, "no number");
        assert!(Map::new(&t, 19, 100.0, 1.0).is_none());
        let one = NiceTicks { count: 1, ..t };
        assert!(Map::new(&one, 2, 100.0, 1.0).is_none());
    }

    /// An amount that fits `i64` once scaled takes the narrow path and
    /// lands where the `i128` path puts it, bit for bit; one that does not
    /// takes the `i128` path, saturating.
    #[test]
    fn the_narrow_path_lands_where_the_wide_one_does() {
        let wide = |map: &Map, raw: i128| {
            let at = raw.saturating_mul(map.up).saturating_sub(map.first) as f64 / map.span;
            let pos = map.length * if map.flip { 1.0 - at } else { at };
            ((pos * map.scale).round() / map.scale) as f32
        };
        let edge = i128::from(i64::MAX);
        // Cents over cents; whole units under ticks at a finer scale (`up`
        // past 1); a span past 2^53; a low tick away from 0.
        let cases = [
            (0, 123_456, 2),
            (0, 3, 0),
            (-9_007_199_254_740_993, 9_007_199_254_740_993, 2),
            (-5_000, 7, 4),
        ];
        let mut ups = Vec::new();
        for (lo, hi, data_scale) in cases {
            let t = nice(Fixed::new(lo, 2), Fixed::new(hi, 2), 6, true);
            for px in [1.0, 2.0] {
                let down = Map::new(&t, data_scale, 240.0, px).unwrap();
                for map in [down, down.rightward()] {
                    ups.push(map.up);
                    let up = map.up;
                    let raws = [
                        0,
                        1,
                        -1,
                        12_345,
                        -98_765,
                        (1 << 53) + 1,
                        -(1 << 53) - 1,
                        edge / up,
                        edge / up + 1,
                        -edge / up - 1,
                        edge,
                        edge + 1,
                        -edge - 2,
                        3 * edge,
                    ];
                    for raw in raws {
                        assert_eq!(
                            map.at(raw).to_bits(),
                            wide(&map, raw).to_bits(),
                            "{raw} over {lo}..{hi} at scale {data_scale}, {px}x"
                        );
                    }
                }
            }
        }
        assert!(ups.iter().any(|&up| up > 1), "a case scales the amounts up");
    }

    /// Every bar with a height draws at least a device pixel wide, however
    /// dense the categories: 365 days in 500 points and 1,000 categories in
    /// 600, at 1x and 2x, stacked and grouped.
    #[test]
    fn dense_categories_keep_every_bar() {
        for (n, width) in [(365_usize, 500.0), (1_000, 600.0)] {
            let rows: Vec<[i64; 2]> = (0..n).map(|c| [100 + (c % 7) as i64, 50]).collect();
            let rows: Vec<&[i64]> = rows.iter().map(|r| &r[..]).collect();
            let data = cats(&rows, 0);
            for px in [1.0, 2.0] {
                for stacked in [true, false] {
                    let out = bars(&data, stacked, width, 200.0, px);
                    let wide = out.iter().filter(|(r, _)| r[2] > r[0]).count();
                    assert_eq!(wide, 2 * n, "{n} in {width} at {px}x, stacked {stacked}");
                    let narrowest = out
                        .iter()
                        .map(|(r, _)| r[2] - r[0])
                        .fold(f32::MAX, f32::min);
                    assert!(
                        narrowest * px >= 1.0 - 1e-4,
                        "a pixel at least: {narrowest}"
                    );
                }
            }
        }
    }

    /// No bar draws past the plot's right edge, however dense: 365 days of
    /// 8 stacks in 500 points (grouped, each bar under a pixel) and 1,000
    /// categories in 500 (stacked, half a pixel a category), at 1x and 2x,
    /// and in a plot whose width is off the pixel grid.
    #[test]
    fn dense_bars_stay_inside_the_plot() {
        for (n, width, stacked) in [
            (365_usize, 500.0_f32, false),
            (365, 500.0, true),
            (1_000, 500.0, true),
            (1_000, 499.7, true),
            (365, 499.7, false),
        ] {
            let rows: Vec<[i64; 8]> = (0..n)
                .map(|c| std::array::from_fn(|s| 40 + ((c + s) % 5) as i64))
                .collect();
            let rows: Vec<&[i64]> = rows.iter().map(|r| &r[..]).collect();
            let data = cats(&rows, 0);
            for px in [1.0, 2.0] {
                let out = bars(&data, stacked, width, 200.0, px);
                assert_eq!(out.len(), 8 * n, "{n} in {width} at {px}x: every bar");
                for (r, _) in &out {
                    assert!(
                        r[0] >= 0.0 && r[2] <= width && r[2] - r[0] >= 1.0 / px - 1e-4,
                        "{n} in {width} at {px}x, stacked {stacked}: {r:?}"
                    );
                }
                // Horizontal, the categories run down: no bar passes the
                // plot's bottom.
                let (lo, hi) = data.extent(stacked);
                let map = Map::new(&nice(lo, hi, 6, true), 0, 300.0, px)
                    .unwrap()
                    .rightward();
                let how = Bars {
                    stacked,
                    horizontal: true,
                    ..Bars::default()
                };
                let mut across = 0;
                each_bar(&data, how, &map, width, px, |b| {
                    across += 1;
                    let r = b.rect;
                    assert!(
                        r[1] >= 0.0 && r[3] <= width && r[3] - r[1] >= 1.0 / px - 1e-4,
                        "horizontal, {n} in {width} at {px}x, stacked {stacked}: {r:?}"
                    );
                });
                assert_eq!(across, 8 * n);
            }
        }
    }
}
