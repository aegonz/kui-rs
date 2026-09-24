//! Transactional reactive-scope context.

use std::hash::Hash;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::component::context::BuildContext;
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::lifecycle::RuntimeContext;
use crate::reactive::dependency::{DependencyCapture, DependencySource};
use crate::state::{
    Binding, FocusState, Observable, OwnerInvalidation, StateRef, StateSlot, StateStorage,
    get_or_init_state, keyed_slot,
};

mod sealed {
    pub trait Sealed {}
}

/// A framework reactive source accepted by [`ReactiveContext::read`].
///
/// This trait is sealed so KUI can guarantee that every implementation reads
/// through the active dependency transaction and preserves the publisher's
/// atomic subscribe-and-snapshot contract.
pub trait ReactiveValue: sealed::Sealed {
    /// Value returned by one tracked read.
    type Output;

    /// Read through the active scope capture.
    ///
    /// This method is public only because it is part of a public sealed trait;
    /// application code should call [`ReactiveContext::read`] instead.
    #[doc(hidden)]
    fn read_in(&self, context: &mut ReactiveContext<'_>) -> Self::Output;
}

/// The only context in which declarative tracked reads may occur.
///
/// A context owns one replacement dependency capture. The scope retains the
/// context through both factory execution and child reconciliation, then
/// commits it. If either phase unwinds, dropping this value rolls back only
/// newly installed edges and leaves the previously committed set intact.
pub struct ReactiveContext<'a> {
    scope_id: ElementId,
    capture: Option<DependencyCapture<'a>>,
    /// The environment this scope builds under. Never optional: every
    /// [`BuildContext`] is constructed over one, and service lookup must not
    /// silently degrade to "not installed" because plumbing was skipped.
    environment: &'a Environment,
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    state_ref: Option<StateRef>,
    runtime_context: Option<RuntimeContext>,
}

impl<'a> ReactiveContext<'a> {
    pub(crate) fn new(
        scope_id: ElementId,
        capture: DependencyCapture<'a>,
        build: &BuildContext<'a>,
    ) -> Self {
        Self {
            scope_id,
            capture: Some(capture),
            environment: build.environment(),
            state_storage: build.state_storage().cloned(),
            state_ref: build
                .state_storage()
                .zip(build.redraw_signal())
                .map(|(storage, redraw)| StateRef::new(Arc::clone(storage), redraw.clone())),
            runtime_context: build.runtime_context().cloned(),
        }
    }

    /// Read and subscribe this scope to `source`.
    #[inline]
    pub fn read<S: ReactiveValue>(&mut self, source: &S) -> S::Output {
        source.read_in(self)
    }

    /// Resolve an environment-installed service handle, **untracked**.
    ///
    /// This is discovery, not reactivity. Environment values are install-once:
    /// an app puts a service handle into the [`Environment`] at boot and never
    /// replaces it, so there is nothing here for a scope to re-read. All
    /// change flows through [`Observable`]s *inside* the resolved service —
    /// pass those to [`read`](Self::read) so this scope depends on the exact
    /// field it consumes instead of on the service as a whole.
    ///
    /// The contract that makes it safe to skip tracking: **replacing an env
    /// value at runtime is unsupported**. No scope observes the swap, so a
    /// replaced handle leaves already-built scopes reading the old one until
    /// something else invalidates them. Install once, mutate through the
    /// interior observables.
    ///
    /// Returns `None` when no value of type `T` is installed anywhere in this
    /// scope's environment chain. The returned borrow is tied to the
    /// environment rather than to `&self`, so a resolved service stays usable
    /// across later `&mut self` calls such as [`read`](Self::read):
    ///
    /// ```
    /// use kui::prelude::{Empty, Observable, Reactive, ReactiveContext};
    ///
    /// struct AppConfigService {
    ///     clock_24h: Observable<bool>,
    /// }
    ///
    /// impl AppConfigService {
    ///     fn clock_24h(&self) -> &Observable<bool> {
    ///         &self.clock_24h
    ///     }
    /// }
    ///
    /// let view = Reactive::scope(|ctx: &mut ReactiveContext<'_>| {
    ///     // `config` is borrowed from the environment, so it outlives the
    ///     // `&mut ctx` reborrow that `read` needs on the next line.
    ///     let Some(config) = ctx.env::<AppConfigService>() else {
    ///         return Empty;
    ///     };
    ///     let _clock_24h: bool = ctx.read(config.clock_24h());
    ///     Empty
    /// });
    /// ```
    ///
    /// # Naming
    ///
    /// `env` rather than `environment` or `get`, deliberately: this is the
    /// *read* half of [`App::env`], the installer, and the two should read as
    /// one pair at both ends of the wire. The longer names belong to the
    /// plumbing level — [`BuildContext::environment`] hands out the container
    /// itself and [`Environment::get`] is that container's own lookup — and a
    /// scope wants neither. `service` was rejected because
    /// [`ComponentServices`] already owns that word for a different thing: a
    /// fixed-shape bundle of per-window handles threaded through the contexts,
    /// not open type-keyed app-level installation.
    ///
    /// [`Observable`]: crate::state::Observable
    /// [`App::env`]: crate::App::env
    /// [`BuildContext::environment`]: crate::component::BuildContext::environment
    /// [`Environment::get`]: crate::environment::Environment::get
    /// [`ComponentServices`]: crate::component::ComponentServices
    #[must_use]
    #[inline]
    pub fn env<T: Send + Sync + 'static>(&self) -> Option<&'a T> {
        self.environment.get::<T>()
    }

    /// Create or reuse stable scope-owned state without subscribing to it.
    ///
    /// State writes invalidate only readers. Merely creating or handing off
    /// the returned binding does not make this scope a dependency consumer.
    /// The initializer runs synchronously only for a vacant cell, with no
    /// [`StateStorage`] guard held; an existing cell skips it. Concurrent
    /// creation of the same identity is unsupported, but if it occurs the
    /// first committed value wins and later creators receive that value.
    pub fn state<T>(&mut self, slot: usize, init: impl FnOnce() -> T) -> Binding<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        self.state_at(StateSlot::Positional(slot), init)
    }

    /// Create or reuse stable keyed scope-owned state without subscribing.
    ///
    /// Prefer keyed state for conditional and repeated logical state.
    /// Its initializer has the same lazy, guard-free contract as
    /// [`Self::state`].
    pub fn state_keyed<K, T>(&mut self, key: K, init: impl FnOnce() -> T) -> Binding<T>
    where
        K: Hash + Eq + Send + Sync + 'static,
        T: Clone + Send + Sync + 'static,
    {
        self.state_at(keyed_slot(key), init)
    }

    /// Create or reuse a scope-owned **derived** observable.
    ///
    /// [`Observable::map`] returns a derivation that lives exactly as long as
    /// the handle you keep: the subscription to the source is anchored inside
    /// the mapped observable itself. Mapping inline in a reactive-scope
    /// factory therefore builds a derivation that dies at the end of the very
    /// closure that created it — the scope installs a dependency edge on an
    /// observable that is already being dropped, so no later source write
    /// ever wakes it, silently and without an error. That trap has shipped as
    /// a production bug more than once; this method closes it.
    ///
    /// What happens once is the *creation* of the derivation, not the running
    /// of `f`. The vacant cell builds one `source.map(f)` and stores it; every
    /// later rebuild finds the cell occupied, returns that same instance, and
    /// drops the `source` and `f` it was handed unused.
    ///
    /// ```
    /// use kui::prelude::{Empty, Observable, Reactive, ReactiveContext};
    ///
    /// let prices = Observable::new(vec![1_u32, 2, 3]);
    ///
    /// let view = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
    ///     let total = ctx.derive("total", &prices, |prices: &Vec<u32>| {
    ///         prices.iter().sum::<u32>()
    ///     });
    ///     // Deriving does not subscribe; reading does.
    ///     let _total: u32 = ctx.read(&total);
    ///     Empty
    /// });
    /// ```
    ///
    /// # Cost model
    ///
    /// The derivation is a live mapped observable, so `f` runs **on every
    /// write to `source`**, on whichever thread performed that write, whether
    /// or not this scope is currently rebuilding or even visible. That is the
    /// point — the recomputed value is what wakes readers — but it means `f`
    /// must be cheap and pure, and it means a `derive` over a
    /// high-frequency source costs one `f` per write for as long as the scope
    /// stays mounted. Each run also clones `T` out of the source (the shared
    /// listener contract) and, when the result differs, publishes `U` to the
    /// derivation's own subscribers.
    ///
    /// Writes to the derivation are `PartialEq`-gated: a write whose mapped
    /// output equals the previous one does not invalidate readers, so `derive`
    /// is also the way to stop a coarse source from waking a scope that only
    /// consumes a narrow projection of it.
    ///
    /// Creating a derivation is not a read: this scope subscribes to nothing
    /// by calling `derive`. Pass the result to [`read`](Self::read) to depend
    /// on it.
    ///
    /// # Teardown
    ///
    /// Unmount drops the scope's [`StateStorage`] cells, which drops the
    /// derivation, which drops the [`Subscription`] it anchors — and that last
    /// drop releases the only strong reference to the callback the source
    /// holds. The source stores listeners as `Weak`, so from that moment the
    /// upgrade fails and `f` can never run again. `Subscription` has no `Drop`
    /// impl and needs none; unsubscription is the refcount reaching zero, not
    /// a teardown hook.
    ///
    /// Reclaiming the source's listener *slot* is a separate, deferred step:
    /// the dangling `Weak` is compacted by the source's next maintenance pass,
    /// which is either a write or the next listener registration. Registration
    /// counts precisely so that an app-lifetime source that is never written —
    /// the common shape for a service handle resolved through
    /// [`env`](Self::env) — cannot accumulate one dead slot per mount.
    /// `repeated_derive_mount_unmount_does_not_accumulate_source_listeners`
    /// pins both halves.
    ///
    /// # Key discipline
    ///
    /// `key` shares the keyed-state namespace with
    /// [`state_keyed`](Self::state_keyed). Two keys are the same slot **iff
    /// they have the same Rust type and compare `Eq`** — keyed identity is
    /// `(TypeId::of::<K>(), K::eq)`, so `"total"` as a `&'static str` and
    /// `String::from("total")` are different slots, and no key can ever alias
    /// a positional [`state`](Self::state) slot.
    ///
    /// When two calls *do* land on one slot, the cell's value type decides
    /// what you get:
    ///
    /// - Different value types — e.g. `state_keyed("total", || 0_u32)` and a
    ///   `derive("total", …)` producing `Observable<u32>` — panic with
    ///   `state type mismatch - same slot used with different types`. Loud.
    /// - The *same* value type — two `derive` calls, or a `state_keyed` whose
    ///   `T` is already `Observable<U>` — silently alias: the first creator
    ///   wins and every later call gets that value with its own `source` and
    ///   `f` dropped unrun. Silent. This is the case to be disciplined about.
    ///
    /// So the key identifies the *derivation*, not the source: fold anything
    /// that can change what should be derived (which source, which projection,
    /// which row id) into the key.
    ///
    /// # Keyed cells accumulate until unmount
    ///
    /// Keyed cells are created on demand and are **never pruned per rebuild** —
    /// only positional slots have a per-rebuild pattern, and nothing garbage
    /// collects a key a later rebuild stopped asking for. A rebuild that
    /// derives under `("row", id)` leaves that derivation — and its live source
    /// subscription, still running `f` on every write — resident after the row
    /// is gone.
    ///
    /// The accumulation is bounded by the number of *distinct* keys the scope
    /// uses over its whole lifetime, and the whole set is freed when the scope
    /// unmounts. That is fine for a fixed handful of keys and wrong for keys
    /// drawn from unbounded data. When keys vary with data, put the scope
    /// where the data's lifetime already is — one scope per row, unmounted
    /// with the row — instead of one long-lived scope keying over every row it
    /// has ever seen.
    ///
    /// [`Observable::map`]: crate::state::Observable::map
    /// [`StateStorage`]: crate::state::StateStorage
    /// [`Subscription`]: crate::state::Subscription
    pub fn derive<K, T, U, F>(&mut self, key: K, source: &Observable<T>, f: F) -> Observable<U>
    where
        K: Hash + Eq + Send + Sync + 'static,
        T: Clone + Send + Sync + 'static,
        U: Clone + PartialEq + Send + Sync + 'static,
        F: Fn(&T) -> U + Send + Sync + 'static,
    {
        let storage = self.storage();
        let source = source.clone();
        // The initializer runs with no StateStorage guard held, so taking the
        // source's value lock inside `map` cannot invert against a state
        // write. An occupied cell skips it entirely and `f` is dropped unrun.
        let (_, derived) = get_or_init_state(
            &storage,
            self.scope_id,
            keyed_slot(key),
            OwnerInvalidation::Never,
            move || source.map(f),
        );
        derived
    }

    /// Create or reuse scope-owned focus state without subscribing to it.
    pub fn focus(&mut self, slot: usize) -> FocusState {
        let storage = self.storage();
        let (_, focus) = get_or_init_state(
            &storage,
            self.scope_id,
            StateSlot::Positional(slot),
            OwnerInvalidation::Never,
            FocusState::new,
        );
        focus
    }

    /// Borrow the cheap managed-runtime handle clone installed for this window
    /// or harness.
    ///
    /// Reactive source factories use this to bind async workers to KUI's
    /// supervised runtime instead of creating an ambient or private runtime.
    #[must_use]
    pub fn runtime_context(&self) -> Option<&RuntimeContext> {
        self.runtime_context.as_ref()
    }

    fn state_at<T>(&mut self, slot: StateSlot, init: impl FnOnce() -> T) -> Binding<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        let storage = self.storage();
        let (signal, _) = get_or_init_state(
            &storage,
            self.scope_id,
            slot,
            OwnerInvalidation::Never,
            init,
        );
        Binding::new(signal, self.state_ref())
    }

    #[inline]
    fn storage(&self) -> Arc<RwLock<StateStorage>> {
        self.state_storage
            .clone()
            .expect("ReactiveContext state requires configured state storage")
    }

    #[inline]
    fn state_ref(&self) -> StateRef {
        self.state_ref
            .clone()
            .expect("ReactiveContext state requires a configured redraw signal")
    }

    #[inline]
    fn read_source<S>(&mut self, source: &S) -> S::Output
    where
        S: DependencySource + ?Sized,
    {
        self.capture
            .as_mut()
            .expect("reactive dependency capture already committed")
            .read(source)
    }

    pub(crate) fn commit(mut self) {
        self.capture
            .take()
            .expect("reactive dependency capture already committed")
            .commit();
    }
}

impl<T> sealed::Sealed for Observable<T> {}

impl<T> ReactiveValue for Observable<T>
where
    T: Clone + Send + Sync + 'static,
{
    type Output = T;

    #[inline]
    fn read_in(&self, context: &mut ReactiveContext<'_>) -> Self::Output {
        context.read_source(self)
    }
}

impl<T> sealed::Sealed for Binding<T> {}

impl<T> ReactiveValue for Binding<T>
where
    T: Clone + Send + Sync + 'static,
{
    type Output = Option<T>;

    #[inline]
    fn read_in(&self, context: &mut ReactiveContext<'_>) -> Self::Output {
        context.read_source(self)
    }
}

impl sealed::Sealed for FocusState {}

impl ReactiveValue for FocusState {
    type Output = bool;

    #[inline]
    fn read_in(&self, context: &mut ReactiveContext<'_>) -> Self::Output {
        context.read_source(self)
    }
}

#[cfg(test)]
mod tests {
    use super::{ReactiveContext, ReactiveValue};
    use crate::state::{Binding, FocusState, Observable};

    fn assert_output<S, Output>()
    where
        S: ReactiveValue<Output = Output>,
    {
    }

    #[test]
    fn reactive_value_outputs_are_exact() {
        assert_output::<Observable<u32>, u32>();
        assert_output::<Binding<u32>, Option<u32>>();
        assert_output::<FocusState, bool>();
    }

    fn accepts_public_context(_: &mut ReactiveContext<'_>) {}

    #[test]
    fn reactive_context_is_a_public_named_surface() {
        let _ = accepts_public_context;
    }

    #[test]
    fn reactive_state_initializer_allows_reentrant_state_write() {
        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let target = harness.binding(0_u32);
        let target_signal = target.signal();
        let target_state_ref = target.state_ref().clone();
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let target_signal = target_signal.clone();
            let target_state_ref = target_state_ref.clone();
            let _owned = context.state(0, move || {
                target_state_ref.set_with_write_contention_hook(
                    &target_signal,
                    1,
                    || {
                        panic!(
                            "ReactiveContext::state initializer ran while the StateStorage lock was held"
                        )
                    },
                );
                7_u32
            });
            Empty
        });

        let mut build = harness.build_context(&environment);
        let _ = scope.build(&mut build);

        assert_eq!(target.get(), Some(1));
    }

    #[test]
    fn reactive_keyed_state_initializer_allows_reentrant_state_write() {
        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let target = harness.binding(0_u32);
        let target_signal = target.signal();
        let target_state_ref = target.state_ref().clone();
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let target_signal = target_signal.clone();
            let target_state_ref = target_state_ref.clone();
            let _owned = context.state_keyed("reentrant-init", move || {
                target_state_ref.set_with_write_contention_hook(
                    &target_signal,
                    1,
                    || {
                        panic!(
                            "ReactiveContext::state_keyed initializer ran while the StateStorage lock was held"
                        )
                    },
                );
                7_u32
            });
            Empty
        });

        let mut build = harness.build_context(&environment);
        let _ = scope.build(&mut build);

        assert_eq!(target.get(), Some(1));
    }

    #[test]
    fn reactive_existing_cell_initializer_runs_once_across_compositions() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::component::{Element, View};
        use crate::environment::Environment;

        let compositions = Arc::new(AtomicUsize::new(0));
        let positional_calls = Arc::new(AtomicUsize::new(0));
        let keyed_calls = Arc::new(AtomicUsize::new(0));
        let observations = Arc::new(Mutex::new(Vec::new()));
        let compositions_for_scope = Arc::clone(&compositions);
        let positional_for_scope = Arc::clone(&positional_calls);
        let keyed_for_scope = Arc::clone(&keyed_calls);
        let observations_for_scope = Arc::clone(&observations);
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let composition = compositions_for_scope.fetch_add(1, Ordering::Relaxed);
            let positional_for_init = Arc::clone(&positional_for_scope);
            let positional = context.state(17, move || {
                positional_for_init.fetch_add(1, Ordering::Relaxed);
                if composition == 0 { 7_u32 } else { 99_u32 }
            });
            let keyed_for_init = Arc::clone(&keyed_for_scope);
            let keyed = context.state_keyed("existing-cell", move || {
                keyed_for_init.fetch_add(1, Ordering::Relaxed);
                if composition == 0 { 11_u32 } else { 101_u32 }
            });
            observations_for_scope
                .lock()
                .expect("reactive state observation log poisoned")
                .push((positional.get(), keyed.get()));
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let mut element = scope.build(&mut build);
        let scope_id = Element::element_id(&element);
        build.set_current_element(Some(scope_id));
        Element::dirty_flags_mut(&mut element)
            .expect("ReactiveElement must expose dirty flags")
            .mark_rebuild();
        let _ = scope.rebuild(&mut element, &mut build);

        assert_eq!(compositions.load(Ordering::Relaxed), 2);
        assert_eq!(positional_calls.load(Ordering::Relaxed), 1);
        assert_eq!(keyed_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            *observations
                .lock()
                .expect("reactive state observation log poisoned"),
            vec![(Some(7), Some(11)), (Some(7), Some(11))],
        );
    }

    /// A service handle of the shape the environment is meant to carry: an
    /// install-once value whose change flows through interior observables.
    struct TestConfigService {
        clock_24h: Observable<bool>,
    }

    /// A type deliberately never installed, to pin the miss path.
    struct AbsentService;

    #[test]
    fn reactive_context_resolves_environment_installed_services() {
        use std::sync::{Arc, Mutex};

        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;

        let mut environment = Environment::new();
        environment.insert(TestConfigService {
            clock_24h: Observable::new(true),
        });

        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_for_scope = Arc::clone(&seen);
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            // The resolved borrow outlives this `&self` call: the service is
            // still usable while `context` is borrowed mutably below.
            let service = context.env::<TestConfigService>();
            let absent = context.env::<AbsentService>().is_some();
            let value = service.map(|service| context.read(&service.clock_24h));
            seen_for_scope
                .lock()
                .expect("environment observation log poisoned")
                .push((value, absent));
            Empty
        });

        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let _ = scope.build(&mut build);

        assert_eq!(
            *seen.lock().expect("environment observation log poisoned"),
            vec![(Some(true), false)],
            "ReactiveContext::env must resolve installed services and report uninstalled ones as None",
        );
    }

    #[test]
    fn resolving_a_service_is_untracked_but_its_observables_are_not() {
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::component::{Element, View};
        use crate::environment::Environment;

        let clock_24h = Observable::new(true);
        let mut environment = Environment::new();
        environment.insert(TestConfigService {
            clock_24h: clock_24h.clone(),
        });

        let resolver = Reactive::scope(|context: &mut ReactiveContext<'_>| {
            let _service = context.env::<TestConfigService>();
            Empty
        });
        let reader = Reactive::scope(|context: &mut ReactiveContext<'_>| {
            let service = context
                .env::<TestConfigService>()
                .expect("the test installs TestConfigService");
            let _value = context.read(&service.clock_24h);
            Empty
        });

        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let resolver_element = resolver.build(&mut build);
        let reader_element = reader.build(&mut build);
        let resolver_id = Element::element_id(&resolver_element);
        let reader_id = Element::element_id(&reader_element);

        harness.registry.clear();
        clock_24h.set(false);

        assert!(
            !harness.registry.is_dirty(resolver_id),
            "resolving a service must not subscribe the scope to anything",
        );
        assert!(
            harness.registry.is_dirty(reader_id),
            "reading a service's observable must subscribe the scope to that field",
        );
    }

    #[test]
    fn derived_observable_survives_scope_rebuilds_and_keeps_tracking() {
        use std::sync::{Arc, Mutex};

        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::component::{Element, View};
        use crate::environment::Environment;

        let source = Observable::new(2_u32);
        let handles: Arc<Mutex<Vec<Observable<u32>>>> = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let source_for_scope = source.clone();
        let handles_for_scope = Arc::clone(&handles);
        let observed_for_scope = Arc::clone(&observed);
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let derived = context.derive("doubled", &source_for_scope, |value: &u32| value * 2);
            observed_for_scope
                .lock()
                .expect("derived observation log poisoned")
                .push(context.read(&derived));
            handles_for_scope
                .lock()
                .expect("derived handle log poisoned")
                .push(derived);
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let mut element = scope.build(&mut build);
        let scope_id = Element::element_id(&element);
        build.set_current_element(Some(scope_id));
        Element::dirty_flags_mut(&mut element)
            .expect("ReactiveElement must expose dirty flags")
            .mark_rebuild();
        let _ = scope.rebuild(&mut element, &mut build);

        let handles = handles.lock().expect("derived handle log poisoned");
        assert_eq!(handles.len(), 2, "the scope factory must have run twice");
        assert!(
            Observable::ptr_eq(&handles[0], &handles[1]),
            "derive must return the same derived observable instance across rebuilds",
        );
        assert_eq!(
            *observed.lock().expect("derived observation log poisoned"),
            vec![4, 4],
        );

        harness.registry.clear();
        source.set(5);

        assert_eq!(
            handles[0].peek(),
            10,
            "the persisted derivation must still recompute after its scope rebuilt",
        );
        assert!(
            harness.registry.is_dirty(scope_id),
            "a source write must invalidate the scope that read the derivation",
        );
    }

    /// Unmount must fully release a derivation's registration on the source,
    /// including on a source that is **never written** — the shape of every
    /// app-lifetime service observable [`ReactiveContext::env`] hands out.
    ///
    /// Two independent growth channels are pinned here, because only one of
    /// them was ever in doubt:
    ///
    /// - *Callback execution.* The internal listener holds the derivation via
    ///   `Weak`, so a torn-down derivation's `f` cannot run again. This
    ///   asserts it directly: after N churn cycles one write recomputes
    ///   exactly the one still-mounted derivation, not N+1 of them.
    /// - *Slot retention.* The released registration still occupies an entry
    ///   in the source's listener vector until a maintenance pass compacts
    ///   it. Writes compact, but an unwritten source never writes — so
    ///   registration compacts too, and the vector stays at the live count
    ///   instead of growing once per mount forever.
    #[test]
    fn repeated_derive_mount_unmount_does_not_accumulate_source_listeners() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;
        use crate::reconciler::Reconciler;

        const CYCLES: usize = 32;

        /// Mount one `derive`-using scope over `source`, counting every run
        /// of the mapping function into `recomputes`, and return the live
        /// reconciler. Dropping it (or calling `clear`) unmounts the scope.
        fn mount_deriving_scope(
            environment: &Environment,
            harness: &crate::test_redraw::TestRedrawHarness,
            source: &Observable<u32>,
            recomputes: &Arc<AtomicUsize>,
        ) -> Reconciler {
            let runtime = crate::lifecycle::shared_test_runtime_handle();
            let mut context = harness.build_context(environment);
            context
                .set_runtime_context(Some(crate::lifecycle::RuntimeContext::new(runtime.clone())));
            let mut mount = crate::MountContext::new(runtime, harness.scheduler.clone());

            let source = source.clone();
            let recomputes = Arc::clone(recomputes);
            let view = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
                let recomputes = Arc::clone(&recomputes);
                let doubled = context.derive("doubled", &source, move |value: &u32| {
                    recomputes.fetch_add(1, Ordering::Relaxed);
                    value * 2
                });
                let _ = context.read(&doubled);
                Empty
            });

            let mut reconciler = Reconciler::for_test_only();
            reconciler.set_state_storage(harness.storage.clone());
            reconciler.reconcile(&view, &mut context, &mut mount);
            reconciler
        }

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let source = Observable::new(1_u32);

        // One scope stays mounted for the whole test, so the assertions
        // below distinguish "released everything" from "released too much".
        let survivor_recomputes = Arc::new(AtomicUsize::new(0));
        let _survivor = mount_deriving_scope(&environment, &harness, &source, &survivor_recomputes);
        assert_eq!(
            survivor_recomputes.load(Ordering::Relaxed),
            1,
            "mounting a deriving scope must build the derivation once",
        );

        let churn_recomputes = Arc::new(AtomicUsize::new(0));
        for _ in 0..CYCLES {
            let mut reconciler =
                mount_deriving_scope(&environment, &harness, &source, &churn_recomputes);
            reconciler.clear();
        }
        assert_eq!(
            churn_recomputes.load(Ordering::Relaxed),
            CYCLES,
            "each cycle must really have built a derivation — otherwise this test is vacuous",
        );
        assert_eq!(
            source.listener_slot_count(),
            2,
            "an unwritten source must not retain one listener slot per mount: \
             expected the survivor plus at most the last cycle's released slot",
        );

        // The one write in this test: exactly one derivation is still alive,
        // so exactly one mapping function may run.
        source.set(3);

        assert_eq!(
            churn_recomputes.load(Ordering::Relaxed),
            CYCLES,
            "an unmounted scope's derivation must never recompute again",
        );
        assert_eq!(
            survivor_recomputes.load(Ordering::Relaxed),
            2,
            "the still-mounted scope's derivation must still recompute",
        );
        assert_eq!(
            source.listener_slot_count(),
            1,
            "the write's compaction pass must leave only the live listener",
        );
    }

    /// Pins the trap [`ReactiveContext::derive`] exists to close: a `map`
    /// created inline in a scope factory is dropped with the closure, so the
    /// scope's dependency edge points at a dead publisher and no later source
    /// write ever wakes it. Run against the same source, side by side.
    #[test]
    fn transient_map_inside_a_scope_dies_while_a_derived_one_keeps_waking_it() {
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::component::{Element, View};
        use crate::environment::Environment;

        let source = Observable::new(2_u32);

        let source_for_trap = source.clone();
        let trap = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            // THE TRAP — do not copy this. `doubled` is the only handle to the
            // derivation, and it dies at the closing brace.
            let doubled = source_for_trap.map(|value: &u32| value * 2);
            let _value = context.read(&doubled);
            Empty
        });

        let source_for_derived = source.clone();
        let derived = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let doubled = context.derive("doubled", &source_for_derived, |value: &u32| value * 2);
            let _value = context.read(&doubled);
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let trap_element = trap.build(&mut build);
        let derived_element = derived.build(&mut build);
        let trap_id = Element::element_id(&trap_element);
        let derived_id = Element::element_id(&derived_element);

        harness.registry.clear();
        source.set(5);

        assert!(
            !harness.registry.is_dirty(trap_id),
            "an inline map inside a scope factory is expected to die with the closure; if this scope now wakes, the trap is gone and `derive` may be reconsidered",
        );
        assert!(
            harness.registry.is_dirty(derived_id),
            "a derived observable owned by scope state must keep waking its scope",
        );
    }

    #[test]
    fn distinct_derive_keys_produce_independent_derivations() {
        use std::sync::{Arc, Mutex};

        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;

        let source = Observable::new(3_u32);
        let handles: Arc<Mutex<Vec<Observable<u32>>>> = Arc::new(Mutex::new(Vec::new()));
        let handles_for_scope = Arc::clone(&handles);
        let source_for_scope = source.clone();
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let doubled = context.derive("doubled", &source_for_scope, |value: &u32| value * 2);
            let squared = context.derive("squared", &source_for_scope, |value: &u32| value * value);
            let mut handles = handles_for_scope
                .lock()
                .expect("derived handle log poisoned");
            handles.push(doubled);
            handles.push(squared);
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let _ = scope.build(&mut build);

        let handles = handles.lock().expect("derived handle log poisoned");
        assert!(
            !Observable::ptr_eq(&handles[0], &handles[1]),
            "distinct derive keys must not alias one derivation",
        );
        assert_eq!((handles[0].peek(), handles[1].peek()), (6, 9));

        source.set(4);

        assert_eq!(
            (handles[0].peek(), handles[1].peek()),
            (8, 16),
            "each keyed derivation must recompute with its own function",
        );
    }

    /// Keyed slot identity is `(TypeId::of::<K>(), K::eq)`, so two keys that
    /// merely *spell* the same collide only when they are the same Rust type.
    #[test]
    fn derive_keys_of_different_rust_types_do_not_collide() {
        use std::sync::{Arc, Mutex};

        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;

        let source = Observable::new(3_u32);
        let handles: Arc<Mutex<Vec<Observable<u32>>>> = Arc::new(Mutex::new(Vec::new()));
        let handles_for_scope = Arc::clone(&handles);
        let source_for_scope = source.clone();
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let borrowed = context.derive("total", &source_for_scope, |value: &u32| value * 2);
            let owned = context.derive(String::from("total"), &source_for_scope, |value: &u32| {
                value * 100
            });
            let mut handles = handles_for_scope
                .lock()
                .expect("derived handle log poisoned");
            handles.push(borrowed);
            handles.push(owned);
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let _ = scope.build(&mut build);

        let handles = handles.lock().expect("derived handle log poisoned");
        assert!(
            !Observable::ptr_eq(&handles[0], &handles[1]),
            "`&'static str` and `String` keys are different types and must not share a slot",
        );
        assert_eq!((handles[0].peek(), handles[1].peek()), (6, 300));
    }

    /// The *silent* half of a key collision: same key type, equal key value,
    /// and the same cell type, so nothing panics — the first creator wins and
    /// the second call's `source` and `f` are dropped unrun.
    #[test]
    fn a_reused_derive_key_of_the_same_cell_type_silently_aliases() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;

        let source = Observable::new(3_u32);
        let second_runs = Arc::new(AtomicUsize::new(0));
        let handles: Arc<Mutex<Vec<Observable<u32>>>> = Arc::new(Mutex::new(Vec::new()));
        let handles_for_scope = Arc::clone(&handles);
        let second_runs_for_scope = Arc::clone(&second_runs);
        let source_for_scope = source.clone();
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let first = context.derive("total", &source_for_scope, |value: &u32| value * 2);
            let counter = Arc::clone(&second_runs_for_scope);
            let second = context.derive("total", &source_for_scope, move |value: &u32| {
                counter.fetch_add(1, Ordering::Relaxed);
                value * 100
            });
            let mut handles = handles_for_scope
                .lock()
                .expect("derived handle log poisoned");
            handles.push(first);
            handles.push(second);
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let _ = scope.build(&mut build);

        let handles = handles.lock().expect("derived handle log poisoned");
        assert!(
            Observable::ptr_eq(&handles[0], &handles[1]),
            "a reused key of the same cell type must return the first derivation",
        );
        assert_eq!(handles[1].peek(), 6, "the first key's `f` is the one kept");

        source.set(4);

        assert_eq!(handles[1].peek(), 8);
        assert_eq!(
            second_runs.load(Ordering::Relaxed),
            0,
            "the shadowed `f` must never run — not at creation and not on a write",
        );
    }

    /// The *loud* half: same key, different cell types, caught by the storage
    /// downcast rather than silently reinterpreted.
    #[test]
    #[should_panic(expected = "state type mismatch")]
    fn a_derive_key_colliding_with_state_keyed_of_another_type_panics() {
        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;

        let source = Observable::new(3_u32);
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let _plain = context.state_keyed("total", || 0_u32);
            let _derived = context.derive("total", &source, |value: &u32| value * 2);
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let _ = scope.build(&mut build);
    }

    /// Keyed cells are never pruned per rebuild: a derivation the current
    /// rebuild stopped asking for stays resident *and keeps recomputing on
    /// every source write*, until the scope unmounts. Pins the accumulation
    /// documented on [`ReactiveContext::derive`], so the advice to "fold
    /// variability into the key" is read with its real cost attached.
    #[test]
    fn keyed_derivations_are_not_pruned_when_a_rebuild_stops_requesting_them() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::component::{Element, View};
        use crate::environment::Environment;

        let source = Observable::new(1_u32);
        let row = Observable::new(0_u32);
        let recomputes = Arc::new(AtomicUsize::new(0));

        let source_for_scope = source.clone();
        let row_for_scope = row.clone();
        let recomputes_for_scope = Arc::clone(&recomputes);
        let scope = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            let id = context.read(&row_for_scope);
            let counter = Arc::clone(&recomputes_for_scope);
            let derived = context.derive(("row", id), &source_for_scope, move |value: &u32| {
                counter.fetch_add(1, Ordering::Relaxed);
                value + id
            });
            let _ = context.read(&derived);
            Empty
        });

        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build = harness.build_context(&environment);
        let mut element = scope.build(&mut build);
        let scope_id = Element::element_id(&element);
        assert_eq!(recomputes.load(Ordering::Relaxed), 1);

        // Rebuild under a different key. Nothing asks for ("row", 0) again.
        row.set(1);
        build.set_current_element(Some(scope_id));
        Element::dirty_flags_mut(&mut element)
            .expect("ReactiveElement must expose dirty flags")
            .mark_rebuild();
        let _ = scope.rebuild(&mut element, &mut build);
        assert_eq!(
            recomputes.load(Ordering::Relaxed),
            2,
            "the new key must build its own derivation",
        );

        source.set(9);
        assert_eq!(
            recomputes.load(Ordering::Relaxed),
            4,
            "the abandoned key's derivation must still be live — two `f` runs per write, \
             not one; keyed cells are not pruned per rebuild",
        );
        assert_eq!(source.listener_slot_count(), 2);

        // Unmount is what frees the whole keyed set.
        harness.storage.write().remove_element(scope_id);
        source.set(10);

        assert_eq!(
            recomputes.load(Ordering::Relaxed),
            4,
            "unmount must release every keyed derivation the scope accumulated",
        );
        assert_eq!(source.listener_slot_count(), 0);
    }

    #[test]
    fn reactive_context_forwards_only_the_configured_managed_runtime() {
        use std::sync::{Arc, Mutex};

        use crate::component::View;
        use crate::component::data::Reactive;
        use crate::component::primitives::Empty;
        use crate::environment::Environment;
        use crate::lifecycle::RuntimeContext;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime must build");
        let managed = RuntimeContext::new(runtime.handle().clone());
        let expected_id = managed.handle().id();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();

        let unconfigured_seen = Arc::clone(&seen);
        let unconfigured = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            unconfigured_seen
                .lock()
                .expect("runtime observation log poisoned")
                .push(
                    context
                        .runtime_context()
                        .map(|runtime| runtime.handle().id()),
                );
            Empty
        });
        let mut unconfigured_build = harness.build_context(&environment);
        let _ = unconfigured.build(&mut unconfigured_build);

        let configured_seen = Arc::clone(&seen);
        let configured = Reactive::scope(move |context: &mut ReactiveContext<'_>| {
            configured_seen
                .lock()
                .expect("runtime observation log poisoned")
                .push(
                    context
                        .runtime_context()
                        .map(|runtime| runtime.handle().id()),
                );
            Empty
        });
        let mut configured_build = harness.build_context(&environment);
        configured_build.set_runtime_context(Some(managed));
        let _ = configured.build(&mut configured_build);

        assert_eq!(
            *seen.lock().expect("runtime observation log poisoned"),
            vec![None, Some(expected_id)],
            "ReactiveContext must not synthesize an ambient/private runtime and must preserve the configured supervised runtime",
        );
    }

    #[test]
    fn cloning_the_managed_runtime_handle_for_a_scope_is_allocation_free() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime must build");
        let managed = crate::RuntimeContext::new(runtime.handle().clone());

        // Warm the thread-local allocation counter and any clone-on-first-use
        // bookkeeping before measuring the steady-state scope path.
        std::hint::black_box(managed.clone());
        let _ = crate::alloc_counter::AllocSnapshot::current_thread();
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        for _ in 0..10_000 {
            std::hint::black_box(managed.clone());
        }
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(delta.allocs, 0, "RuntimeContext cloning must not allocate");
        assert_eq!(
            delta.deallocs, 0,
            "RuntimeContext cloning must not deallocate"
        );
    }
}
