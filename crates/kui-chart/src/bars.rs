//! Bars as rectangles: where each category's bars go in a plot, on the
//! device grid.
//!
//! [`Map`] turns an exact amount into a height in the plot, once per tick
//! set (the powers of ten are taken when it is made, not per bar).
//! [`each_bar`] walks a [`Cats`] and gives each bar's rectangle, snapped to
//! whole device pixels:
//! - **stacked**, a category's positive amounts stack up from 0 and its
//!   negative ones down from 0, each in stack order. Each edge is the
//!   snapped height of an exact running sum, so two neighbours share their
//!   edge (no gap pixel, no overlap), and the two directions never meet
//!   but at 0;
//! - **grouped**, its amounts stand side by side, each from 0.
//!
//! A bar whose snapped height is 0 is left out. A bar with a height is at
//! least one device pixel wide, however dense the categories: where a
//! category is under about a pixel and a half, neighbours then touch or
//! overlap (grouped bars of one category first), but no amount vanishes.
//! A bar held to its pixel grows right, but at the plot's right edge it
//! grows left, so no bar draws past the plot.

use kui_locale::{Fixed, MAX_SCALE};

use crate::Cats;
use crate::ticks::NiceTicks;

/// The share of a category's pitch its bars take; the rest is the gap,
/// half on each side.
pub const BAR_SHARE: f32 = 0.7;

/// The map from an exact amount to a height in a plot `height` points tall
/// at `scale` device pixels a point, for one tick set: the lowest tick at
/// the bottom, the highest at the top.
#[derive(Clone, Copy, Debug)]
pub struct Map {
    /// The lowest tick at the common scale.
    first: i128,
    /// The ticks' span at the common scale, as a float.
    span: f64,
    /// What an amount at the data's scale is multiplied by to reach the
    /// common scale.
    up: i128,
    height: f64,
    scale: f64,
}

impl Map {
    /// The map for `ticks` over data at `scale` decimals; `None` when
    /// either has no number (a scale past `MAX_SCALE`) or the ticks have
    /// no span.
    #[must_use]
    pub fn new(ticks: &NiceTicks, data_scale: u8, height: f32, px: f32) -> Option<Self> {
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
        Some(Self {
            first,
            span: span as f64,
            up: pow(data_scale),
            height: f64::from(height),
            scale: f64::from(px.max(f32::MIN_POSITIVE)),
        })
    }

    /// The height of amount `raw` (digits at the data's scale), from the
    /// plot's top, snapped to the device grid.
    #[must_use]
    pub fn y(&self, raw: i128) -> f32 {
        let at = raw.saturating_mul(self.up).saturating_sub(self.first) as f64 / self.span;
        let y = self.height * (1.0 - at);
        ((y * self.scale).round() / self.scale) as f32
    }

    /// [`Self::y`] for an exact amount at any scale; `None` for one with no
    /// number.
    #[must_use]
    pub fn y_of(&self, v: Fixed, data_scale: u8) -> Option<f32> {
        if v.scale > MAX_SCALE || data_scale > MAX_SCALE {
            return None;
        }
        // At the data's scale, exact when `v` has no more decimals.
        let raw = if v.scale <= data_scale {
            i128::from(v.raw) * 10_i128.pow(u32::from(data_scale - v.scale))
        } else {
            i128::from(v.raw) / 10_i128.pow(u32::from(v.scale - data_scale))
        };
        Some(self.y(raw))
    }
}

/// `x` snapped to the device grid of `px` pixels a point.
fn snap(x: f32, px: f32) -> f32 {
    if px > 0.0 { (x * px).round() / px } else { x }
}

/// The left and right edges of a bar from `x0` to `x1`, snapped to the
/// device grid of `px` pixels a point, at least one pixel apart, and never
/// past the plot's last whole pixel before `end`: a bar held to its pixel
/// grows right from `x0`, or left from that last pixel where growing right
/// would pass it.
fn edges(x0: f32, x1: f32, end: f32, px: f32) -> (f32, f32) {
    if px <= 0.0 {
        return (x0, x1);
    }
    let pixel = 1.0 / px;
    let last = (end * px).floor() / px;
    let (a, b) = (snap(x0, px), snap(x1, px).min(last));
    if b - a >= pixel {
        (a, b)
    } else if a + pixel <= last {
        (a, a + pixel)
    } else {
        ((last - pixel).max(0.0), last)
    }
}

/// Gives `bar(rect, stack)` for each bar of `data` in a plot `width`
/// points wide, through `map`.
///
/// A rect is `[x0, y0, x1, y1]`, top above bottom, on whole device pixels
/// at `px` pixels a point. Categories are `width / categories` apart, their
/// bars [`BAR_SHARE`] of that, centred, and each bar at least a pixel
/// wide and inside the plot.
pub fn each_bar(
    data: &Cats,
    stacked: bool,
    map: &Map,
    width: f32,
    px: f32,
    mut bar: impl FnMut([f32; 4], usize),
) {
    let cats = data.cats().len();
    let stacks = data.stacks().len();
    if cats == 0 || stacks == 0 || width <= 0.0 {
        return;
    }
    let pitch = width / cats as f32;
    let group = pitch * BAR_SHARE;
    let zero = map.y(0);
    for cat in 0..cats {
        let left = cat as f32 * pitch + (pitch - group) / 2.0;
        let row = data.row(cat);
        if stacked {
            let (x0, x1) = edges(left, left + group, width, px);
            let (mut up, mut down) = (0_i128, 0_i128);
            let (mut top, mut bottom) = (zero, zero);
            for (stack, &v) in row.iter().enumerate() {
                if v >= 0 {
                    up += i128::from(v);
                    let y = map.y(up);
                    if y < top {
                        bar([x0, y, x1, top], stack);
                    }
                    top = y;
                } else {
                    down += i128::from(v);
                    let y = map.y(down);
                    if y > bottom {
                        bar([x0, bottom, x1, y], stack);
                    }
                    bottom = y;
                }
            }
        } else {
            let each = group / stacks as f32;
            for (stack, &v) in row.iter().enumerate() {
                let (x0, x1) = edges(
                    left + stack as f32 * each,
                    left + (stack + 1) as f32 * each,
                    width,
                    px,
                );
                let y = map.y(i128::from(v));
                if y < zero {
                    bar([x0, y, x1, zero], stack);
                } else if y > zero {
                    bar([x0, zero, x1, y], stack);
                }
            }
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
        each_bar(data, stacked, &map, width, px, |r, s| out.push((r, s)));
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
        let zero = map.y(0);
        let ups: Vec<_> = out.iter().filter(|(_, s)| s % 2 == 0).collect();
        let downs: Vec<_> = out.iter().filter(|(_, s)| s % 2 == 1).collect();
        assert_eq!((ups.len(), downs.len()), (2, 2));
        assert!(ups.iter().all(|(r, _)| r[3] <= zero), "{ups:?}");
        assert!(downs.iter().all(|(r, _)| r[1] >= zero), "{downs:?}");
        // The two positives stack: 500 then 400 on top, 900 in all.
        assert_eq!(ups[0].0[3], zero);
        assert_eq!(ups[1].0[3], ups[0].0[1]);
        assert_eq!(ups[1].0[1], map.y(900));
        assert_eq!(downs[1].0[1], downs[0].0[3]);
        assert_eq!(downs[1].0[3], map.y(-500));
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
        assert_eq!(map.y(0), 100.0, "the first tick, 0, at the bottom");
        assert_eq!(t.first.raw, 0);
        let top = i128::from(t.last().raw) * 10_i128.pow(u32::from(2 - t.decimals));
        assert_eq!(map.y(top), 0.0);
        assert_eq!(map.y_of(t.last(), 2), Some(0.0));
        assert_eq!(map.y_of(Fixed::new(1, 19), 2), None, "no number");
        assert!(Map::new(&t, 19, 100.0, 1.0).is_none());
        let one = NiceTicks { count: 1, ..t };
        assert!(Map::new(&one, 2, 100.0, 1.0).is_none());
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
            }
        }
    }
}
