//! Whole device pixels split among slots by weight, largest remainder
//! first.

/// `value`, a length in logical units, in whole device pixels at `scale`.
///
/// It is `value · scale` rounded to the nearest, a half away from zero. A
/// product that is negative or not finite (an `f32` overflow too) counts
/// as 0, and one past `u64::MAX` as `u64::MAX`. `scale` is a display's
/// scale, finite and positive, as `cx.scale()` gives it: the function does
/// not check it, so the containers pay no branch for it.
///
/// It is the containers' one rounding rule: [`Padding`](super::Padding)
/// rounds each inset with it, and a flex gap, a track and an alignment's
/// free space are counted in its pixels. A widget that counts its own
/// chrome uses it too, so its sizes land on the pixels a container gives
/// it.
///
/// ```
/// use kui_core::layout::device_px;
///
/// assert_eq!(device_px(10.5, 2.0), 21);
/// assert_eq!(device_px(0.2, 2.0), 0);
/// assert_eq!(device_px(0.25, 2.0), 1);
/// assert_eq!(device_px(-3.0, 1.0), 0);
/// assert_eq!(device_px(f32::NAN, 2.0), 0);
/// ```
#[inline]
#[must_use]
pub fn device_px(value: f32, scale: f32) -> u64 {
    let pixels = (value * scale).round();
    if pixels.is_finite() && pixels > 0.0 {
        pixels as u64
    } else {
        0
    }
}

/// Device pixels split among slots in proportion to their weights.
///
/// Each slot of weight `w` gets the floor of its exact share,
/// `total · w / W` (`W` the weights' sum), and the pixels left over go one
/// each to the slots with the largest remainders, ties to the earlier
/// slot. A slot of weight 0 gets nothing. The shares sum to `total`
/// exactly, and each is its exact share rounded down or up.
///
/// It is made from the weights in order ([`Self::new`]) and then asked
/// each slot's share in the same order ([`Self::next`]). It allocates
/// nothing: the smallest remainder that still rounds up is found by a
/// binary search over the remainders, so [`Self::new`] walks the weights
/// once, and when a pixel is left over `ceil(log2(W)) + 1` more times
/// ([`Self::equal`] none). The products `total · w` are taken in `u128`,
/// so any `u64` total splits exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shares {
    total: u64,
    /// The weights' sum: 0 shares nothing.
    sum: u64,
    /// A remainder above this rounds up.
    above: u64,
    /// Slots with a remainder of exactly `above` still to round up.
    ties: u64,
}

impl Shares {
    /// Nothing to share.
    pub const NONE: Self = Self {
        total: 0,
        sum: 0,
        above: u64::MAX,
        ties: 0,
    };

    /// `total` pixels among the slots `weights()` lists, in order; `sum`
    /// is their sum.
    pub fn new<I: Iterator<Item = u64>>(total: u64, sum: u64, weights: impl Fn() -> I) -> Self {
        debug_assert_eq!(weights().sum::<u64>(), sum, "the weights' sum");
        if sum == 0 {
            return Self::NONE;
        }
        let floors: u64 = weights().map(|weight| floor(total, weight, sum)).sum();
        let extra = total - floors;
        if extra == 0 {
            return Self {
                total,
                sum,
                above: u64::MAX,
                ties: 0,
            };
        }
        // The slots past remainder `at`. Nonincreasing in `at`, and 0 at
        // `sum - 1`: the smallest `at` with no more than `extra` past it
        // is the threshold.
        let past = |at: u64| {
            weights()
                .filter(|&weight| weight > 0 && remainder(total, weight, sum) > at)
                .count() as u64
        };
        let (mut low, mut high) = (0, sum - 1);
        while low < high {
            let mid = low + (high - low) / 2;
            if past(mid) <= extra {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        Self {
            total,
            sum,
            above: low,
            ties: extra - past(low),
        }
    }

    /// `total` pixels among `slots` slots of equal weight: the first
    /// `total % slots` get one more.
    pub const fn equal(total: u64, slots: u64) -> Self {
        if slots == 0 {
            return Self::NONE;
        }
        let rest = total % slots;
        Self {
            total,
            sum: slots,
            above: rest,
            ties: rest,
        }
    }

    /// The next slot's share, given its weight (the one [`Self::new`]
    /// listed for it; 1 for [`Self::equal`]).
    pub const fn next(&mut self, weight: u64) -> u64 {
        if self.sum == 0 || weight == 0 {
            return 0;
        }
        let remainder = remainder(self.total, weight, self.sum);
        let mut share = floor(self.total, weight, self.sum);
        if remainder > self.above {
            share += 1;
        } else if remainder == self.above && self.ties > 0 {
            self.ties -= 1;
            share += 1;
        }
        share
    }
}

/// `total · weight / sum`, rounded down: no more than `total` while
/// `weight` is at most `sum`.
#[allow(clippy::cast_possible_truncation)]
const fn floor(total: u64, weight: u64, sum: u64) -> u64 {
    (total as u128 * weight as u128 / sum as u128) as u64
}

/// `total · weight % sum`: less than `sum`.
#[allow(clippy::cast_possible_truncation)]
const fn remainder(total: u64, weight: u64, sum: u64) -> u64 {
    (total as u128 * weight as u128 % sum as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(total: u64, weights: &[u64]) -> Vec<u64> {
        let sum = weights.iter().sum();
        let mut shares = Shares::new(total, sum, || weights.iter().copied());
        weights.iter().map(|&weight| shares.next(weight)).collect()
    }

    /// The products are taken wide: a total near `u64::MAX` (a huge
    /// finite length) still splits exactly, 2:3.
    #[test]
    fn a_huge_total_splits_without_overflow() {
        // `u64::MAX` is a multiple of 5.
        assert_eq!(
            split(u64::MAX, &[2, 3]),
            [u64::MAX / 5 * 2, u64::MAX / 5 * 3]
        );
        let got = split(u64::MAX - 1, &[2, 3]);
        assert_eq!(got.iter().sum::<u64>(), u64::MAX - 1);
        // Remainders 3 and 2: the extra pixel goes to the first.
        assert_eq!(got, [u64::MAX / 5 * 2, u64::MAX / 5 * 3 - 1]);
    }

    /// The shares sum to the total, each is its exact share rounded down
    /// or up, and the extra pixels go to the largest remainders, ties to
    /// the earlier slot. Checked against a sort over every small case.
    #[test]
    fn shares_go_to_the_largest_remainders_first() {
        assert_eq!(split(10, &[1, 1, 1]), [4, 3, 3], "ties: the first");
        assert_eq!(split(10, &[1, 2, 2]), [2, 4, 4], "4.0 is exact");
        assert_eq!(split(11, &[1, 2, 2]), [2, 5, 4], "2.2, 4.4, 4.4");
        assert_eq!(split(7, &[3, 0, 1]), [5, 0, 2], "5.25, 0, 1.75");
        assert_eq!(split(0, &[1, 2]), [0, 0]);
        assert_eq!(split(5, &[0, 0]), [0, 0], "no weight shares nothing");
        for total in 0..40_u64 {
            for a in 0..5_u64 {
                for b in 0..5 {
                    for c in 0..5 {
                        let weights = [a, b, c, 1, 3];
                        let sum: u64 = weights.iter().sum();
                        let got = split(total, &weights);
                        assert_eq!(got.iter().sum::<u64>(), total, "{weights:?}");
                        // The reference: floors, then the extra pixels by
                        // remainder (largest first, then by slot).
                        let mut want: Vec<u64> = weights.iter().map(|w| total * w / sum).collect();
                        let mut order: Vec<usize> = (0..weights.len()).collect();
                        order.sort_by_key(|&i| (std::cmp::Reverse(total * weights[i] % sum), i));
                        let extra = total - want.iter().sum::<u64>();
                        for &i in &order[..extra as usize] {
                            want[i] += 1;
                        }
                        assert_eq!(got, want, "{total} among {weights:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn equal_shares_give_the_first_slots_the_rest() {
        let mut shares = Shares::equal(11, 4);
        let got: Vec<u64> = (0..4).map(|_| shares.next(1)).collect();
        assert_eq!(got, [3, 3, 3, 2]);
        assert_eq!(
            Shares::equal(11, 4),
            Shares::new(11, 4, || [1_u64; 4].into_iter())
        );
        assert_eq!(Shares::equal(5, 0).next(1), 0);
    }

    #[test]
    fn lengths_count_whole_device_pixels() {
        assert_eq!(device_px(10.5, 2.0), 21);
        assert_eq!(device_px(4.0 / 3.0, 1.5), 2);
        assert_eq!(device_px(-3.0, 1.0), 0);
        assert_eq!(device_px(f32::INFINITY, 1.0), 0);
        assert_eq!(device_px(f32::NEG_INFINITY, 1.0), 0);
        assert_eq!(device_px(f32::NAN, 1.0), 0);
        assert_eq!(device_px(0.0, 2.0), 0);
        // To the nearest: less than a half pixel rounds down, a half up.
        assert_eq!(device_px(0.2, 2.0), 0);
        assert_eq!(device_px(1.2, 1.0), 1);
        assert_eq!(device_px(0.25, 2.0), 1);
        assert_eq!(device_px(0.75, 2.0), 2);
        assert_eq!(device_px(1.4, 1.5), 2);
    }
}
