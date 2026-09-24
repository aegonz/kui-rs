//! Shared, thread-safe state for async operations.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::RwLock;
use rustc_hash::FxHashMap;
#[cfg(test)]
use tokio::sync::mpsc;

#[cfg(any(test, feature = "test-introspection"))]
use crate::interaction::ElementId;
use crate::reactive::dependency::{
    DependencyKey, DependencyLease, DependencySource, SourceId, SubscriberTarget,
    SubscriptionOwner, SubscriptionToken,
};
#[cfg(test)]
use crate::scheduler::RedrawSignal;

/// Shared, thread-safe state that automatically triggers redraws.
///
/// Similar to SwiftUI's @StateObject or Combine's ObservableObject.
/// Can be updated from any thread (async tasks, WebSocket handlers).
///
/// # Thread Safety
///
/// `Observable<T>` is `Clone` (via `Arc`) and can be safely shared across threads.
/// When `set()` or `update()` is called from any thread:
/// 1. Each subscribing element is marked dirty in the dirty registry of
///    the context it subscribed under — one observable can fan out to
///    several windows, each with its own registry
/// 2. Each marked registry wakes its own window's render loop via its
///    redraw signal (clean→dirty transition, ADR-008)
///
/// # Example
///
/// ```ignore
/// // Create shared state
/// let prices = Observable::new(vec![]);
///
/// // Pass to async task (Clone, not move)
/// let prices_clone = prices.clone();
/// ctx.spawn(async move {
///     let mut ws = connect_websocket().await;
///     while let Some(msg) = ws.next().await {
///         // Auto-triggers redraw!
///         prices_clone.update(|p| p.push(parse(msg)));
///     }
/// });
///
/// // Outside a reactive scope, read without subscribing.
/// let current = prices.peek();
/// ```
pub struct Observable<T> {
    inner: Arc<ObservableInner<T>>,
}

/// Type-erased publisher runtime shared by one [`Observable`] instance.
///
/// Each dependency edge has a process-unique token and one subscriber-local
/// target. Its non-cloneable [`DependencyLease`] owns exactly that token.
struct ObservableRuntime {
    source_id: SourceId,
    routes: RwLock<FxHashMap<SubscriptionToken, SubscriberTarget>>,
    /// Callback listeners registered via
    /// [`Observable::subscribe_changes`],
    /// [`Observable::subscribe_and_snapshot`] or
    /// [`Observable::subscribe_signal`], plus the internal listeners that
    /// drive [`Observable::map`] and
    /// [`Observable::distinct_until_changed`].
    ///
    /// Held as `Weak`: the strong [`Arc`] lives inside the returned
    /// [`Subscription`] handle. Dropping the handle releases the strong
    /// reference, so the stored `Weak` can no longer upgrade and the
    /// callback is *never invoked again* — unsubscription is immediate and
    /// does not depend on compaction. Allows kui-external code to react to
    /// observable changes without participating in the view tree's
    /// dirty-flag machinery.
    ///
    /// Reclaiming the *slot* is separate from unsubscribing, and happens at
    /// both of `Observable`'s maintenance points: `notify_listeners` compacts
    /// when a write observes a dead entry, and `push_listener` compacts
    /// before storing a new one. The second point is load-bearing — without
    /// it a source that is written rarely or never (an app-lifetime config
    /// observable, say) would accumulate one dead slot per
    /// subscribe/unsubscribe cycle for the life of the process, since
    /// nothing else ever runs the compactor. With it, the vector is bounded
    /// by (live listeners + registrations since the last maintenance point).
    listeners: RwLock<Vec<Weak<ListenerCallback>>>,
    /// Number of entries in `listeners` (live + dead-pending-compaction),
    /// mirrored outside the lock so every write to a listener-free
    /// observable — the overwhelmingly common case — skips the listeners
    /// lock entirely (audit B6). Mutated only while holding the
    /// `listeners` WRITE lock (compact-then-push in `push_listener`,
    /// compaction in `notify_listeners`), so it equals `listeners.len()` at
    /// every unlock.
    ///
    /// `Relaxed` is sound because every listener registration is ordered
    /// through the value lock. Registration stores the count while holding
    /// a value read guard; a writer whose commit follows registration must
    /// acquire the value write guard after that read guard is released.
    /// The lock handoff makes the count store visible before that writer's
    /// subsequent notify. The zero-listener case therefore remains a
    /// lock-free fast path without permitting a post-registration commit to
    /// skip its listener.
    listener_count: AtomicUsize,
}

impl ObservableRuntime {
    #[inline]
    const fn dependency_key(&self) -> DependencyKey {
        DependencyKey::new(self.source_id)
    }
}

impl SubscriptionOwner for ObservableRuntime {
    fn detach(&self, key: DependencyKey, token: SubscriptionToken) {
        if key == self.dependency_key() {
            self.routes.write().remove(&token);
        }
    }
}

/// Type-erased listener callback. The closure captures the
/// [`Observable<T>`]'s `Weak<ObservableInner<T>>` and reads the current
/// value (cloned) on each invocation, so the listener doesn't pin the
/// observable alive after the user drops their `Observable<T>` handle.
type ListenerCallback = dyn Fn() + Send + Sync;

/// RAII handle returned by [`Observable::subscribe_changes`] and
/// [`Observable::subscribe_and_snapshot`].
///
/// The subscription stays active for the lifetime of this handle. Dropping
/// it releases the only strong reference to the underlying callback, which
/// takes effect in two distinct steps:
///
/// 1. **Unsubscription is immediate.** The callback (and everything it
///    captured) is dropped right there, and the observable's stored `Weak`
///    can no longer upgrade, so no later write invokes it. There is no
///    window in which a released subscription still runs.
/// 2. **Slot reclamation is deferred.** The now-dangling `Weak` still
///    occupies an entry in the observable's listener vector until a
///    maintenance pass compacts it — either the next write that observes a
///    dead entry, or the next listener registration on that observable.
///
/// This type has no `Drop` impl and needs none: step 1 is a consequence of
/// the `Arc` strong count reaching zero, not of any teardown code here.
///
/// [`Observable::map`] and [`Observable::distinct_until_changed`] use the
/// same mechanism internally — the derived observable owns the source
/// `Subscription`, so dropping the derivation unsubscribes it from its
/// source.
///
/// Mirrors the lifetime semantics of Flutter's
/// `ChangeNotifier.removeListener` callback handle and Rx's `Subscription`.
#[must_use = "dropping the Subscription unsubscribes the callback"]
pub struct Subscription {
    _keep_alive: Arc<ListenerCallback>,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").finish_non_exhaustive()
    }
}

struct ObservableInner<T> {
    /// The actual value, protected by RwLock for thread-safe access.
    value: RwLock<T>,
    /// Per-subscriber notification routes and callback listeners.
    runtime: Arc<ObservableRuntime>,
    /// Type-erased anchors used to keep upstream pipeline pieces alive
    /// for as long as this observable exists. Used by [`Observable::map`]
    /// and [`Observable::distinct_until_changed`] to pin both the
    /// subscription on the source AND the source observable itself, so a
    /// chained expression like `source.map(...).distinct_until_changed()`
    /// keeps the intermediate map alive end-to-end.
    chain_anchors: RwLock<Vec<Arc<dyn Any + Send + Sync>>>,
}

impl<T> Observable<T> {
    /// Create new observable state with an initial value.
    pub fn new(value: T) -> Self {
        let runtime = Arc::new(ObservableRuntime {
            source_id: SourceId::new(),
            routes: RwLock::new(FxHashMap::default()),
            listeners: RwLock::new(Vec::new()),
            listener_count: AtomicUsize::new(0),
        });

        Self {
            inner: Arc::new(ObservableInner {
                value: RwLock::new(value),
                runtime,
                chain_anchors: RwLock::new(Vec::new()),
            }),
        }
    }

    /// Notify all subscribers and their windows' render loops.
    fn notify(&self) {
        let mut any_dead = false;
        {
            // Each route carries its own registry and dirty kind. Two scopes
            // can read one source from different windows or with different
            // invalidation costs without mutating publisher state.
            //
            // Redraw wakeup: each registry fires its own redraw signal
            // on its clean→dirty transition (idempotent via the
            // scheduler, ADR-008), so there is no observable-level
            // signal to ping here.
            //
            // Lock order: the routes READ lock is held across
            // marking. `DirtyRegistry`'s mark path takes only its own
            // internal locks and the scheduler's atomics — never an
            // observable lock — so no cycle. Dead routes are only
            // recorded here; compaction happens below so the WRITE lock
            // is never held while marking.
            let routes = self.inner.runtime.routes.read();
            for target in routes.values() {
                if target.is_alive() {
                    target.mark_dirty();
                } else {
                    any_dead = true;
                }
            }
        }

        if any_dead {
            // A window closed: drop its routes. Liveness is re-checked
            // under the write lock — a registry can die between the read
            // pass and here, and a fresh subscribe can land in between;
            // `retain` keeps exactly the routes that are live now.
            self.inner
                .runtime
                .routes
                .write()
                .retain(|_, target| target.is_alive());
        }

        self.notify_listeners();
    }

    /// Dispatch callback listeners. Snapshots the live `Weak` set into
    /// strong `Arc`s before invoking, so callbacks can call back into
    /// `set()` / `update()` on the same observable without deadlocking on
    /// the listeners lock. Dead `Weak` entries trigger a compaction pass.
    ///
    /// Per-write cost discipline (audit B6): the listener-free case —
    /// the overwhelming majority of observables — returns on one relaxed
    /// atomic load, before any lock. With listeners, the snapshot is
    /// taken under the READ lock (parallel writers don't serialize), and
    /// the WRITE lock is taken only when a dead `Weak` was observed
    /// during snapshotting, i.e. when compaction is actually needed —
    /// the same read-then-write-if-dead pattern as the dependency route map
    /// compaction in [`Self::notify`].
    ///
    /// Lock-order invariant: the listeners lock is a leaf — it is never
    /// held while acquiring a value lock. The snapshot below is taken and
    /// the guard dropped before any callback runs; callbacks are free to
    /// read or write observable values (including this one's).
    fn notify_listeners(&self) {
        if self.inner.runtime.listener_count.load(Ordering::Relaxed) == 0 {
            return;
        }

        let mut any_dead = false;
        let snapshot: Vec<Arc<ListenerCallback>> = {
            let guard = self.inner.runtime.listeners.read();
            let mut alive = Vec::with_capacity(guard.len());
            for weak in guard.iter() {
                match weak.upgrade() {
                    Some(strong) => alive.push(strong),
                    None => any_dead = true,
                }
            }
            alive
        };

        if any_dead {
            // Liveness is re-checked under the write lock — a listener
            // can drop between the snapshot and here, and a fresh
            // subscribe can land in between; `retain` keeps exactly the
            // entries that are live now.
            let mut guard = self.inner.runtime.listeners.write();
            guard.retain(|weak| weak.strong_count() > 0);
            self.inner
                .runtime
                .listener_count
                .store(guard.len(), Ordering::Relaxed);
        }

        for listener in snapshot {
            listener();
        }
    }

    /// Register a **payload-free** change signal — a callback invoked on every
    /// future write, with no access to the new value.
    ///
    /// Unlike [`Self::subscribe_changes`], this never clones the stored value:
    /// the stored [`ListenerCallback`] is already a `Fn()`, so the callback is
    /// stored directly and `notify_listeners` invokes it without touching the
    /// value lock. Per-write cost is therefore O(1) rather than O(clone(T)) —
    /// the right primitive for a listener that only needs to *invalidate* on
    /// change (mark-dirty, set a stale flag, wake a loop) on a high-frequency
    /// observable whose `T` is expensive to clone.
    ///
    /// Registration is linearized through the value read lock exactly as
    /// [`Self::subscribe_changes`] is, so no write committed after this call
    /// returns can be missed. The returned [`Subscription`] is an RAII handle;
    /// drop it to unsubscribe.
    ///
    /// The callback does not need to read `self`, so it does not pin the
    /// observable: once every strong `Observable<T>` handle is dropped there is
    /// no writer left to notify, and the listener storage lives in
    /// `ObservableInner` which those handles own.
    pub fn subscribe_signal<F>(&self, callback: F) -> Subscription
    where
        F: Fn() + Send + Sync + 'static,
    {
        // Hold the value read guard across registration so this listener is
        // ordered against writers — a write whose commit follows registration
        // acquires the value write guard only after this guard is released.
        let value = self.inner.value.read();
        let untyped: Arc<ListenerCallback> = Arc::new(callback);
        self.push_listener(&untyped);
        drop(value);
        Subscription {
            _keep_alive: untyped,
        }
    }

    /// Store one listener `Weak`, compacting released ones first.
    ///
    /// Compacting *here* — and not only in [`Self::notify_listeners`] — is
    /// what bounds the listener vector independently of write traffic. A
    /// dropped [`Subscription`] stops firing immediately, but its slot is
    /// only reclaimed by a maintenance pass; if writes were the sole
    /// maintenance point, a rarely-written source would grow one dead slot
    /// per subscribe/unsubscribe cycle forever. Registration is not a hot
    /// path (it already takes the write lock to push), so paying O(len) here
    /// to keep `len` at the live-listener count is strictly cheaper than
    /// paying it on every write.
    ///
    /// `strong_count() > 0` is the liveness test rather than `upgrade()`
    /// because no value is needed: a live [`Subscription`] holds the only
    /// strong reference, and this method's own `untyped` is strong on the
    /// caller's stack before it is downgraded, so a listener can never be
    /// compacted between construction and registration. A listener whose
    /// `Subscription` was dropped while an in-flight `notify_listeners`
    /// snapshot still holds it strong is merely retained one pass longer.
    fn push_listener(&self, untyped: &Arc<ListenerCallback>) {
        let mut guard = self.inner.runtime.listeners.write();
        guard.retain(|weak| weak.strong_count() > 0);
        guard.push(Arc::downgrade(untyped));
        // Mirror the count outside the lock — see the `listener_count`
        // field docs; updated before the guard drops so it equals `len()`.
        self.inner
            .runtime
            .listener_count
            .store(guard.len(), Ordering::Relaxed);
    }

    /// Number of listener slots currently stored (live plus
    /// dead-pending-compaction). Test introspection for the leak-shape
    /// assertions behind `push_listener`'s compaction contract.
    #[cfg(any(test, feature = "test-introspection"))]
    #[must_use]
    pub fn listener_slot_count(&self) -> usize {
        self.inner.runtime.listeners.read().len()
    }

    /// True when at least one exact dependency route has a live target.
    #[inline]
    pub fn is_bound(&self) -> bool {
        self.inner
            .runtime
            .routes
            .read()
            .values()
            .any(SubscriberTarget::is_alive)
    }

    /// Subscribed element ids (test introspection — see
    /// [`Self::subscriber_count`] for the production-facing metric).
    #[cfg(any(test, feature = "test-introspection"))]
    pub fn subscriber_ids(&self) -> Vec<ElementId> {
        self.inner
            .runtime
            .routes
            .read()
            .values()
            .map(SubscriberTarget::element_id)
            .collect()
    }

    /// Get the number of subscriber routes (for debugging/metrics).
    ///
    /// May transiently include routes whose registry has already been
    /// dropped — dead routes are compacted on the next notify.
    #[inline]
    pub fn subscriber_count(&self) -> usize {
        self.inner.runtime.routes.read().len()
    }

    /// Returns true if `self` and `other` are clones of the same
    /// underlying observable. Independently created observables are never
    /// equal even if their values match.
    #[must_use]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        Arc::ptr_eq(&a.inner, &b.inner)
    }
}

impl<T: Clone + Send + Sync + 'static> Observable<T> {
    /// Install one exact dependency route and snapshot the value in the same
    /// publisher linearization window.
    ///
    /// The value read guard remains held through route installation and the
    /// snapshot clone. A writer therefore either commits before this guard
    /// (and is visible in the snapshot) or after the route exists (and marks
    /// the subscriber dirty). It cannot disappear between the two.
    pub(crate) fn subscribe_dependency_and_snapshot(
        &self,
        target: SubscriberTarget,
    ) -> (T, DependencyLease) {
        self.subscribe_dependency_and_snapshot_impl(target, || {}, || {})
    }

    fn subscribe_dependency_and_snapshot_impl<AfterRead, BeforeInstall>(
        &self,
        target: SubscriberTarget,
        after_read_guard: AfterRead,
        immediately_preinstall: BeforeInstall,
    ) -> (T, DependencyLease)
    where
        AfterRead: FnOnce(),
        BeforeInstall: FnOnce(),
    {
        let value = self.inner.value.read();
        after_read_guard();

        let key = self.inner.runtime.dependency_key();
        let token = SubscriptionToken::new();
        immediately_preinstall();
        let replaced = self.inner.runtime.routes.write().insert(token, target);
        debug_assert!(
            replaced.is_none(),
            "process-unique subscription tokens must never replace a route"
        );

        // Construct the lease before cloning so an unwinding T::clone drops
        // the just-installed route instead of leaking it.
        let owner: Arc<dyn SubscriptionOwner> = self.inner.runtime.clone();
        let lease = DependencyLease::new(key, token, Arc::downgrade(&owner));
        let snapshot = value.clone();
        drop(value);
        (snapshot, lease)
    }

    #[cfg(test)]
    fn subscribe_dependency_and_snapshot_with_test_hooks<AfterRead, BeforeInstall>(
        &self,
        target: SubscriberTarget,
        after_read_guard: AfterRead,
        immediately_preinstall: BeforeInstall,
    ) -> (T, DependencyLease)
    where
        AfterRead: FnOnce(),
        BeforeInstall: FnOnce(),
    {
        self.subscribe_dependency_and_snapshot_impl(
            target,
            after_read_guard,
            immediately_preinstall,
        )
    }

    /// Transform this observable into a new one whose value is `f(source)`,
    /// recomputed on every write to the source.
    ///
    /// The mapped observable is independent — other code can record it as a
    /// transactional dependency or call [`subscribe_changes`] like any other
    /// `Observable<U>`. Internally it holds a [`Subscription`] to the source;
    /// dropping the mapped observable unsubscribes.
    ///
    /// `f` must be pure (no side effects) — it may run on any thread that
    /// writes the source.
    ///
    /// Mirrors Rx's `map`, Riverpod's `provider.select`, SwiftUI's
    /// `Publisher.map`.
    ///
    /// [`subscribe_changes`]: Self::subscribe_changes
    pub fn map<U, F>(&self, f: F) -> Observable<U>
    where
        U: Clone + PartialEq + Send + Sync + 'static,
        F: Fn(&T) -> U + Send + Sync + 'static,
    {
        // Hold the source's value read-lock across BOTH the initial compute
        // and the listener registration. Writers commit under the value
        // write-lock, so every source write either lands before this guard
        // (and is visible in the initial value) or commits after the
        // listener is registered (and is delivered through it). Computing
        // the initial value and subscribing as separate steps loses any
        // write landing in between — permanently, for one-shot sources
        // written during UI construction.
        let source_guard = self.inner.value.read();
        let mapped = Observable::new(f(&source_guard));
        // Hold the mapped inner via Weak inside the closure so the listener
        // doesn't form a strong cycle with the chain_anchors slot on the
        // mapped's own inner. When the last user-held `Observable<U>` is
        // dropped, the inner drops, chain_anchors drops, the subscription
        // Arc drops, and this closure dies.
        let weak_mapped = Arc::downgrade(&mapped.inner);
        // `subscribe_changes` must not be called while this guard is held:
        // when a writer is waiting, recursively acquiring a parking_lot
        // read lock may deadlock. The private helper deliberately does not
        // touch the value lock.
        let subscription = self.register_listener(move |source| {
            if let Some(inner) = weak_mapped.upgrade() {
                Observable { inner }.set(f(source));
            }
        });
        drop(source_guard);
        // Anchor the subscription AND a strong handle to the source so a
        // chained `source.map(...).distinct_until_changed()` keeps the
        // intermediate map alive end-to-end.
        mapped.attach(Arc::new(subscription));
        mapped.attach(Arc::new(self.clone()));
        mapped
    }

    /// Returns a new observable that drops writes whose value equals the
    /// previous value.
    ///
    /// Subscribers (both dependency edges and callback listeners via
    /// [`subscribe_changes`]) fire only when the new value differs from the
    /// last propagated one. Use to filter noisy sources where consecutive
    /// equal writes would trigger redundant work (autosave, redundant HTTP
    /// calls, etc.).
    ///
    /// Same `Subscription` teardown semantics as [`map`]: the wrapper
    /// observable owns the source subscription; dropping it unsubscribes.
    ///
    /// [`subscribe_changes`]: Self::subscribe_changes
    /// [`map`]: Self::map
    pub fn distinct_until_changed(&self) -> Observable<T>
    where
        T: PartialEq,
    {
        // The source's own `set()` already gates on PartialEq, but a chained
        // pipeline (e.g. `source.map(|x| x.field).distinct_until_changed()`)
        // can still emit equal writes because the mapped output isn't
        // gated. We add a second gate here on the wrapper itself.
        //
        // As in `map`, the source's value read-lock is held across the
        // initial read AND the listener registration so a concurrent write
        // is either visible in the initial value or delivered through the
        // listener — never lost in between.
        let source_guard = self.inner.value.read();
        let wrapped = Observable::new(source_guard.clone());
        let weak_wrapped = Arc::downgrade(&wrapped.inner);
        // As in `map`, register directly while the existing source read
        // guard is held; recursively acquiring another read guard can
        // deadlock behind a waiting writer.
        let subscription = self.register_listener(move |source| {
            if let Some(inner) = weak_wrapped.upgrade() {
                Observable { inner }.set(source.clone());
            }
        });
        drop(source_guard);
        wrapped.attach(Arc::new(subscription));
        wrapped.attach(Arc::new(self.clone()));
        wrapped
    }

    /// Internal helper used by [`map`] and [`distinct_until_changed`] to
    /// pin upstream pipeline pieces (the parent `Subscription`, plus a
    /// strong handle to the source observable) for as long as `self`
    /// exists.
    fn attach(&self, anchor: Arc<dyn Any + Send + Sync>) {
        self.inner.chain_anchors.write().push(anchor);
    }

    /// Register a callback for future change notifications from this
    /// observable.
    ///
    /// Use this to drive side effects from observable changes outside of the
    /// view tree — autosave, analytics, async kickoff, bridging to
    /// non-reactive subsystems. Inside a view, read through a transactional
    /// reactive scope so the framework owns the resulting dependency lease.
    ///
    /// Registration is linearized through the value lock. Every write whose
    /// commit follows this method's registration point is delivered. This
    /// method intentionally does not replay or return the current value. When
    /// a consumer needs one atomic binding made from initial state plus future
    /// changes, use [`Self::subscribe_and_snapshot`].
    ///
    /// The callback receives the latest value by reference. It runs
    /// synchronously on the notifying writer thread, **after** that writer's
    /// value has been committed to storage. Independent writer threads do not
    /// serialize their callbacks: invocations may overlap, and each invocation
    /// clones the latest stored value rather than preserving a per-commit event
    /// payload.
    ///
    /// Each invocation clones the current value out from under the value
    /// read lock before calling the callback. The clone is deliberate
    /// (audit B6 kept it): callbacks are allowed to re-enter `set()` /
    /// `update()` on the SAME observable — pinned by
    /// `subscribe_changes_handles_callback_writeback_without_deadlock` — which
    /// needs the value write lock, so dispatching a `&T` borrowed from
    /// the read guard would deadlock that documented pattern. Per-write
    /// listener cost is therefore O(clone(T)); keep `T` small for
    /// high-frequency observables with listeners attached.
    ///
    /// The returned [`Subscription`] is an RAII handle. Drop it to
    /// unsubscribe. Best practice: hold the handle in element state or a
    /// long-lived owner so it lives as long as the subscription should be
    /// active.
    ///
    /// Mirrors Flutter's `ChangeNotifier.addListener`, SwiftUI's
    /// `.onChange(of:)`, and Rx's `subscribe`.
    ///
    /// If the callback does not need the value — it only invalidates on change
    /// — use [`Self::subscribe_signal`] instead: it avoids the per-write clone.
    ///
    pub fn subscribe_changes<F>(&self, callback: F) -> Subscription
    where
        F: Fn(&T) + Send + Sync + 'static,
    {
        let value = self.inner.value.read();
        let subscription = self.register_listener(callback);
        drop(value);
        subscription
    }

    /// Atomically capture the current value and register for future writes.
    ///
    /// The returned snapshot and subscription form one linearized binding: a
    /// concurrent write cannot be absent from both the snapshot and future
    /// notifications. A writer that committed before the snapshot but had not
    /// yet notified listeners may also produce a redundant notification, so
    /// consumers should treat callbacks as invalidations carrying the latest
    /// value rather than as an exactly-once event stream. Consumers that
    /// initialize from the current value and then stay synchronized must use
    /// this method rather than splitting [`Self::peek`] and
    /// [`Self::subscribe_changes`] into two independently racing operations.
    ///
    /// Callback execution and teardown semantics are identical to
    /// [`Self::subscribe_changes`].
    #[must_use = "dropping the returned Subscription immediately unregisters the listener"]
    pub fn subscribe_and_snapshot<F>(&self, callback: F) -> (T, Subscription)
    where
        F: Fn(&T) + Send + Sync + 'static,
    {
        let value = self.inner.value.read();
        let snapshot = value.clone();
        let subscription = self.register_listener(callback);
        drop(value);
        (snapshot, subscription)
    }

    /// Construct and store one listener without acquiring the value lock.
    ///
    /// Callers must already hold a value read guard so registration is ordered
    /// against writers. `map` and `distinct_until_changed` use this directly
    /// because they already hold that guard; recursively taking another read
    /// lock could deadlock behind a waiting writer.
    fn register_listener<F>(&self, callback: F) -> Subscription
    where
        F: Fn(&T) + Send + Sync + 'static,
    {
        // The closure reads the latest value through a Weak<ObservableInner>
        // each invocation. This prevents the listener from keeping the
        // observable alive after the user drops their `Observable<T>` handle
        // — once all strong refs go, `upgrade()` returns None and the call
        // is a no-op until the listener itself is dropped.
        let weak_inner = Arc::downgrade(&self.inner);
        let untyped: Arc<ListenerCallback> = Arc::new(move || {
            if let Some(inner) = weak_inner.upgrade() {
                let value = inner.value.read().clone();
                callback(&value);
            }
        });

        self.push_listener(&untyped);

        Subscription {
            _keep_alive: untyped,
        }
    }
}

impl<T: Clone> Observable<T> {
    /// Get value without subscribing (for read-only access outside of build).
    ///
    /// Use this in event handlers or async tasks where you don't want to
    /// establish a dependency.
    #[inline]
    pub fn peek(&self) -> T {
        self.inner.value.read().clone()
    }
}

impl<T: Clone + Send + Sync + 'static> DependencySource for Observable<T> {
    type Output = T;

    #[inline]
    fn dependency_key(&self) -> DependencyKey {
        self.inner.runtime.dependency_key()
    }

    #[inline]
    fn snapshot(&self) -> Self::Output {
        self.peek()
    }

    #[inline]
    fn subscribe_dependency_and_snapshot(
        &self,
        target: SubscriberTarget,
    ) -> (Self::Output, DependencyLease) {
        Observable::subscribe_dependency_and_snapshot(self, target)
    }
}

impl<T: PartialEq> Observable<T> {
    #[inline]
    fn replace_if_changed(current: &mut T, value: T) -> bool {
        if *current == value {
            false
        } else {
            *current = value;
            true
        }
    }

    /// Set value, mark all subscribers dirty, and request redraw.
    ///
    /// Thread-safe: can be called from any thread.
    /// Only notifies if the value actually changed (via PartialEq).
    pub fn set(&self, value: T) {
        let changed = {
            let mut guard = self.inner.value.write();
            Self::replace_if_changed(&mut guard, value)
        };

        if changed {
            self.notify();
        }
    }

    /// Test seam that positively identifies writer contention: `hook` runs
    /// only after an initial non-blocking write acquisition failed and just
    /// before joining the blocking acquisition path.
    #[cfg(test)]
    fn set_with_write_contention_hook<F>(&self, value: T, hook: F)
    where
        F: FnOnce(),
    {
        let changed = if let Some(mut guard) = self.inner.value.try_write() {
            Self::replace_if_changed(&mut guard, value)
        } else {
            hook();
            let mut guard = self.inner.value.write();
            Self::replace_if_changed(&mut guard, value)
        };

        if changed {
            self.notify();
        }
    }
}

impl<T> Observable<T> {
    /// Update the value in-place and notify subscribers.
    ///
    /// Thread-safe: can be called from any thread.
    /// Always notifies (no equality check possible).
    pub fn update<F>(&self, f: F)
    where
        F: FnOnce(&mut T),
    {
        {
            let mut guard = self.inner.value.write();
            f(&mut *guard);
        }
        self.notify();
    }

    /// Replace the value and return the old value.
    ///
    /// Always notifies subscribers.
    pub fn replace(&self, value: T) -> T {
        let old = {
            let mut guard = self.inner.value.write();
            std::mem::replace(&mut *guard, value)
        };
        self.notify();
        old
    }
}

impl<T: Default> Observable<T> {
    /// Take the value, leaving Default in its place.
    ///
    /// Always notifies subscribers.
    pub fn take(&self) -> T {
        let value = {
            let mut guard = self.inner.value.write();
            std::mem::take(&mut *guard)
        };
        self.notify();
        value
    }
}

impl<T> Clone for Observable<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T: Default> Default for Observable<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc_counter::thread_snapshot;
    use crate::component::DirtyKind;
    use crate::reactive::DirtyRegistry;
    use crate::reactive::dependency::{DependencyCapture, DependencySet, SubscriberTarget};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    #[derive(Debug)]
    struct BlockingClone {
        value: u32,
        block_once: Arc<AtomicBool>,
        clone_entered: Arc<std::sync::Barrier>,
        release_clone: Arc<std::sync::Barrier>,
    }

    impl Clone for BlockingClone {
        fn clone(&self) -> Self {
            if self.block_once.swap(false, Ordering::AcqRel) {
                self.clone_entered.wait();
                self.release_clone.wait();
            }
            Self {
                value: self.value,
                block_once: Arc::clone(&self.block_once),
                clone_entered: Arc::clone(&self.clone_entered),
                release_clone: Arc::clone(&self.release_clone),
            }
        }
    }

    impl PartialEq for BlockingClone {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    struct PanickingClone {
        panic_once: Arc<AtomicBool>,
    }

    impl Clone for PanickingClone {
        fn clone(&self) -> Self {
            assert!(
                !self.panic_once.swap(false, Ordering::AcqRel),
                "intentional snapshot clone panic"
            );
            Self {
                panic_once: Arc::clone(&self.panic_once),
            }
        }
    }

    fn test_registry_and_channel() -> (Arc<DirtyRegistry>, RedrawSignal) {
        let (tx, _rx) = mpsc::channel(16);
        let clock = Arc::new(crate::animation::SystemAnimationClock)
            as Arc<dyn crate::animation::AnimationClock>;
        let scheduler = crate::scheduler::SchedulerBinding::new(clock, tx);
        let signal = scheduler.redraw_signal();
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal.clone()));
        (registry, signal)
    }

    fn target(id: ElementId, registry: &Arc<DirtyRegistry>, kind: DirtyKind) -> SubscriberTarget {
        SubscriberTarget::new(id, Arc::downgrade(registry), kind)
    }

    #[test]
    fn test_observable_new() {
        let obs = Observable::new(42);
        assert_eq!(obs.peek(), 42);
        assert!(!obs.is_bound());
        assert_eq!(obs.subscriber_count(), 0);
    }

    #[test]
    fn dependency_subscription_binds_and_snapshots() {
        let (registry, _redraw_signal) = test_registry_and_channel();
        let id = ElementId::new();
        let obs = Observable::new(42);

        assert!(!obs.is_bound());
        let (value, lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        assert_eq!(value, 42);
        assert!(obs.is_bound());
        assert_eq!(obs.subscriber_count(), 1);

        drop(lease);
        assert!(!obs.is_bound());
        assert_eq!(obs.subscriber_count(), 0);
    }

    #[test]
    fn dependency_capture_reads_observable_and_owns_its_exact_lease() {
        let obs = Observable::new(0_u32);
        let registry = Arc::new(DirtyRegistry::new());
        let id = ElementId::new();
        let mut committed = DependencySet::default();
        let subscriber = target(id, &registry, DirtyKind::Rebuild);

        let mut capture = DependencyCapture::new(&mut committed, subscriber);
        assert_eq!(capture.read(&obs), 0);
        capture.commit();

        assert_eq!(committed.len(), 1);
        assert_eq!(obs.subscriber_count(), 1);
        obs.set(1);
        assert!(registry.is_dirty(id));

        registry.drain();
        committed.clear();
        assert_eq!(obs.subscriber_count(), 0);
        obs.set(2);
        assert!(!registry.is_dirty(id));
    }

    #[test]
    fn test_observable_set_marks_dirty() {
        let (registry, _redraw_signal) = test_registry_and_channel();
        let id = ElementId::new();
        let obs = Observable::new(0);
        let (_snapshot, _lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));

        obs.set(100);

        assert!(registry.is_dirty(id));
    }

    #[test]
    fn test_observable_set_same_value_no_dirty() {
        let (registry, _redraw_signal) = test_registry_and_channel();
        let id = ElementId::new();
        let obs = Observable::new(42);
        let (_snapshot, _lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        registry.drain(); // Clear

        obs.set(42); // Same value

        assert!(!registry.has_dirty());
    }

    #[test]
    fn test_observable_update_always_notifies() {
        let (registry, _redraw_signal) = test_registry_and_channel();
        let id = ElementId::new();
        let obs = Observable::new(vec![1, 2, 3]);
        let (_snapshot, _lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        registry.drain(); // Clear

        obs.update(|v| v.push(4));

        assert!(registry.has_dirty());
        assert_eq!(obs.peek(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn test_observable_multi_subscriber() {
        let (registry, _redraw_signal) = test_registry_and_channel();

        let id1 = ElementId::new();
        let id2 = ElementId::new();
        let obs = Observable::new(0);
        let (_, _lease1) =
            obs.subscribe_dependency_and_snapshot(target(id1, &registry, DirtyKind::Rebuild));
        let (_, _lease2) =
            obs.subscribe_dependency_and_snapshot(target(id2, &registry, DirtyKind::Rebuild));

        assert_eq!(obs.subscriber_count(), 2);

        obs.set(100);

        let dirty = registry.drain();
        assert_eq!(dirty.len(), 2);
        assert!(dirty.contains(&id1));
        assert!(dirty.contains(&id2));
    }

    #[test]
    fn test_observable_thread_safety() {
        use std::thread;

        let obs = Observable::new(0);

        // Set from multiple threads
        let mut handles = vec![];
        for i in 0..10 {
            let obs_clone = obs.clone();
            handles.push(thread::spawn(move || {
                obs_clone.set(i);
            }));
        }

        for handle in handles {
            handle.join().unwrap();
        }

        // Value should be one of 0-9
        let final_value = obs.peek();
        assert!(final_value < 10);
    }

    #[test]
    fn test_observable_clone() {
        let obs1 = Observable::new(42);
        let obs2 = obs1.clone();

        obs2.update(|v| *v = 100);

        // Both point to same data
        assert_eq!(obs1.peek(), 100);
        assert_eq!(obs2.peek(), 100);
    }

    #[test]
    fn test_observable_replace() {
        let (registry, _redraw_signal) = test_registry_and_channel();
        let id = ElementId::new();
        let obs = Observable::new(42);
        let (_, _lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        registry.drain();

        let old = obs.replace(100);

        assert_eq!(old, 42);
        assert_eq!(obs.peek(), 100);
        assert!(registry.has_dirty());
    }

    #[test]
    fn test_observable_take() {
        let (registry, _redraw_signal) = test_registry_and_channel();
        let id = ElementId::new();
        let obs = Observable::new(vec![1, 2, 3]);
        let (_, _lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        registry.drain();

        let taken = obs.take();

        assert_eq!(taken, vec![1, 2, 3]);
        assert!(obs.peek().is_empty());
        assert!(registry.has_dirty());
    }

    #[test]
    fn dropping_exact_lease_stops_dirty_marks_and_redraws() {
        let (tx, mut rx) = mpsc::channel(16);
        let clock = Arc::new(crate::animation::SystemAnimationClock)
            as Arc<dyn crate::animation::AnimationClock>;
        let scheduler = crate::scheduler::SchedulerBinding::new(clock, tx);
        let signal = scheduler.redraw_signal();
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal.clone()));
        let id = ElementId::new();
        let obs = Observable::new(0);
        let (_, lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        drop(lease);

        obs.set(1);

        assert!(!registry.has_dirty());
        assert!(
            rx.try_recv().is_err(),
            "a detached exact route must not wake the render loop"
        );
    }

    #[test]
    fn dropping_older_same_target_lease_preserves_newer_route() {
        let obs = Observable::new(0_u32);
        let registry = Arc::new(DirtyRegistry::new());
        let id = ElementId::new();
        let (_, old_lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        let (_, new_lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));

        assert_eq!(obs.subscriber_count(), 2);
        drop(old_lease);
        assert_eq!(obs.subscriber_count(), 1);

        obs.set(1);
        assert!(registry.is_dirty(id));

        drop(new_lease);
        assert_eq!(obs.subscriber_count(), 0);
    }

    #[test]
    fn dirty_kind_is_owned_by_each_subscription_edge() {
        let obs = Observable::new(0_u32);
        let registry = Arc::new(DirtyRegistry::new());
        let rebuild_id = ElementId::new();
        let paint_id = ElementId::new();
        let (_, _rebuild_lease) = obs.subscribe_dependency_and_snapshot(target(
            rebuild_id,
            &registry,
            DirtyKind::Rebuild,
        ));
        let (_, _paint_lease) =
            obs.subscribe_dependency_and_snapshot(target(paint_id, &registry, DirtyKind::Paint));

        obs.set(1);

        let rebuild = registry.drain();
        let paint = registry.drain_paint_only();
        assert_eq!(rebuild, std::iter::once(rebuild_id).collect());
        assert_eq!(paint, std::iter::once(paint_id).collect());
    }

    #[test]
    fn dropping_one_window_lease_preserves_only_the_other_window() {
        let obs = Observable::new(0_u32);
        let registry_a = Arc::new(DirtyRegistry::new());
        let registry_b = Arc::new(DirtyRegistry::new());
        let id_a = ElementId::new();
        let id_b = ElementId::new();
        let (_, lease_a) =
            obs.subscribe_dependency_and_snapshot(target(id_a, &registry_a, DirtyKind::Rebuild));
        let (_, _lease_b) =
            obs.subscribe_dependency_and_snapshot(target(id_b, &registry_b, DirtyKind::Rebuild));

        drop(lease_a);
        obs.set(1);

        assert!(!registry_a.is_dirty(id_a));
        assert!(registry_b.is_dirty(id_b));
        assert_eq!(obs.subscriber_count(), 1);
    }

    #[test]
    fn one_write_fans_out_to_two_live_window_registries_with_exact_lanes() {
        let obs = Observable::new(0_u32);
        let registry_a = Arc::new(DirtyRegistry::new());
        let registry_b = Arc::new(DirtyRegistry::new());
        let id_a = ElementId::new();
        let id_b = ElementId::new();
        let (_, lease_a) =
            obs.subscribe_dependency_and_snapshot(target(id_a, &registry_a, DirtyKind::Rebuild));
        let (_, _lease_b) =
            obs.subscribe_dependency_and_snapshot(target(id_b, &registry_b, DirtyKind::Paint));

        obs.set(1);

        assert_eq!(registry_a.drain(), std::iter::once(id_a).collect());
        assert!(registry_a.drain_paint_only().is_empty());
        assert!(registry_b.drain().is_empty());
        assert_eq!(
            registry_b.drain_paint_only(),
            std::iter::once(id_b).collect()
        );

        drop(lease_a);
        obs.set(2);

        assert!(!registry_a.has_dirty());
        assert!(registry_a.drain_paint_only().is_empty());
        assert!(registry_b.drain().is_empty());
        assert_eq!(
            registry_b.drain_paint_only(),
            std::iter::once(id_b).collect()
        );
        assert_eq!(obs.subscriber_count(), 1);
    }

    #[test]
    fn dead_registry_routes_compact_without_affecting_exact_lease_drop() {
        let obs = Observable::new(0_u32);
        let dead_registry = Arc::new(DirtyRegistry::new());
        let live_registry = Arc::new(DirtyRegistry::new());
        let dead_id = ElementId::new();
        let live_id = ElementId::new();
        let (_, dead_lease) = obs.subscribe_dependency_and_snapshot(target(
            dead_id,
            &dead_registry,
            DirtyKind::Rebuild,
        ));
        let (_, _live_lease) = obs.subscribe_dependency_and_snapshot(target(
            live_id,
            &live_registry,
            DirtyKind::Rebuild,
        ));
        drop(dead_registry);

        obs.set(1);

        assert!(live_registry.is_dirty(live_id));
        assert_eq!(obs.subscriber_count(), 1);
        drop(dead_lease);
        assert_eq!(obs.subscriber_count(), 1);
    }

    #[test]
    fn snapshot_clone_panic_rolls_back_the_new_route() {
        let obs = Observable::new(PanickingClone {
            panic_once: Arc::new(AtomicBool::new(true)),
        });
        let registry = Arc::new(DirtyRegistry::new());
        let id = ElementId::new();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild))
        }));

        assert!(result.is_err());
        assert_eq!(obs.subscriber_count(), 0);

        let (_snapshot, lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        assert_eq!(obs.subscriber_count(), 1);
        drop(lease);
        assert_eq!(obs.subscriber_count(), 0);
    }

    #[test]
    fn concurrent_route_churn_and_writes_preserve_the_owned_route() {
        let obs = Observable::new(0_u64);
        let registry = Arc::new(DirtyRegistry::new());
        let stable_id = ElementId::new();
        let (_, _stable_lease) =
            obs.subscribe_dependency_and_snapshot(target(stable_id, &registry, DirtyKind::Rebuild));
        let start = Arc::new(std::sync::Barrier::new(3));

        let writer = {
            let obs = obs.clone();
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                for value in 1..=10_000 {
                    obs.set(value);
                }
            })
        };
        let churn = {
            let obs = obs.clone();
            let registry = Arc::clone(&registry);
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                let churn_id = ElementId::new();
                start.wait();
                for _ in 0..10_000 {
                    let (_, lease) = obs.subscribe_dependency_and_snapshot(target(
                        churn_id,
                        &registry,
                        DirtyKind::Paint,
                    ));
                    drop(lease);
                }
            })
        };

        start.wait();
        writer.join().expect("writer thread");
        churn.join().expect("subscription churn thread");

        assert_eq!(obs.subscriber_count(), 1);
        registry.drain();
        obs.set(u64::MAX);
        assert!(registry.is_dirty(stable_id));
    }

    #[test]
    fn route_notify_is_allocation_free_after_warmup() {
        let obs = Observable::new(0_u32);
        let registry = Arc::new(DirtyRegistry::new());
        let id = ElementId::new();
        let (_, _lease) =
            obs.subscribe_dependency_and_snapshot(target(id, &registry, DirtyKind::Rebuild));
        obs.set(1);

        let before = thread_snapshot();
        for value in 2..=1_001 {
            obs.set(value);
        }
        let delta = thread_snapshot().delta_since(before);

        assert!(registry.is_dirty(id));
        assert_eq!(delta.allocs, 0);
        assert_eq!(delta.deallocs, 0);
    }

    #[test]
    fn exact_edge_churn_is_allocation_free_after_warmup() {
        let obs = Observable::new(());
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = target(ElementId::new(), &registry, DirtyKind::Rebuild);

        let (_, warmup_lease) = obs.subscribe_dependency_and_snapshot(subscriber.clone());
        drop(warmup_lease);

        let before = thread_snapshot();
        for _ in 0..100_000 {
            let (_, lease) = obs.subscribe_dependency_and_snapshot(subscriber.clone());
            drop(lease);
        }
        let delta = thread_snapshot().delta_since(before);

        assert_eq!(obs.subscriber_count(), 0);
        assert_eq!(delta.allocs, 0);
        assert_eq!(delta.deallocs, 0);
    }

    /// Audit B6 — a `set` on an observable with zero listeners must not
    /// acquire the listeners lock at all. Pinned by holding the
    /// listeners WRITE lock from the test thread: a notify path that
    /// still touches the lock (read or write) blocks until the guard
    /// drops, so the writer thread can only finish within the deadline
    /// if it skipped the lock. Deterministic in the red direction (the
    /// old path provably blocks); the 2s deadline only bounds machine
    /// pauses in the green direction.
    #[test]
    fn zero_listener_set_does_not_touch_the_listeners_lock() {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        let obs = Observable::new(0_i32);
        let guard = obs.inner.runtime.listeners.write();

        let done = Arc::new(AtomicBool::new(false));
        let writer = {
            let obs = obs.clone();
            let done = Arc::clone(&done);
            std::thread::spawn(move || {
                obs.set(1);
                done.store(true, Ordering::Release);
            })
        };

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !done.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            done.load(Ordering::Acquire),
            "a zero-listener set must complete without touching the listeners lock"
        );
        drop(guard);
        writer.join().expect("writer thread");
        assert_eq!(obs.peek(), 1);
    }

    /// Audit B6 — the maintenance invariant behind the zero-listener
    /// fast path: `listener_count` mirrors the entry count (live + dead
    /// pending compaction) at every unlock, and an all-dead listener set
    /// compacts back to the lock-free zero path on the next write.
    #[test]
    fn listener_count_tracks_subscribe_and_compaction() {
        let obs = Observable::new(0_i32);
        let count = |o: &Observable<i32>| o.inner.runtime.listener_count.load(Ordering::Relaxed);

        assert_eq!(count(&obs), 0);
        let sub_a = obs.subscribe_changes(|_| {});
        assert_eq!(count(&obs), 1);
        let sub_b = obs.subscribe_changes(|_| {});
        assert_eq!(count(&obs), 2);

        // Dropping a subscription leaves a dead Weak entry until a
        // maintenance pass runs. Neither a write nor a registration happens
        // between the drop and this assert, so the count still tracks
        // ENTRIES rather than live listeners.
        drop(sub_a);
        assert_eq!(count(&obs), 2);
        obs.set(1);
        assert_eq!(count(&obs), 1, "dead entry must compact on notify");

        drop(sub_b);
        obs.set(2);
        assert_eq!(
            count(&obs),
            0,
            "an all-dead listener set must compact back to the lock-free zero path"
        );
    }

    /// The second maintenance point: registration compacts too, so listener
    /// slots stay bounded on a source that is **never written**.
    ///
    /// Writes are the only other compactor, so without registration-time
    /// compaction this loop grows the vector by one dead slot per iteration
    /// with nothing in the process ever able to reclaim them — the shape an
    /// app-lifetime config observable takes when UI scopes subscribe and
    /// unsubscribe across mounts.
    #[test]
    fn listener_slots_do_not_accumulate_without_writes() {
        let obs = Observable::new(0_i32);
        let held = obs.subscribe_changes(|_| {});

        for _ in 0..64 {
            let transient = obs.subscribe_changes(|_| {});
            drop(transient);
        }

        assert_eq!(
            obs.listener_slot_count(),
            2,
            "an unwritten source must not accumulate a slot per subscribe/unsubscribe cycle",
        );
        drop(held);
    }

    /// Same invariant one level up: `map` registers an internal listener, so
    /// creating and dropping derivations against an unwritten source must
    /// not accumulate slots either.
    #[test]
    fn map_create_drop_cycles_do_not_accumulate_listener_slots() {
        let source = Observable::new(1_i32);
        let live = source.map(|value| value * 2);

        for _ in 0..64 {
            let transient = source.map(|value| value + 1);
            assert_eq!(transient.peek(), 2);
            drop(transient);
        }

        assert_eq!(
            source.listener_slot_count(),
            2,
            "a dropped derivation's source slot must be reclaimed by the next registration",
        );
        source.set(3);
        assert_eq!(live.peek(), 6, "the surviving derivation must still track");
        assert_eq!(source.listener_slot_count(), 1);
    }

    #[test]
    fn subscribe_and_snapshot_does_not_lose_a_blocked_racing_write() {
        let clone_entered = Arc::new(std::sync::Barrier::new(2));
        let release_clone = Arc::new(std::sync::Barrier::new(2));
        let source = Observable::new(BlockingClone {
            value: 0,
            block_once: Arc::new(AtomicBool::new(true)),
            clone_entered: Arc::clone(&clone_entered),
            release_clone: Arc::clone(&release_clone),
        });
        let observed = Arc::new(AtomicU32::new(0));
        let observed_by_callback = Arc::clone(&observed);
        let (binding_tx, binding_rx) = std::sync::mpsc::channel();

        let subscriber = {
            let source = source.clone();
            std::thread::spawn(move || {
                let binding = source.subscribe_and_snapshot(move |value| {
                    observed_by_callback.store(value.value, Ordering::Release);
                });
                binding_tx.send(binding).unwrap();
            })
        };

        clone_entered.wait();
        let writer = {
            let source = source.clone();
            std::thread::spawn(move || {
                source.set(BlockingClone {
                    value: 1,
                    block_once: Arc::new(AtomicBool::new(false)),
                    clone_entered: Arc::new(std::sync::Barrier::new(1)),
                    release_clone: Arc::new(std::sync::Barrier::new(1)),
                });
            })
        };
        release_clone.wait();

        let (initial, subscription) = binding_rx.recv().unwrap();
        assert_eq!(initial.value, 0);
        writer.join().unwrap();
        assert_eq!(observed.load(Ordering::Acquire), 1);
        drop(subscription);
        subscriber.join().unwrap();
    }

    #[test]
    fn subscribe_changes_delivers_every_write_started_after_return() {
        let source = Observable::new(0_u32);
        let observed = Arc::new(AtomicU32::new(0));
        let sink = Arc::clone(&observed);
        let subscription = source.subscribe_changes(move |value| {
            sink.store(*value, Ordering::Release);
        });

        let writer = {
            let source = source.clone();
            std::thread::spawn(move || source.set(7))
        };
        writer.join().unwrap();

        assert_eq!(observed.load(Ordering::Acquire), 7);
        drop(subscription);
    }

    #[test]
    fn subscribe_changes_fires_on_write() {
        use parking_lot::Mutex;

        let obs = Observable::new(0i32);
        let captured: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let _sub = obs.subscribe_changes(move |v| captured_clone.lock().push(*v));

        obs.set(1);
        obs.set(2);
        obs.set(2); // PartialEq guard suppresses no-op write
        obs.set(3);

        assert_eq!(captured.lock().clone(), vec![1, 2, 3]);
    }

    #[test]
    fn subscribe_changes_drops_on_subscription_drop() {
        use parking_lot::Mutex;

        let obs = Observable::new(0i32);
        let captured: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let sub = obs.subscribe_changes(move |v| captured_clone.lock().push(*v));

        obs.set(1);
        drop(sub);
        obs.set(2);
        obs.set(3);

        assert_eq!(captured.lock().clone(), vec![1]);
    }

    #[test]
    fn subscribe_changes_handles_callback_writeback_without_deadlock() {
        // A callback that calls back into set() on the same observable must
        // not deadlock — the listeners lock is released before dispatch and
        // the value RwLock is released by the time notify() is invoked.
        use parking_lot::Mutex;

        let obs = Observable::new(0i32);
        let obs_clone = obs.clone();
        let history: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let history_clone = history.clone();
        let _sub = obs.subscribe_changes(move |v| {
            history_clone.lock().push(*v);
            // Re-enter set: must not deadlock and must reach the new value.
            if *v == 1 {
                obs_clone.set(2);
            }
        });

        obs.set(1);

        assert_eq!(history.lock().clone(), vec![1, 2]);
        assert_eq!(obs.peek(), 2);
    }

    #[test]
    fn subscribe_signal_notifies_without_cloning_unlike_subscribe_changes() {
        use std::sync::atomic::AtomicUsize;

        // Payload whose `Clone` bumps a shared counter, so the test can prove
        // exactly how many times the observable cloned its stored value. Its
        // `PartialEq` (on `tag`) lets `set` reach the notify path.
        #[derive(Default)]
        struct CloneCounted {
            tag: u32,
            clones: Arc<AtomicUsize>,
        }
        impl Clone for CloneCounted {
            fn clone(&self) -> Self {
                self.clones.fetch_add(1, Ordering::Relaxed);
                Self {
                    tag: self.tag,
                    clones: Arc::clone(&self.clones),
                }
            }
        }
        impl PartialEq for CloneCounted {
            fn eq(&self, other: &Self) -> bool {
                self.tag == other.tag
            }
        }

        // --- signal path: fires on writes, clones nothing ---
        let signal_clones = Arc::new(AtomicUsize::new(0));
        let signal_obs = Observable::new(CloneCounted {
            tag: 0,
            clones: Arc::clone(&signal_clones),
        });
        let fires = Arc::new(AtomicUsize::new(0));
        let fires_cb = Arc::clone(&fires);
        let signal_sub = signal_obs.subscribe_signal(move || {
            fires_cb.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(
            signal_clones.load(Ordering::Relaxed),
            0,
            "registering a signal must not clone the value"
        );

        signal_obs.update(|v| v.tag = 1);
        signal_obs.set(CloneCounted {
            tag: 2,
            clones: Arc::clone(&signal_clones),
        });

        assert_eq!(
            fires.load(Ordering::Relaxed),
            2,
            "signal must fire on both update() and set()"
        );
        assert_eq!(
            signal_clones.load(Ordering::Relaxed),
            0,
            "notifying a signal listener must not clone the value"
        );

        // --- change path: the SAME writes DO clone (pins the contrast) ---
        let change_clones = Arc::new(AtomicUsize::new(0));
        let change_obs = Observable::new(CloneCounted {
            tag: 0,
            clones: Arc::clone(&change_clones),
        });
        let change_sub = change_obs.subscribe_changes(|_| {});
        change_obs.update(|v| v.tag = 1);
        change_obs.set(CloneCounted {
            tag: 2,
            clones: Arc::clone(&change_clones),
        });
        assert!(
            change_clones.load(Ordering::Relaxed) >= 2,
            "subscribe_changes clones the value on every notify (one per write)"
        );

        drop(signal_sub);
        drop(change_sub);
    }

    #[test]
    fn subscribe_signal_drops_on_subscription_drop() {
        use std::sync::atomic::AtomicUsize;

        let obs = Observable::new(0i32);
        let fires = Arc::new(AtomicUsize::new(0));
        let fires_cb = Arc::clone(&fires);
        let sub = obs.subscribe_signal(move || {
            fires_cb.fetch_add(1, Ordering::Relaxed);
        });

        obs.set(1);
        drop(sub);
        obs.set(2);
        obs.set(3);

        assert_eq!(
            fires.load(Ordering::Relaxed),
            1,
            "a dropped signal subscription stops receiving notifications"
        );
    }

    #[test]
    fn subscribe_changes_drops_listener_when_observable_dropped() {
        use parking_lot::Mutex;

        let captured: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let sub = {
            let obs = Observable::new(0i32);
            let captured_clone = captured.clone();
            let sub = obs.subscribe_changes(move |v| captured_clone.lock().push(*v));
            obs.set(1);
            sub
            // obs dropped here. The Weak<ObservableInner> inside the listener
            // closure will fail to upgrade on any future call, but there are
            // no future calls because obs is gone.
        };

        // Subscription still alive; just nothing to listen to.
        assert_eq!(captured.lock().clone(), vec![1]);
        drop(sub);
    }

    #[test]
    fn map_propagates_source_writes() {
        use parking_lot::Mutex;

        let source = Observable::new(1i32);
        let doubled = source.map(|v| v * 2);

        let captured: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let _sub = doubled.subscribe_changes(move |v| captured_clone.lock().push(*v));

        source.set(5);
        source.set(10);

        assert_eq!(captured.lock().clone(), vec![10, 20]);
        assert_eq!(doubled.peek(), 20);
    }

    #[test]
    fn map_initial_value_computed_at_construction() {
        let source = Observable::new(7i32);
        let doubled = source.map(|v| v * 2);
        assert_eq!(doubled.peek(), 14);
    }

    #[test]
    fn map_drop_unsubscribes_from_source() {
        let source = Observable::new(0i32);
        let invocations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let invocations_clone = invocations.clone();

        {
            let _doubled = source.map(move |v| {
                invocations_clone.fetch_add(1, Ordering::SeqCst);
                v * 2
            });
            source.set(1);
            // mapping closure ran for initial + 1 write
            assert!(invocations.load(Ordering::SeqCst) >= 2);
        }
        let after_drop = invocations.load(Ordering::SeqCst);

        source.set(2);
        source.set(3);

        assert_eq!(
            invocations.load(Ordering::SeqCst),
            after_drop,
            "dropping the mapped observable must unsubscribe from source"
        );
    }

    #[test]
    fn distinct_until_changed_suppresses_equal_writes() {
        use parking_lot::Mutex;

        // The source already suppresses equal writes via PartialEq, so to
        // exercise distinct_until_changed we go through a `map` whose output
        // *can* be equal even when the source changed.
        let source = Observable::new(0i32);
        let dual_state = source.map(|v| v / 2);
        let distinct = dual_state.distinct_until_changed();

        let captured: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let _sub = distinct.subscribe_changes(move |v| captured_clone.lock().push(*v));

        source.set(0); // div2 = 0 — equal to initial, suppressed by source PartialEq
        source.set(1); // div2 = 0 — different source value, same mapped value, suppressed by distinct
        source.set(2); // div2 = 1 — propagates
        source.set(3); // div2 = 1 — suppressed by distinct
        source.set(4); // div2 = 2 — propagates

        assert_eq!(captured.lock().clone(), vec![1, 2]);
    }

    #[test]
    fn distinct_until_changed_propagates_changed_writes() {
        use parking_lot::Mutex;

        let source = Observable::new(0i32);
        let distinct = source.map(|v| v * 10).distinct_until_changed();

        let captured: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let _sub = distinct.subscribe_changes(move |v| captured_clone.lock().push(*v));

        source.set(1);
        source.set(2);
        source.set(3);

        assert_eq!(captured.lock().clone(), vec![10, 20, 30]);
    }

    #[test]
    fn distinct_until_changed_drop_unsubscribes_from_source() {
        let source = Observable::new(0i32);
        let propagations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let propagations_clone = propagations.clone();

        {
            let distinct = source.distinct_until_changed();
            let _sub = distinct.subscribe_changes(move |_| {
                propagations_clone.fetch_add(1, Ordering::SeqCst);
            });
            source.set(1);
            assert!(propagations.load(Ordering::SeqCst) >= 1);
        }
        let after_drop = propagations.load(Ordering::SeqCst);

        source.set(2);
        source.set(3);

        assert_eq!(
            propagations.load(Ordering::SeqCst),
            after_drop,
            "dropping the wrapper must unsubscribe from source"
        );
    }

    /// Race one `source.set(1)` against `build(source)` on another thread.
    ///
    /// The writer busy-waits on an atomic flag (not a futex) so both
    /// threads resume within nanoseconds of each other, then spins a
    /// per-iteration swept offset so the write's landing point scans
    /// across the construction window. Returns the post-construction
    /// value of the derived observable once the write has been published.
    fn race_write_against_construction<U: Clone>(
        iteration: usize,
        build: impl FnOnce(&Observable<u32>) -> Observable<U>,
    ) -> U {
        use std::sync::atomic::AtomicBool;

        let source = Observable::new(0u32);
        let go = Arc::new(AtomicBool::new(false));
        let writer = {
            let source = source.clone();
            let go = Arc::clone(&go);
            std::thread::spawn(move || {
                while !go.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                // Sweep the write across the construction window.
                for _ in 0..(iteration % 64) {
                    std::hint::spin_loop();
                }
                source.set(1);
            })
        };

        go.store(true, Ordering::Release);
        let derived = build(&source);
        writer.join().expect("writer thread");
        derived.peek()
    }

    #[test]
    fn map_does_not_lose_a_write_racing_construction() {
        // A write landing between map()'s initial read of the source and
        // its listener registration must still reach the mapped
        // observable. For one-shot sources (config loaded once by an async
        // task during UI construction) a write lost here is permanent
        // staleness. Looped: the interleaving is scheduler-dependent.
        for iteration in 0..2000 {
            let mapped =
                race_write_against_construction(iteration, |source| source.map(|v| v * 10));
            assert_eq!(
                mapped, 10,
                "a write racing map() construction must not be lost",
            );
        }
    }

    #[test]
    fn distinct_until_changed_does_not_lose_a_write_racing_construction() {
        // Same construction race as map(): the wrapper must observe a
        // write that lands between its initial read and its subscribe.
        for iteration in 0..2000 {
            let wrapped = race_write_against_construction(iteration, |source| {
                source.distinct_until_changed()
            });
            assert_eq!(
                wrapped, 1,
                "a write racing distinct_until_changed() construction must not be lost",
            );
        }
    }

    #[test]
    fn subscribe_and_snapshot_linearizes_with_concurrent_write() {
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;

        use crate::reactive::dependency::SubscriberTarget;

        let observable = Observable::new(0_u32);
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let (reader_locked_tx, reader_locked_rx) = sync_channel(0);
        let (release_reader_tx, release_reader_rx) = sync_channel(0);

        let reader = {
            let observable = observable.clone();
            std::thread::spawn(move || {
                observable.subscribe_dependency_and_snapshot_with_test_hooks(
                    target,
                    move || {
                        reader_locked_tx
                            .send(())
                            .expect("reader-lock rendezvous receiver dropped");
                        release_reader_rx
                            .recv()
                            .expect("reader release sender dropped");
                    },
                    || {},
                )
            })
        };

        reader_locked_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("reader must reach the hook while holding the value guard");
        let (writer_contended_tx, writer_contended_rx) = sync_channel(0);
        let writer = {
            let observable = observable.clone();
            std::thread::spawn(move || {
                // The cfg-test seam invokes this hook only after try_write
                // failed against a live read guard, immediately before the
                // writer joins the blocking write-lock path. This is a
                // positive contention rendezvous, not a scheduler-silence
                // inference.
                observable.set_with_write_contention_hook(1, move || {
                    writer_contended_tx
                        .send(())
                        .expect("writer-contention receiver dropped");
                });
            })
        };
        writer_contended_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("writer must attempt and fail try_write while the reader holds the guard");

        release_reader_tx
            .send(())
            .expect("blocked reader dropped before release");
        let (snapshot, lease) = reader.join().expect("reader thread panicked");
        writer.join().expect("writer thread panicked");

        assert_eq!(snapshot, 0, "reader linearized before the write");
        assert!(
            registry.is_dirty(subscriber),
            "an old snapshot must be paired with a later dirty mark"
        );
        drop(lease);

        let precommitted = Observable::new(0_u32);
        precommitted.set(1);
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let (snapshot, lease) =
            precommitted.subscribe_dependency_and_snapshot_with_test_hooks(target, || {}, || {});

        assert_eq!(snapshot, 1, "a pre-committed write must be in the snapshot");
        assert!(
            !registry.is_dirty(subscriber),
            "no later mark is required when the snapshot includes the write"
        );
        drop(lease);
    }

    #[test]
    fn clone_drop_install_cannot_lose_a_write_completed_at_preinstall_gate() {
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;

        use crate::reactive::dependency::SubscriberTarget;

        let observable = Observable::new(0_u32);
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let (preinstall_tx, preinstall_rx) = sync_channel(0);
        let (allow_install_tx, allow_install_rx) = sync_channel(0);

        let reader = {
            let observable = observable.clone();
            std::thread::spawn(move || {
                observable.subscribe_dependency_and_snapshot_with_test_hooks(
                    target,
                    || {},
                    move || {
                        preinstall_tx
                            .send(())
                            .expect("preinstall rendezvous receiver dropped");
                        allow_install_rx
                            .recv()
                            .expect("preinstall release sender dropped");
                    },
                )
            })
        };

        preinstall_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("reader must pause immediately before route installation");

        // If a broken implementation cloned the old value and dropped its
        // read guard before this gate, this try-write succeeds. The reader is
        // still blocked before route installation, so the full set(1)
        // commits and notifies an empty route table deterministically.
        let writer_completed_before_install = match observable.inner.value.try_write() {
            Some(probe) => {
                drop(probe);
                observable.set(1);
                true
            }
            None => false,
        };

        allow_install_tx
            .send(())
            .expect("preinstall reader dropped before release");
        let (snapshot, lease) = reader.join().expect("reader thread panicked");

        if !writer_completed_before_install {
            // The intended guard-through-install implementation prevents the
            // preinstall write. Complete the opposite linearization order
            // after the route exists so the same postcondition applies.
            observable.set(1);
        }
        assert!(
            snapshot == 1 || registry.is_dirty(subscriber),
            "every completed write is either included in the snapshot or produces a later mark"
        );
        drop(lease);
    }

    #[test]
    fn write_contention_hook_is_silent_without_a_failed_try_write() {
        let observable = Observable::new(0_u32);
        let hook_calls = Arc::new(AtomicUsize::new(0));
        let hook_calls_for_set = Arc::clone(&hook_calls);

        observable.set_with_write_contention_hook(1, move || {
            hook_calls_for_set.fetch_add(1, Ordering::SeqCst);
        });

        assert_eq!(observable.peek(), 1);
        assert_eq!(
            hook_calls.load(Ordering::SeqCst),
            0,
            "the hook is a failed-try_write witness, not a generic write hook"
        );
    }
}
