//! View modifier extension traits.
//!
//! Provides the fluent modifier API for adding behavior, layout, visual, and
//! animation modifiers to views.
//!
//! # Layout
//!
//! The modifier surface is split across four sub-traits so each file stays
//! focused:
//!
//! - [`InteractionModifiers`]: events, gestures, focus/keyboard, cursor,
//!   accessibility, lifecycle, theming, context menus.
//! - [`LayoutModifiers`]: frame, padding, flex, fixed-size, responsive
//!   overrides, alignment guides.
//! - [`VisualModifiers`]: opacity, blur, shadow, shader effects, font/color/
//!   control-size styling, masks, overlays, popups, sheets, tooltips.
//! - [`AnimationModifiers`]: animated values, transitions, transforms,
//!   matched-geometry effects.
//!
//! [`ViewExt`] is a marker super-trait that combines all four; downstream
//! callers should `use kui::prelude::*;` (or import the four sub-traits) to
//! bring every method into scope. Importing `ViewExt` alone is not enough —
//! Rust's method resolution requires the trait that *declares* the method to
//! be in scope, not just a super-trait.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::prelude::*;
//!
//! RectView::filled(Color::BLUE)
//!     .size(100.0, 50.0)
//!     .padding(8.0)
//!     .on_tap(|| println!("Tapped!"))
//!     .on_hover(|h| println!("Hover: {}", h))
//!     .tooltip("A blue rectangle")
//! ```
//!
//! # Modifier Order Matters
//!
//! Modifiers wrap the view before them, so visual and layout results depend on
//! order. `view.padding(8.0).background(color)` paints the background outside
//! the padded content. `view.background(color).padding(8.0)` paints only behind
//! the original content and then adds outer spacing. This matches SwiftUI-style
//! modifier composition and is intentional.

use crate::component::traits::View;

mod animation;
mod interaction;
mod layout;
mod visual;

#[cfg(test)]
mod tests;

pub use animation::AnimationModifiers;
pub use interaction::InteractionModifiers;
pub use layout::LayoutModifiers;
pub use visual::VisualModifiers;

/// Umbrella trait combining every modifier sub-trait.
///
/// Auto-implemented for any [`View`]. Useful as a generic bound, but **not**
/// sufficient on its own to call modifier methods — Rust method resolution
/// requires the declaring trait in scope, not just a super-trait, so each of
/// [`InteractionModifiers`], [`LayoutModifiers`], [`VisualModifiers`], and
/// [`AnimationModifiers`] must also be imported (most easily via
/// `use kui::prelude::*;`).
pub trait ViewExt:
    InteractionModifiers + LayoutModifiers + VisualModifiers + AnimationModifiers + View + Sized
{
}

impl<V: View + Sized> ViewExt for V {}
