//! Core traits for the component system.
//!
//! This module defines the two fundamental traits:
//!
//! - [`View`]: Lightweight, immutable description of UI (rebuilt on state changes)
//! - [`Element`]: Long-lived, stateful backing for a View (persists across rebuilds)
//!
//! # Architecture
//!
//! ```text
//! Widget.view() -> View tree (lightweight descriptions)
//!        │
//!        ▼
//! Reconciler diffs View trees
//!        │
//!        ▼
//! Element tree (stateful, long-lived)
//!        │
//!        ▼
//! Layout pass (measure & position)
//!        │
//!        ▼
//! Render pass (produce primitives)
//! ```
//!
//! This file is a thin hub over per-trait sibling modules. The trait
//! surfaces and their blanket impls live in `view.rs`, `element.rs`,
//! `any_view.rs`, `any_element.rs`, plus the capability traits in
//! `accessible.rs`, `command_provider.rs`, `event_handler.rs`,
//! `events.rs`, `focusable.rs`, `layout_guide.rs`, `lifecycle.rs`,
//! and `overlay_provider.rs`.

// Module-scope re-imports kept reachable to sibling modules via `super::*`
// (most notably `events.rs`, which historically read these out of the
// pre-split hub) and to the `tests` submodule via its `use super::*;`
// glob. Keeping them here means the trait moves require no edits to
// existing siblings or test code.
use std::sync::atomic::{AtomicU64, Ordering};

use crate::input::{KeyboardEvent, MouseButton, ScrollDelta};
use crate::interaction::ElementId;

#[cfg(test)]
use crate::layout::Rect;

mod accessible;
mod any_element;
mod any_view;
mod command_provider;
mod element;
mod event_handler;
mod events;
mod focusable;
mod layout_guide;
mod lifecycle;
mod overlay_provider;
mod view;

pub use accessible::Accessible;
pub use any_element::AnyElement;
pub use any_view::{AnyView, RebuildOutcome};
pub use command_provider::CommandProvider;
pub use element::Element;
pub use event_handler::{EventHandler, ScrollReveal};
#[cfg(feature = "metrics")]
pub(crate) use events::OsStamp;
pub(crate) use events::TranslatedSubtree;
pub use events::{
    CommandContext, EventCapture, EventContext, EventDisposition, EventFocus, EventInvalidation,
    EventOutcome, EventPhase, EventTimestamp, FocusReason, InputEvent, PointerGestureEvent,
    PointerGesturePhase, PointerSignalEvent,
};
pub use focusable::Focusable;
pub use layout_guide::LayoutGuide;
pub use lifecycle::Lifecycle;
pub use overlay_provider::{OverlayProvider, OverlayProviderRegistry};
pub use view::View;

#[cfg(test)]
mod tests;
