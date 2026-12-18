//! Value ticks: [`nice`], exact on integers.

use kui_locale::{Fixed, MAX_SCALE};

use super::NiceTicks;

/// The fewest intervals [`nice`] aims for.
pub const MIN_TARGET: u8 = 2;

/// The most intervals [`nice`] gives: a value axis has at most 13 ticks.
pub const MAX_TARGET: u8 = 12;

/// The room an interval wants, in the unit of the axis's length:
/// [`target_for`] asks for one interval per 48.
pub const PX_PER_INTERVAL: f32 = 48.0;

/// The intervals an axis `length` long aims for: one per
/// [`PX_PER_INTERVAL`], from [`MIN_TARGET`] to [`MAX_TARGET`].
#[must_use]
pub fn target_for(length: f32) -> u8 {
    let n = (length / PX_PER_INTERVAL).floor();
    if n.is_nan() || n <= f32::from(MIN_TARGET) {
        MIN_TARGET
    } else if n >= f32::from(MAX_TARGET) {
        MAX_TARGET
    } else {
        n as u8
    }
}

/// A step's leading digits: 1, 2, 2.5 or 5.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lead {
    One,
    Two,
    TwoHalf,
    Five,
}

/// A step of `lead × 10^k` raw units (2.5 only for `k >= 1`, so the step is
/// a whole number of raw units).
#[derive(Clone, Copy, Debug)]
struct Step {
    lead: Lead,
    k: u32,
}

impl Step {
    /// The step in raw units; `None` past `i128`.
    fn raw(self) -> Option<i128> {
        match self.lead {
            Lead::One => pow10(self.k),
            Lead::Two => pow10(self.k)?.checked_mul(2),
            Lead::TwoHalf => pow10(self.k.checked_sub(1)?)?.checked_mul(25),
            Lead::Five => pow10(self.k)?.checked_mul(5),
        }
    }

    /// The next larger nice step.
    const fn next(self) -> Self {
        let Self { lead, k } = self;
        match lead {
            Lead::One => Self { lead: Lead::Two, k },
            Lead::Two if k >= 1 => Self {
                lead: Lead::TwoHalf,
                k,
            },
            Lead::Two | Lead::TwoHalf => Self {
                lead: Lead::Five,
                k,
            },
            Lead::Five => Self {
                lead: Lead::One,
                k: k + 1,
            },
        }
    }

    /// The decimals its multiples need at the data's scale `s`: `s − k`,
    /// one more for 2.5, never below 0 (and never above `s`).
    fn decimals(self, s: u8) -> u8 {
        let extra = u32::from(self.lead == Lead::TwoHalf);
        let d = (u32::from(s) + extra).saturating_sub(self.k);
        d.min(u32::from(s)) as u8
    }
}

/// `10^k`, `None` past `i128`.
fn pow10(k: u32) -> Option<i128> {
    10_i128.checked_pow(k)
}

/// `⌈n / d⌉` for `d > 0`.
const fn ceil_div(n: i128, d: i128) -> i128 {
    -(-n).div_euclid(d)
}

/// The value axis's ticks for data from `lo` to `hi`, with at most `target`
/// intervals (held to [`MIN_TARGET`] to [`MAX_TARGET`];
/// [`target_for`] gives it from the axis's length).
///
/// All arithmetic is on integers in the data's raw units, at the larger of
/// the two scales `s` (cents for an amount at scale 2), in `i128`:
///
/// 1. `zero` (bars and areas) widens the range to include 0. The order of
///    `lo` and `hi` does not matter.
/// 2. A range of no width (one value, a flat series) takes 0 to one raw
///    unit past its value, so the value lies below the top tick (above the
///    bottom one below 0), not on it; 0 to 1 when the value is 0, the case
///    for no data (pass 0 for both). The axis still has a domain and at
///    least two ticks.
/// 3. The smallest step of 1, 2, 2.5 or 5 × 10^k raw units (2.5 only for
///    k ≥ 1) at least `⌈width / target⌉`.
/// 4. The domain snapped outward to whole steps (`div_euclid`, so it
///    floors below 0 too); while that takes more than `target` intervals,
///    the next step.
///
/// So the first tick is at or below the data's lowest, the last at or above
/// its highest, and there are at most `target + 1 <= 13` ticks, all at the
/// same `decimals` (`s − k`, one more for 2.5, never more than `s`). Ticks
/// past `i64`'s range at those decimals are left out (amounts within
/// `10^17` raw units never meet that). A bound with no number (a scale past
/// [`MAX_SCALE`]) counts as 0.
#[must_use]
pub fn nice(lo: Fixed, hi: Fixed, target: u8, zero: bool) -> NiceTicks {
    let target = i128::from(target.clamp(MIN_TARGET, MAX_TARGET));
    let s = [lo, hi]
        .iter()
        .filter(|v| v.scale <= MAX_SCALE)
        .map(|v| v.scale)
        .max()
        .unwrap_or(0);
    let raw = |v: Fixed| -> i128 {
        if v.scale > MAX_SCALE {
            return 0;
        }
        // At most 10^18 × i64: inside i128.
        i128::from(v.raw) * 10_i128.pow(u32::from(s - v.scale))
    };
    let (mut a, mut b) = (raw(lo).min(raw(hi)), raw(lo).max(raw(hi)));
    if zero {
        a = a.min(0);
        b = b.max(0);
    }
    if a == b {
        match a.signum() {
            1 => (a, b) = (0, b + 1),
            -1 => (a, b) = (a - 1, 0),
            _ => b = 10_i128.pow(u32::from(s)),
        }
    }
    // At most about 1.9 × 10^37: every step below is inside i128.
    let width = b - a;
    let wanted = ceil_div(width, target);
    let mut step = Step {
        lead: Lead::One,
        k: wanted.ilog10(),
    };
    while step.raw().is_some_and(|v| v < wanted) {
        step = step.next();
    }
    let (v, first, last) = loop {
        let Some(v) = step.raw() else {
            return NiceTicks {
                step: Fixed::new(1, 0),
                first: Fixed::ZERO,
                count: 1,
                decimals: 0,
            };
        };
        let first = a.div_euclid(v) * v;
        let last = ceil_div(b, v) * v;
        if (last - first) / v <= target {
            break (v, first, last);
        }
        step = step.next();
    };
    fit(v, first, last, step.decimals(s), s)
}

/// The ticks from `first` to `last`, `v` apart (raw units at scale `s`),
/// written at `d` decimals and held to `i64`'s range there.
fn fit(v: i128, first: i128, last: i128, d: u8, s: u8) -> NiceTicks {
    const MIN: i128 = i64::MIN as i128;
    const MAX: i128 = i64::MAX as i128;
    // The step and both ends are multiples of 10^(s − d): exact.
    let unit = 10_i128.pow(u32::from(s - d));
    let (mut v, mut first, mut last) = (v / unit, first / unit, last / unit);
    if v > MAX {
        // Only at 0 decimals, for a range of more than 10^19: the largest
        // nice step `i64` holds, with the ends snapped to it again.
        let big = 5 * 10_i128.pow(18);
        first = first.div_euclid(big) * big;
        last = ceil_div(last, big) * big;
        v = big;
    }
    let first = first.max(ceil_div(MIN, v) * v);
    let last = last.min(MAX.div_euclid(v) * v);
    let count = (last - first) / v + 1;
    NiceTicks {
        step: Fixed::new(v as i64, d),
        first: Fixed::new(first as i64, d),
        count: count as u8,
        decimals: d,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticks(lo: (i64, u8), hi: (i64, u8), target: u8, zero: bool) -> Vec<String> {
        let t = nice(Fixed::new(lo.0, lo.1), Fixed::new(hi.0, hi.1), target, zero);
        t.iter().map(|f| f.to_string()).collect()
    }

    #[test]
    fn steps_take_the_next_lead() {
        let mut s = Step {
            lead: Lead::One,
            k: 0,
        };
        let mut seen = Vec::new();
        for _ in 0..9 {
            seen.push(s.raw().unwrap());
            s = s.next();
        }
        assert_eq!(seen, [1, 2, 5, 10, 20, 25, 50, 100, 200]);
    }

    #[test]
    fn targets_follow_the_length() {
        assert_eq!(target_for(0.0), MIN_TARGET);
        assert_eq!(target_for(f32::NAN), MIN_TARGET);
        assert_eq!(target_for(240.0), 5);
        assert_eq!(target_for(287.9), 5);
        assert_eq!(target_for(10_000.0), MAX_TARGET);
    }

    /// Below zero the domain floors and ceils with `div_euclid`: a range
    /// from -1.3 to -0.2 at a step of 1 snaps out to -2, where `/`, which
    /// truncates toward zero, would start at -1, above the data.
    #[test]
    fn negative_ranges_snap_outward() {
        assert_eq!(ticks((-13, 1), (-2, 1), 2, false), ["-2", "-1", "0"]);
        assert_eq!(ticks((-15, 1), (-5, 1), 2, false), ["-1.5", "-1.0", "-0.5"]);
        assert_eq!(
            ticks((-1_234, 0), (-1, 0), 5, true),
            ["-1250", "-1000", "-750", "-500", "-250", "0"]
        );
        assert_eq!(ticks((-7, 0), (3, 0), 4, false), ["-10", "-5", "0", "5"]);
    }

    /// Past `i64`'s range the ticks that do not fit are left out, and
    /// nothing panics.
    #[test]
    fn extreme_ranges_stay_in_i64() {
        for (lo, hi) in [
            (Fixed::new(i64::MIN, 0), Fixed::new(i64::MAX, 0)),
            (Fixed::new(i64::MIN, 0), Fixed::new(i64::MAX, 18)),
            (Fixed::new(i64::MAX, 0), Fixed::new(i64::MAX, 0)),
            (Fixed::new(1, 18), Fixed::new(2, 18)),
            (Fixed::new(5, 19), Fixed::new(7, 255)),
        ] {
            for target in [0, 2, 7, 12, 200] {
                let t = nice(lo, hi, target, false);
                assert!(
                    t.count >= 1 && t.count <= 13,
                    "{lo:?} {hi:?} {target}: {t:?}"
                );
                assert!(t.step.raw > 0, "{t:?}");
                let last =
                    i128::from(t.first.raw) + i128::from(t.step.raw) * i128::from(t.count - 1);
                assert!(i64::try_from(last).is_ok(), "{t:?}");
            }
        }
    }
}
