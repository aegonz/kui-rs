//! Two-way binding for parent-to-child data flow.
//!
//! `Binding<T>` provides a self-contained two-way connection to state.
//! Unlike `Signal<T>` which requires a separate `StateRef` for access,
//! `Binding<T>` can directly read and write values.
//!
//! # SwiftUI Comparison
//!
//! This is similar to SwiftUI's `@Binding` - it allows child views to
//! read and write parent state without owning it.

use crate::reactive::dependency::{
    DependencyKey, DependencyLease, DependencySource, SubscriberTarget,
};

use super::key::StateKey;
use super::signal::Signal;
use super::state_ref::StateRef;

/// Two-way binding for parent→child data flow.
///
/// `Binding<T>` is `Clone` and can be:
/// - Passed to child views as props
/// - Captured in closures for event handlers
/// - Used to read and write state directly
///
/// # Example
///
/// ```ignore
/// use kui::component::TextField;
///
/// fn email_field(reactive: &mut ReactiveContext<'_>) -> TextField {
///     let email = reactive.state(0, String::new);
///     TextField::new(email).placeholder("Email")
/// }
/// ```
pub struct Binding<T> {
    signal: Signal<T>,
    state_ref: StateRef,
}

impl<T> Clone for Binding<T> {
    fn clone(&self) -> Self {
        Self {
            signal: self.signal.clone(),
            state_ref: self.state_ref.clone(),
        }
    }
}

impl<T> std::fmt::Debug for Binding<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Binding")
            .field("key", self.signal.key())
            .finish()
    }
}

impl<T> PartialEq for Binding<T> {
    fn eq(&self, other: &Self) -> bool {
        self.signal == other.signal
    }
}

impl<T> Eq for Binding<T> {}

impl<T> Binding<T> {
    /// Create a binding from a signal and state reference.
    ///
    /// This is the primary way to create a binding - from an existing
    /// `Signal<T>` and `StateRef`.
    #[inline]
    pub fn new(signal: Signal<T>, state_ref: StateRef) -> Self {
        Self { signal, state_ref }
    }

    /// Get the state key.
    #[inline]
    pub fn key(&self) -> &StateKey {
        self.signal.key()
    }

    /// Get the underlying signal.
    #[inline]
    pub fn signal(&self) -> Signal<T> {
        self.signal.clone()
    }

    /// Get the state reference (for advanced use cases).
    #[inline]
    pub fn state_ref(&self) -> &StateRef {
        &self.state_ref
    }
}

impl<T: Clone + Send + Sync + 'static> Binding<T> {
    /// Get the current value.
    ///
    /// Returns `None` if the target state no longer exists, usually because
    /// the owning element was unmounted.
    #[inline]
    pub fn get(&self) -> Option<T> {
        self.state_ref.try_get(&self.signal)
    }

    /// Get the current value and panic if it no longer exists.
    ///
    /// Use this only when the caller has a framework invariant proving the
    /// owning element is still mounted. Most UI code should prefer [`get`](Self::get).
    #[inline]
    pub fn unwrap_get(&self) -> T {
        self.get()
            .expect("binding target not found - owning element may have been unmounted")
    }

    /// Try to get the current value without tracking a dependency.
    #[inline]
    pub fn try_get(&self) -> Option<T> {
        self.get()
    }
}

impl<T: Clone + Send + Sync + 'static> DependencySource for Binding<T> {
    type Output = Option<T>;

    #[inline]
    fn dependency_key(&self) -> DependencyKey {
        self.signal.runtime().dependency_key()
    }

    #[inline]
    fn snapshot(&self) -> Self::Output {
        self.get()
    }

    #[inline]
    fn subscribe_dependency_and_snapshot(
        &self,
        target: SubscriberTarget,
    ) -> (Self::Output, DependencyLease) {
        self.state_ref.subscribe_and_snapshot(&self.signal, target)
    }
}

impl<T> Binding<T> {
    #[cfg(test)]
    pub(crate) fn dependency_edge_count(&self) -> usize {
        self.signal.runtime().edge_count()
    }
}

impl<T: PartialEq + Clone + Send + Sync + 'static> Binding<T> {
    /// Set a new value.
    ///
    /// Only triggers a rebuild if the value actually changed (via PartialEq).
    #[inline]
    pub fn set(&self, value: T) {
        self.state_ref.set(&self.signal, value);
    }
}

impl<T: Clone + Send + Sync + 'static> Binding<T> {
    /// Set a new value without equality check.
    ///
    /// Always triggers a rebuild, even if the value is the same.
    #[inline]
    pub fn set_unchecked(&self, value: T) {
        self.state_ref.set_unchecked(&self.signal, value);
    }

    /// Modify the value in-place.
    ///
    /// Always triggers a rebuild.
    #[inline]
    pub fn modify<F>(&self, f: F)
    where
        T: PartialEq,
        F: FnOnce(&mut T),
    {
        self.state_ref.modify(&self.signal, f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::ElementId;
    use crate::state::key::StateSlot;
    use crate::state::storage::{OwnerInvalidation, get_or_init_state};

    fn create_test_binding<T: Clone + Send + Sync + 'static>(init: T) -> Binding<T> {
        let h = crate::test_redraw::test_redraw_harness();
        let element_id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &h.storage,
            element_id,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || init,
        );
        Binding::new(signal, h.state_ref)
    }

    #[test]
    fn test_binding_get_set() {
        let binding = create_test_binding(42);

        assert_eq!(binding.get(), Some(42));
        assert_eq!(binding.unwrap_get(), 42);
        binding.set(100);
        assert_eq!(binding.get(), Some(100));
    }

    #[test]
    fn test_binding_clone() {
        let binding = create_test_binding(42);
        let binding2 = binding.clone();

        binding.set(100);
        assert_eq!(binding2.get(), Some(100)); // Same underlying state
    }

    #[test]
    fn test_binding_modify() {
        let binding = create_test_binding(vec![1, 2, 3]);

        binding.modify(|v| v.push(4));
        assert_eq!(binding.get(), Some(vec![1, 2, 3, 4]));
    }

    #[test]
    fn test_binding_equality() {
        let binding1 = create_test_binding(42);
        let binding2 = binding1.clone();

        assert_eq!(binding1, binding2);
    }

    #[test]
    fn test_binding_debug() {
        let binding = create_test_binding(42);
        let debug_str = format!("{:?}", binding);
        assert!(debug_str.contains("Binding"));
    }

    #[test]
    fn binding_subscription_drop_removes_only_its_token() {
        use std::sync::Arc;

        use crate::component::DirtyKind;
        use crate::reactive::dependency::{DependencySource, SubscriberTarget};

        let h = crate::test_redraw::test_redraw_harness();
        let owner = ElementId::new();
        let subscriber = ElementId::new();
        let (signal, _) = get_or_init_state(
            &h.storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || 0_u32,
        );
        let binding = Binding::new(signal, h.state_ref);
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&h.registry), DirtyKind::Rebuild);

        let (old_snapshot, old_lease) = binding.subscribe_dependency_and_snapshot(target.clone());
        let (new_snapshot, new_lease) = binding.subscribe_dependency_and_snapshot(target);
        assert_eq!((old_snapshot, new_snapshot), (Some(0), Some(0)));
        assert_eq!(binding.dependency_edge_count(), 2);

        drop(old_lease);
        assert_eq!(
            binding.dependency_edge_count(),
            1,
            "dropping a stale lease must not remove the newer token"
        );
        h.registry.clear();
        binding.set(1);
        assert!(h.registry.is_dirty(subscriber));

        drop(new_lease);
        assert_eq!(binding.dependency_edge_count(), 0);
    }

    #[test]
    fn binding_subscribe_and_snapshot_linearizes_with_a_concurrent_write() {
        use std::sync::Arc;
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;

        use crate::component::DirtyKind;
        use crate::reactive::dependency::SubscriberTarget;

        let h = crate::test_redraw::test_redraw_harness();
        let owner = ElementId::new();
        let subscriber = ElementId::new();
        let (signal, _) = get_or_init_state(
            &h.storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || 0_u32,
        );
        let binding = Binding::new(signal, h.state_ref);
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&h.registry), DirtyKind::Rebuild);
        let (reader_locked_tx, reader_locked_rx) = sync_channel(0);
        let (release_reader_tx, release_reader_rx) = sync_channel(0);

        let reader = {
            let binding = binding.clone();
            std::thread::spawn(move || {
                binding.state_ref.subscribe_and_snapshot_with_test_hooks(
                    &binding.signal,
                    target,
                    move || {
                        reader_locked_tx.send(()).expect("reader receiver");
                        release_reader_rx.recv().expect("reader release");
                    },
                    || {},
                )
            })
        };

        reader_locked_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("reader must hold the storage read guard");
        let (writer_contended_tx, writer_contended_rx) = sync_channel(0);
        let writer = {
            let binding = binding.clone();
            std::thread::spawn(move || {
                binding
                    .state_ref
                    .set_with_write_contention_hook(&binding.signal, 1, move || {
                        writer_contended_tx.send(()).expect("writer receiver")
                    });
            })
        };
        writer_contended_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("writer must fail try_write while the reader holds the guard");

        release_reader_tx.send(()).expect("reader still alive");
        let (snapshot, lease) = reader.join().expect("reader thread");
        writer.join().expect("writer thread");

        assert_eq!(snapshot, Some(0));
        assert!(h.registry.is_dirty(subscriber));
        drop(lease);
    }

    #[test]
    fn snapshot_clone_panic_rolls_back_the_provisional_edge() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::component::DirtyKind;

        #[derive(Debug)]
        struct PanicClone {
            panic_on_clone: Arc<AtomicBool>,
        }

        impl Clone for PanicClone {
            fn clone(&self) -> Self {
                assert!(
                    !self.panic_on_clone.load(Ordering::Relaxed),
                    "intentional snapshot clone panic"
                );
                Self {
                    panic_on_clone: Arc::clone(&self.panic_on_clone),
                }
            }
        }

        let h = crate::test_redraw::test_redraw_harness();
        let should_panic = Arc::new(AtomicBool::new(false));
        let (signal, _) = get_or_init_state(
            &h.storage,
            ElementId::new(),
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || PanicClone {
                panic_on_clone: Arc::clone(&should_panic),
            },
        );
        let binding = Binding::new(signal, h.state_ref);
        let target = SubscriberTarget::new(
            ElementId::new(),
            Arc::downgrade(&h.registry),
            DirtyKind::Rebuild,
        );
        should_panic.store(true, Ordering::Relaxed);

        let result = catch_unwind(AssertUnwindSafe(|| {
            let _ = binding.subscribe_dependency_and_snapshot(target);
        }));

        assert!(result.is_err());
        assert_eq!(binding.dependency_edge_count(), 0);
    }
}
