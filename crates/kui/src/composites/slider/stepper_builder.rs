//! Public `View` builder for [`Stepper`] — the paired ± buttons composite
//! that shares value semantics with [`Slider`] but exposes only discrete
//! stepping.
//!
//! [`Slider`]: super::Slider

use std::sync::Arc;

use crate::component::{BuildContext, View};
use crate::state::Binding;

use super::helpers::OnChangeFn;
use super::range::SliderRange;
use super::stepper_element::{StepperConfig, StepperElement};
use super::style::StepperStyle;

/// Numeric stepper with paired ± buttons.
pub struct Stepper {
    value: Binding<f32>,
    range: SliderRange,
    style: StepperStyle,
    disabled: bool,
    on_change: Option<OnChangeFn>,
    accessibility_label: Option<String>,
}

impl Stepper {
    /// Create a stepper bound to `value` with a range and step. The range's
    /// `step` defaults to `1.0` if the input range is continuous.
    pub fn new(value: Binding<f32>, range: SliderRange) -> Self {
        let range = if range.step.is_some() {
            range
        } else {
            SliderRange {
                step: Some(1.0),
                ..range
            }
        };
        Self {
            value,
            range,
            style: StepperStyle::default(),
            disabled: false,
            on_change: None,
            accessibility_label: None,
        }
    }

    /// Apply a custom style.
    #[must_use]
    pub fn style(mut self, style: StepperStyle) -> Self {
        self.style = style;
        self
    }

    /// Disable the stepper.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Add a callback fired with the new value after every change.
    #[must_use]
    pub fn on_change<F: Fn(f32) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_change = Some(Arc::new(f));
        self
    }

    /// Set an accessibility label.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

impl View for Stepper {
    type Element = StepperElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        StepperElement::build(
            StepperConfig {
                value: self.value.clone(),
                range: self.range,
                style: self.style.clone(),
                disabled: self.disabled,
                on_change: self.on_change.clone(),
                accessibility_label: self.accessibility_label.clone(),
            },
            ctx,
        )
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        element.update(
            StepperConfig {
                value: self.value.clone(),
                range: self.range,
                style: self.style.clone(),
                disabled: self.disabled,
                on_change: self.on_change.clone(),
                accessibility_label: self.accessibility_label.clone(),
            },
            ctx,
        )
    }
}
