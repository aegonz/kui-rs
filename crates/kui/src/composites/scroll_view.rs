//! ScrollView composite component.
//!
//! A scrollable container that clips its content and handles scroll
//! input. The scrollbars are first-class children of the scroll view
//! element (see [`scrollbar::ScrollbarElement`]) so they participate in
//! hit-testing and cursor resolution like any other element.
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::ScrollView;
//! use kui::component::VStack;
//!
//! ScrollView::new(VStack::new((
//!     TextView::new("Line 1"),
//!     TextView::new("Line 2"),
//!     // ... many more lines
//! )))
//! ```

use std::time::Duration;

mod accessibility;
mod activity;
mod activity_transitions;
mod api;
mod builder;
pub(crate) mod config;
mod element;
mod event_handler;
mod helpers;
mod lifecycle;
mod mutations;
mod offset;
pub(crate) mod scrollbar;
mod scrollbar_reconcile;
mod style;

#[cfg(test)]
mod tests;

pub use builder::ScrollView;
pub use config::{ScrollDirection, ScrollWheelBehavior, ScrollbarVisibility};
pub use element::ScrollViewElement;
pub use offset::ScrollOffset;
pub use style::ScrollbarStyle;

pub(crate) const SCROLLBAR_IDLE_DELAY: Duration = Duration::from_millis(700);
pub(crate) const SCROLLBAR_FADE_IN: Duration = Duration::from_millis(120);
pub(crate) const SCROLLBAR_FADE_OUT: Duration = Duration::from_millis(250);
/// Hover-in duration for the strip-thickness expansion and track-alpha
/// fade-in. Native macOS uses roughly this cadence.
pub(crate) const SCROLLBAR_EXPAND_IN: Duration = Duration::from_millis(120);
/// Hover-out duration for the strip-thickness collapse and track-alpha
/// fade-out. Slightly slower than the fade-in for a softer feel.
pub(crate) const SCROLLBAR_EXPAND_OUT: Duration = Duration::from_millis(180);

// Re-exports for the `tests` submodule's `use super::super::*;` glob,
// preserving the symbol set the original single-file `scroll_view.rs`
// had at module scope. Production code reaches these symbols through
// their own canonical paths.
#[cfg(test)]
pub(super) use super::scroll_physics::ScrollPhysics;
#[cfg(test)]
pub(super) use crate::animation::AnimationSpec;
#[cfg(test)]
pub(super) use crate::component::{Element, LayoutCtx, PointerSignalEvent, View};
#[cfg(test)]
pub(super) use crate::layout::{Axis, BoxConstraints, LayoutOwner, Point, Rect, Size};
#[cfg(test)]
pub(super) use crate::render::RenderContext;
#[cfg(test)]
pub(crate) use activity::ScrollActivity;
#[cfg(test)]
pub(super) use std::time::Instant;
