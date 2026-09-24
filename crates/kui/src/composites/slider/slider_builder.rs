//! Public `View` builders for [`Slider`] and [`VerticalSlider`], plus the
//! shared [`SliderOrientation`] tag.
//!
//! Both builders construct a [`SliderElement`]; the only difference is the
//! orientation carried into the element.

use std::sync::Arc;

use crate::component::{BuildContext, View};
use crate::state::Binding;

use super::helpers::OnChangeFn;
use super::range::SliderRange;
use super::slider_element::{SliderConfig, SliderElement};
use super::style::SliderStyle;

/// Orientation tag carried on the element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliderOrientation {
    /// Track runs left-to-right; higher values are to the right.
    Horizontal,
    /// Track runs bottom-to-top; higher values are at the top.
    Vertical,
}

/// Horizontal slider bound to `Binding<f32>`.
pub struct Slider {
    value: Binding<f32>,
    range: SliderRange,
    style: SliderStyle,
    disabled: bool,
    on_change: Option<OnChangeFn>,
    accessibility_label: Option<String>,
}

impl Slider {
    /// Create a slider over `[0.0, 1.0]`.
    pub fn new(value: Binding<f32>) -> Self {
        Self {
            value,
            range: SliderRange::new(0.0, 1.0),
            style: SliderStyle::default(),
            disabled: false,
            on_change: None,
            accessibility_label: None,
        }
    }

    /// Replace the numeric range.
    #[must_use]
    pub fn range(mut self, range: SliderRange) -> Self {
        self.range = range;
        self
    }

    /// Apply a custom style.
    #[must_use]
    pub fn style(mut self, style: SliderStyle) -> Self {
        self.style = style;
        self
    }

    /// Disable the slider (no drag, no keyboard, no focus).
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

impl View for Slider {
    type Element = SliderElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        SliderElement::build(
            SliderConfig {
                value: self.value.clone(),
                range: self.range,
                style: self.style.clone(),
                disabled: self.disabled,
                on_change: self.on_change.clone(),
                accessibility_label: self.accessibility_label.clone(),
                orientation: SliderOrientation::Horizontal,
            },
            ctx,
        )
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        element.update(
            SliderConfig {
                value: self.value.clone(),
                range: self.range,
                style: self.style.clone(),
                disabled: self.disabled,
                on_change: self.on_change.clone(),
                accessibility_label: self.accessibility_label.clone(),
                orientation: SliderOrientation::Horizontal,
            },
            ctx,
        )
    }
}

/// Vertical-axis slider. Higher values are toward the top.
pub struct VerticalSlider {
    value: Binding<f32>,
    range: SliderRange,
    style: SliderStyle,
    disabled: bool,
    on_change: Option<OnChangeFn>,
    accessibility_label: Option<String>,
}

impl VerticalSlider {
    /// Create a vertical slider over `[0.0, 1.0]`.
    pub fn new(value: Binding<f32>) -> Self {
        Self {
            value,
            range: SliderRange::new(0.0, 1.0),
            style: SliderStyle::default(),
            disabled: false,
            on_change: None,
            accessibility_label: None,
        }
    }

    /// Replace the numeric range.
    #[must_use]
    pub fn range(mut self, range: SliderRange) -> Self {
        self.range = range;
        self
    }

    /// Apply a custom style.
    #[must_use]
    pub fn style(mut self, style: SliderStyle) -> Self {
        self.style = style;
        self
    }

    /// Disable the slider.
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

impl View for VerticalSlider {
    type Element = SliderElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        SliderElement::build(
            SliderConfig {
                value: self.value.clone(),
                range: self.range,
                style: self.style.clone(),
                disabled: self.disabled,
                on_change: self.on_change.clone(),
                accessibility_label: self.accessibility_label.clone(),
                orientation: SliderOrientation::Vertical,
            },
            ctx,
        )
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        element.update(
            SliderConfig {
                value: self.value.clone(),
                range: self.range,
                style: self.style.clone(),
                disabled: self.disabled,
                on_change: self.on_change.clone(),
                accessibility_label: self.accessibility_label.clone(),
                orientation: SliderOrientation::Vertical,
            },
            ctx,
        )
    }
}
