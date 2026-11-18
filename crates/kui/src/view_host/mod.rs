//! View container system for managing declarative UI.
//!
//! This module provides [`ViewContainer`] which owns a retained root blueprint,
//! element tree, reconciler, and overlay manager.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                         ViewContainer                                    │
//! │                                                                          │
//! │   ┌─────────────────────────────────────────────────────────────────┐   │
//! │   │                  Retained root blueprint                         │   │
//! │   │          (produced once by a `ViewFactory`)                      │   │
//! │   └─────────────────────────────────────────────────────────────────┘   │
//! │                              │                                          │
//! │                              ▼                                          │
//! │   ┌─────────────────────────────────────────────────────────────────┐   │
//! │   │                       Reconciler                                 │   │
//! │   │         (diffs view trees, updates element tree)                 │   │
//! │   └─────────────────────────────────────────────────────────────────┘   │
//! │                              │                                          │
//! │                              ▼                                          │
//! │   ┌─────────────────────────────────────────────────────────────────┐   │
//! │   │                     Element Tree                                 │   │
//! │   │         (long-lived, stateful backing for views)                 │   │
//! │   └─────────────────────────────────────────────────────────────────┘   │
//! │                                                                          │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Reactive State
//!
//! Root factories run once per window. Dynamic descriptions use explicit
//! `Reactive::scope` elements, whose exact dependencies invalidate only the
//! retained scope that read them.
//!
//! ```ignore
//! let initial_count = 0;
//!
//! App::new()
//!     .window_scene("counter", WindowInstancePolicy::Singleton, {
//!         let counter = counter.clone();
//!         move |_session| Reactive::scope(move |ctx| {
//!             let count = ctx.state(0, || initial_count);
//!             TextView::new(format!("{}", ctx.read(&count).unwrap_or_default()))
//!         })
//!     })
//!     .open_initial_window(WindowOpenRequest::new("counter", WindowOptions::new("Counter")))
//!     .run();
//! ```
//!
//! # Lifecycle
//!
//! 1. **Creation**: the view factory is consumed into one root blueprint
//! 2. **Rebuild**: dirty retained descriptions are reconciled by reference
//! 3. **Reconciliation**: View tree is diffed against existing elements
//! 4. **Layout**: Element tree is measured and positioned
//! 5. **Render**: Elements produce render primitives
//! 6. **Events**: Input events are routed to elements
//! 7. **State Change**: Reactive state triggers rebuild

mod container;
mod debug_overlay;

#[cfg(all(test, feature = "testing"))]
pub(crate) use container::focus_lookups;
pub use container::{AccessibilityEmit, FocusedTextInput, ViewContainer, ViewFactory};

/// Re-export the cfg-gated dispatch-channel introspection hook so test
/// harnesses (currently `kui-test`) can install observers and assert on
/// channel routing. Only present under `#[cfg(test)]` or when the
/// `test-introspection` feature is enabled.
#[cfg(any(test, feature = "test-introspection"))]
pub use container::{DispatchChannel, DispatchObserver};
