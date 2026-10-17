//! Reactive state management.
//!
//! This module provides state containers for efficient UI updates. Prefer the
//! narrowest type that matches the ownership shape:
//!
//! ## Decision Tree
//!
//! - Element-local state read during build and mutated from closures:
//!   [`Signal<T>`] plus [`StateRef`].
//! - Scope-owned or parent-owned state handed to a child for two-way
//!   reads/writes: [`Binding<T>`], created with `ReactiveContext::state`.
//! - App-shared, async, or cross-thread state: [`Observable<T>`].
//! - Closure access to an existing element-local signal: [`StateRef`].
//!
//! [`Binding::get`] is fallible because the owning element can unmount while a
//! binding handle is still held. Use [`Binding::unwrap_get`] only when a local
//! framework invariant proves the owner is still mounted.
//!
//! See `crates/kui/src/state/README.md` in the repository for the durable
//! decision guide.
//!
//! ## Usage
//!
//! ### Element-Local State (like SwiftUI's @State)
//!
//! ```ignore
//! impl View for Counter {
//!     fn build(&self, ctx: &mut BuildContext) -> Self::Element {
//!         // Create state - returns (cloneable handle, current value)
//!         let (count, value) = ctx.element_state(0, || 0);
//!
//!         CounterElement { count, display: value }
//!     }
//! }
//!
//! // In event handler
//! let state_ref = ctx.state_ref();
//! Button::text("+").on_click(move || {
//!     let current = state_ref.get(&count);
//!     state_ref.set(&count, current + 1);
//! })
//! ```
//!
//! ### Shared/Async State (like SwiftUI's @StateObject)
//!
//! ```ignore
//! // Create shared state
//! let prices = Observable::new(vec![]);
//!
//! // In async task - auto-triggers redraw
//! let prices_clone = prices.clone();
//! ctx.spawn(async move {
//!     while let Some(msg) = ws.next().await {
//!         prices_clone.update(|p| p.push(parse(msg)));
//!     }
//! });
//!
//! // In a narrow reactive scope - exact subscription
//! let current = ctx.read(&prices);
//! ```

mod binding;
mod focus_state;
mod key;
mod observable;
mod signal;
mod state_ref;
mod storage;

pub use binding::Binding;
pub(crate) use focus_state::focus_request_generation;
#[cfg(test)]
pub(crate) use focus_state::thread_focus_request_generation;
pub use focus_state::{FocusRequest, FocusState, notify_focus_request_armed};
// The auto-focus arm census lives with the `AutoFocus` machinery; its
// public notify seam is re-exported here so both census notifies share
// one discoverable home next to `FocusRequest`/`FocusState`.
pub use crate::component::interactive::notify_auto_focus_armed;
pub use key::StateKey;
pub use observable::{Observable, Subscription};
pub use signal::Signal;
pub use state_ref::StateRef;
pub use storage::{SharedStateStorage, StateStorage, shared_storage};

pub(crate) use key::{StateSlot, keyed_slot, resolve_slot};
pub(crate) use storage::{OwnerInvalidation, get_or_init_positional_bool_batch, get_or_init_state};
