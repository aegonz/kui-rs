//! Button composite component.
//!
//! A simple, configurable button with label and click handling.
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::Button;
//!
//! Button::text("Click Me")
//!     .on_click(|| println!("Clicked!"))
//! ```

use crate::component::ElementNode;

type ElementBox = ElementNode;

mod element;
mod helpers;
mod interaction;
mod label;
mod style;

#[cfg(test)]
mod tests;

pub use element::{Button, ButtonElement};
pub use label::{Label, LabelElement};
pub use style::{ButtonAxisSizing, ButtonShape, ButtonStyle};

// Re-exports for the `tests` submodule's `use super::super::*;` glob,
// preserving the symbol set the original single-file `button.rs` had at
// module scope. Production code reaches these symbols through their own
// canonical paths.
#[cfg(test)]
pub(super) use crate::animation::Transaction;
#[cfg(test)]
pub(super) use crate::component::{
    Accessible, Element, EventContext, EventHandler, EventOutcome, InputEvent, LayoutCtx, View,
};
#[cfg(test)]
pub(super) use crate::input::{Key, KeyboardEvent, NamedKey};
#[cfg(test)]
pub(super) use crate::interaction::ElementId;
#[cfg(test)]
pub(super) use crate::layout::{
    Align2, BoxConstraints, CornerRadii, EdgeInsets, LayoutOwner, Point, Rect, Size,
};
#[cfg(test)]
pub(super) use crate::render::RenderContext;
#[cfg(test)]
pub(super) use crate::style::{Color, Shadow, Stroke};
#[cfg(test)]
pub(super) use std::sync::Arc;
