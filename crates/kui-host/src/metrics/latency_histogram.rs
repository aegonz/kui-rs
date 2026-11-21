//! Fixed, allocation-free logarithmic latency histogram.

/// Number of sub-buckets retained per power-of-two nanosecond range.
const SUB_BUCKETS: usize = 16;
/// Number of powers of two representable by `u64` nanoseconds.
const EXPONENTS: usize = u64::BITS as usize;

/// Number of buckets in a [`FrameLatencyHistogram`].
///
/// Sixteen buckets per power of two give a bounded ~6.25% bucket width while
/// retaining the full `u64` nanosecond domain without an overflow cap. That
/// resolution is finer than perfcheck's 10% calibrated tail threshold: a real
/// 10% regression cannot hide inside one bucket, while crossing one adjacent
/// bucket boundary cannot manufacture a 10% regression.
pub const FRAME_LATENCY_HISTOGRAM_BUCKETS: usize = EXPONENTS * SUB_BUCKETS;

/// Cumulative fixed histogram, for the input-latency metrics.
///
/// Buckets are logarithmic and cover the complete `u64` nanosecond domain.
/// Percentiles and histogram-derived maxima are reported as conservative
/// bucket upper bounds. The exact arithmetic mean remains available from the
/// separately recorded count and total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameLatencyHistogram {
    #[doc(hidden)]
    pub buckets: [u64; FRAME_LATENCY_HISTOGRAM_BUCKETS],
}

impl FrameLatencyHistogram {
    /// Construct an empty histogram.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buckets: [0; FRAME_LATENCY_HISTOGRAM_BUCKETS],
        }
    }

    /// Borrow the cumulative bucket counts.
    #[must_use]
    pub const fn buckets(&self) -> &[u64; FRAME_LATENCY_HISTOGRAM_BUCKETS] {
        &self.buckets
    }

    /// Sum all bucket counts with saturation.
    #[must_use]
    pub fn sample_count(&self) -> u64 {
        self.buckets.iter().copied().fold(0, u64::saturating_add)
    }

    /// Checked interval subtraction for one collector lifetime epoch.
    ///
    /// Returns `None` if any bucket moved backwards (snapshots came from
    /// different epochs) or either side reached terminal `u64` saturation,
    /// where subsequent samples can no longer be represented exactly.
    #[must_use]
    pub fn checked_delta_since(&self, earlier: &Self) -> Option<Self> {
        if self.is_saturated() || earlier.is_saturated() {
            return None;
        }
        let mut buckets = [0; FRAME_LATENCY_HISTOGRAM_BUCKETS];
        for (index, value) in buckets.iter_mut().enumerate() {
            *value = self.buckets[index].checked_sub(earlier.buckets[index])?;
        }
        Some(Self { buckets })
    }

    /// Whether any bucket reached terminal saturation.
    #[must_use]
    pub fn is_saturated(&self) -> bool {
        self.buckets.contains(&u64::MAX)
    }

    /// Conservative upper bound for an integer percentile.
    ///
    /// `numerator / denominator` must be in `(0, 1]`; invalid or empty
    /// queries return zero.
    #[must_use]
    pub fn percentile_upper_bound_ns(&self, numerator: u64, denominator: u64) -> u64 {
        let count = self.sample_count();
        if count == 0 || numerator == 0 || denominator == 0 || numerator > denominator {
            return 0;
        }
        let rank =
            ((u128::from(count) * u128::from(numerator)).div_ceil(u128::from(denominator))).max(1);
        let mut cumulative = 0u128;
        for (index, bucket_count) in self.buckets.iter().copied().enumerate() {
            cumulative += u128::from(bucket_count);
            if cumulative >= rank {
                return bucket_upper_bound_ns(index);
            }
        }
        u64::MAX
    }

    /// Conservative upper bound of the largest recorded sample.
    #[must_use]
    pub fn max_upper_bound_ns(&self) -> u64 {
        self.buckets
            .iter()
            .rposition(|count| *count != 0)
            .map(bucket_upper_bound_ns)
            .unwrap_or(0)
    }
}

impl Default for FrameLatencyHistogram {
    fn default() -> Self {
        Self::new()
    }
}

/// Map a nanosecond sample to one of sixteen sub-buckets in its power-of-two
/// range. The final range naturally ends at `u64::MAX`.
#[inline]
pub fn latency_bucket_index(nanoseconds: u64) -> usize {
    if nanoseconds == 0 {
        return 0;
    }
    let exponent = (u64::BITS - 1 - nanoseconds.leading_zeros()) as usize;
    let base = 1u64 << exponent;
    let offset = nanoseconds - base;
    let sub_bucket = ((u128::from(offset) * SUB_BUCKETS as u128) / u128::from(base)) as usize;
    (exponent * SUB_BUCKETS + sub_bucket).min(FRAME_LATENCY_HISTOGRAM_BUCKETS - 1)
}

fn bucket_upper_bound_ns(index: usize) -> u64 {
    let index = index.min(FRAME_LATENCY_HISTOGRAM_BUCKETS - 1);
    let exponent = index / SUB_BUCKETS;
    let sub_bucket = index % SUB_BUCKETS;
    let base = 1u128 << exponent;
    let offset_exclusive = (base * (sub_bucket + 1) as u128).div_ceil(SUB_BUCKETS as u128);
    let upper = base + offset_exclusive - 1;
    u64::try_from(upper).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_mapping_is_monotonic_and_covers_u64_domain() {
        let mut previous = 0;
        for sample in [
            0,
            1,
            2,
            3,
            7,
            8,
            9,
            1_000,
            1_000_000,
            1_000_000_000,
            u64::MAX,
        ] {
            let index = latency_bucket_index(sample);
            assert!(index >= previous);
            assert!(bucket_upper_bound_ns(index) >= sample);
            previous = index;
        }
        assert_eq!(
            latency_bucket_index(u64::MAX),
            FRAME_LATENCY_HISTOGRAM_BUCKETS - 1
        );
        assert_eq!(
            bucket_upper_bound_ns(FRAME_LATENCY_HISTOGRAM_BUCKETS - 1),
            u64::MAX
        );
    }

    #[test]
    fn histogram_delta_and_percentiles_use_bucket_upper_bounds() {
        let mut earlier = [0; FRAME_LATENCY_HISTOGRAM_BUCKETS];
        earlier[latency_bucket_index(10)] = 2;
        let earlier = FrameLatencyHistogram { buckets: earlier };

        let mut later = earlier.clone().buckets;
        later[latency_bucket_index(10)] += 1;
        later[latency_bucket_index(20)] += 1;
        let delta = FrameLatencyHistogram { buckets: later }
            .checked_delta_since(&earlier)
            .expect("same monotonic epoch");

        assert_eq!(delta.sample_count(), 2);
        assert!(delta.percentile_upper_bound_ns(50, 100) >= 10);
        assert!(delta.percentile_upper_bound_ns(95, 100) >= 20);
        assert!(delta.max_upper_bound_ns() >= 20);
    }

    #[test]
    fn ten_percent_latency_growth_cannot_hide_inside_one_bucket() {
        for exponent in 10..=60 {
            let base = 1u64 << exponent;
            for sub_bucket in 0..SUB_BUCKETS {
                let lower_offset = u64::try_from(
                    (u128::from(base) * sub_bucket as u128).div_ceil(SUB_BUCKETS as u128),
                )
                .expect("representative bucket lower bound");
                let lower = base + lower_offset;
                let ten_percent_higher = u64::try_from((u128::from(lower) * 110).div_ceil(100))
                    .expect("representative ten-percent regression");

                assert_ne!(
                    latency_bucket_index(lower),
                    latency_bucket_index(ten_percent_higher),
                    "a 10% regression hid in exponent {exponent}, sub-bucket {sub_bucket}",
                );
            }
        }
    }

    #[test]
    fn one_bucket_boundary_step_stays_below_the_ten_percent_gate() {
        for exponent in 10..=60 {
            let first_index = exponent * SUB_BUCKETS;
            for index in first_index..first_index + SUB_BUCKETS - 1 {
                let current = u128::from(bucket_upper_bound_ns(index));
                let next = u128::from(bucket_upper_bound_ns(index + 1));
                assert!(
                    next * 100 < current * 110,
                    "one quantization step crossed the 10% gate at bucket {index}",
                );
            }
        }
    }

    #[test]
    fn checked_delta_rejects_backwards_or_saturated_epochs() {
        let index = latency_bucket_index(10);
        let mut earlier = [0; FRAME_LATENCY_HISTOGRAM_BUCKETS];
        earlier[index] = 2;
        let earlier = FrameLatencyHistogram { buckets: earlier };

        let mut backwards = [0; FRAME_LATENCY_HISTOGRAM_BUCKETS];
        backwards[index] = 1;
        let backwards = FrameLatencyHistogram { buckets: backwards };
        assert!(backwards.checked_delta_since(&earlier).is_none());

        let mut saturated = [0; FRAME_LATENCY_HISTOGRAM_BUCKETS];
        saturated[index] = u64::MAX;
        let saturated = FrameLatencyHistogram { buckets: saturated };
        assert!(saturated.is_saturated());
        assert!(saturated.checked_delta_since(&earlier).is_none());
    }
}
