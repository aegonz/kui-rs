//! Low-level handle to one state-storage cell.

use std::marker::PhantomData;
use std::sync::Arc;

use super::binding::Binding;
use super::key::StateKey;
use super::state_ref::StateRef;
use super::storage::StateRuntime;

/// Element-local state handle with exact slot and publisher identity.
///
/// Similar to SwiftUI's @State. The value is stored in `StateStorage`,
/// and this handle is just a key to access it.
///
/// # Example
///
/// ```ignore
/// impl View for CounterView {
///     fn build(&self, ctx: &mut BuildContext) -> Self::Element {
///         // Create state - returns a cloneable handle and current value.
///         let (count, value) = ctx.element_state(0, || 0);
///
///         CounterElement {
///             count,
///             display: value,
///         }
///     }
/// }
///
/// // In event handler closure
/// Button::text("+").on_click(move |state_ref| {
///     let current = state_ref.get(&count);
///     state_ref.set(&count, current + 1);
/// })
/// ```
pub struct Signal<T> {
    key: StateKey,
    runtime: Arc<StateRuntime>,
    _marker: PhantomData<T>,
}

impl<T> std::fmt::Debug for Signal<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signal").field("key", &self.key).finish()
    }
}

// Manual Clone impl to avoid T: Clone bound
impl<T> Clone for Signal<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            key: self.key.clone(),
            runtime: Arc::clone(&self.runtime),
            _marker: PhantomData,
        }
    }
}

// PartialEq based on key only
impl<T> PartialEq for Signal<T> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl<T> Eq for Signal<T> {}

impl<T> Signal<T> {
    /// Create a new signal handle (internal, created by StateStorage).
    #[inline]
    pub(super) fn new(key: StateKey, runtime: Arc<StateRuntime>) -> Self {
        Self {
            key,
            runtime,
            _marker: PhantomData,
        }
    }

    /// Get the state key.
    #[inline]
    pub fn key(&self) -> &StateKey {
        &self.key
    }

    #[inline]
    pub(super) fn runtime(&self) -> &Arc<StateRuntime> {
        &self.runtime
    }

    /// Create a binding for passing to children.
    ///
    /// Bindings allow children to read and write parent state
    /// without owning it.
    ///
    /// # Arguments
    ///
    /// * `state_ref` - The state reference for reading/writing
    ///
    /// # Example
    ///
    /// ```ignore
    /// let (count, _) = ctx.element_state(0, || 0);
    /// let state_ref = ctx.state_ref();
    /// let binding = count.binding(state_ref);
    /// ```
    #[inline]
    pub fn binding(&self, state_ref: StateRef) -> Binding<T> {
        Binding::new(self.clone(), state_ref)
    }
}

#[cfg(test)]
mod tests {
    use crate::interaction::ElementId;
    use crate::state::key::StateSlot;
    use crate::state::storage::{OwnerInvalidation, get_or_init_state};

    #[test]
    fn signal_clone_retains_exact_state_and_source_identity() {
        let h = crate::test_redraw::test_redraw_harness();
        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &h.storage,
            id,
            StateSlot::Positional(usize::MAX),
            OwnerInvalidation::Never,
            || 42_i32,
        );
        let clone = signal.clone();

        assert_eq!(signal, clone);
        assert_eq!(signal.key(), clone.key());
        assert!(std::sync::Arc::ptr_eq(signal.runtime(), clone.runtime()));
    }

    #[test]
    fn test_signal_binding() {
        let h = crate::test_redraw::test_redraw_harness();
        let state_ref = h.state_ref.clone();
        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &h.storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || 7_i32,
        );

        let binding = signal.binding(state_ref);
        assert_eq!(binding.key(), signal.key());
        assert_eq!(binding.get(), Some(7));
    }
}
