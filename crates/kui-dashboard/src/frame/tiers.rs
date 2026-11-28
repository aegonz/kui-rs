//! A tile kind's tiers: which content a box of a given size shows.

use kui_core::layout::Size;

use crate::tiles::Tier;

/// The length a tier is picked by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TierAxis {
    /// The box's width.
    #[default]
    Width,
    /// The box's height.
    Height,
    /// The shorter of the two.
    Shorter,
}

/// The unit of a tier's thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Unit {
    /// Points: a threshold is the same at every scale.
    #[default]
    Points,
    /// Device pixels: a scale change can change the tier.
    DevicePixels,
}

/// A tile kind's tiers: up to [`Self::MAX`] thresholds, rising, on one
/// length of the tile's box. The tier is the number of thresholds the
/// length reaches.
///
/// With hysteresis, a tile falls below a threshold only at that threshold
/// less the hysteresis, so a box that wobbles around one does not switch
/// its content back and forth; a tile's tier then depends on the one it
/// had. A tile's size comes from the grid alone, so a tier change never
/// feeds back into it, and no hysteresis is needed for the layout to
/// settle: the default is none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tiers {
    at: [f32; Self::MAX],
    count: u8,
    axis: TierAxis,
    unit: Unit,
    hysteresis: f32,
}

impl Tiers {
    /// The most thresholds: tiers 0 to 7.
    pub const MAX: usize = 7;

    /// One tier: every box shows the same content, [`Tier`] 0.
    pub const ONE: Self = Self {
        at: [0.0; Self::MAX],
        count: 0,
        axis: TierAxis::Width,
        unit: Unit::Points,
        hysteresis: 0.0,
    };

    /// Thresholds `at` in points, on `axis`, with `hysteresis` points.
    ///
    /// # Panics
    ///
    /// When `at` holds more than [`Self::MAX`] thresholds, one that is
    /// not finite and positive, or two that do not rise; or when
    /// `hysteresis` is negative, not finite, or not less than the least
    /// gap between two thresholds and the first threshold.
    #[must_use]
    pub const fn points(axis: TierAxis, at: &[f32], hysteresis: f32) -> Self {
        Self::new(axis, Unit::Points, at, hysteresis)
    }

    /// Thresholds `at` in device pixels, on `axis`, with `hysteresis`
    /// device pixels; as [`Self::points`] otherwise.
    ///
    /// # Panics
    ///
    /// As [`Self::points`].
    #[must_use]
    pub const fn pixels(axis: TierAxis, at: &[f32], hysteresis: f32) -> Self {
        Self::new(axis, Unit::DevicePixels, at, hysteresis)
    }

    const fn new(axis: TierAxis, unit: Unit, at: &[f32], hysteresis: f32) -> Self {
        assert!(
            at.len() <= Self::MAX,
            "a kind has 7 tier thresholds at most"
        );
        assert!(
            hysteresis.is_finite() && hysteresis >= 0.0,
            "a tier hysteresis is finite and not negative"
        );
        let mut out = [0.0; Self::MAX];
        let mut below = 0.0;
        let mut i = 0;
        while i < at.len() {
            let here = at[i];
            assert!(
                here.is_finite() && here > below,
                "tier thresholds are finite, positive and rising"
            );
            assert!(
                hysteresis < here - below,
                "a tier hysteresis is less than the gap below each threshold"
            );
            out[i] = here;
            below = here;
            i += 1;
        }
        Self {
            at: out,
            count: at.len() as u8,
            axis,
            unit,
            hysteresis,
        }
    }

    /// The thresholds, rising.
    #[must_use]
    pub fn thresholds(&self) -> &[f32] {
        &self.at[..usize::from(self.count)]
    }

    /// The length it picks by.
    #[must_use]
    pub const fn axis(&self) -> TierAxis {
        self.axis
    }

    /// Its thresholds' unit.
    #[must_use]
    pub const fn unit(&self) -> Unit {
        self.unit
    }

    /// Its hysteresis, in its unit.
    #[must_use]
    pub const fn hysteresis(&self) -> f32 {
        self.hysteresis
    }

    /// Whether a box's tier can depend on the tier it had.
    #[must_use]
    pub fn remembers(&self) -> bool {
        self.count > 0 && self.hysteresis > 0.0
    }

    /// The tier of a box of `size` points at `scale`, for a tile that had
    /// tier `last` (`None`: no tier yet). It counts the thresholds the
    /// length reaches; a threshold below `last`'s is reached down to
    /// itself less the hysteresis. A length that is not a number reaches
    /// none.
    #[must_use]
    pub fn pick(&self, size: Size, scale: f32, last: Option<Tier>) -> Tier {
        let length = match self.axis {
            TierAxis::Width => size.width,
            TierAxis::Height => size.height,
            // `f32::min` drops a NaN: either side's is the length's.
            TierAxis::Shorter if size.width.is_nan() || size.height.is_nan() => f32::NAN,
            TierAxis::Shorter => size.width.min(size.height),
        };
        let length = match self.unit {
            Unit::Points => length,
            Unit::DevicePixels => length * scale,
        };
        let kept = last.map_or(0, |tier| tier.0);
        let mut tier = 0;
        for (i, &threshold) in self.thresholds().iter().enumerate() {
            let at = if i < usize::from(kept) {
                threshold - self.hysteresis
            } else {
                threshold
            };
            // Rising thresholds, and a hysteresis below each gap: the
            // lowered ones still rise, so the first one missed ends it.
            if length >= at {
                tier += 1;
            } else {
                break;
            }
        }
        Tier(tier)
    }
}

impl Default for Tiers {
    fn default() -> Self {
        Self::ONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(width: f32) -> Size {
        Size::new(width, 100.0)
    }

    /// ADR-027's query: one threshold at 520 points wide.
    #[test]
    fn a_tier_counts_the_thresholds_its_box_reaches() {
        let tiers = Tiers::points(TierAxis::Width, &[520.0], 0.0);
        assert_eq!(tiers.pick(wide(519.5), 2.0, None), Tier(0));
        assert_eq!(tiers.pick(wide(520.0), 2.0, None), Tier(1));
        assert_eq!(tiers.pick(wide(900.0), 1.0, Some(Tier(0))), Tier(1));
        let three = Tiers::points(TierAxis::Shorter, &[100.0, 200.0, 300.0], 0.0);
        assert_eq!(three.pick(Size::new(250.0, 120.0), 1.0, None), Tier(1));
        assert_eq!(three.pick(Size::new(350.0, 330.0), 1.0, None), Tier(3));
        assert_eq!(three.pick(Size::new(f32::NAN, 330.0), 1.0, None), Tier(0));
        assert_eq!(three.pick(Size::new(330.0, f32::NAN), 1.0, None), Tier(0));
        let tall = Tiers::points(TierAxis::Height, &[100.0], 0.0);
        assert_eq!(tall.pick(Size::new(10.0, 150.0), 1.0, None), Tier(1));
        assert_eq!(Tiers::ONE.pick(wide(1.0e6), 1.0, Some(Tier(3))), Tier(0));
        assert!(!Tiers::ONE.remembers() && !tiers.remembers());
    }

    #[test]
    fn device_pixel_tiers_follow_the_scale() {
        let tiers = Tiers::pixels(TierAxis::Width, &[600.0], 0.0);
        assert_eq!(tiers.pick(wide(400.0), 1.0, None), Tier(0));
        assert_eq!(tiers.pick(wide(400.0), 2.0, None), Tier(1));
        assert_eq!(tiers.pick(wide(400.0), 1.5, None), Tier(1));
        let points = Tiers::points(TierAxis::Width, &[600.0], 0.0);
        assert_eq!(points.pick(wide(400.0), 2.0, None), Tier(0));
    }

    /// Up at the threshold, down at the threshold less the hysteresis.
    #[test]
    fn hysteresis_lowers_only_the_thresholds_below_the_last_tier() {
        let tiers = Tiers::points(TierAxis::Width, &[300.0, 500.0], 20.0);
        assert!(tiers.remembers());
        assert_eq!(
            tiers.pick(wide(490.0), 1.0, Some(Tier(1))),
            Tier(1),
            "not up early"
        );
        assert_eq!(tiers.pick(wide(500.0), 1.0, Some(Tier(1))), Tier(2));
        assert_eq!(tiers.pick(wide(485.0), 1.0, Some(Tier(2))), Tier(2), "held");
        assert_eq!(tiers.pick(wide(479.0), 1.0, Some(Tier(2))), Tier(1), "down");
        assert_eq!(tiers.pick(wide(281.0), 1.0, Some(Tier(2))), Tier(1));
        assert_eq!(tiers.pick(wide(279.0), 1.0, Some(Tier(2))), Tier(0));
        assert_eq!(
            tiers.pick(wide(485.0), 1.0, None),
            Tier(1),
            "fresh: no memory"
        );
    }

    #[test]
    #[should_panic(expected = "tier thresholds are finite, positive and rising")]
    fn thresholds_rise() {
        let _ = Tiers::points(TierAxis::Width, &[300.0, 300.0], 0.0);
    }

    #[test]
    #[should_panic(expected = "less than the gap below each threshold")]
    fn the_hysteresis_is_less_than_each_gap() {
        let _ = Tiers::points(TierAxis::Width, &[300.0, 320.0], 20.0);
    }

    #[test]
    #[should_panic(expected = "7 tier thresholds at most")]
    fn a_kind_has_seven_thresholds_at_most() {
        let _ = Tiers::points(
            TierAxis::Width,
            &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
            0.0,
        );
    }
}
