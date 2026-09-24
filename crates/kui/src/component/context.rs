//! Context types for view building and layout.
//!
//! These contexts are passed to View and Element methods to provide
//! access to shared resources and collect results.

use std::hash::Hash;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::animation::{
    Animatable, AnimatedSignal, AnimatedSlot, AnimationPolicy, MatchedGeometryKey,
    MatchedGeometryRegistry, MatchedGeometryRole, PhaseAnimator, PhaseAnimatorState, Transaction,
};
use crate::component::lifecycle::ElementNode;
use crate::component::services::ComponentServices;
use crate::component::traits::AnyElement;
use crate::environment::Environment;
use crate::environment::KuiControlTheme;
use crate::interaction::ElementId;
use crate::layout::owner::{LayoutOwner, is_relayout_boundary};
use crate::layout::{BoxConstraints, Rect, Size};
use crate::lifecycle::RuntimeContext;
use crate::reactive::DirtyRegistry;
use crate::responsive::StyleContext;
use crate::scheduler::{RedrawSignal, SchedulerBinding};
use crate::state::{
    OwnerInvalidation, Signal, StateRef, StateStorage, get_or_init_state, keyed_slot, resolve_slot,
};

/// Context passed to [`View::build`](crate::component::View::build) and
/// [`View::rebuild`](crate::component::View::rebuild).
///
/// Provides access to the environment and allows views to register
/// callbacks or access shared state during building.
///
/// # Reactive State Support
///
/// The context provides explicit element-private state via
/// [`element_state`](Self::element_state):
///
/// ```ignore
/// impl View for Counter {
///     fn build(&self, ctx: &mut BuildContext) -> Self::Element {
///         let (count, value) = ctx.element_state(0, || 0);
///         CounterElement { count, display: value }
///     }
/// }
/// ```
///
/// For closures (event handlers), use [`state_ref`](Self::state_ref) to get a
/// `StateRef` that can be cloned into closures.
pub struct BuildContext<'a> {
    /// The environment containing theme and other shared values.
    env: &'a Environment,
    /// Current element being built/rebuilt (for reactive dependency tracking).
    current_element_id: Option<ElementId>,
    /// Dirty registry for reactive state (shared with WidgetContainer).
    dirty_registry: Option<Arc<DirtyRegistry>>,
    /// Central state storage for element-local state.
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    /// Handle to request redraws (for Observable and StateRef). See
    /// [[adr-008-unify-request-a-frame]] — `RedrawSignal` replaces the
    /// raw `mpsc::Sender<()>` so consumers cannot accidentally call
    /// `.send().await` and block the frame loop.
    redraw_signal: Option<RedrawSignal>,
    /// Current animation transaction inherited by this build.
    transaction: Transaction,
    /// Frame timestamp used for deterministic animation retargeting.
    animation_time: Instant,
    /// Per-dirty-element transactions captured by state writes.
    pending_transactions: Arc<FxHashMap<ElementId, Transaction>>,
    /// Element IDs that were genuinely present in the registry drain for this
    /// reconcile pass. This stays distinct from conservative ancestor/subtree
    /// force marks so composite fast paths can tell direct reactive work from a
    /// a freshly regenerated description propagated through clean children.
    directly_dirty_ids: Arc<FxHashSet<ElementId>>,
    /// Whether the reconciler explicitly force-marked the complete retained
    /// tree before this pass. Composite paint-only shortcuts must yield when
    /// this is true because any retained description may have changed.
    full_tree_description_forced: bool,
    /// Whether reconciler outcomes recorded through this context should be
    /// queued for a later LayoutOwner pass. Layout-time retained builders set
    /// this to false because their owning element consumes the outcome in the
    /// current layout transaction.
    record_layout_changes: bool,
    /// Element holders whose active host-owned pointer session must be ended
    /// after this reconcile pass. Inline storage keeps the no-request path
    /// allocation-free.
    pointer_session_cancellations: SmallVec<[ElementId; 2]>,
    /// Current POSITIONAL slot index per element. Keyed slots
    /// (`element_state_keyed`) live in a disjoint exact-key namespace and never
    /// touch these counters.
    slot_counters: FxHashMap<ElementId, usize>,
    /// Positional slots used during the current build/rebuild invocation
    /// per element. Keyed slots are excluded — see
    /// `StateStorage::record_slot_pattern`.
    used_slots: FxHashMap<ElementId, Vec<usize>>,
    /// Per-window service handles (animation driver, matched-geometry registry,
    /// future Phase 3/4 services). See [`ComponentServices`].
    services: Option<ComponentServices>,
    /// Per-window async runtime handle. Populated by `ViewContainer` so
    /// build-time spawned cleanup and rebuild-time lifecycle dispatch can
    /// access KUI's runtime via [`Self::runtime_context`]. `None` only in
    /// low-level unit tests that construct a `BuildContext` directly.
    runtime: Option<RuntimeContext>,
}

/// Stable summary of why a retained element participates in the current
/// rebuild pass. Composite fast paths use this instead of inspecting raw
/// reconciler dirty sets or root-force bookkeeping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildCause {
    owner_direct: bool,
    other_direct: bool,
    full_tree_description_forced: bool,
}

impl RebuildCause {
    /// Whether this element is the sole direct reactive source for the pass.
    #[inline]
    pub const fn is_owner_only(self) -> bool {
        self.owner_direct && !self.other_direct
    }

    /// Whether another direct reactive source must also be reconciled.
    #[inline]
    pub const fn includes_other_work(self) -> bool {
        self.other_direct
    }

    /// Whether every retained description was explicitly invalidated.
    #[inline]
    pub const fn full_tree_description_forced(self) -> bool {
        self.full_tree_description_forced
    }
}

impl<'a> BuildContext<'a> {
    /// Create a new build context.
    #[inline]
    pub fn new(env: &'a Environment) -> Self {
        Self {
            env,
            current_element_id: None,
            dirty_registry: None,
            state_storage: None,
            redraw_signal: None,
            transaction: Transaction::default(),
            animation_time: Instant::now(),
            pending_transactions: Arc::new(FxHashMap::default()),
            directly_dirty_ids: Arc::new(FxHashSet::default()),
            full_tree_description_forced: false,
            record_layout_changes: true,
            pointer_session_cancellations: SmallVec::new(),
            slot_counters: FxHashMap::default(),
            used_slots: FxHashMap::default(),
            services: None,
            runtime: None,
        }
    }

    /// Create a build context with a dirty registry for reactive state support.
    #[inline]
    pub fn with_dirty_registry(env: &'a Environment, registry: Arc<DirtyRegistry>) -> Self {
        Self {
            env,
            current_element_id: None,
            dirty_registry: Some(registry),
            state_storage: None,
            redraw_signal: None,
            transaction: Transaction::default(),
            animation_time: Instant::now(),
            pending_transactions: Arc::new(FxHashMap::default()),
            directly_dirty_ids: Arc::new(FxHashSet::default()),
            full_tree_description_forced: false,
            record_layout_changes: true,
            pointer_session_cancellations: SmallVec::new(),
            slot_counters: FxHashMap::default(),
            used_slots: FxHashMap::default(),
            services: None,
            runtime: None,
        }
    }

    /// Create a fully configured build context with state support.
    #[inline]
    pub fn with_state_support(
        env: &'a Environment,
        registry: Arc<DirtyRegistry>,
        storage: Arc<RwLock<StateStorage>>,
        redraw_signal: RedrawSignal,
    ) -> Self {
        Self {
            env,
            current_element_id: None,
            dirty_registry: Some(registry),
            state_storage: Some(storage),
            redraw_signal: Some(redraw_signal),
            transaction: Transaction::default(),
            animation_time: Instant::now(),
            pending_transactions: Arc::new(FxHashMap::default()),
            directly_dirty_ids: Arc::new(FxHashSet::default()),
            full_tree_description_forced: false,
            record_layout_changes: true,
            pointer_session_cancellations: SmallVec::new(),
            slot_counters: FxHashMap::default(),
            used_slots: FxHashMap::default(),
            services: None,
            runtime: None,
        }
    }

    /// Get the environment.
    ///
    /// The borrow is tied to the environment this context was built over, not
    /// to `&self`: `BuildContext<'a>` already holds `&'a Environment`, so
    /// callers may keep the resolved reference while continuing to use this
    /// context mutably. [`ReactiveContext::env`] depends on that.
    ///
    /// [`ReactiveContext::env`]: crate::reactive::ReactiveContext::env
    #[inline]
    pub const fn environment(&self) -> &'a Environment {
        self.env
    }

    /// Mark this context as a layout-time retained reconciliation context.
    /// Rebuild outcomes are consumed immediately by the owning layout and
    /// must not enqueue a redundant next-frame layout-change record.
    pub(crate) fn consume_reconcile_outcomes_in_layout(&mut self) {
        self.record_layout_changes = false;
    }

    pub(crate) const fn records_layout_changes(&self) -> bool {
        self.record_layout_changes
    }

    /// Resolve the inherited [`AnimationPolicy`] for this subtree.
    ///
    /// Element-internal animations (e.g. scrollbar fade, momentum decay)
    /// should consult this to honor reduced-motion / disabled-animation
    /// settings the same way view-modifier animations do through
    /// transactions. Defaults to [`AnimationPolicy::Normal`] when no
    /// provider has been installed.
    #[inline]
    pub fn animation_policy(&self) -> AnimationPolicy {
        self.env
            .get::<AnimationPolicy>()
            .copied()
            .unwrap_or_default()
    }

    /// Get a concrete app-owned theme from the environment.
    #[inline]
    pub fn theme<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.env.app_theme::<T>()
    }

    /// Get KUI built-in control theme defaults, if installed by the app.
    #[inline]
    pub fn control_theme(&self) -> Option<&Arc<dyn KuiControlTheme>> {
        self.env.control_theme()
    }

    /// Get a value from the environment.
    #[inline]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.env.get::<T>()
    }

    /// Get the current responsive style context.
    #[inline]
    pub fn style_context(&self) -> StyleContext {
        StyleContext::from_environment(self.env)
    }

    /// Run a build operation with a scoped environment while preserving state
    /// tracking and slot bookkeeping.
    pub fn with_environment<R>(
        &mut self,
        env: &Environment,
        f: impl FnOnce(&mut BuildContext<'_>) -> R,
    ) -> R {
        let mut scoped = BuildContext {
            env,
            current_element_id: self.current_element_id,
            dirty_registry: self.dirty_registry.clone(),
            state_storage: self.state_storage.clone(),
            redraw_signal: self.redraw_signal.clone(),
            transaction: self.transaction.clone(),
            animation_time: self.animation_time,
            pending_transactions: self.pending_transactions.clone(),
            directly_dirty_ids: self.directly_dirty_ids.clone(),
            full_tree_description_forced: self.full_tree_description_forced,
            record_layout_changes: self.record_layout_changes,
            pointer_session_cancellations: std::mem::take(&mut self.pointer_session_cancellations),
            slot_counters: std::mem::take(&mut self.slot_counters),
            used_slots: std::mem::take(&mut self.used_slots),
            services: self.services.clone(),
            runtime: self.runtime.clone(),
        };
        let result = f(&mut scoped);
        self.current_element_id = scoped.current_element_id;
        self.transaction = scoped.transaction;
        self.animation_time = scoped.animation_time;
        self.pending_transactions = scoped.pending_transactions;
        self.directly_dirty_ids = scoped.directly_dirty_ids;
        self.full_tree_description_forced = scoped.full_tree_description_forced;
        self.record_layout_changes = scoped.record_layout_changes;
        self.pointer_session_cancellations = scoped.pointer_session_cancellations;
        self.slot_counters = scoped.slot_counters;
        self.used_slots = scoped.used_slots;
        result
    }

    /// Set the current element ID (called by reconciler during rebuild).
    ///
    /// This is used by reactive state reads to know which element to subscribe.
    #[inline]
    pub fn set_current_element(&mut self, id: Option<ElementId>) {
        self.current_element_id = id;
    }

    /// Get the current element ID.
    ///
    /// Returns `Some(id)` if currently building/rebuilding an element with an ID,
    /// `None` otherwise.
    #[inline]
    pub fn current_element_id(&self) -> Option<ElementId> {
        self.current_element_id
    }

    /// End the current element's host-owned pointer session after reconciliation.
    ///
    /// Components call this when a rebuild invalidates the model or source
    /// state captured by an outstanding session. The host removes ownership
    /// first and delivers exactly one `ExternalCancel`; a later pointer-up can
    /// therefore never reach stale interaction state.
    pub fn cancel_pointer_session(&mut self) {
        let id = self
            .current_element_id
            .expect("pointer-session cancellation requires a current rebuild element");
        if !self.pointer_session_cancellations.contains(&id) {
            self.pointer_session_cancellations.push(id);
        }
    }

    pub(crate) fn take_pointer_session_cancellations(&mut self) -> SmallVec<[ElementId; 2]> {
        std::mem::take(&mut self.pointer_session_cancellations)
    }

    /// Current animation transaction.
    #[inline]
    pub fn transaction(&self) -> Transaction {
        self.transaction.clone()
    }

    /// Borrow the current animation transaction without cloning.
    #[inline]
    pub fn transaction_ref(&self) -> &Transaction {
        &self.transaction
    }

    /// Set the current animation transaction.
    #[inline]
    pub fn set_transaction(&mut self, transaction: Transaction) {
        self.transaction = transaction;
    }

    /// Frame timestamp used for animation retargeting during this build.
    #[inline]
    pub const fn animation_time(&self) -> Instant {
        self.animation_time
    }

    /// Set the frame timestamp used for animation retargeting.
    #[inline]
    pub fn set_animation_time(&mut self, animation_time: Instant) {
        self.animation_time = animation_time;
    }

    /// Install transactions captured with the dirty IDs for this rebuild.
    #[inline]
    pub fn set_pending_transactions(&mut self, transactions: FxHashMap<ElementId, Transaction>) {
        self.pending_transactions = Arc::new(transactions);
    }

    /// Install the exact rebuild-dirty IDs drained for this reconcile pass.
    /// Called by the reconciler before it expands those IDs into conservative
    /// ancestor flags.
    #[inline]
    pub(crate) fn set_directly_dirty_ids(&mut self, ids: FxHashSet<ElementId>) {
        self.directly_dirty_ids = Arc::new(ids);
    }

    /// Summarize direct reactive ownership and full-tree forcing for `id`.
    /// This is O(number of direct dirty sources), not O(element subtree), and
    /// keeps reconciler storage details behind one typed composition contract.
    #[inline]
    pub fn rebuild_cause_for(&self, id: ElementId) -> RebuildCause {
        RebuildCause {
            owner_direct: self.directly_dirty_ids.contains(&id),
            other_direct: self
                .directly_dirty_ids
                .iter()
                .any(|dirty_id| *dirty_id != id),
            full_tree_description_forced: self.full_tree_description_forced,
        }
    }

    /// Install whether the reconciler force-marked every retained description
    /// before this pass. This distinguishes explicit whole-tree invalidation
    /// from ordinary element-local reactive work.
    #[inline]
    pub(crate) fn set_full_tree_description_forced(&mut self, forced: bool) {
        self.full_tree_description_forced = forced;
    }

    /// Return the transaction captured for a specific dirty element, if any.
    #[inline]
    pub fn pending_transaction_for(&self, id: ElementId) -> Option<Transaction> {
        self.pending_transactions.get(&id).cloned()
    }

    /// Run a build operation with a scoped animation transaction.
    pub fn with_transaction<R>(
        &mut self,
        transaction: Transaction,
        f: impl FnOnce(&mut BuildContext<'_>) -> R,
    ) -> R {
        let previous = std::mem::replace(&mut self.transaction, transaction);
        let result = f(self);
        self.transaction = previous;
        result
    }

    /// Get the dirty registry.
    ///
    /// Returns `Some` if reactive state support is enabled.
    #[inline]
    pub fn dirty_registry(&self) -> Option<&Arc<DirtyRegistry>> {
        self.dirty_registry.as_ref()
    }

    /// Get the redraw signal handle.
    ///
    /// Returns `Some` if state support is enabled.
    #[inline]
    pub fn redraw_signal(&self) -> Option<&RedrawSignal> {
        self.redraw_signal.as_ref()
    }

    /// Set the redraw signal (for testing or late binding).
    #[inline]
    pub fn set_redraw_signal(&mut self, signal: Option<RedrawSignal>) {
        self.redraw_signal = signal;
    }

    /// Set the state storage (for late binding).
    #[inline]
    pub fn set_state_storage(&mut self, storage: Option<Arc<RwLock<StateStorage>>>) {
        self.state_storage = storage;
    }

    /// Per-window async runtime, if attached.
    ///
    /// `Some` for any build driven by `ViewContainer`. `None` only in legacy
    /// unit tests that construct a `BuildContext` directly. Consumers that
    /// spawn during build should prefer the typed
    /// [`RuntimeContext::spawn`] path over bare `tokio::spawn`.
    #[inline]
    pub fn runtime_context(&self) -> Option<&RuntimeContext> {
        self.runtime.as_ref()
    }

    /// Set the per-window async runtime (called by `ViewContainer`).
    #[inline]
    pub fn set_runtime_context(&mut self, runtime: Option<RuntimeContext>) {
        self.runtime = runtime;
    }

    /// Build a [`crate::lifecycle::LifecycleContext`] snapshot from this
    /// build context.
    ///
    /// Returned value carries the current animation time, the runtime
    /// handle, and the state storage. Build-time helpers that retain or
    /// prune removal-transition children pass this snapshot so
    /// `on_unmount` callbacks dispatched from the retain/prune path see
    /// the runtime, and so the unmounted subtrees' `element_state` slots are
    /// dropped from storage.
    ///
    /// In production this returns the runtime attached via
    /// [`Self::set_runtime_context`] (always populated by
    /// `ViewContainer`). Tests that construct `BuildContext` directly
    /// fall back to a process-wide shared tokio runtime so they don't
    /// need to manage one explicitly.
    #[inline]
    pub fn lifecycle_context(&self) -> crate::lifecycle::LifecycleContext {
        let runtime = self
            .runtime
            .clone()
            .unwrap_or_else(|| RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle()));
        crate::lifecycle::LifecycleContext::new(self.animation_time, runtime)
            .with_state_storage(self.state_storage.clone())
    }

    /// Deep-unmount one child subtree with this build pass's runtime and state
    /// storage. Call this before replacing a consumed child slot.
    pub fn unmount_tree(&self, element: &mut dyn AnyElement) {
        let lifecycle = self.lifecycle_context();
        crate::reconciler::Reconciler::unmount_tree_with_cleanup(
            element,
            self.state_storage(),
            lifecycle.runtime(),
        );
    }

    /// Batched form of [`Self::unmount_tree`], sharing one lifecycle context
    /// while each removed subtree releases only its own exact leases.
    pub fn unmount_trees<'b, I>(&self, elements: I)
    where
        I: IntoIterator<Item = &'b mut dyn AnyElement>,
    {
        let lifecycle = self.lifecycle_context();
        crate::reconciler::Reconciler::unmount_trees_with_cleanup(
            elements,
            self.state_storage(),
            lifecycle.runtime(),
        );
    }

    /// Reset the slot counter for a new element build.
    ///
    /// Called by the reconciler when starting to build/rebuild an element.
    #[inline]
    pub fn reset_slot_counter(&mut self) {
        if let Some(id) = self.current_element_id {
            self.record_slot_pattern(id);
            self.used_slots.remove(&id);
            self.slot_counters.insert(id, 0);
        }
    }

    /// Record the current element's slot pattern after a build/rebuild pass.
    ///
    /// This is called by the reconciler once the element's factory has finished.
    /// Keeping this explicit avoids extending unrelated borrows through `Drop`.
    #[inline]
    pub(crate) fn finish_slot_recording(&mut self) {
        if let Some(id) = self.current_element_id {
            self.record_slot_pattern(id);
            self.used_slots.remove(&id);
        }
    }

    /// Create or access element-local state.
    ///
    /// Returns a cloneable `Signal<T>` handle and the current value.
    /// On first call, creates state with the initializer. On subsequent calls,
    /// returns the existing value.
    ///
    /// The initializer runs synchronously only when the resolved cell is
    /// vacant, and runs with no [`StateStorage`] guard held. Existing cells
    /// skip it. Concurrent creation of the same identity is unsupported, but
    /// if it occurs the first committed value wins and later creators receive
    /// that value.
    /// A nonzero `slot_hint` is used as a stable slot key. A zero hint uses
    /// the next positional slot for compact call sites.
    ///
    /// Safe to call from anywhere inside a `View::build` or
    /// `View::rebuild`: the framework's `<V: View as AnyView>::build_any`
    /// trampoline always sets `current_element_id` before calling
    /// `View::build`, and the reconciler sets it before each rebuild.
    ///
    /// # Panics
    ///
    /// Panics if called outside the framework's build/rebuild path —
    /// i.e. when the context has no `current_element_id` (raw
    /// `BuildContext::new` test setups) or no `state_storage` (test
    /// contexts built without `with_state_support`).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let (count, value) = ctx.element_state(0, || 0);
    /// // count: Signal<i32> (clone into closures that need it)
    /// // value: i32 (current value for display)
    /// ```
    pub fn element_state<T, F>(&mut self, slot_hint: usize, init: F) -> (Signal<T>, T)
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce() -> T,
    {
        let element_id = self.current_element_id.expect(
            "element_state called without current element — the framework's \
             build_any trampoline should have set one. Are you calling \
             element_state from outside View::build/rebuild?",
        );
        let storage = self.state_storage.as_ref().expect(
            "element_state called without state storage — construct the \
             BuildContext via BuildContext::with_state_support(...) in tests \
             (production ViewContainer wires this automatically).",
        );

        let slot = resolve_slot(self.slot_counters.entry(element_id).or_insert(0), slot_hint);
        self.used_slots.entry(element_id).or_default().push(
            slot.positional_index()
                .expect("resolved slot is positional"),
        );

        get_or_init_state(storage, element_id, slot, OwnerInvalidation::Always, init)
    }

    /// Create or access element-local state using a stable exact key.
    ///
    /// Use this for conditional state or repeated logical fields where a
    /// numeric slot hint would be hard to keep stable.
    ///
    /// Keyed slots use exact typed equality in a namespace disjoint from
    /// positional slots, so calling this conditionally neither collides with
    /// nor shifts any positional slot.
    /// The initializer has the same lazy, guard-free contract as
    /// [`Self::element_state`].
    ///
    /// # Panics
    ///
    /// Panics under the same conditions as [`Self::element_state`] (no
    /// current element / no state storage on the context).
    pub fn element_state_keyed<K, T, F>(&mut self, key: K, init: F) -> (Signal<T>, T)
    where
        K: Hash + Eq + Send + Sync + 'static,
        T: Clone + Send + Sync + 'static,
        F: FnOnce() -> T,
    {
        let element_id = self.current_element_id.expect(
            "element_state_keyed called without current element — the framework's \
             build_any trampoline should have set one. Are you calling \
             element_state_keyed from outside View::build/rebuild?",
        );
        let storage = self.state_storage.as_ref().expect(
            "element_state_keyed called without state storage — construct the \
             BuildContext via BuildContext::with_state_support(...) in tests \
             (production ViewContainer wires this automatically).",
        );

        let slot = keyed_slot(key);
        get_or_init_state(storage, element_id, slot, OwnerInvalidation::Always, init)
    }

    /// Get a `StateRef` for use in event handler closures.
    ///
    /// `StateRef` is `Clone` and can be captured by closures to read/write state.
    ///
    /// # Panics
    ///
    /// Panics if state support is not enabled.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let state_ref = ctx.state_ref();
    /// Button::text("+").on_click(move |_| {
    ///     let current = state_ref.get(&count);
    ///     state_ref.set(&count, current + 1);
    /// })
    /// ```
    pub fn state_ref(&self) -> StateRef {
        let storage = self
            .state_storage
            .as_ref()
            .expect("state_ref called without state storage")
            .clone();
        let redraw_signal = self
            .redraw_signal
            .as_ref()
            .expect("state_ref called without redraw signal")
            .clone();

        StateRef::new(storage, redraw_signal)
    }

    /// Get the state storage (for advanced use cases).
    #[inline]
    pub fn state_storage(&self) -> Option<&Arc<RwLock<StateStorage>>> {
        self.state_storage.as_ref()
    }

    fn record_slot_pattern(&mut self, element_id: ElementId) {
        let Some(slots) = self.used_slots.get(&element_id) else {
            return;
        };
        if slots.is_empty() {
            return;
        }
        if let Some(storage) = &self.state_storage {
            storage.write().record_slot_pattern(element_id, slots);
        }
    }

    /// The per-window [`SchedulerBinding`], if attached.
    ///
    /// Most callers want this to construct a
    /// [`crate::scheduler::Ticker`] or attach an
    /// [`crate::animation::AnimationController`].
    #[inline]
    pub fn scheduler(&self) -> Option<&Arc<SchedulerBinding>> {
        self.services
            .as_ref()
            .and_then(ComponentServices::scheduler)
    }

    /// Attach a scheduler binding to this context (used by the view host).
    ///
    /// Convenience wrapper that promotes/updates the underlying
    /// [`ComponentServices`] bundle. Prefer [`Self::set_services`] when more
    /// than one service needs to be installed.
    #[inline]
    pub fn set_scheduler(&mut self, scheduler: Arc<SchedulerBinding>) {
        match self.services.as_mut() {
            Some(services) => services.set_scheduler(scheduler),
            None => {
                self.services = Some(ComponentServices::new().with_scheduler(scheduler));
            }
        }
    }

    /// The per-window service bundle, if attached.
    #[inline]
    pub fn services(&self) -> Option<&ComponentServices> {
        self.services.as_ref()
    }

    /// Replace the per-window service bundle on this context.
    ///
    /// Used by the view host when handing a context to a build/rebuild pass.
    #[inline]
    pub fn set_services(&mut self, services: ComponentServices) {
        self.services = Some(services);
    }

    /// Create or access an [`AnimatedSignal`] in element-local state.
    ///
    /// On first call, allocates an animated slot initialised to `initial`,
    /// subscribes the slot to the per-window scheduler binding, and
    /// returns a cloneable handle. Subsequent calls return the same handle.
    ///
    /// # Panics
    ///
    /// Panics if state storage or the scheduler binding are not
    /// configured (this is wired up automatically by the view host).
    pub fn use_animated_state<T>(&mut self, initial: T) -> AnimatedSignal<T>
    where
        T: Animatable + PartialEq + 'static,
    {
        self.use_animated_state_keyed(0_u16, initial)
    }

    /// Like [`use_animated_state`](Self::use_animated_state) but keyed by a
    /// stable key for use in branches and loops.
    pub fn use_animated_state_keyed<K, T>(&mut self, key: K, initial: T) -> AnimatedSignal<T>
    where
        K: Hash + Eq + Send + Sync + 'static,
        T: Animatable + PartialEq + 'static,
    {
        let scheduler = Arc::clone(
            self.scheduler()
                .expect("use_animated_state requires an attached SchedulerBinding"),
        );
        let registry = Arc::clone(
            self.dirty_registry()
                .expect("use_animated_state requires a configured DirtyRegistry"),
        );
        let element_id = self
            .current_element_id()
            .expect("use_animated_state must be called inside a View::build for a current element");

        let initial_for_init = initial;
        let (signal, slot_arc) =
            self.element_state_keyed(key, move || Arc::new(AnimatedSlot::new(initial_for_init)));

        // First call (or any rebuild before attachment runs) wires the
        // slot's underlying field to the scheduler and installs a
        // dirty-mark listener for the host element. `attach` is
        // idempotent so calling it on every rebuild is safe.
        slot_arc.attach(&scheduler, registry, element_id);

        AnimatedSignal::from_signal(signal)
    }

    /// SwiftUI-style `phaseAnimator`: cycle through a discrete sequence of
    /// phases stored in element-local state.
    pub fn use_phase_animator<P, I>(&mut self, phases: I) -> PhaseAnimator<P>
    where
        P: Send + Sync + 'static,
        I: IntoIterator<Item = P>,
    {
        self.use_phase_animator_keyed(0_u16, phases)
    }

    /// Like [`use_phase_animator`](Self::use_phase_animator) but keyed by
    /// a stable key.
    pub fn use_phase_animator_keyed<K, P, I>(&mut self, key: K, phases: I) -> PhaseAnimator<P>
    where
        K: Hash + Eq + Send + Sync + 'static,
        P: Send + Sync + 'static,
        I: IntoIterator<Item = P>,
    {
        let collected: Vec<P> = phases.into_iter().collect();
        let (signal, _) =
            self.element_state_keyed(key, move || Arc::new(PhaseAnimatorState::new(collected)));
        PhaseAnimator::from_signal(signal)
    }
}

/// Context passed to [`Element::layout`](crate::component::Element::layout) and
/// [`Element::layout_children`](crate::component::Element::layout_children).
///
/// Provides access to the environment and allows elements to report
/// information during layout.
pub struct LayoutContext<'a> {
    /// The environment containing theme and other shared values.
    env: &'a Environment,
    /// Current animation transaction for layout-time animation sampling.
    transaction: Transaction,
    /// Frame timestamp used for deterministic layout-time animation sampling.
    animation_time: Instant,
    /// Per-window service handles (matched-geometry registry, future Phase 3/4
    /// services). Stored as a single bundle so the layout API doesn't widen
    /// every time a new service lands. See [`ComponentServices`].
    services: Option<ComponentServices>,
    /// Child bounds collected during layout_children.
    child_bounds: Vec<Rect>,
    /// Insets that descendants should treat as outside the safe display
    /// area (custom titlebars, system toolbars, notches, on-screen keyboards).
    /// Defaults to [`crate::layout::EdgeInsets::ZERO`]. Window code populates
    /// this for the root layout pass; child layouts that consume an inset
    /// (e.g. `safe_area_inset` modifier when it lands) shrink the value
    /// before forwarding it via `scoped`.
    safe_area_insets: crate::layout::EdgeInsets,
    /// Per-window async runtime handle. Populated by `ViewContainer` so
    /// layout-time removal-transition pruning can construct lifecycle
    /// contexts that carry the runtime through to `on_unmount`. `None`
    /// only in legacy unit tests that construct a `LayoutContext`
    /// directly.
    runtime: Option<RuntimeContext>,
    /// `true` for the duration of a layout pass driven by an active
    /// layout-affecting animation (a `Ticker` with `schedules_layout(true)`,
    /// e.g. text-field drag-autoscroll). Such layouts are time-dependent:
    /// an element's measured size changes frame-to-frame with no rebuild
    /// and no proposal change, which the per-element `(proposal,
    /// content_version)` memo cannot represent. While set, `LifecycleElement`
    /// bypasses that memo so the animated subtree re-measures every frame.
    /// Propagated to children via [`Self::scoped`]. Defaults to `false`,
    /// so ordinary (non-animated) frames keep the memo's full benefit.
    layout_animation_active: bool,
}

impl<'a> LayoutContext<'a> {
    /// Create a new layout context.
    #[inline]
    pub fn new(env: &'a Environment) -> Self {
        Self {
            env,
            transaction: Transaction::default(),
            animation_time: Instant::now(),
            services: None,
            child_bounds: Vec::new(),
            safe_area_insets: crate::layout::EdgeInsets::ZERO,
            runtime: None,
            layout_animation_active: false,
        }
    }

    /// Create a layout context with an explicit transaction.
    #[inline]
    pub fn with_transaction(env: &'a Environment, transaction: Transaction) -> Self {
        Self {
            env,
            transaction,
            animation_time: Instant::now(),
            services: None,
            child_bounds: Vec::new(),
            safe_area_insets: crate::layout::EdgeInsets::ZERO,
            runtime: None,
            layout_animation_active: false,
        }
    }

    /// Create a layout context with an explicit transaction and matched-geometry registry.
    ///
    /// Convenience over [`Self::with_services`] when only the matched-geometry
    /// registry needs to be populated.
    #[inline]
    pub fn with_matched_geometry(
        env: &'a Environment,
        transaction: Transaction,
        matched_geometry: MatchedGeometryRegistry,
    ) -> Self {
        Self::with_services(
            env,
            transaction,
            ComponentServices::new().with_matched_geometry(matched_geometry),
        )
    }

    /// Create a layout context with an explicit transaction and service bundle.
    #[inline]
    pub fn with_services(
        env: &'a Environment,
        transaction: Transaction,
        services: ComponentServices,
    ) -> Self {
        Self {
            env,
            transaction,
            animation_time: Instant::now(),
            services: Some(services),
            child_bounds: Vec::new(),
            safe_area_insets: crate::layout::EdgeInsets::ZERO,
            runtime: None,
            layout_animation_active: false,
        }
    }

    /// Set the frame timestamp used for layout-time animation sampling.
    #[inline]
    pub fn with_animation_time(mut self, animation_time: Instant) -> Self {
        self.animation_time = animation_time;
        self
    }

    /// Set the safe-area insets seen by descendants.
    #[inline]
    pub fn with_safe_area_insets(mut self, insets: crate::layout::EdgeInsets) -> Self {
        self.safe_area_insets = insets;
        self
    }

    /// Mark this layout pass as driven by an active layout-affecting
    /// animation. While set, `LifecycleElement` bypasses its per-element
    /// layout memo so time-dependent subtrees (e.g. a text field
    /// auto-scrolling past its edge) re-measure every frame instead of
    /// returning a stale cached size. See [`Self::layout_animation_active`].
    #[inline]
    #[must_use]
    pub fn with_layout_animation_active(mut self, active: bool) -> Self {
        self.layout_animation_active = active;
        self
    }

    /// Whether this layout pass is driven by an active layout-affecting
    /// animation (see [`Self::with_layout_animation_active`]). The layout
    /// memo in `LifecycleElement` consults this to decide whether a cache
    /// hit is trustworthy this frame.
    #[inline]
    #[must_use]
    pub fn layout_animation_active(&self) -> bool {
        self.layout_animation_active
    }

    /// Create a scoped child context preserving layout-time services.
    #[inline]
    pub fn scoped<'b>(&self, env: &'b Environment, transaction: Transaction) -> LayoutContext<'b> {
        LayoutContext {
            env,
            transaction,
            animation_time: self.animation_time,
            services: self.services.clone(),
            child_bounds: Vec::new(),
            safe_area_insets: self.safe_area_insets,
            runtime: self.runtime.clone(),
            layout_animation_active: self.layout_animation_active,
        }
    }

    /// Get the environment.
    #[inline]
    pub fn environment(&self) -> &Environment {
        self.env
    }

    /// Resolve the inherited [`AnimationPolicy`] for this subtree.
    ///
    /// See [`BuildContext::animation_policy`] for the contract.
    #[inline]
    pub fn animation_policy(&self) -> AnimationPolicy {
        self.env
            .get::<AnimationPolicy>()
            .copied()
            .unwrap_or_default()
    }

    /// Current animation transaction.
    #[inline]
    pub fn transaction(&self) -> Transaction {
        self.transaction.clone()
    }

    /// Borrow the current animation transaction without cloning.
    #[inline]
    pub fn transaction_ref(&self) -> &Transaction {
        &self.transaction
    }

    /// Frame timestamp used for layout-time animation sampling.
    #[inline]
    pub const fn animation_time(&self) -> Instant {
        self.animation_time
    }

    /// Insets that descendants should treat as outside the safe area.
    /// See [`Self::with_safe_area_insets`] for the full contract.
    #[inline]
    pub const fn safe_area_insets(&self) -> crate::layout::EdgeInsets {
        self.safe_area_insets
    }

    /// Mutate the safe-area insets in place. Useful when a wrapper
    /// (e.g. a future `SafeAreaInset` modifier) consumes a portion of the
    /// inset before forwarding the context to the child.
    #[inline]
    pub fn set_safe_area_insets(&mut self, insets: crate::layout::EdgeInsets) {
        self.safe_area_insets = insets;
    }

    /// The per-window service bundle, if attached.
    #[inline]
    pub fn services(&self) -> Option<&ComponentServices> {
        self.services.as_ref()
    }

    /// Per-window async runtime, if attached.
    ///
    /// `Some` for any layout driven by `ViewContainer`. `None` only in
    /// legacy unit tests that construct a `LayoutContext` directly.
    /// Layout-time removal-transition helpers read this to build
    /// lifecycle contexts that carry the runtime through to
    /// `on_unmount`.
    #[inline]
    pub fn runtime_context(&self) -> Option<&RuntimeContext> {
        self.runtime.as_ref()
    }

    /// Attach an async runtime handle to this context (used by the view host).
    #[inline]
    pub fn set_runtime_context(&mut self, runtime: Option<RuntimeContext>) {
        self.runtime = runtime;
    }

    /// Build a [`crate::lifecycle::LifecycleContext`] snapshot from this
    /// layout context.
    ///
    /// Returned value carries the current animation time plus the
    /// runtime handle. Layout-time helpers that dispatch
    /// removal-transition lifecycle callbacks consume this snapshot to
    /// keep `on_unmount` and `removal_transition_complete` driven by a
    /// single coherent context.
    ///
    /// In production this returns the runtime attached via
    /// [`Self::set_runtime_context`] (always populated by
    /// `ViewContainer`). Tests that construct `LayoutContext` directly
    /// fall back to a process-wide shared tokio runtime so they don't
    /// need to manage one explicitly.
    #[inline]
    pub fn lifecycle_context(&self) -> crate::lifecycle::LifecycleContext {
        let runtime = self
            .runtime
            .clone()
            .unwrap_or_else(|| RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle()));
        crate::lifecycle::LifecycleContext::new(self.animation_time, runtime)
    }

    /// The per-window matched-geometry registry, if attached.
    #[inline]
    pub fn matched_geometry_registry(&self) -> Option<&MatchedGeometryRegistry> {
        self.services
            .as_ref()
            .and_then(ComponentServices::matched_geometry)
    }

    /// Record a matched-geometry rect for this layout pass.
    pub fn record_matched_geometry(&mut self, key: MatchedGeometryKey, rect: Rect) {
        if let Some(registry) = self.matched_geometry_registry() {
            registry.record(key, rect);
        }
    }

    /// Record a matched-geometry rect with an explicit source/destination role.
    pub fn record_matched_geometry_with_role(
        &mut self,
        key: MatchedGeometryKey,
        rect: Rect,
        role: MatchedGeometryRole,
    ) {
        if let Some(registry) = self.matched_geometry_registry() {
            registry.record_with_role(key, rect, role);
        }
    }

    /// Return the previous layout rect for a matched-geometry key.
    #[inline]
    pub fn previous_matched_geometry(&self, key: MatchedGeometryKey) -> Option<Rect> {
        self.matched_geometry_registry()
            .and_then(|registry| registry.previous(key))
    }

    /// Return the previous matched-geometry rect paired to `role`.
    #[inline]
    pub fn previous_matched_geometry_for_role(
        &self,
        key: MatchedGeometryKey,
        role: MatchedGeometryRole,
    ) -> Option<Rect> {
        self.matched_geometry_registry()
            .and_then(|registry| registry.previous_for_role(key, role))
    }

    /// Return the previous matched-geometry rect paired to the next current
    /// record for `role`.
    #[inline]
    pub fn previous_matched_geometry_for_next_record(
        &self,
        key: MatchedGeometryKey,
        role: MatchedGeometryRole,
    ) -> Option<Rect> {
        self.matched_geometry_registry()
            .and_then(|registry| registry.previous_for_next_record(key, role))
    }

    /// Get a concrete app-owned theme from the environment.
    #[inline]
    pub fn theme<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.env.app_theme::<T>()
    }

    /// Get KUI built-in control theme defaults, if installed by the app.
    #[inline]
    pub fn control_theme(&self) -> Option<&Arc<dyn KuiControlTheme>> {
        self.env.control_theme()
    }

    /// Get a value from the environment.
    #[inline]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.env.get::<T>()
    }

    /// Get the current responsive style context.
    #[inline]
    pub fn style_context(&self) -> StyleContext {
        StyleContext::from_environment(self.env)
    }

    /// Record the bounds for a child element.
    ///
    /// Called during `layout_children` to record where each child is positioned.
    #[inline]
    pub fn set_child_bounds(&mut self, index: usize, bounds: Rect) {
        if index >= self.child_bounds.len() {
            self.child_bounds.resize(index + 1, Rect::ZERO);
        }
        self.child_bounds[index] = bounds;
    }

    /// Get the recorded bounds for a child.
    #[inline]
    pub fn get_child_bounds(&self, index: usize) -> Option<Rect> {
        self.child_bounds.get(index).copied()
    }

    /// Clear child bounds for reuse.
    #[inline]
    pub fn clear_child_bounds(&mut self) {
        self.child_bounds.clear();
    }

    /// Get all child bounds.
    #[inline]
    pub fn child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    /// Reserve space for child bounds.
    #[inline]
    pub fn reserve_child_bounds(&mut self, count: usize) {
        if self.child_bounds.len() < count {
            self.child_bounds.resize(count, Rect::ZERO);
        }
    }
}

// clippy: LayoutCtx and its impls are defined after this (large) test module;
// relocating them is out of scope for this lint-cleanup.
#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct TestEnvValue(i32);

    #[test]
    fn test_build_context_environment() {
        let mut env = Environment::new();
        env.insert(TestEnvValue(42));
        let ctx = BuildContext::new(&env);

        assert_eq!(ctx.environment().get::<TestEnvValue>().unwrap().0, 42);
        assert!(ctx.get::<TestEnvValue>().is_some());
    }

    #[test]
    fn test_build_context_get_missing() {
        let env = Environment::new();
        let ctx = BuildContext::new(&env);

        #[derive(Clone)]
        struct NotInEnv;

        assert!(ctx.get::<NotInEnv>().is_none());
    }

    #[test]
    fn rebuild_cause_classifies_owner_other_and_full_tree_work() {
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);
        let owner = ElementId::new();
        let other = ElementId::new();

        ctx.set_directly_dirty_ids(FxHashSet::from_iter([owner]));
        let owner_only = ctx.rebuild_cause_for(owner);
        assert!(owner_only.is_owner_only());
        assert!(!owner_only.includes_other_work());
        assert!(!owner_only.full_tree_description_forced());

        ctx.set_directly_dirty_ids(FxHashSet::from_iter([owner, other]));
        ctx.set_full_tree_description_forced(true);
        let concurrent = ctx.rebuild_cause_for(owner);
        assert!(!concurrent.is_owner_only());
        assert!(concurrent.includes_other_work());
        assert!(concurrent.full_tree_description_forced());
    }

    #[test]
    fn test_build_context_current_element_id() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // Initially no element ID
        assert!(ctx.current_element_id().is_none());

        // Set an ID
        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        assert_eq!(ctx.current_element_id(), Some(id));

        // Clear it
        ctx.set_current_element(None);
        assert!(ctx.current_element_id().is_none());
    }

    #[test]
    fn test_build_context_dirty_registry() {
        let env = Environment::new();

        // Without registry
        let ctx = BuildContext::new(&env);
        assert!(ctx.dirty_registry().is_none());

        // With registry
        let registry = Arc::new(DirtyRegistry::new());
        let ctx = BuildContext::with_dirty_registry(&env, registry.clone());
        assert!(ctx.dirty_registry().is_some());
    }

    fn create_test_context(env: &Environment) -> BuildContext<'_> {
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
        BuildContext::with_state_support(env, registry, storage, signal)
    }

    #[tokio::test]
    async fn use_animated_state_creates_signal_and_subscribes_to_scheduler() {
        use crate::animation::AnimationChannel;
        use std::time::{Duration, Instant};

        let env = Environment::new();
        let mut ctx = create_test_context(&env);
        let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel(4);
        let t0 = Instant::now();
        let clock = Arc::new(crate::animation::FakeAnimationClock::new(t0))
            as Arc<dyn crate::animation::AnimationClock>;
        let binding = SchedulerBinding::new(clock, redraw_tx);
        ctx.set_scheduler(Arc::clone(&binding));

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        let signal = ctx.use_animated_state(0.0_f32);
        let storage = ctx
            .state_storage()
            .expect("state storage should be configured")
            .clone();
        let state_ref = StateRef::new(storage, ctx.redraw_signal().expect("redraw signal").clone());

        assert_eq!(signal.target(&state_ref), 0.0);
        let tx = crate::animation::Transaction::animated(crate::animation::AnimationSpec::tween(
            Duration::from_millis(100),
            crate::animation::Curve::Linear,
        ));
        signal.set(10.0, &tx, AnimationChannel::Opacity, &state_ref);

        // Drive the binding 50ms forward through two frames.
        binding.handle_begin_frame(t0);
        binding.handle_post_frame_callbacks();
        binding.handle_begin_frame(t0 + Duration::from_millis(50));
        binding.handle_post_frame_callbacks();

        let mid = signal.value(&state_ref);
        assert!((mid - 5.0).abs() < 0.05, "expected ~5.0, got {mid}");

        // Once the signal begins animating the scheduler should have a
        // live transient callback (the controller's ticker).
        assert!(binding.transient_callback_count() >= 1);
    }

    #[test]
    fn test_build_context_with_state_support() {
        let env = Environment::new();
        let ctx = create_test_context(&env);

        assert!(ctx.dirty_registry().is_some());
        assert!(ctx.state_storage().is_some());
        assert!(ctx.redraw_signal().is_some());
    }

    #[test]
    fn test_build_context_use_state() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        // First call creates state
        let (signal, value) = ctx.element_state(0, || 42);
        assert_eq!(value, 42);

        assert_eq!(signal.key().slot().positional_index(), Some(0));
    }

    #[test]
    fn element_state_initializer_allows_reentrant_state_write() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let target = harness.binding(0_u32);
        let target_signal = target.signal();
        let target_state_ref = target.state_ref().clone();

        ctx.set_current_element(Some(ElementId::new()));
        ctx.reset_slot_counter();
        let _owned = ctx.element_state(0, move || {
            target_state_ref.set_with_write_contention_hook(&target_signal, 1, || {
                panic!(
                    "BuildContext::element_state initializer ran while the StateStorage lock was held"
                )
            });
            7_u32
        });

        assert_eq!(target.get(), Some(1));
    }

    #[test]
    fn element_keyed_state_initializer_allows_reentrant_state_write() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let target = harness.binding(0_u32);
        let target_signal = target.signal();
        let target_state_ref = target.state_ref().clone();

        ctx.set_current_element(Some(ElementId::new()));
        ctx.reset_slot_counter();
        let _owned = ctx.element_state_keyed("reentrant-init", move || {
            target_state_ref.set_with_write_contention_hook(&target_signal, 1, || {
                panic!(
                    "BuildContext::element_state_keyed initializer ran while the StateStorage lock was held"
                )
            });
            7_u32
        });

        assert_eq!(target.get(), Some(1));
    }

    #[test]
    fn build_context_existing_cell_initializer_runs_once_across_passes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let env = Environment::new();
        let mut ctx = create_test_context(&env);
        let positional_calls = AtomicUsize::new(0);
        let keyed_calls = AtomicUsize::new(0);

        ctx.set_current_element(Some(ElementId::new()));
        ctx.reset_slot_counter();
        let (_, positional_first) = ctx.element_state(17, || {
            positional_calls.fetch_add(1, Ordering::Relaxed);
            7_u32
        });
        let (_, keyed_first) = ctx.element_state_keyed("existing-cell", || {
            keyed_calls.fetch_add(1, Ordering::Relaxed);
            11_u32
        });

        ctx.reset_slot_counter();
        let (_, positional_second) = ctx.element_state(17, || {
            positional_calls.fetch_add(1, Ordering::Relaxed);
            99_u32
        });
        let (_, keyed_second) = ctx.element_state_keyed("existing-cell", || {
            keyed_calls.fetch_add(1, Ordering::Relaxed);
            101_u32
        });

        assert_eq!(positional_first, 7);
        assert_eq!(positional_second, 7);
        assert_eq!(keyed_first, 11);
        assert_eq!(keyed_second, 11);
        assert_eq!(positional_calls.load(Ordering::Relaxed), 1);
        assert_eq!(keyed_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn test_build_context_use_state_multiple_slots() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        let (count, _) = ctx.element_state(0, || 0);
        let (name, _): (Signal<String>, String) = ctx.element_state(1, || "hello".to_string());

        // Different state keys
        assert_ne!(count.key(), name.key());
    }

    #[test]
    fn test_build_context_use_state_persists() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        // First build
        let (signal, value) = ctx.element_state(0, || 42);
        assert_eq!(value, 42);

        // Modify via state_ref
        let state_ref = ctx.state_ref();
        state_ref.set(&signal, 100);

        // Second build - should return persisted value
        ctx.reset_slot_counter();
        let (signal2, value2) = ctx.element_state(0, || 42);
        assert_eq!(value2, 100);
        assert_eq!(signal.key(), signal2.key());
    }

    #[test]
    fn test_build_context_use_state_honors_nonzero_slot_hint() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        let (named, named_value) = ctx.element_state(12, || "named".to_string());
        let (next, next_value) = ctx.element_state(0, || "next".to_string());

        assert_eq!(named.key().slot().positional_index(), Some(12));
        assert_ne!(named.key(), next.key());
        assert_eq!(named_value, "named");
        assert_eq!(next_value, "next");
    }

    #[test]
    fn test_build_context_use_state_keyed_reuses_named_slot() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        let (signal, value) = ctx.element_state_keyed("expanded", || false);
        assert!(!value);

        let state_ref = ctx.state_ref();
        state_ref.set(&signal, true);

        ctx.reset_slot_counter();
        let (next_signal, next_value) = ctx.element_state_keyed("expanded", || false);

        assert_eq!(signal.key(), next_signal.key());
        assert!(next_value);
    }

    /// Audit B4 — BuildContext keyed-state pin: a
    /// CONDITIONALLY-called keyed state must not perturb the element's
    /// positional slot counter. `resolve_slot` used to bump the counter
    /// to `keyed_hash16 + 1`, so flipping the branch reset or
    /// cross-wired every later positional slot.
    #[test]
    fn conditional_keyed_state_does_not_shift_positional_slots() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);
        let id = ElementId::new();
        ctx.set_current_element(Some(id));

        // Rebuild 1: the keyed branch is ACTIVE.
        ctx.reset_slot_counter();
        let (_first, _) = ctx.element_state(0, || 1_i32);
        let (_keyed, _) = ctx.element_state_keyed("expanded", || 9_i32);
        let (second, _) = ctx.element_state(0, || 2_i32);
        ctx.state_ref().set(&second, 42_i32);

        // Rebuild 2: the keyed branch is SKIPPED.
        ctx.reset_slot_counter();
        let (_first_again, _) = ctx.element_state(0, || 1_i32);
        let (second_again, second_value) = ctx.element_state(0, || 2_i32);

        assert_eq!(
            second.key(),
            second_again.key(),
            "positional slots after a conditional keyed state must keep \
             their identity across the branch flip"
        );
        assert_eq!(
            second_value, 42,
            "the positional cell's value must survive the branch flip"
        );
    }

    #[test]
    fn test_build_context_state_ref() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        let (signal, _) = ctx.element_state(0, || 0);
        let state_ref = ctx.state_ref();

        // Can read and write via state_ref
        assert_eq!(state_ref.get(&signal), 0);
        state_ref.set(&signal, 42);
        assert_eq!(state_ref.get(&signal), 42);
    }

    #[test]
    fn test_build_context_state_ref_clone() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));
        ctx.reset_slot_counter();

        let (signal, _) = ctx.element_state(0, || 0);
        let state_ref1 = ctx.state_ref();
        let state_ref2 = state_ref1.clone();

        // Both clones access same storage
        state_ref1.set(&signal, 42);
        assert_eq!(state_ref2.get(&signal), 42);
    }

    #[test]
    fn test_build_context_slot_counter_reset() {
        let env = Environment::new();
        let mut ctx = create_test_context(&env);

        let id = ElementId::new();
        ctx.set_current_element(Some(id));

        // First element
        ctx.reset_slot_counter();
        let (s1, _) = ctx.element_state(0, || 1);
        let (s2, _) = ctx.element_state(1, || 2);

        // Different slots
        assert_ne!(s1.key(), s2.key());

        // Reset for rebuild - same slots should give same keys
        ctx.reset_slot_counter();
        let (s1_again, v1) = ctx.element_state(0, || 999);
        let (s2_again, v2) = ctx.element_state(1, || 999);

        assert_eq!(s1.key(), s1_again.key());
        assert_eq!(s2.key(), s2_again.key());
        // Values should be from first initialization
        assert_eq!(v1, 1);
        assert_eq!(v2, 2);
    }

    #[test]
    fn test_layout_context_environment() {
        let mut env = Environment::new();
        env.insert(TestEnvValue(7));
        let ctx = LayoutContext::new(&env);

        assert_eq!(ctx.environment().get::<TestEnvValue>().unwrap().0, 7);
        assert!(ctx.get::<TestEnvValue>().is_some());
    }

    #[test]
    fn animation_policy_defaults_to_normal_without_provider() {
        let env = Environment::new();
        let build = BuildContext::new(&env);
        let layout = LayoutContext::new(&env);
        assert_eq!(build.animation_policy(), AnimationPolicy::Normal);
        assert_eq!(layout.animation_policy(), AnimationPolicy::Normal);
    }

    #[test]
    fn animation_policy_reads_provider_value() {
        let mut env = Environment::new();
        env.insert(AnimationPolicy::Disabled);
        let build = BuildContext::new(&env);
        let layout = LayoutContext::new(&env);
        assert_eq!(build.animation_policy(), AnimationPolicy::Disabled);
        assert_eq!(layout.animation_policy(), AnimationPolicy::Disabled);
    }

    #[test]
    fn test_layout_context_child_bounds() {
        let env = Environment::new();
        let mut ctx = LayoutContext::new(&env);

        // Initially empty
        assert!(ctx.child_bounds().is_empty());
        assert!(ctx.get_child_bounds(0).is_none());

        // Set some bounds
        ctx.set_child_bounds(0, Rect::from_xywh(0.0, 0.0, 100.0, 50.0));
        ctx.set_child_bounds(2, Rect::from_xywh(0.0, 50.0, 100.0, 50.0));

        // Check they were set
        assert_eq!(ctx.child_bounds().len(), 3);
        assert_eq!(
            ctx.get_child_bounds(0),
            Some(Rect::from_xywh(0.0, 0.0, 100.0, 50.0))
        );
        assert_eq!(ctx.get_child_bounds(1), Some(Rect::ZERO)); // gap filled with zero
        assert_eq!(
            ctx.get_child_bounds(2),
            Some(Rect::from_xywh(0.0, 50.0, 100.0, 50.0))
        );

        // Clear
        ctx.clear_child_bounds();
        assert!(ctx.child_bounds().is_empty());
    }

    #[test]
    fn test_layout_context_reserve() {
        let env = Environment::new();
        let mut ctx = LayoutContext::new(&env);

        ctx.reserve_child_bounds(5);
        assert_eq!(ctx.child_bounds().len(), 5);

        // Should not shrink
        ctx.reserve_child_bounds(3);
        assert_eq!(ctx.child_bounds().len(), 5);
    }
}

/// The single-pass layout child API (layout-engine-v2).
///
/// Passed to [`Element::layout`](crate::component::Element::layout). It threads
/// the [`LayoutOwner`] (for the per-node cache + dirty-list) plus the same
/// environment/animation/service surface [`LayoutContext`] exposed. Child
/// positions are stored by each container in its own `cached_child_bounds`
/// (read by render + hit-test), so there is no `set_child_bounds` here.
///
/// All non-owner state is held by reference (or `Copy`), so [`Self::layout_child`]
/// recurses by re-borrowing the owner and copying the rest — no per-child
/// allocation or clone of the service bundle.
pub struct LayoutCtx<'a> {
    owner: &'a mut LayoutOwner,
    env: &'a Environment,
    transaction: &'a Transaction,
    animation_time: Instant,
    services: Option<&'a ComponentServices>,
    runtime: Option<&'a RuntimeContext>,
    /// Per-window state storage. Populated by `ViewContainer` so
    /// layout-time removal-transition pruning drops the unmounted
    /// subtrees' `element_state` slots (see
    /// [`crate::reconciler::Reconciler::unmount_tree_with_cleanup`]).
    /// `None` only in test fixtures built via [`Self::for_test`].
    state_storage: Option<&'a Arc<RwLock<StateStorage>>>,
    safe_area_insets: crate::layout::EdgeInsets,
    layout_animation_active: bool,
    /// The element this context lays out the children *of* (`None` at the
    /// container root). A child measured via [`Self::layout_child`] records
    /// `parent = node_id`, `depth = node_depth + 1` into the owner topology,
    /// which feeds the `mark_needs_layout` walk-to-boundary and the drain's
    /// shallowest-first sort (layout-engine-v2 Phase 6 incremental relayout).
    node_id: Option<ElementId>,
    /// Depth of `node_id` from the container root. The container's top-level
    /// context is depth 0, so the root element is recorded at depth 1.
    node_depth: u32,
}

impl<'a> LayoutCtx<'a> {
    /// Construct a root layout context. Called by `ViewContainer` each frame.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        owner: &'a mut LayoutOwner,
        env: &'a Environment,
        transaction: &'a Transaction,
        animation_time: Instant,
        services: Option<&'a ComponentServices>,
        runtime: Option<&'a RuntimeContext>,
        state_storage: Option<&'a Arc<RwLock<StateStorage>>>,
        safe_area_insets: crate::layout::EdgeInsets,
        layout_animation_active: bool,
    ) -> Self {
        Self {
            owner,
            env,
            transaction,
            animation_time,
            services,
            runtime,
            state_storage,
            safe_area_insets,
            layout_animation_active,
            node_id: None,
            node_depth: 0,
        }
    }

    /// Reposition this context at a specific tree node (its `(parent, depth)`),
    /// so the container's incremental drain can re-lay a dirty relayout
    /// boundary in isolation while keeping the boundary's owner topology
    /// consistent. `node_depth` is the *parent's* depth, i.e. the boundary's
    /// own depth minus one.
    #[must_use]
    pub(crate) fn at_node(mut self, node_id: Option<ElementId>, node_depth: u32) -> Self {
        self.node_id = node_id;
        self.node_depth = node_depth;
        self
    }

    /// Construct a `LayoutCtx` for tests / harnesses: services and runtime
    /// default to `None`, safe-area to zero, animation off. The caller owns
    /// `owner` ([`LayoutOwner::new`]), `env`, and `transaction`
    /// (e.g. `Transaction::default()`).
    pub fn for_test(
        owner: &'a mut LayoutOwner,
        env: &'a Environment,
        transaction: &'a Transaction,
    ) -> Self {
        Self {
            owner,
            env,
            transaction,
            animation_time: Instant::now(),
            services: None,
            runtime: None,
            state_storage: None,
            safe_area_insets: crate::layout::EdgeInsets::ZERO,
            layout_animation_active: false,
            node_id: None,
            node_depth: 0,
        }
    }

    /// Lay out an [`ElementNode`] child under `constraints`, returning its
    /// size. The common path used by container/wrapper elements.
    ///
    /// Cache hit (`!needs_layout && last_constraints == constraints`) returns
    /// the stored size without recursing; a miss recurses into the child's
    /// `layout`, then records `(constraints, size, is_relayout_boundary)`.
    /// `parent_uses_size` feeds relayout-boundary derivation (§6).
    #[inline]
    pub fn layout_child(
        &mut self,
        child: &mut ElementNode,
        constraints: BoxConstraints,
        parent_uses_size: bool,
    ) -> Size {
        let env = self.env;
        self.layout_child_core(child.as_element_mut(), constraints, parent_uses_size, env)
    }

    /// Like [`Self::layout_child`] but under a scoped `Environment`
    /// (theme/responsive scoping).
    ///
    /// CACHING CONTRACT (audit H7): the owner cache keys on id +
    /// constraints ONLY — it does not see the environment. A scoped pass
    /// therefore caches correctly only while the scoped values are
    /// stable. Layout is not pure in (element, constraints): descendants
    /// read env values at layout time (`ContainerMetrics`, text font
    /// defaults), so a scoping container that injects a DIFFERENT value
    /// than last time must invalidate its child subtree first via
    /// [`Self::invalidate_layout_subtree`] — otherwise an interposed
    /// constraints firewall (e.g. a fixed-size frame) lets descendants
    /// cache-hit on identical constraints and serve sizes measured under
    /// the old environment. `ContainerQuery` and the overlay layer do
    /// this; new scoping containers must follow the same discipline.
    #[inline]
    pub fn layout_child_in_env(
        &mut self,
        child: &mut ElementNode,
        constraints: BoxConstraints,
        parent_uses_size: bool,
        env: &Environment,
    ) -> Size {
        self.layout_child_core(child.as_element_mut(), constraints, parent_uses_size, env)
    }

    /// Lay out a type-erased child held by the framework (e.g. the overlay
    /// layer's `element_for_mut` → `&mut dyn AnyElement`).
    #[inline]
    pub fn layout_child_dyn(
        &mut self,
        child: &mut dyn AnyElement,
        constraints: BoxConstraints,
        parent_uses_size: bool,
    ) -> Size {
        let env = self.env;
        self.layout_child_core(child, constraints, parent_uses_size, env)
    }

    /// [`Self::layout_child_dyn`] under a scoped `Environment` (overlay
    /// scoping). The caching contract on [`Self::layout_child_in_env`]
    /// applies: callers must invalidate the subtree when the scoped
    /// value they inject changes (audit H7).
    #[inline]
    pub fn layout_child_dyn_in_env(
        &mut self,
        child: &mut dyn AnyElement,
        constraints: BoxConstraints,
        parent_uses_size: bool,
        env: &Environment,
    ) -> Size {
        self.layout_child_core(child, constraints, parent_uses_size, env)
    }

    /// Lay out a disconnected root whose scoped owner will drive it later in
    /// the frame. Registration is release-effective owner metadata, not a
    /// debug tree-membership inference, so the container can safely defer only
    /// roots guaranteed to have this later driver.
    pub(crate) fn layout_deferred_root_dyn(
        &mut self,
        child: &mut dyn AnyElement,
        constraints: BoxConstraints,
        parent_uses_size: bool,
    ) -> Size {
        debug_assert!(
            self.node_id.is_none(),
            "deferred layout roots must start a disconnected topology"
        );
        self.owner.register_deferred_layout_root(child.element_id());
        let env = self.env;
        self.layout_child_core(child, constraints, parent_uses_size, env)
    }

    /// [`Self::layout_deferred_root_dyn`] under a scoped environment.
    pub(crate) fn layout_deferred_root_dyn_in_env(
        &mut self,
        child: &mut dyn AnyElement,
        constraints: BoxConstraints,
        parent_uses_size: bool,
        env: &Environment,
    ) -> Size {
        debug_assert!(
            self.node_id.is_none(),
            "deferred layout roots must start a disconnected topology"
        );
        self.owner.register_deferred_layout_root(child.element_id());
        self.layout_child_core(child, constraints, parent_uses_size, env)
    }

    /// Force `needs_layout` across an element subtree, so the next layout
    /// of each node misses the owner's (id, constraints) cache and
    /// re-measures (audit H7).
    ///
    /// For env-scoping containers (`ContainerQuery`, the overlay layer):
    /// call this BEFORE laying the child when the value injected into the
    /// scoped `Environment` differs from the previous pass. The cache does
    /// not key on the environment, so without this an interposed
    /// constraints firewall (fixed-size frame, tight box) lets descendants
    /// serve sizes measured under the old scoped values.
    ///
    /// Marks top-down through the live element tree via the owner's
    /// standard [`Self::mark_needs_layout`] walk: each node's upward
    /// boundary walk short-circuits at the first already-dirty ancestor,
    /// so the total cost is O(subtree). Ancestors on the current layout
    /// stack have their flags cleared again as their in-progress layouts
    /// record; any boundary this enqueues is either on the current path
    /// (cleared before the drain re-reads it) or genuinely needs the
    /// relayout the next drain iteration gives it.
    pub fn invalidate_layout_subtree(&mut self, root: &dyn AnyElement) {
        self.owner.mark_needs_layout(root.element_id());
        for child in root.children() {
            self.invalidate_layout_subtree(child.as_element());
        }
    }

    /// Deep-unmount a retained child subtree that is replaced during layout.
    ///
    /// Layout-time compound widgets sometimes need a fresh child identity
    /// after the normal reconcile pass has completed. This mirrors
    /// [`BuildContext::unmount_tree`] while preserving the current frame's
    /// runtime and state-storage cleanup contract.
    pub fn unmount_tree(&self, element: &mut dyn AnyElement) {
        let lifecycle = self.lifecycle_context();
        crate::reconciler::Reconciler::unmount_tree_with_cleanup(
            element,
            lifecycle.state_storage(),
            lifecycle.runtime(),
        );
    }

    /// Shared cache-hit / recurse / record core: a hit returns the stored size
    /// without recursing; a miss recurses into `child.layout(constraints, &mut
    /// child_ctx)` (re-borrowing the owner, under `env`), then records the
    /// result + relayout-boundary flag.
    fn layout_child_core(
        &mut self,
        child: &mut dyn AnyElement,
        constraints: BoxConstraints,
        parent_uses_size: bool,
        env: &Environment,
    ) -> Size {
        let id = child.element_id();
        let child_depth = self.node_depth + 1;
        if let Some(size) = self.owner.cached_size(id, constraints) {
            crate::component::layout::cache::record_cache_hit();
            return size;
        }
        crate::component::layout::cache::record_cache_miss();
        // Maintain the owner's parent/depth topology on the MISS path only: a
        // cache hit means this node (and its parent/depth) is unchanged since
        // the miss that last laid it out, so its links are still valid. The
        // first layout of any node is always a miss, so topology is always
        // established. This keeps the hot cache-hit path free of the extra
        // hashmap write. (`mark_needs_layout`'s walk + the drain's depth sort
        // read these links.)
        self.owner.link_parent(id, self.node_id, child_depth);
        let sized_by_parent = child.sized_by_parent();
        let observes_descendant_layout = child.observes_descendant_layout();
        let raw = {
            let mut child_ctx = LayoutCtx {
                owner: &mut *self.owner,
                env,
                transaction: self.transaction,
                animation_time: self.animation_time,
                services: self.services,
                runtime: self.runtime,
                state_storage: self.state_storage,
                safe_area_insets: self.safe_area_insets,
                layout_animation_active: self.layout_animation_active,
                node_id: Some(id),
                node_depth: child_depth,
            };
            child.layout(constraints, &mut child_ctx)
        };
        debug_assert_eq!(
            constraints.constrain(raw),
            raw,
            "Element::layout returned a size outside its constraints"
        );
        let size = constraints.constrain(raw);
        let boundary = is_relayout_boundary(constraints, sized_by_parent, parent_uses_size);
        self.owner.record_layout(id, constraints, size, boundary);
        self.owner
            .set_observes_descendant_layout(id, observes_descendant_layout);
        size
    }

    /// Request a relayout of `id` (animation-driven / explicit), propagating to
    /// the nearest relayout boundary.
    pub fn mark_needs_layout(&mut self, id: ElementId) {
        self.owner.mark_needs_layout(id);
    }

    /// The environment for this subtree.
    #[inline]
    pub fn environment(&self) -> &Environment {
        self.env
    }

    /// Read a value from the environment.
    #[inline]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.env.get::<T>()
    }

    /// Read a concrete app-owned theme from the environment.
    #[inline]
    pub fn theme<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.env.app_theme::<T>()
    }

    /// KUI built-in control-theme defaults, if installed.
    #[inline]
    pub fn control_theme(&self) -> Option<&Arc<dyn KuiControlTheme>> {
        self.env.control_theme()
    }

    /// The current responsive style context.
    #[inline]
    pub fn style_context(&self) -> StyleContext {
        StyleContext::from_environment(self.env)
    }

    /// The current animation transaction (cloned).
    #[inline]
    pub fn transaction(&self) -> Transaction {
        self.transaction.clone()
    }

    /// Borrow the current animation transaction without cloning.
    #[inline]
    pub fn transaction_ref(&self) -> &Transaction {
        self.transaction
    }

    /// Frame timestamp for layout-time animation sampling.
    #[inline]
    pub const fn animation_time(&self) -> Instant {
        self.animation_time
    }

    /// Insets descendants should treat as outside the safe area.
    #[inline]
    pub const fn safe_area_insets(&self) -> crate::layout::EdgeInsets {
        self.safe_area_insets
    }

    /// Inherited animation policy for this subtree.
    #[inline]
    pub fn animation_policy(&self) -> AnimationPolicy {
        self.env
            .get::<AnimationPolicy>()
            .copied()
            .unwrap_or_default()
    }

    /// `true` while a layout-affecting animation drives this pass.
    #[inline]
    pub const fn layout_animation_active(&self) -> bool {
        self.layout_animation_active
    }

    /// The per-window service bundle, if attached.
    #[inline]
    pub fn services(&self) -> Option<&ComponentServices> {
        self.services
    }

    /// The per-window async runtime, if attached.
    #[inline]
    pub fn runtime_context(&self) -> Option<&RuntimeContext> {
        self.runtime
    }

    /// The per-window state storage, if attached. Layout-time unmount
    /// helpers pass this to
    /// [`crate::reconciler::Reconciler::unmount_tree_with_cleanup`] so
    /// pruned subtrees drop their `element_state` slots.
    #[inline]
    pub fn state_storage(&self) -> Option<&Arc<RwLock<StateStorage>>> {
        self.state_storage
    }

    /// The per-window matched-geometry registry, if attached.
    #[inline]
    pub fn matched_geometry_registry(&self) -> Option<&MatchedGeometryRegistry> {
        self.services.and_then(ComponentServices::matched_geometry)
    }

    /// Record a matched-geometry rect for this layout pass.
    pub fn record_matched_geometry(&mut self, key: MatchedGeometryKey, rect: Rect) {
        if let Some(registry) = self.matched_geometry_registry() {
            registry.record(key, rect);
        }
    }

    /// Record a matched-geometry rect with an explicit source/destination role.
    pub fn record_matched_geometry_with_role(
        &mut self,
        key: MatchedGeometryKey,
        rect: Rect,
        role: MatchedGeometryRole,
    ) {
        if let Some(registry) = self.matched_geometry_registry() {
            registry.record_with_role(key, rect, role);
        }
    }

    /// Previous-frame layout rect for a matched-geometry key.
    #[inline]
    pub fn previous_matched_geometry(&self, key: MatchedGeometryKey) -> Option<Rect> {
        self.matched_geometry_registry()
            .and_then(|registry| registry.previous(key))
    }

    /// Previous matched-geometry rect paired to `role`.
    #[inline]
    pub fn previous_matched_geometry_for_role(
        &self,
        key: MatchedGeometryKey,
        role: MatchedGeometryRole,
    ) -> Option<Rect> {
        self.matched_geometry_registry()
            .and_then(|registry| registry.previous_for_role(key, role))
    }

    /// Previous matched-geometry rect paired to the next current record for `role`.
    #[inline]
    pub fn previous_matched_geometry_for_next_record(
        &self,
        key: MatchedGeometryKey,
        role: MatchedGeometryRole,
    ) -> Option<Rect> {
        self.matched_geometry_registry()
            .and_then(|registry| registry.previous_for_next_record(key, role))
    }

    /// Build a [`crate::lifecycle::LifecycleContext`] snapshot (for layout-time
    /// removal-transition pruning). Carries the state storage so pruned
    /// subtrees drop their `element_state` slots.
    pub fn lifecycle_context(&self) -> crate::lifecycle::LifecycleContext {
        let runtime = self
            .runtime
            .cloned()
            .unwrap_or_else(|| RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle()));
        crate::lifecycle::LifecycleContext::new(self.animation_time, runtime)
            .with_state_storage(self.state_storage.cloned())
    }
}
