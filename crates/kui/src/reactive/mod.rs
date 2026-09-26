//! Exact, transactional dependency tracking for reactive scopes.
//!
//! # New State System
//!
//! For application state, use [`Observable<T>`](crate::state::Observable) from the `state` module:
//!
//! ```ignore
//! use kui::state::Observable;
//!
//! // Create shared state
//! let counter = Observable::new(0);
//!
//! // In a narrow reactive scope:
//! Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
//!     let value = ctx.read(&counter);
//!     TextView::new(format!("{}", value))
//! })
//!
//! // In event handler:
//! counter.set(counter.peek() + 1);  // Triggers redraw
//! ```
//!
//! For scope-owned application state, use [`ReactiveContext::state`] and pass
//! the resulting [`Binding<T>`](crate::state::Binding) to children. Merely
//! creating the binding does not subscribe the scope; call
//! [`ReactiveContext::read`] where the value affects the description.
//!
//! ```ignore
//! let count = ctx.state(0, || 0);
//! let value = ctx.read(&count);
//! ```
//!
//! # Architecture
//!
//! ```text
//! State Change (any thread)
//!      │
//!      ▼
//! Observable::set() / StateStorage::set()
//!      │
//!      ├─ Compare old vs new value
//!      │
//!      └─ If changed: mark subscribers dirty via DirtyRegistry
//!              │
//!              ▼
//!         RedrawSignal::wake() → WakeSlot
//!              │
//!              ▼
//! UI Thread: Reconciler::reconcile()
//!      │
//!      ├─ Drain DirtyRegistry
//!      │
//!      ├─ Mark matching elements dirty
//!      │
//!      └─ Rebuild dirty elements
//! ```

mod context;
pub(crate) mod dependency;
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
pub mod diagnostics;
mod dirty_registry;

pub use context::{ReactiveContext, ReactiveValue};
pub use dirty_registry::DirtyRegistry;
pub(crate) use dirty_registry::RetainedSetPeak;
