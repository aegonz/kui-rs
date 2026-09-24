//! State reference for event handler closures.

use std::sync::Arc;

use parking_lot::RwLock;

use crate::reactive::dependency::{DependencyLease, SubscriberTarget};
use crate::scheduler::RedrawSignal;

use super::binding::Binding;
use super::signal::Signal;
use super::storage::StateStorage;

/// Reference to state storage for use in event handler closures.
///
/// `StateRef` is `Clone` (via `Arc`) and allows closures to read and write
/// element-local state without having access to `BuildContext`.
///
/// # Example
///
/// ```ignore
/// // In element body/render building
/// let count = self.count.clone();
/// let state_ref = ctx.state_ref();  // Clone this for closures
///
/// Button::text("+").on_click(move |_| {
///     let current = state_ref.get(&count);
///     state_ref.set(&count, current + 1);
/// })
/// ```
#[derive(Clone)]
pub struct StateRef {
    storage: Arc<RwLock<StateStorage>>,
    redraw_signal: RedrawSignal,
}

impl StateRef {
    /// Create a new state reference.
    pub fn new(storage: Arc<RwLock<StateStorage>>, redraw_signal: RedrawSignal) -> Self {
        Self {
            storage,
            redraw_signal,
        }
    }

    /// Get the current value of a signal.
    ///
    /// # Panics
    ///
    /// Panics if the state doesn't exist (element was unmounted).
    pub fn get<T: Clone + Send + Sync + 'static>(&self, signal: &Signal<T>) -> T {
        self.storage
            .read()
            .get(signal.key())
            .expect("state not found - element may have been unmounted")
    }

    /// Try to get the current value of a signal.
    ///
    /// Returns `None` if the state doesn't exist.
    pub fn try_get<T: Clone + Send + Sync + 'static>(&self, signal: &Signal<T>) -> Option<T> {
        self.storage.read().get(signal.key())
    }

    /// Set the value of a signal.
    ///
    /// Marks the element dirty if the value changed (via PartialEq).
    pub fn set<T: PartialEq + Send + Sync + 'static>(&self, signal: &Signal<T>, value: T) {
        self.storage.write().set(signal.key(), value);
        // Note: DirtyRegistry.mark_dirty() handles redraw signaling internally
    }

    /// Set the value without equality check (always marks dirty).
    pub fn set_unchecked<T: Send + Sync + 'static>(&self, signal: &Signal<T>, value: T) {
        self.storage.write().set_unchecked(signal.key(), value);
    }

    /// Modify the value in-place.
    ///
    /// Always marks the element dirty.
    pub fn modify<T, F>(&self, signal: &Signal<T>, f: F)
    where
        T: Clone + PartialEq + Send + Sync + 'static,
        F: FnOnce(&mut T),
    {
        self.storage.write().modify(signal.key(), f);
    }

    /// Get the current value of a binding.
    pub fn get_binding<T: Clone + Send + Sync + 'static>(&self, binding: &Binding<T>) -> T {
        self.storage
            .read()
            .get(binding.key())
            .expect("binding target not found")
    }

    /// Set the value of a binding.
    pub fn set_binding<T: PartialEq + Send + Sync + 'static>(
        &self,
        binding: &Binding<T>,
        value: T,
    ) {
        self.storage.write().set(binding.key(), value);
    }

    /// Install one exact route and read its state value atomically with respect
    /// to writers on this storage.
    pub(crate) fn subscribe_and_snapshot<T>(
        &self,
        signal: &Signal<T>,
        target: SubscriberTarget,
    ) -> (Option<T>, DependencyLease)
    where
        T: Clone + Send + Sync + 'static,
    {
        self.subscribe_and_snapshot_impl(signal, target, || {}, || {})
    }

    fn subscribe_and_snapshot_impl<T, AfterRead, BeforeInstall>(
        &self,
        signal: &Signal<T>,
        target: SubscriberTarget,
        after_read_guard: AfterRead,
        immediately_preinstall: BeforeInstall,
    ) -> (Option<T>, DependencyLease)
    where
        T: Clone + Send + Sync + 'static,
        AfterRead: FnOnce(),
        BeforeInstall: FnOnce(),
    {
        // Writers require the storage write guard. Holding this read guard
        // through route installation and cloning therefore gives the same
        // snapshot-or-dirty guarantee as Observable's value guard.
        let storage = self.storage.read();
        after_read_guard();
        immediately_preinstall();
        let lease = signal.runtime().subscribe(target);
        let snapshot = storage.get(signal.key());
        drop(storage);
        (snapshot, lease)
    }

    #[cfg(test)]
    pub(crate) fn subscribe_and_snapshot_with_test_hooks<T, AfterRead, BeforeInstall>(
        &self,
        signal: &Signal<T>,
        target: SubscriberTarget,
        after_read_guard: AfterRead,
        immediately_preinstall: BeforeInstall,
    ) -> (Option<T>, DependencyLease)
    where
        T: Clone + Send + Sync + 'static,
        AfterRead: FnOnce(),
        BeforeInstall: FnOnce(),
    {
        self.subscribe_and_snapshot_impl(signal, target, after_read_guard, immediately_preinstall)
    }

    #[cfg(test)]
    pub(crate) fn set_with_write_contention_hook<T, F>(&self, signal: &Signal<T>, value: T, hook: F)
    where
        T: PartialEq + Send + Sync + 'static,
        F: FnOnce(),
    {
        if let Some(mut storage) = self.storage.try_write() {
            storage.set(signal.key(), value);
        } else {
            hook();
            self.storage.write().set(signal.key(), value);
        }
    }

    /// Request a redraw manually.
    ///
    /// Usually not needed since `set()` handles this automatically,
    /// but useful if you've modified state through other means.
    pub fn request_redraw(&self) {
        self.redraw_signal.notify(crate::frame::Lane::Rebuild);
    }
}

impl std::fmt::Debug for StateRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateRef").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::ElementId;
    use crate::reactive::DirtyRegistry;
    use crate::scheduler::SchedulerBinding;
    use crate::state::key::StateSlot;
    use crate::state::storage::{OwnerInvalidation, get_or_init_state};

    fn test_setup() -> (Arc<RwLock<StateStorage>>, RedrawSignal, Arc<DirtyRegistry>) {
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let clock = Arc::new(crate::animation::SystemAnimationClock)
            as Arc<dyn crate::animation::AnimationClock>;
        let scheduler = SchedulerBinding::new(clock, tx);
        let signal = scheduler.redraw_signal();
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal.clone()));
        let storage = Arc::new(RwLock::new(StateStorage::new(
            registry.clone(),
            signal.clone(),
        )));
        (storage, signal, registry)
    }

    #[test]
    fn test_state_ref_get_set() {
        let (storage, tx, _registry) = test_setup();
        let state_ref = StateRef::new(storage.clone(), tx);

        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || 42,
        );

        assert_eq!(state_ref.get(&signal), 42);

        state_ref.set(&signal, 100);
        assert_eq!(state_ref.get(&signal), 100);
    }

    #[test]
    fn test_state_ref_modify() {
        let (storage, tx, _registry) = test_setup();
        let state_ref = StateRef::new(storage.clone(), tx);

        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || vec![1, 2, 3],
        );

        state_ref.modify(&signal, |v| v.push(4));
        assert_eq!(state_ref.get(&signal), vec![1, 2, 3, 4]);
    }

    #[test]
    fn test_state_ref_clone() {
        let (storage, tx, _registry) = test_setup();
        let state_ref1 = StateRef::new(storage.clone(), tx);
        let state_ref2 = state_ref1.clone();

        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || 0,
        );

        state_ref1.set(&signal, 42);
        assert_eq!(state_ref2.get(&signal), 42); // Same underlying storage
    }

    #[test]
    fn test_state_ref_marks_dirty() {
        let (storage, tx, registry) = test_setup();
        let state_ref = StateRef::new(storage.clone(), tx);

        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || 0,
        );
        registry.drain(); // Clear

        state_ref.set(&signal, 100);

        assert!(registry.is_dirty(id));
    }

    #[test]
    fn test_state_ref_try_get() {
        let (storage, tx, _registry) = test_setup();
        let state_ref = StateRef::new(storage.clone(), tx);

        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || 42,
        );

        assert_eq!(state_ref.try_get(&signal), Some(42));

        // Remove element
        storage.write().remove_element(id);

        assert_eq!(state_ref.try_get(&signal), None);
    }

    #[test]
    fn test_state_ref_binding() {
        let (storage, tx, _registry) = test_setup();
        let state_ref = StateRef::new(storage.clone(), tx);

        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || 42,
        );
        let binding = signal.binding(state_ref.clone());

        assert_eq!(state_ref.get_binding(&binding), 42);

        state_ref.set_binding(&binding, 100);
        assert_eq!(state_ref.get(&signal), 100);
    }

    #[test]
    fn test_state_ref_in_closure() {
        let (storage, tx, _registry) = test_setup();
        let state_ref = StateRef::new(storage.clone(), tx);

        let id = ElementId::new();
        let (signal, _) = get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || 0,
        );

        // Simulate how it would be used in a click handler
        let state_ref_clone = state_ref.clone();
        let signal_for_increment = signal.clone();
        let increment = move || {
            let current = state_ref_clone.get(&signal_for_increment);
            state_ref_clone.set(&signal_for_increment, current + 1);
        };

        increment();
        increment();
        increment();

        assert_eq!(state_ref.get(&signal), 3);
    }
}
