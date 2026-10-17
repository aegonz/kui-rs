//! Interactive components for handling user input.
//!
//! This module provides wrapper components that add interactivity to views:
//!
//! - [`AutoFocus`] - One-shot focus into the first focusable descendant
//! - [`Clickable`] - Click and double-click detection
//! - [`FocusShortcut`] - Move focus into a subtree from a keyboard command
//! - [`Hoverable`] - Hover state tracking
//! - [`KeyboardCommand`] - Scoped keyboard command declaration
//! - [`Pressable`] - Press/release state tracking
//! - [`InteractionState`] - Provides hover/press bindings (SwiftUI-like pattern)
//!
//! These components wrap any view and add event handling behavior.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::interactive::*;
//! use kui::component::primitives::*;
//!
//! // Make a rect clickable
//! Clickable::new(
//!     RectView::filled(Color::BLUE).size(100.0, 50.0)
//! ).on_click(|| println!("Clicked!"))
//!
//! // Track hover state
//! Hoverable::new(
//!     RectView::filled(Color::GRAY).size(100.0, 50.0)
//! ).on_hover_change(|hovered| println!("Hovered: {}", hovered))
//!
//! // Track press state
//! Pressable::new(
//!     RectView::filled(Color::GREEN).size(100.0, 50.0)
//! ).on_press_change(|pressed| println!("Pressed: {}", pressed))
//!
//! // SwiftUI-like pattern with bindings
//! InteractionState::new(|state| {
//!     let color = if state.is_pressed() {
//!         Color::DARK_GRAY
//!     } else if state.is_hovered() {
//!         Color::LIGHT_GRAY
//!     } else {
//!         Color::GRAY
//!     };
//!     RectView::filled(color).size(100.0, 50.0)
//! })
//! ```

mod auto_focus;
mod clickable;
mod cursor;
mod droppable;
mod focus_shortcut;
mod hoverable;
mod interaction_bindings;
mod interaction_state;
mod keyboard_command;
mod long_pressable;
mod pressable;

pub(crate) use auto_focus::auto_focus_arm_generation;
#[cfg(test)]
pub(crate) use auto_focus::thread_auto_focus_arm_generation;
pub use auto_focus::{AutoFocus, AutoFocusElement, notify_auto_focus_armed};
pub use clickable::{Clickable, ClickableElement};
pub use cursor::{CursorArea, CursorAreaElement};
pub use droppable::{Droppable, DroppableElement};
pub use focus_shortcut::{FocusShortcut, FocusShortcutElement};
pub use hoverable::{Hoverable, HoverableElement};
pub use interaction_bindings::{InteractionBindings, InteractionBindingsBuilder, InteractionSlot};
pub use interaction_state::{InteractionData, InteractionState, InteractionStateElement};
pub use keyboard_command::{KeyboardCommand, KeyboardCommandElement};
pub use long_pressable::{LongPressable, LongPressableElement};
pub use pressable::{Pressable, PressableElement};
