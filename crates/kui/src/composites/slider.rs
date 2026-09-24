//! Slider, vertical slider, and stepper composites.
//!
//! - [`Slider`]: horizontal track with a draggable thumb bound to
//!   `Binding<f32>`. Configurable `min`, `max`, optional `step` for
//!   quantization. Keyboard: arrow keys (±step), Page Up/Down (±10 steps),
//!   Home/End (min/max).
//! - [`VerticalSlider`]: same behavior, vertical orientation.
//! - [`Stepper`]: paired ± buttons with a value label between them; uses the
//!   same value semantics as Slider but exposes only discrete stepping.
//!
//! All three expose [`AccessibilityRole::Slider`]. The accessible value is the
//! current value formatted as text. Phase 4 will add typed payload
//! (`Slider { value, min, max, step }`) directly on `AccessibilityRole`; this
//! composite is forward-compatible since it stores the typed values on the
//! element and simply formats them for the current role payload.
//!
//! [`AccessibilityRole::Slider`]: crate::accessibility::AccessibilityRole::Slider

mod helpers;
mod range;
mod slider_builder;
mod slider_element;
mod stepper_builder;
mod stepper_element;
mod style;

#[cfg(test)]
mod tests;

pub use range::SliderRange;
pub use slider_builder::{Slider, SliderOrientation, VerticalSlider};
pub use slider_element::SliderElement;
pub use stepper_builder::Stepper;
pub use stepper_element::StepperElement;
pub use style::{SliderStyle, StepperStyle};

// Re-exports for the `tests` submodule's `use super::*;` glob. These
// preserve the symbol set the original single-file `slider.rs` had at
// module scope so the test file's existing imports keep working.
#[cfg(test)]
pub(super) use crate::component::{Element, EventContext, InputEvent, View};
#[cfg(test)]
pub(super) use crate::input::{Key, KeyboardEvent, NamedKey};
#[cfg(test)]
pub(super) use crate::interaction::ElementId;
#[cfg(test)]
pub(super) use crate::layout::{Point, Rect, Size};
#[cfg(test)]
pub(super) use crate::state::Binding;
