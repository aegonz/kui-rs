//! Central storage for element-local state.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;
use crate::reactive::dependency::{
    DependencyKey, DependencyLease, SourceId, SubscriberTarget, SubscriptionOwner,
    SubscriptionToken,
};
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use crate::reactive::diagnostics::GraphDiagnosticsRecorder;
use crate::scheduler::RedrawSignal;

use super::key::{StateKey, StateSlot};
use super::signal::Signal;

/// Ids the retirement log holds before it first grows (2 KiB per window).
/// Sized above the largest per-frame retirement batch measured in the
/// steady-state benches (a kui-table selection-drag autoscroll frame peaks
/// between 128 and 256 recycled cells and headers), so logging on a steady
/// frame never allocates.
const RETIREMENT_LOG_CAPACITY: usize = 256;

/// Whether writes implicitly invalidate the element that owns a state cell.
///
/// Reactive-scope state uses [`Never`](Self::Never): creation is not a read,
/// and only explicit dependency leases are notified. Element-private
/// implementation state uses [`Always`](Self::Always) because its owner is the
/// direct consumer by construction. Interaction state the owner paints from
/// (hover, press, the focus ring) uses
/// [`AlwaysWithPaint`](Self::AlwaysWithPaint): the view that describes the
/// owner stays equal, so the rebuild a write asks for reports no change and
/// only a paint mark tells a repaint boundary above the owner that its capture
/// is out of date. Interaction state nothing paints from (keyboard focus, and
/// the focus visibility of a control that draws no focus ring) uses `Always`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerInvalidation {
    #[allow(
        dead_code,
        reason = "reactive scope state uses this policy in the next hard-cut checkpoint"
    )]
    Never,
    Always,
    AlwaysWithPaint,
}

pub(super) struct StateRuntime {
    source_id: SourceId,
    routes: RwLock<FxHashMap<SubscriptionToken, SubscriberTarget>>,
}

impl StateRuntime {
    fn new() -> Self {
        Self {
            source_id: SourceId::new(),
            routes: RwLock::new(FxHashMap::default()),
        }
    }

    #[inline]
    pub(super) const fn dependency_key(&self) -> DependencyKey {
        DependencyKey::new(self.source_id)
    }

    pub(super) fn subscribe(self: &Arc<Self>, target: SubscriberTarget) -> DependencyLease {
        let key = self.dependency_key();
        let token = SubscriptionToken::new();
        let replaced = self.routes.write().insert(token, target);
        debug_assert!(
            replaced.is_none(),
            "process-unique state subscription tokens must not replace a route"
        );
        let owner: Arc<dyn SubscriptionOwner> = self.clone();
        DependencyLease::new(key, token, Arc::downgrade(&owner))
    }

    fn notify(&self) {
        let mut any_dead = false;
        {
            let routes = self.routes.read();
            for target in routes.values() {
                if target.is_alive() {
                    target.mark_dirty();
                } else {
                    any_dead = true;
                }
            }
        }
        if any_dead {
            self.routes.write().retain(|_, target| target.is_alive());
        }
    }

    fn clear(&self) {
        self.routes.write().clear();
    }

    #[cfg(test)]
    pub(super) fn edge_count(&self) -> usize {
        self.routes.read().len()
    }
}

impl SubscriptionOwner for StateRuntime {
    fn detach(&self, key: DependencyKey, token: SubscriptionToken) {
        if key == self.dependency_key() {
            self.routes.write().remove(&token);
        }
    }
}

struct StateValue {
    value: Box<dyn Any + Send + Sync>,
    owner_invalidation: OwnerInvalidation,
    runtime: Arc<StateRuntime>,
}

struct StateReservation<T> {
    key: StateKey,
    owner_invalidation: OwnerInvalidation,
    value_type: PhantomData<fn() -> T>,
}

enum StateReservationResult<T> {
    Existing((Signal<T>, T)),
    Vacant(StateReservation<T>),
}

enum StateCommit<T> {
    Inserted(Signal<T>),
    Existing {
        existing: (Signal<T>, T),
        reservation: StateReservation<T>,
    },
    OwnerGone(StateReservation<T>),
}

/// Central storage for all element-owned state.
///
/// State values are stored in a HashMap keyed by `StateKey`, which combines
/// the element ID, slot index, and generation. This allows:
/// - Multiple states per element (via slot index)
/// - Stale access detection across owner removal and recreation through a
///   monotonic, never-reused lifecycle generation
/// - Automatic cleanup on element unmount
pub struct StateStorage {
    /// State values keyed by StateKey
    values: FxHashMap<StateKey, StateValue>,
    /// Exact keys owned by each element. Teardown visits only this small list.
    owned_keys: FxHashMap<ElementId, SmallVec<[StateKey; 4]>>,
    /// Current lifecycle generation for each live state owner. Entries are
    /// dropped on unmount; generation values themselves are never reused.
    generations: FxHashMap<ElementId, u64>,
    /// Next lifecycle generation. Keeping this counter storage-wide avoids
    /// retaining one tombstone per removed owner while preventing ABA when an
    /// `ElementId` is recreated during an in-flight initializer.
    next_generation: u64,
    /// Last completed state slot pattern for each element or view factory.
    slot_patterns: FxHashMap<ElementId, Vec<usize>>,
    /// Retirement log: every element id [`Self::remove_element`] tore down
    /// since the view host last drained it. `None` (the default) records
    /// nothing; a `ViewContainer` opts in so its retained per-element layout
    /// state can forget elements that left the tree on frames that never
    /// reach a full relayout (layout-time recycling in `VirtualGrid` and the
    /// table header recycler retires cells without a structural change).
    /// `remove_element` already runs once per unmounted node under this
    /// storage's write lock, so the push is a plain `Vec` append into a
    /// buffer pre-sized at opt-in; the host drains it in place on every
    /// rebuild and layout, so steady state never allocates.
    retired_elements: Option<Vec<ElementId>>,
    /// Dirty registry for marking elements when state changes
    dirty_registry: Arc<DirtyRegistry>,
    /// Handle to request redraws. Stored alongside the registry for
    /// services that hand `StateStorage` to consumers needing both.
    /// `mark_dirty_for` itself goes through the registry, which carries
    /// its own copy of the signal.
    redraw_signal: RedrawSignal,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    diagnostics: Option<GraphDiagnosticsRecorder>,
}

impl StateStorage {
    /// Create a new state storage.
    pub fn new(dirty_registry: Arc<DirtyRegistry>, redraw_signal: RedrawSignal) -> Self {
        Self {
            values: FxHashMap::default(),
            owned_keys: FxHashMap::default(),
            generations: FxHashMap::default(),
            next_generation: 0,
            slot_patterns: FxHashMap::default(),
            retired_elements: None,
            dirty_registry,
            redraw_signal,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_graph_diagnostics(mut self, diagnostics: GraphDiagnosticsRecorder) -> Self {
        self.diagnostics = Some(diagnostics);
        self
    }

    fn existing_state<T: Clone + Send + Sync + 'static>(
        &self,
        element_id: ElementId,
        slot: &StateSlot,
        owner_invalidation: OwnerInvalidation,
    ) -> Option<(Signal<T>, T)> {
        let generation = *self.generations.get(&element_id)?;
        let key = StateKey::new(element_id, slot.clone(), generation);
        self.existing_state_for_key(&key, owner_invalidation)
    }

    fn existing_state_for_key<T: Clone + Send + Sync + 'static>(
        &self,
        key: &StateKey,
        owner_invalidation: OwnerInvalidation,
    ) -> Option<(Signal<T>, T)> {
        let existing = self.values.get(key)?;
        assert_eq!(
            existing.owner_invalidation, owner_invalidation,
            "one state identity cannot change its owner invalidation policy"
        );
        let value = existing
            .value
            .downcast_ref::<T>()
            .expect("state type mismatch - same slot used with different types")
            .clone();
        Some((
            Signal::new(key.clone(), Arc::clone(&existing.runtime)),
            value,
        ))
    }

    fn reserve_state<T: Clone + Send + Sync + 'static>(
        &mut self,
        element_id: ElementId,
        slot: StateSlot,
        owner_invalidation: OwnerInvalidation,
    ) -> StateReservationResult<T> {
        let generation = self.owner_generation_or_insert(element_id);
        let key = StateKey::new(element_id, slot, generation);
        if let Some(existing) = self.existing_state_for_key(&key, owner_invalidation) {
            return StateReservationResult::Existing(existing);
        }
        StateReservationResult::Vacant(StateReservation {
            key,
            owner_invalidation,
            value_type: PhantomData,
        })
    }

    fn owner_generation_or_insert(&mut self, element_id: ElementId) -> u64 {
        if let Some(&generation) = self.generations.get(&element_id) {
            return generation;
        }
        let generation = self.next_generation;
        self.next_generation = self
            .next_generation
            .checked_add(1)
            .expect("state owner lifecycle generation space exhausted");
        self.generations.insert(element_id, generation);
        generation
    }

    fn commit_prepared_state<T: Clone + Send + Sync + 'static>(
        &mut self,
        reservation: StateReservation<T>,
        candidate: &mut Option<T>,
    ) -> StateCommit<T> {
        let key = &reservation.key;
        if self
            .generations
            .get(&key.element_id())
            .is_none_or(|generation| *generation != key.generation())
        {
            return StateCommit::OwnerGone(reservation);
        }
        if let Some(existing) = self.existing_state_for_key(key, reservation.owner_invalidation) {
            return StateCommit::Existing {
                existing,
                reservation,
            };
        }

        let initial = candidate
            .take()
            .expect("vacant state reservation must carry a prepared value");
        let runtime = Arc::new(StateRuntime::new());
        self.values.insert(
            key.clone(),
            StateValue {
                value: Box::new(initial),
                owner_invalidation: reservation.owner_invalidation,
                runtime: Arc::clone(&runtime),
            },
        );
        self.owned_keys
            .entry(key.element_id())
            .or_default()
            .push(key.clone());
        StateCommit::Inserted(Signal::new(key.clone(), runtime))
    }

    /// Get or initialize framework-owned positional boolean state in one
    /// storage transaction.
    ///
    /// This intentionally narrow operation exists for interaction-state
    /// bundles. Its inputs and values are built-in `usize`/`bool` and the
    /// framework's [`OwnerInvalidation`], so no application `Hash`, `Eq`,
    /// `Clone`, `Drop`, or initializer closure can run while the storage write
    /// guard is held. Each cell carries the policy requested with its slot.
    fn get_or_init_positional_bool_batch(
        &mut self,
        element_id: ElementId,
        slots: &[(usize, OwnerInvalidation)],
    ) -> SmallVec<[Signal<bool>; 8]> {
        if slots.is_empty() {
            return SmallVec::new();
        }
        let generation = self.owner_generation_or_insert(element_id);

        let mut signals = SmallVec::new();
        for &(slot, owner_invalidation) in slots {
            let key = StateKey::new(element_id, StateSlot::Positional(slot), generation);
            if let Some(existing) = self.values.get(&key) {
                assert_eq!(
                    existing.owner_invalidation, owner_invalidation,
                    "one state identity cannot change its owner invalidation policy"
                );
                existing
                    .value
                    .downcast_ref::<bool>()
                    .expect("state type mismatch - same slot used with different types");
                signals.push(Signal::new(key, Arc::clone(&existing.runtime)));
                continue;
            }

            let runtime = Arc::new(StateRuntime::new());
            self.values.insert(
                key.clone(),
                StateValue {
                    value: Box::new(false),
                    owner_invalidation,
                    runtime: Arc::clone(&runtime),
                },
            );
            self.owned_keys
                .entry(element_id)
                .or_default()
                .push(key.clone());
            signals.push(Signal::new(key, runtime));
        }
        signals
    }

    /// Get a state value by key.
    pub(crate) fn get<T: Clone + 'static>(&self, key: &StateKey) -> Option<T> {
        self.values.get(key)?.value.downcast_ref::<T>().cloned()
    }

    /// Set a state value and mark dirty (owner + subscribers) if changed.
    pub(crate) fn set<T: PartialEq + Send + Sync + 'static>(&mut self, key: &StateKey, value: T) {
        let notification = self.values.get_mut(key).and_then(|existing| {
            let existing_value = existing
                .value
                .downcast_mut::<T>()
                .expect("state type mismatch while setting value");
            if *existing_value == value {
                return None;
            }
            *existing_value = value;
            Some((existing.owner_invalidation, Arc::clone(&existing.runtime)))
        });
        if let Some((owner_invalidation, runtime)) = notification {
            self.mark_dirty_for(key, owner_invalidation, &runtime);
        }
    }

    /// Set a state value without equality check (always marks dirty).
    pub(crate) fn set_unchecked<T: Send + Sync + 'static>(&mut self, key: &StateKey, value: T) {
        let notification = self.values.get_mut(key).map(|existing| {
            *existing
                .value
                .downcast_mut::<T>()
                .expect("state type mismatch while setting unchecked value") = value;
            (existing.owner_invalidation, Arc::clone(&existing.runtime))
        });
        if let Some((owner_invalidation, runtime)) = notification {
            self.mark_dirty_for(key, owner_invalidation, &runtime);
        }
    }

    /// Modify a state value in-place (always marks dirty).
    pub(crate) fn modify<T: Clone + Send + Sync + 'static, F: FnOnce(&mut T)>(
        &mut self,
        key: &StateKey,
        f: F,
    ) {
        let notification = self.values.get_mut(key).map(|existing| {
            f(existing
                .value
                .downcast_mut::<T>()
                .expect("state type mismatch while modifying value"));
            (existing.owner_invalidation, Arc::clone(&existing.runtime))
        });
        if let Some((owner_invalidation, runtime)) = notification {
            self.mark_dirty_for(key, owner_invalidation, &runtime);
        }
    }

    /// Mark all elements that should rebuild when `key` changes:
    ///
    /// - the owner only when the cell explicitly opted into owner invalidation,
    ///   and for paint as well when the owner paints from the cell;
    /// - every exact subscriber route owned by a live dependency lease.
    fn mark_dirty_for(
        &self,
        key: &StateKey,
        owner_invalidation: OwnerInvalidation,
        runtime: &StateRuntime,
    ) {
        match owner_invalidation {
            OwnerInvalidation::Never => {}
            OwnerInvalidation::Always => self.dirty_registry.mark_dirty(key.element_id()),
            OwnerInvalidation::AlwaysWithPaint => {
                self.dirty_registry.mark_rebuild_and_paint(key.element_id())
            }
        }
        runtime.notify();
    }

    /// Remove all state for an element (called on unmount).
    ///
    /// Drops the element's generation entry. Stale Signal handles remain
    /// invalid both while the entry is absent and after recreation, because a
    /// recreated owner receives a fresh storage-wide lifecycle generation.
    /// Route maps are cleared for every owned cell; later lease drops are
    /// harmless token removals against an already-empty map. When
    /// retirement logging is on ([`Self::log_retired_elements`]) the id is
    /// also appended to the retirement log.
    pub fn remove_element(&mut self, element_id: ElementId) {
        // Drop the owner entry outright. A later allocation of the same id
        // receives a fresh storage-wide generation, so stale keys and
        // reservations remain invalid without retaining an owner tombstone.
        self.generations.remove(&element_id);
        if let Some(keys) = self.owned_keys.remove(&element_id) {
            for key in keys {
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                if let Some(diagnostics) = &self.diagnostics {
                    diagnostics.record_state_key_removal_visit();
                }
                if let Some(value) = self.values.remove(&key) {
                    value.runtime.clear();
                }
            }
        }
        self.slot_patterns.remove(&element_id);
        if let Some(retired) = &mut self.retired_elements {
            retired.push(element_id);
        }
    }

    /// Start recording every id [`Self::remove_element`] retires, for the
    /// owning view host to consume with [`Self::drain_retired_elements`].
    /// Idempotent. The log is pre-sized to [`RETIREMENT_LOG_CAPACITY`] here,
    /// once, so a host that drains it on every frame never allocates for it.
    /// Storage no host drains must stay unlogged, or the log itself would
    /// grow without bound.
    pub(crate) fn log_retired_elements(&mut self) {
        self.retired_elements
            .get_or_insert_with(|| Vec::with_capacity(RETIREMENT_LOG_CAPACITY));
    }

    /// Hand every id retired since the last drain to `retire`, in retirement
    /// order, and empty the log. The log keeps its capacity, so logging and
    /// draining allocate only when one batch outgrows the pre-sized buffer
    /// (and then once, to the new high-water mark). A no-op when retirement
    /// logging is off.
    pub(crate) fn drain_retired_elements(&mut self, mut retire: impl FnMut(ElementId)) {
        if let Some(retired) = &mut self.retired_elements {
            for id in retired.drain(..) {
                retire(id);
            }
        }
    }

    /// `(len, capacity)` of the retirement log, or `None` when logging is off.
    #[cfg(test)]
    pub(crate) fn retirement_log_len_and_capacity(&self) -> Option<(usize, usize)> {
        self.retired_elements
            .as_ref()
            .map(|retired| (retired.len(), retired.capacity()))
    }

    /// Get the redraw signal.
    #[inline]
    pub fn redraw_signal(&self) -> &RedrawSignal {
        &self.redraw_signal
    }

    /// Get the dirty registry.
    #[inline]
    pub fn dirty_registry(&self) -> &Arc<DirtyRegistry> {
        &self.dirty_registry
    }

    /// Check if a key is valid (element still exists with matching generation).
    pub fn is_valid(&self, key: &StateKey) -> bool {
        self.generations
            .get(&key.element_id())
            .is_some_and(|&generation| generation == key.generation())
            && self.values.contains_key(key)
    }

    /// Record the POSITIONAL state slot pattern used by one element or
    /// view factory. Keyed state slots are excluded by the
    /// callers: their identity is hash-stable by construction, and the
    /// documented keyed use case — conditional state — would vary the
    /// pattern across rebuilds by design, turning the warning below into
    /// noise exactly when the API is used correctly.
    ///
    /// In debug builds this warns when a rebuild uses a different slot pattern,
    /// which usually means state was created conditionally without an explicit
    /// slot hint or keyed state.
    pub(crate) fn record_slot_pattern(&mut self, element_id: ElementId, slots: &[usize]) {
        if slots.is_empty() {
            return;
        }

        #[cfg(debug_assertions)]
        if let Some(previous) = self.slot_patterns.get(&element_id)
            && previous.as_slice() != slots
        {
            tracing::warn!(
                element_id = element_id.raw(),
                previous = ?previous,
                current = ?slots,
                "state slot pattern changed across rebuilds; use stable slot hints or keyed state for conditional state"
            );
        }

        self.slot_patterns.insert(element_id, slots.to_vec());
    }

    #[cfg(test)]
    pub(crate) fn slot_pattern(&self, element_id: ElementId) -> Option<&[usize]> {
        self.slot_patterns.get(&element_id).map(Vec::as_slice)
    }

    /// Whether any state slot is still stored for `element_id`. Test probe
    /// for unmount-path cleanup assertions.
    #[cfg(test)]
    pub(crate) fn has_state_for(&self, element_id: ElementId) -> bool {
        self.owned_keys
            .get(&element_id)
            .is_some_and(|keys| !keys.is_empty())
    }

    /// Number of per-element generation entries currently retained.
    /// Test probe for unmount-path cleanup assertions.
    #[cfg(test)]
    pub(crate) fn generations_len(&self) -> usize {
        self.generations.len()
    }
}

pub(crate) fn get_or_init_state<T>(
    storage: &SharedStateStorage,
    element_id: ElementId,
    slot: StateSlot,
    owner_invalidation: OwnerInvalidation,
    init: impl FnOnce() -> T,
) -> (Signal<T>, T)
where
    T: Clone + Send + Sync + 'static,
{
    let existing = {
        let storage = storage.read();
        storage.existing_state(element_id, &slot, owner_invalidation)
    };
    if let Some(existing) = existing {
        return existing;
    }

    let reservation_result = {
        let mut storage = storage.write();
        storage.reserve_state(element_id, slot, owner_invalidation)
    };
    let reservation = match reservation_result {
        StateReservationResult::Existing(existing) => return existing,
        StateReservationResult::Vacant(reservation) => reservation,
    };

    let initial = init();
    let initial_snapshot = initial.clone();
    let mut candidate = Some(initial);
    let commit = storage
        .write()
        .commit_prepared_state(reservation, &mut candidate);
    match commit {
        StateCommit::Inserted(signal) => (signal, initial_snapshot),
        StateCommit::Existing {
            existing,
            reservation: _reservation,
        } => existing,
        StateCommit::OwnerGone(_reservation) => {
            panic!("state owner was removed during state initialization; refusing to resurrect it")
        }
    }
}

/// Provision framework-owned positional `bool` state with one write-lock
/// acquisition. The slot list is copied before locking, and the locked phase
/// operates exclusively on built-in `usize`/`bool` values and the framework's
/// [`OwnerInvalidation`].
pub(crate) fn get_or_init_positional_bool_batch(
    storage: &SharedStateStorage,
    element_id: ElementId,
    slots: &[(usize, OwnerInvalidation)],
) -> SmallVec<[Signal<bool>; 8]> {
    assert!(
        slots.len() <= 8,
        "interaction-state bool batch supports at most eight positional slots"
    );
    let slots: SmallVec<[(usize, OwnerInvalidation); 8]> = slots.iter().copied().collect();
    storage
        .write()
        .get_or_init_positional_bool_batch(element_id, &slots)
}

/// Thread-safe wrapper around StateStorage.
pub type SharedStateStorage = Arc<RwLock<StateStorage>>;

/// Create a new shared state storage.
pub fn shared_storage(
    dirty_registry: Arc<DirtyRegistry>,
    redraw_signal: RedrawSignal,
) -> SharedStateStorage {
    Arc::new(RwLock::new(StateStorage::new(
        dirty_registry,
        redraw_signal,
    )))
}

#[cfg(test)]
mod tests {
    use std::hash::{Hash, Hasher};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CollisionKeyA(u8);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CollisionKeyB(u8);

    impl Hash for CollisionKeyA {
        fn hash<H: Hasher>(&self, state: &mut H) {
            0x5eed_cafe_u64.hash(state);
        }
    }

    impl Hash for CollisionKeyB {
        fn hash<H: Hasher>(&self, state: &mut H) {
            0x5eed_cafe_u64.hash(state);
        }
    }

    fn test_registry_and_channel() -> (Arc<DirtyRegistry>, RedrawSignal) {
        let tx = crate::app::wake::WakeSlot::new();
        let clock = Arc::new(crate::animation::SystemAnimationClock)
            as Arc<dyn crate::animation::AnimationClock>;
        let scheduler = crate::scheduler::SchedulerBinding::new(clock, tx);
        let signal = scheduler.redraw_signal();
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal.clone()));
        (registry, signal)
    }

    /// Direct-storage fixture helper. Production creation always routes
    /// through `get_or_init_state`, which keeps initializer execution, the
    /// initial snapshot clone, and losing-candidate drop outside the shared
    /// lock.
    fn direct_state<T: Clone + Send + Sync + 'static>(
        storage: &mut StateStorage,
        element_id: ElementId,
        slot: StateSlot,
        owner_invalidation: OwnerInvalidation,
        initial: T,
    ) -> (Signal<T>, T) {
        match storage.reserve_state(element_id, slot, owner_invalidation) {
            StateReservationResult::Existing(existing) => existing,
            StateReservationResult::Vacant(reservation) => {
                let snapshot = initial.clone();
                let mut candidate = Some(initial);
                match storage.commit_prepared_state(reservation, &mut candidate) {
                    StateCommit::Inserted(signal) => (signal, snapshot),
                    StateCommit::Existing { .. } | StateCommit::OwnerGone(_) => {
                        unreachable!("exclusive direct fixture insertion cannot lose reservation")
                    }
                }
            }
        }
    }

    #[test]
    fn initialization_does_not_resurrect_an_owner_removed_after_reservation() {
        let (registry, signal) = test_registry_and_channel();
        let storage = shared_storage(registry, signal);
        let owner = ElementId::new();

        let result = catch_unwind(AssertUnwindSafe({
            let storage = Arc::clone(&storage);
            move || {
                let storage_for_init = Arc::clone(&storage);
                let _ = get_or_init_state(
                    &storage,
                    owner,
                    StateSlot::Positional(0),
                    OwnerInvalidation::Always,
                    move || {
                        storage_for_init.write().remove_element(owner);
                        42_u32
                    },
                );
            }
        }));

        let panic = result.expect_err("removed state owner must reject a stale reservation");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .expect("owner-removal panic should carry a descriptive message");
        assert!(
            message.contains("removed during state initialization"),
            "unexpected panic: {message}"
        );
        let storage = storage.read();
        assert_eq!(storage.generations_len(), 0);
        assert!(!storage.has_state_for(owner));
    }

    #[test]
    fn stale_reservation_cannot_attach_to_a_recreated_owner_lifecycle() {
        let (registry, signal) = test_registry_and_channel();
        let storage = shared_storage(registry, signal);
        let owner = ElementId::new();
        let recreated_key = Arc::new(Mutex::new(None));
        let (stale_signal, _) = get_or_init_state(
            &storage,
            owner,
            StateSlot::Positional(1),
            OwnerInvalidation::Always,
            || 5_u32,
        );

        let result = catch_unwind(AssertUnwindSafe({
            let storage = Arc::clone(&storage);
            let recreated_key = Arc::clone(&recreated_key);
            move || {
                let storage_for_init = Arc::clone(&storage);
                let _ = get_or_init_state(
                    &storage,
                    owner,
                    StateSlot::Positional(0),
                    OwnerInvalidation::Always,
                    move || {
                        storage_for_init.write().remove_element(owner);
                        let (recreated, value) = get_or_init_state(
                            &storage_for_init,
                            owner,
                            StateSlot::Positional(0),
                            OwnerInvalidation::Always,
                            || 11_u32,
                        );
                        assert_eq!(value, 11);
                        *recreated_key.lock().expect("recreated key lock poisoned") =
                            Some(recreated.key().clone());
                        22_u32
                    },
                );
            }
        }));

        let panic = result.expect_err(
            "a reservation from the removed lifecycle must not join the recreated lifecycle",
        );
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .expect("stale-reservation panic should carry a descriptive message");
        assert!(
            message.contains("removed during state initialization"),
            "unexpected panic: {message}"
        );

        let recreated_key = recreated_key
            .lock()
            .expect("recreated key lock poisoned")
            .clone()
            .expect("nested creator must commit the recreated lifecycle");
        let storage = storage.read();
        assert!(!storage.is_valid(stale_signal.key()));
        assert_eq!(storage.get::<u32>(stale_signal.key()), None);
        assert!(storage.is_valid(&recreated_key));
        assert_ne!(stale_signal.key().generation(), recreated_key.generation());
        assert_eq!(storage.get::<u32>(&recreated_key), Some(11));
    }

    #[test]
    fn same_key_winner_is_returned_when_commit_loses_the_reservation_race() {
        let (registry, signal) = test_registry_and_channel();
        let storage = shared_storage(registry, signal);
        let owner = ElementId::new();
        let storage_for_init = Arc::clone(&storage);

        let (signal, value) = get_or_init_state(
            &storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            move || {
                let (_, winner) = get_or_init_state(
                    &storage_for_init,
                    owner,
                    StateSlot::Positional(0),
                    OwnerInvalidation::Always,
                    || 11_u32,
                );
                assert_eq!(winner, 11);
                22_u32
            },
        );

        assert_eq!(value, 11);
        assert_eq!(storage.read().get::<u32>(signal.key()), Some(11));
    }

    struct ReentrantDropProbe {
        storage: SharedStateStorage,
        reacquired: Arc<AtomicBool>,
        armed: bool,
    }

    struct ReentrantInitialCloneProbe {
        storage: SharedStateStorage,
        cloned_outside_guard: Arc<AtomicBool>,
    }

    struct ReentrantKeyDropProbe {
        identity: u8,
        storage: SharedStateStorage,
        reacquired: Arc<AtomicBool>,
    }

    impl PartialEq for ReentrantKeyDropProbe {
        fn eq(&self, other: &Self) -> bool {
            self.identity == other.identity
        }
    }

    impl Eq for ReentrantKeyDropProbe {}

    impl Hash for ReentrantKeyDropProbe {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.identity.hash(state);
        }
    }

    impl Drop for ReentrantKeyDropProbe {
        fn drop(&mut self) {
            let _guard = self
                .storage
                .try_write()
                .expect("stale keyed reservation dropped while storage guard was held");
            self.reacquired.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn stale_keyed_reservation_is_dropped_after_the_commit_guard() {
        let (registry, signal) = test_registry_and_channel();
        let storage = shared_storage(registry, signal);
        let owner = ElementId::new();
        let reacquired = Arc::new(AtomicBool::new(false));

        let result = catch_unwind(AssertUnwindSafe({
            let storage = Arc::clone(&storage);
            let reacquired = Arc::clone(&reacquired);
            move || {
                let storage_for_init = Arc::clone(&storage);
                let _ = get_or_init_state(
                    &storage,
                    owner,
                    StateSlot::keyed(ReentrantKeyDropProbe {
                        identity: 7,
                        storage: Arc::clone(&storage),
                        reacquired,
                    }),
                    OwnerInvalidation::Always,
                    move || {
                        storage_for_init.write().remove_element(owner);
                        42_u32
                    },
                );
            }
        }));

        assert!(result.is_err(), "removed owner must reject the reservation");
        assert!(
            reacquired.load(Ordering::Relaxed),
            "key destructor must run after the commit write guard is released"
        );
    }

    impl Clone for ReentrantInitialCloneProbe {
        fn clone(&self) -> Self {
            let _guard = self
                .storage
                .try_write()
                .expect("initial state snapshot cloned while storage guard was held");
            self.cloned_outside_guard.store(true, Ordering::Relaxed);
            Self {
                storage: Arc::clone(&self.storage),
                cloned_outside_guard: Arc::clone(&self.cloned_outside_guard),
            }
        }
    }

    #[test]
    fn initial_snapshot_is_cloned_after_the_reservation_guard_is_released() {
        let (registry, signal) = test_registry_and_channel();
        let storage = shared_storage(registry, signal);
        let cloned_outside_guard = Arc::new(AtomicBool::new(false));

        let _ = get_or_init_state(
            &storage,
            ElementId::new(),
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || ReentrantInitialCloneProbe {
                storage: Arc::clone(&storage),
                cloned_outside_guard: Arc::clone(&cloned_outside_guard),
            },
        );

        assert!(cloned_outside_guard.load(Ordering::Relaxed));
    }

    impl Clone for ReentrantDropProbe {
        fn clone(&self) -> Self {
            Self {
                storage: Arc::clone(&self.storage),
                reacquired: Arc::clone(&self.reacquired),
                armed: false,
            }
        }
    }

    impl Drop for ReentrantDropProbe {
        fn drop(&mut self) {
            if self.armed {
                let _guard = self
                    .storage
                    .try_write()
                    .expect("losing state candidate dropped while storage guard was held");
                self.reacquired.store(true, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn losing_candidate_is_dropped_after_the_commit_guard() {
        let (registry, signal) = test_registry_and_channel();
        let storage = shared_storage(registry, signal);
        let owner = ElementId::new();
        let reacquired = Arc::new(AtomicBool::new(false));
        let storage_for_init = Arc::clone(&storage);
        let reacquired_for_init = Arc::clone(&reacquired);

        let (_, value) = get_or_init_state(
            &storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            move || {
                let (_, winner) = get_or_init_state(
                    &storage_for_init,
                    owner,
                    StateSlot::Positional(0),
                    OwnerInvalidation::Always,
                    || ReentrantDropProbe {
                        storage: Arc::clone(&storage_for_init),
                        reacquired: Arc::clone(&reacquired_for_init),
                        armed: false,
                    },
                );
                drop(winner);
                ReentrantDropProbe {
                    storage: Arc::clone(&storage_for_init),
                    reacquired: Arc::clone(&reacquired_for_init),
                    armed: true,
                }
            },
        );

        assert!(reacquired.load(Ordering::Relaxed));
        drop(value);
    }

    #[test]
    fn positional_bool_batch_initializes_and_reuses_requested_slots() {
        let (registry, signal) = test_registry_and_channel();
        let storage = shared_storage(registry, signal);
        let owner = ElementId::new();

        let empty_owner = ElementId::new();
        assert!(get_or_init_positional_bool_batch(&storage, empty_owner, &[]).is_empty());
        assert!(!storage.read().generations.contains_key(&empty_owner));

        let slots = [2, 0, 6].map(|slot| (slot, OwnerInvalidation::AlwaysWithPaint));
        let first = get_or_init_positional_bool_batch(&storage, owner, &slots);
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].key().slot(), StateSlot::Positional(2));
        assert_eq!(first[1].key().slot(), StateSlot::Positional(0));
        assert_eq!(first[2].key().slot(), StateSlot::Positional(6));
        assert_eq!(storage.read().owned_keys[&owner].len(), 3);

        storage.write().set(first[0].key(), true);
        let second = get_or_init_positional_bool_batch(&storage, owner, &slots);
        assert_eq!(storage.read().owned_keys[&owner].len(), 3);
        for (first, second) in first.iter().zip(&second) {
            assert_eq!(first.key(), second.key());
        }
        assert_eq!(storage.read().get::<bool>(second[0].key()), Some(true));
        assert_eq!(storage.read().get::<bool>(second[1].key()), Some(false));
        assert_eq!(storage.read().get::<bool>(second[2].key()), Some(false));
    }

    #[test]
    fn test_use_state_creates_initial() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let id = ElementId::new();

        let (signal, value) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            42,
        );

        assert_eq!(value, 42);
        assert_eq!(storage.get::<i32>(signal.key()), Some(42));
    }

    #[test]
    fn test_use_state_returns_existing() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let id = ElementId::new();

        let (signal1, value1) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            42,
        );
        storage.set(signal1.key(), 100);
        let (_signal2, value2) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            42,
        );

        assert_eq!(value1, 42);
        assert_eq!(value2, 100); // Returns updated value, not default
    }

    #[test]
    fn test_multiple_slots() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let id = ElementId::new();

        let (signal0, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            1,
        );
        let (signal1, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(1),
            OwnerInvalidation::Always,
            2,
        );
        let (signal2, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(2),
            OwnerInvalidation::Always,
            3,
        );

        assert_eq!(storage.get::<i32>(signal0.key()), Some(1));
        assert_eq!(storage.get::<i32>(signal1.key()), Some(2));
        assert_eq!(storage.get::<i32>(signal2.key()), Some(3));
    }

    #[test]
    fn test_set_marks_dirty() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry.clone(), tx);
        let id = ElementId::new();

        let (signal, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            0,
        );
        storage.set(signal.key(), 100);

        assert!(registry.is_dirty(id));
    }

    #[test]
    fn test_set_same_value_no_dirty() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry.clone(), tx);
        let id = ElementId::new();

        let (signal, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            42,
        );
        registry.drain(); // Clear any existing dirty state
        storage.set(signal.key(), 42); // Same value

        assert!(!registry.has_dirty());
    }

    #[test]
    fn test_remove_element() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let id = ElementId::new();

        let (signal, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            42,
        );
        assert!(storage.is_valid(signal.key()));

        storage.remove_element(id);

        assert!(!storage.is_valid(signal.key()));
        assert_eq!(storage.get::<i32>(signal.key()), None);
        assert!(storage.slot_pattern(id).is_none());
    }

    /// Audit A8 — `remove_element` must drop the generation entry rather than
    /// retaining one tombstone per unmounted owner. The storage-wide monotonic
    /// counter prevents reuse without keeping dead owner entries.
    #[test]
    fn test_remove_element_drops_generation_entry() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let id = ElementId::new();

        let before = storage.generations_len();
        let (signal, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            42,
        );
        assert_eq!(storage.generations_len(), before + 1);

        storage.remove_element(id);

        assert_eq!(
            storage.generations_len(),
            before,
            "generation entries must not outlive the element"
        );
        assert!(
            !storage.is_valid(signal.key()),
            "stale keys must stay invalid after the entry is dropped"
        );
    }

    /// The retirement log is opt-in (unlogged storage must not grow a log no
    /// host drains), records every removed id including stateless ones, and
    /// drains in place so its capacity is reused.
    #[test]
    fn retirement_log_is_opt_in_and_drains_in_place() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let [unlogged, stateful, stateless] =
            [ElementId::new(), ElementId::new(), ElementId::new()];
        let mut drained = Vec::new();

        storage.remove_element(unlogged);
        storage.drain_retired_elements(|id| drained.push(id));
        assert!(drained.is_empty(), "retirement logging is off by default");

        storage.log_retired_elements();
        let _ = direct_state(
            &mut storage,
            stateful,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            1_u8,
        );
        storage.remove_element(stateful);
        storage.remove_element(stateless);
        storage.drain_retired_elements(|id| drained.push(id));
        assert_eq!(drained, vec![stateful, stateless]);

        drained.clear();
        storage.drain_retired_elements(|id| drained.push(id));
        assert!(drained.is_empty(), "a drained log restarts empty");

        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        storage.remove_element(unlogged);
        storage.remove_element(stateless);
        storage.drain_retired_elements(|id| drained.push(id));
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(drained, vec![unlogged, stateless]);
        assert_eq!(
            delta.allocs, 0,
            "a batch within the log's retained capacity must not allocate",
        );
    }

    /// Stale keys must read as invalid and absent after removal. A recreated
    /// owner receives a new generation, so the old key remains invalid even
    /// after the per-owner entry is populated again.
    #[test]
    fn test_stale_keys_stay_invalid_after_removal() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let id = ElementId::new();

        let (signal1, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            1,
        );
        storage.remove_element(id);

        assert!(!storage.is_valid(signal1.key()));
        assert_eq!(storage.get::<i32>(signal1.key()), None);
    }

    #[test]
    fn test_modify() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry.clone(), tx);
        let id = ElementId::new();

        let (signal, _) = direct_state(
            &mut storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            vec![1, 2, 3],
        );
        storage.modify(signal.key(), |v: &mut Vec<i32>| v.push(4));

        assert_eq!(
            storage.get::<Vec<i32>>(signal.key()),
            Some(vec![1, 2, 3, 4])
        );
        assert!(registry.is_dirty(id));
    }

    #[test]
    fn test_record_slot_pattern_tracks_last_pattern() {
        let (registry, tx) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, tx);
        let id = ElementId::new();

        storage.record_slot_pattern(id, &[0, 4, 9]);

        assert_eq!(storage.slot_pattern(id), Some([0, 4, 9].as_slice()));
    }

    #[test]
    fn scoped_state_without_a_reader_never_marks_its_owner() {
        use super::super::key::StateSlot;

        let (registry, signal) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry.clone(), signal);
        let owner = ElementId::new();
        let (state, _) = direct_state(
            &mut storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            0_u32,
        );

        storage.set(state.key(), 1_u32);

        assert!(
            !registry.is_dirty(owner),
            "scope-owned state creation is not a dependency"
        );
    }

    #[test]
    fn scoped_state_read_routes_only_to_the_reading_scope() {
        use super::super::binding::Binding;
        use super::super::key::StateSlot;
        use crate::component::DirtyKind;
        use crate::reactive::dependency::{DependencySource, SubscriberTarget};

        let h = crate::test_redraw::test_redraw_harness();
        let owner = ElementId::new();
        let scope = ElementId::new();
        let (state, _) = get_or_init_state(
            &h.storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || 0_u32,
        );
        let binding = Binding::new(state, h.state_ref.clone());
        let target = SubscriberTarget::new(scope, Arc::downgrade(&h.registry), DirtyKind::Rebuild);
        let (snapshot, lease) = binding.subscribe_dependency_and_snapshot(target);
        assert_eq!(snapshot, Some(0));

        h.registry.clear();
        binding.set(1);

        assert!(!h.registry.is_dirty(owner));
        assert!(h.registry.is_dirty(scope));
        drop(lease);
    }

    #[test]
    fn removing_an_owned_cell_clears_only_its_exact_route_map() {
        use super::super::binding::Binding;
        use super::super::key::StateSlot;
        use crate::component::DirtyKind;
        use crate::reactive::dependency::{DependencySource, SubscriberTarget};

        let h = crate::test_redraw::test_redraw_harness();
        let owner = ElementId::new();
        let other_owner = ElementId::new();
        let subscriber = ElementId::new();
        let (state, _) = get_or_init_state(
            &h.storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || 0_u32,
        );
        let (other_state, _) = get_or_init_state(
            &h.storage,
            other_owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || 0_u32,
        );
        let binding = Binding::new(state, h.state_ref.clone());
        let other_binding = Binding::new(other_state, h.state_ref.clone());
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&h.registry), DirtyKind::Rebuild);
        let (_, removed_lease) = binding.subscribe_dependency_and_snapshot(target.clone());
        let (_, other_lease) = other_binding.subscribe_dependency_and_snapshot(target);

        h.storage.write().remove_element(owner);

        assert_eq!(binding.dependency_edge_count(), 0);
        assert_eq!(other_binding.dependency_edge_count(), 1);
        drop(removed_lease);
        drop(other_lease);
    }

    #[test]
    fn element_state_keeps_explicit_owner_invalidation() {
        use super::super::key::StateSlot;

        let (registry, signal) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry.clone(), signal);
        let owner = ElementId::new();
        let (state, _) = direct_state(
            &mut storage,
            owner,
            StateSlot::Positional(usize::MAX),
            OwnerInvalidation::Always,
            0_u32,
        );

        storage.set(state.key(), 1_u32);

        assert!(registry.is_dirty(owner));
    }

    #[test]
    fn remove_element_visits_only_its_owned_state_keys() {
        use super::super::key::StateSlot;
        use crate::reactive::diagnostics;

        let (registry, signal) = test_registry_and_channel();
        let capture = diagnostics::capture();
        let mut storage =
            StateStorage::new(registry, signal).with_graph_diagnostics(capture.recorder());
        let first_unrelated = ElementId::new();
        let _ = direct_state(
            &mut storage,
            first_unrelated,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            0_u32,
        );
        for index in 1..10_000_usize {
            let _ = direct_state(
                &mut storage,
                ElementId::new(),
                StateSlot::Positional(index),
                OwnerInvalidation::Never,
                index,
            );
        }

        let owner = ElementId::new();
        for slot in 0..3 {
            let _ = direct_state(
                &mut storage,
                owner,
                StateSlot::Positional(slot),
                OwnerInvalidation::Never,
                slot,
            );
        }
        storage.remove_element(owner);

        let observed = capture.snapshot();
        assert_eq!(observed.state_key_removal_visits, 3);
        assert!(storage.has_state_for(first_unrelated));
        assert!(!storage.has_state_for(owner));
    }

    #[test]
    fn keyed_hash_and_type_collisions_keep_distinct_state_cells() {
        use super::super::key::StateSlot;

        let (registry, signal) = test_registry_and_channel();
        let mut storage = StateStorage::new(registry, signal);
        let owner = ElementId::new();
        let (a1, _) = direct_state(
            &mut storage,
            owner,
            StateSlot::keyed(CollisionKeyA(1)),
            OwnerInvalidation::Never,
            11_u32,
        );
        let (a2, _) = direct_state(
            &mut storage,
            owner,
            StateSlot::keyed(CollisionKeyA(2)),
            OwnerInvalidation::Never,
            12_u32,
        );
        let (b1, _) = direct_state(
            &mut storage,
            owner,
            StateSlot::keyed(CollisionKeyB(1)),
            OwnerInvalidation::Never,
            21_u32,
        );

        let first_same_type_key = a1.key();
        let second_same_type_key = a2.key();
        let other_type_key = b1.key();
        assert_ne!(first_same_type_key, second_same_type_key);
        assert_ne!(first_same_type_key, other_type_key);
        assert_ne!(second_same_type_key, other_type_key);
        storage.set(first_same_type_key, 111_u32);
        assert_eq!(storage.get::<u32>(first_same_type_key), Some(111));
        assert_eq!(storage.get::<u32>(second_same_type_key), Some(12));
        assert_eq!(storage.get::<u32>(other_type_key), Some(21));
    }
}
