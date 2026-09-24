//! Numeric range + step quantization shared by [`Slider`], [`VerticalSlider`],
//! and [`Stepper`].
//!
//! [`Slider`]: super::Slider
//! [`VerticalSlider`]: super::VerticalSlider
//! [`Stepper`]: super::Stepper

/// Closed numeric range with optional step quantization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderRange {
    /// Lower bound (inclusive).
    pub min: f32,
    /// Upper bound (inclusive).
    pub max: f32,
    /// Optional step. `None` means the value is continuous.
    pub step: Option<f32>,
}

impl SliderRange {
    /// Continuous range with no step quantization.
    #[must_use]
    pub const fn new(min: f32, max: f32) -> Self {
        Self {
            min,
            max,
            step: None,
        }
    }

    /// Range with a fixed step. Calls `step.max(0.0)` so a negative step is
    /// treated as continuous.
    #[must_use]
    pub fn stepped(min: f32, max: f32, step: f32) -> Self {
        let step = if step.is_finite() && step > 0.0 {
            Some(step)
        } else {
            None
        };
        Self { min, max, step }
    }

    /// Length of the range. Returns 0 for inverted or zero-length ranges.
    #[inline]
    pub(super) fn extent(self) -> f32 {
        (self.max - self.min).max(0.0)
    }

    /// Clamp `value` into `[min, max]`. NaN folds to `min`.
    pub(super) fn clamp(self, value: f32) -> f32 {
        if value.is_nan() {
            self.min
        } else {
            value.clamp(self.min, self.max)
        }
    }

    /// Quantize `value` to the nearest step boundary, then clamp.
    pub(super) fn quantize(self, value: f32) -> f32 {
        let clamped = self.clamp(value);
        let Some(step) = self.step else {
            return clamped;
        };
        let stepped = self.min + ((clamped - self.min) / step).round() * step;
        self.clamp(stepped)
    }

    /// Effective step used by keyboard arrow keys: configured step, otherwise
    /// 1% of the range so a continuous slider still moves visibly per keypress.
    pub(super) fn keyboard_step(self) -> f32 {
        self.step
            .unwrap_or_else(|| (self.extent() / 100.0).max(0.001))
    }

    /// Step used by Page Up / Page Down — 10× the keyboard step.
    pub(super) fn page_step(self) -> f32 {
        self.keyboard_step() * 10.0
    }

    /// Fraction in `[0, 1]` representing `value`'s position in the range.
    pub(super) fn fraction(self, value: f32) -> f32 {
        let extent = self.extent();
        if extent <= 0.0 {
            0.0
        } else {
            ((value - self.min) / extent).clamp(0.0, 1.0)
        }
    }
}
