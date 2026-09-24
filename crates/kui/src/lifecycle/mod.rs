//! Widget lifecycle management for async-backed components.
//!
//! This module provides tools for managing element lifecycle with async operations:
//!
//! - [`MountContext`]: Context provided during mount for spawning async tasks
//! - [`CancellableTask`]: A spawned task with cooperative cancellation support
//! - [`TaskGroup`]: Supervision for named app/service tasks
//!
//! # Example
//!
//! ```ignore
//! impl Element for MyWidget {
//!     fn on_mount(&mut self, ctx: &mut MountContext) {
//!         // Spawn a background task that can close gracefully.
//!         self.task = Some(ctx.spawn_cancellable_with_token(|cancel| async move {
//!             loop {
//!                 tokio::select! {
//!                     _ = cancel.cancelled() => break,
//!                     _ = tokio::time::sleep(Duration::from_secs(1)) => {
//!                         // Update state...
//!                     }
//!                 }
//!             }
//!         }));
//!     }
//!
//!     fn on_unmount(&mut self, _ctx: &LifecycleContext) {
//!         // Task is automatically cancelled when dropped
//!         if let Some(task) = self.task.take() {
//!             task.cancel();
//!         }
//!     }
//! }
//! ```

use std::fmt::Display;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use tokio::task::JoinHandle;

use crate::animation::{Animation, AnimationExt, ListenerHandle};
use crate::component::{AnyElement, ComponentServices, OverlayProviderRegistry};
use crate::frame::{Activity, ControlFlow, FrameInfo, Lane};
use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;
use crate::scheduler::{FrameRegistration, RedrawSignal, SchedulerBinding};

mod cancellable;
mod runtime;
mod tasks;

pub use cancellable::CancellableTask;
pub use runtime::{RuntimeContext, SpawnOnDrop};
pub use tasks::{TaskGroup, TaskHandle, TaskOutcome, TaskReport, TaskShutdownReport};
pub use tokio_util::sync::CancellationToken;

/// Return a tokio handle suitable for synthesising a [`RuntimeContext`]
/// when no production runtime has been threaded in.
///
/// Inside `#[tokio::test]` (or any other ambient tokio scope) reuses
/// the current handle. Otherwise lazily builds a single per-process
/// multi-thread runtime and shares its handle across callers. Useful
/// for tests that construct kui-internal contexts directly (no
/// `ViewContainer` / no `Harness`) and need a real runtime but don't
/// want to manage one themselves.
#[doc(hidden)]
pub fn shared_test_runtime_handle() -> tokio::runtime::Handle {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return handle;
    }
    static TEST_RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    TEST_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to build shared kui test runtime")
        })
        .handle()
        .clone()
}

/// Context provided to elements during mount for async operations.
///
/// `MountContext` provides access to KUI's runtime context for spawning
/// background tasks and a channel to request re-renders when async state
/// changes.
pub struct MountContext {
    /// Runtime context for spawning tasks.
    runtime: RuntimeContext,
    /// Type-safe handle for requesting a re-render. See
    /// [[adr-008-unify-request-a-frame]] — the raw `mpsc::Sender<()>`
    /// it replaces exposed `.send().await`, which can block the frame
    /// loop when the bounded channel fills.
    redraw_signal: RedrawSignal,
    /// Per-window service handles. Always populated with at least a
    /// [`SchedulerBinding`]; future Phase 3/4 services arrive here
    /// without widening every constructor or call site.
    services: ComponentServices,
    /// Per-window dirty registry. `None` for legacy test fixtures that
    /// pre-date push-based notify; production paths always populate this
    /// via [`Self::with_dirty_registry`]. Required by
    /// [`Self::observe_animation`] to wire animator value-change
    /// listeners into the reconciler's dirty-marking pipe.
    dirty_registry: Option<Arc<DirtyRegistry>>,
    /// `ElementId` of the element currently receiving an `on_mount`
    /// call. Set by `Reconciler::mount_tree` before each element's
    /// callback fires and cleared afterward. `None` outside an
    /// `on_mount` callback and in legacy test fixtures that drive
    /// lifecycle directly.
    current_element_id: Option<ElementId>,
    /// Per-window overlay-provider registry (audit C-019). The
    /// framework lifecycle wrapper registers every mounted element
    /// whose `as_overlay_provider` projection is `Some`, so the
    /// container's overlay sync can resolve providers by id instead of
    /// walking the whole tree per frame. `None` only in legacy test
    /// fixtures that construct contexts directly; production paths
    /// attach it via [`Self::with_overlay_providers`], and retained
    /// clones (VirtualGrid layout-time mounts) inherit it.
    overlay_providers: Option<OverlayProviderRegistry>,
}

impl MountContext {
    /// Create a new mount context.
    ///
    /// # Arguments
    ///
    /// * `runtime` - Handle to the tokio runtime
    /// * `scheduler` - Per-window scheduler binding. The redraw signal
    ///   handed to async tasks is derived from this.
    #[inline]
    pub fn new(runtime: tokio::runtime::Handle, scheduler: Arc<SchedulerBinding>) -> Self {
        Self::with_runtime_context(RuntimeContext::new(runtime), scheduler)
    }

    /// Create a mount context from a KUI runtime context and a per-window
    /// scheduler binding.
    #[inline]
    pub fn with_runtime_context(runtime: RuntimeContext, scheduler: Arc<SchedulerBinding>) -> Self {
        let redraw_signal = scheduler.redraw_signal();
        let services = ComponentServices::new().with_scheduler(scheduler);
        Self {
            runtime,
            redraw_signal,
            services,
            dirty_registry: None,
            current_element_id: None,
            overlay_providers: None,
        }
    }

    /// Create a mount context with an existing runtime context and a fully
    /// populated [`ComponentServices`] bundle.
    ///
    /// # Panics
    ///
    /// Panics if `services` does not contain a [`SchedulerBinding`] — the
    /// redraw signal cannot be derived without one.
    #[inline]
    pub fn with_runtime_context_and_services(
        runtime: RuntimeContext,
        services: ComponentServices,
    ) -> Self {
        let redraw_signal = services
            .scheduler()
            .expect("MountContext requires a SchedulerBinding in its ComponentServices")
            .redraw_signal();
        Self {
            runtime,
            redraw_signal,
            services,
            dirty_registry: None,
            current_element_id: None,
            overlay_providers: None,
        }
    }

    /// Attach a [`DirtyRegistry`] so [`Self::observe_animation`] can
    /// wire animator value-change listeners into the reconciler's
    /// dirty-marking pipe. The registry is the same instance held by
    /// `ViewContainer` and `BuildContext`; consumers thread it through
    /// the chain so an element's animation listener can mark its own
    /// `ElementId` dirty without going through the legacy
    /// pull-based driver-registration shim.
    #[inline]
    #[must_use]
    pub fn with_dirty_registry(mut self, registry: Arc<DirtyRegistry>) -> Self {
        self.dirty_registry = Some(registry);
        self
    }

    /// Access the attached [`DirtyRegistry`] if one was supplied via
    /// [`Self::with_dirty_registry`]. Used internally by
    /// [`Self::observe_animation`]; consumers typically don't call
    /// this directly.
    #[inline]
    pub fn dirty_registry(&self) -> Option<&Arc<DirtyRegistry>> {
        self.dirty_registry.as_ref()
    }

    /// Attach the per-window [`OverlayProviderRegistry`] (audit C-019)
    /// so mount walks reached from this context register overlay
    /// providers for the container's registry-based overlay sync. The
    /// registry is the same instance held by `ViewContainer`; both
    /// per-frame mount contexts and the retained clones lazy containers
    /// keep for layout-time mounts carry it.
    #[inline]
    #[must_use]
    pub fn with_overlay_providers(mut self, registry: OverlayProviderRegistry) -> Self {
        self.overlay_providers = Some(registry);
        self
    }

    /// The attached [`OverlayProviderRegistry`], if any. Read by the
    /// framework lifecycle wrapper during `on_mount` dispatch.
    #[inline]
    pub fn overlay_providers(&self) -> Option<&OverlayProviderRegistry> {
        self.overlay_providers.as_ref()
    }

    /// Set the [`ElementId`] of the element about to receive an
    /// `on_mount` call. Called by `Reconciler::mount_tree` before each
    /// element's callback fires. Returns the previous id so the caller
    /// can restore it after the callback returns — preserving the
    /// invariant that `current_element_id` reflects the id of the
    /// element being mounted at the top of the recursion.
    #[inline]
    pub fn set_current_element_id(&mut self, id: Option<ElementId>) -> Option<ElementId> {
        std::mem::replace(&mut self.current_element_id, id)
    }

    /// `ElementId` of the element currently receiving an `on_mount`
    /// call. `None` outside an `on_mount` callback.
    #[inline]
    pub fn current_element_id(&self) -> Option<ElementId> {
        self.current_element_id
    }

    /// Register `f` to run on frames while the returned handle lives, with
    /// the element being mounted as its target on `lane`.
    ///
    /// Each firing reports that element as a `lane` target in the slot's
    /// [`FiredDemand`](crate::scheduler::FiredDemand). Transitional: nothing
    /// marks it on the window's dirty registry until
    /// [`SchedulerBinding::fire`] does (demand-api Task 5).
    ///
    /// `lane` and `activity` are required (ADR-047 rule 2); a registration
    /// without a lane does not compile. Registering is not demand, but a
    /// firing is. `f` returns [`ControlFlow::Continue`] to fire next slot,
    /// [`ControlFlow::WaitUntil`] to park until an instant, or
    /// [`ControlFlow::Break`] to pause. The handle's `resume` restarts the same
    /// closure. Outside `on_mount`, where there is no current element, the
    /// registration has no target.
    ///
    /// `f` must not own the window's binding, directly or through a
    /// [`RedrawSignal`] or a dirty registry: see [`SchedulerBinding::on_frame`].
    pub fn on_frame(
        &self,
        lane: Lane,
        activity: Activity,
        f: impl FnMut(&FrameInfo) -> ControlFlow + Send + 'static,
    ) -> FrameRegistration {
        self.scheduler()
            .on_frame(lane, activity, self.current_element_id, f)
    }

    /// Ask for an attributed relayout of `id` next slot (PERF-07). The layout
    /// pass walks `id` up to its nearest relayout boundary; this is never a
    /// full-tree relayout.
    pub fn request_layout(&self, id: ElementId) {
        self.scheduler().request_layout(id);
    }

    /// Mount `element` and all of its descendants through the framework's
    /// canonical lifecycle walk.
    ///
    /// Use this when an already-mounted element creates a fresh retained
    /// subtree outside normal reconciliation. The walk attributes each
    /// `on_mount` callback to that node's [`ElementId`], restores the caller's
    /// prior attribution afterward, and relies on the framework lifecycle
    /// wrapper to keep mounting one-shot per element instance.
    ///
    /// Returns the number of nodes visited.
    #[inline]
    pub fn mount_tree(&mut self, element: &mut dyn AnyElement) -> usize {
        crate::reconciler::Reconciler::mount_tree(element, self)
    }

    /// Subscribe `animation`'s value-change listener to dirty-mark the
    /// current element. Pair this with the `Arc<dyn Animation<T>>`
    /// produced by [`Tween::animate`](crate::animation::Tween::animate)
    /// or [`AnimationController::animation`](crate::animation::AnimationController::animation)
    /// to plug the controller's tick output into the reconciler's
    /// push-based redraw pipe. Returns the [`ListenerHandle`]; store it
    /// in an element field so the subscription survives across rebuilds
    /// (dropping the handle unregisters the listener).
    ///
    /// Returns `None` if the context lacks a `DirtyRegistry` or a
    /// current element id — the configuration we use in legacy unit
    /// tests that drive lifecycle directly without going through the
    /// reconciler. Production `on_mount` callbacks always get `Some`.
    pub fn observe_animation<T>(&self, animation: &Arc<dyn Animation<T>>) -> Option<ListenerHandle>
    where
        T: Send + Sync + 'static,
    {
        let id = self.current_element_id?;
        let registry = self.dirty_registry.as_ref()?.clone();
        // Use the animation-specific fast path that skips the
        // thread-local `current_transaction()` read. Animation listeners
        // never fire from inside a `with_animation { … }` scope, so the
        // transaction would always be `None` — the read is wasted work
        // on the per-tick hot path.
        Some(animation.add_listener(move || {
            registry.mark_dirty_animation(id);
        }))
    }

    /// Like [`Self::observe_animation`], but routes each per-tick dirty mark
    /// to the **paint-only** path ([`DirtyKind::Paint`]) rather than the
    /// rebuild path.
    ///
    /// Use this for animations whose value is consumed solely in `render()`
    /// (e.g. an opacity multiply) and never feeds layout or the view tree —
    /// the backing controller is created with `schedules_layout = false`. The
    /// reconciler then repaints the element from its retained primitive cache
    /// without re-running the view factory, reconcile, or layout. Routing such
    /// an animation through [`Self::observe_animation`] instead forces a full
    /// root-view-factory recompose every frame the controller advances, which
    /// is ruinous for *continuous* render-only animations (a pulse, a caret
    /// blink) that re-arm on every frame.
    ///
    /// Returns `None` under the same conditions as [`Self::observe_animation`]
    /// (the context lacks a `DirtyRegistry` or a current element id).
    ///
    /// [`DirtyKind`]: crate::component::DirtyKind
    pub fn observe_animation_paint<T>(
        &self,
        animation: &Arc<dyn Animation<T>>,
    ) -> Option<ListenerHandle>
    where
        T: Send + Sync + 'static,
    {
        let id = self.current_element_id?;
        let registry = self.dirty_registry.as_ref()?.clone();
        Some(animation.add_listener(move || {
            registry.mark_dirty_with_kind(id, crate::component::DirtyKind::Paint);
        }))
    }

    /// Get the tokio runtime handle.
    #[inline]
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        self.runtime.handle()
    }

    /// Get KUI's runtime context.
    ///
    /// Hold the returned reference (or clone it) to spawn tasks tied
    /// to this window. See the [`LifecycleContext`] type-level docs for
    /// the cancellation idioms that compose with this handle:
    /// [`CancellableTask`] held on the element,
    /// [`RuntimeContext::spawn_detached_on_drop`] for fire-and-forget
    /// cleanup, and `child_token()` + `tokio::select!` for long-lived
    /// work that needs to observe app shutdown.
    #[inline]
    pub fn runtime_context(&self) -> &RuntimeContext {
        &self.runtime
    }

    /// Clone the app-shutdown token for this context.
    #[inline]
    pub fn shutdown_token(&self) -> CancellationToken {
        self.runtime.shutdown_token()
    }

    /// Clone the runtime task group.
    #[inline]
    pub fn task_group(&self) -> TaskGroup {
        self.runtime.task_group()
    }

    /// Spawn a cancellable async task.
    ///
    /// The task will run until completion or until cancelled by dropping the
    /// future. Use this for simple loops that do not need async cleanup.
    /// Prefer [`Self::spawn_cancellable_with_token`] for open transports.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let task = ctx.spawn_cancellable(async move {
    ///     loop {
    ///         tokio::time::sleep(Duration::from_secs(1)).await;
    ///         // Refresh a snapshot...
    ///     }
    /// });
    /// ```
    pub fn spawn_cancellable<F>(&self, future: F) -> CancellableTask<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.runtime.spawn_cancellable(future)
    }

    /// Spawn a cancellable async task and pass it a cancellation token.
    ///
    /// Use this for long-lived operations such as WebSocket, MQTT, or gRPC
    /// streams where cancellation should close the protocol cleanly.
    pub fn spawn_cancellable_with_token<F, Fut>(&self, factory: F) -> CancellableTask<Fut::Output>
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future + Send + 'static,
        Fut::Output: Send + 'static,
    {
        self.runtime.spawn_cancellable_with_token(factory)
    }

    /// Spawn a fire-and-forget task (no cancellation handle).
    ///
    /// Use this when the caller will await or otherwise handle the returned
    /// [`JoinHandle`]. Use [`Self::spawn_logged`] for fire-and-forget tasks
    /// whose errors should be reported.
    pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.runtime.spawn(future)
    }

    /// Spawn blocking or CPU-heavy work on Tokio's blocking pool.
    pub fn spawn_blocking<F, R>(&self, function: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.runtime.spawn_blocking(function)
    }

    /// Spawn blocking work whose `Result` is logged and reported.
    pub fn spawn_blocking_logged<N, F, E>(&self, name: N, function: F) -> TaskHandle
    where
        N: Into<String>,
        F: FnOnce() -> Result<(), E> + Send + 'static,
        E: Display + Send + 'static,
    {
        self.runtime.spawn_blocking_logged(name, function)
    }

    /// Spawn a named task whose `Result` is logged and supervised.
    pub fn spawn_logged<N, F, E>(&self, name: N, future: F) -> TaskHandle
    where
        N: Into<String>,
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        self.runtime.spawn_logged(name, future)
    }

    /// Spawn a named long-lived service task.
    pub fn spawn_supervised<N, F, Fut, E>(&self, name: N, factory: F) -> TaskHandle
    where
        N: Into<String>,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        self.runtime.spawn_supervised(name, factory)
    }

    /// Request a re-render after async state update.
    ///
    /// This is a non-blocking operation that signals the UI to redraw.
    /// Safe to call from background tasks.
    #[inline]
    pub fn request_redraw(&self) {
        self.redraw_signal.notify();
    }

    /// Borrow the type-safe redraw signal. Async tasks hold a clone
    /// (`ctx.redraw().clone()`) and call `.notify()` whenever they
    /// produce work the UI should observe. See
    /// [[adr-008-unify-request-a-frame]] for the rationale; the prior
    /// `redraw_sender() -> mpsc::Sender<()>` exposed an `.await`able
    /// `send()` method that could block the frame loop.
    #[inline]
    pub fn redraw(&self) -> &RedrawSignal {
        &self.redraw_signal
    }

    /// Clone the per-window animation driver.
    ///
    /// # Panics
    ///
    /// Panics if the underlying [`ComponentServices`] bundle has no animation
    /// driver installed. All `MountContext` constructors install one, so this
    /// only fires if the bundle is replaced with [`Self::set_services`] (or
    /// equivalent) without populating an animation driver — a programming
    /// error rather than a recoverable state.
    /// The per-window [`SchedulerBinding`]. Returned as an `&Arc<…>` so
    /// callers can clone the binding without cloning the service bundle.
    ///
    /// All `MountContext` constructors install a scheduler; this panics
    /// only if the bundle is later replaced via [`Self::set_services`]
    /// with one that omits it.
    #[inline]
    pub fn scheduler(&self) -> &Arc<SchedulerBinding> {
        self.services
            .scheduler()
            .expect("MountContext was constructed without a scheduler binding")
    }

    /// The per-window service bundle attached to this context.
    #[inline]
    pub fn services(&self) -> &ComponentServices {
        &self.services
    }

    /// Replace the per-window service bundle.
    #[inline]
    pub fn set_services(&mut self, services: ComponentServices) {
        self.services = services;
    }
}

impl Clone for MountContext {
    fn clone(&self) -> Self {
        Self {
            runtime: self.runtime.clone(),
            redraw_signal: self.redraw_signal.clone(),
            services: self.services.clone(),
            dirty_registry: self.dirty_registry.clone(),
            current_element_id: self.current_element_id,
            overlay_providers: self.overlay_providers.clone(),
        }
    }
}

/// Context passed to all `Lifecycle` hooks except `on_mount` (which receives
/// the richer `MountContext`).
///
/// Carries the binding-owned frame timestamp so consumers that need
/// wall-clock-anchored state (gesture timestamps, caret blink, etc.) can
/// read a single coherent snapshot per frame without reaching for
/// `Instant::now()`. Animation values themselves no longer need this —
/// they arrive via controller listeners — but real-time input still
/// does.
///
/// Also carries a [`RuntimeContext`] so `on_unmount` and the
/// removal-transition hooks can spawn async cleanup tasks via the typed
/// `ctx.runtime()` path. The reconciler and view-host always supply
/// one; the framework also enters the runtime around the surrounding
/// dispatch so bare `tokio::spawn` works as a fallback. Prefer
/// `ctx.runtime()` for clarity.
///
/// # Cancellation pattern
///
/// `on_unmount` runs synchronously and must not block. Three idioms,
/// in priority order:
///
/// 1. Held [`CancellableTask`] (cancel-on-drop). Best for tracked
///    work — store the handle on the element, drop it in
///    `on_unmount` (or by `&mut self` replacement).
/// 2. [`SpawnOnDrop`] for fire-and-forget cleanup that should
///    outlive the element (graceful RPC close, telemetry flush).
///    Construct via [`RuntimeContext::spawn_detached_on_drop`].
/// 3. Explicit `ctx.runtime().spawn(...)` inside `on_unmount`.
///    For long-lived work, take `ctx.runtime().child_token()` and
///    `tokio::select!` on it so the spawned task observes app
///    shutdown.
///
/// Note: `animation_time` is only meaningful during frame-driven
/// dispatch (rebuild, layout, removal-transition pruning). During
/// reconciler `clear()` and other non-frame teardown paths it defaults
/// to `Instant::now()`; consumers should not rely on its value inside
/// `on_unmount`.
#[derive(Clone)]
pub struct LifecycleContext {
    animation_time: Instant,
    runtime: RuntimeContext,
    /// Per-window state storage, threaded through so unmount paths
    /// reached from this dispatch (retained-removal pruning, overlay
    /// teardown) can drop the unmounted elements' `use_state` slots.
    /// `ElementId`s are never recycled, so a teardown that skips this
    /// leaks the slots for the life of the process. Producers with a
    /// storage handle (`BuildContext::lifecycle_context`,
    /// `LayoutCtx::lifecycle_context`, `ViewContainer`) always attach
    /// it; `None` only in legacy test fixtures.
    state_storage: Option<Arc<parking_lot::RwLock<crate::state::StateStorage>>>,
}

impl std::fmt::Debug for LifecycleContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LifecycleContext")
            .field("animation_time", &self.animation_time)
            .field("runtime", &self.runtime)
            .field("has_state_storage", &self.state_storage.is_some())
            .finish()
    }
}

impl LifecycleContext {
    /// Build a lifecycle context anchored to `animation_time` carrying
    /// the runtime for async cleanup paths.
    ///
    /// Production lifecycle dispatch goes through the reconciler /
    /// view-host, which supplies the runtime. Tests that construct
    /// `LifecycleContext` directly build a [`RuntimeContext`] via
    /// [`RuntimeContext::new`].
    #[inline]
    pub const fn new(animation_time: Instant, runtime: RuntimeContext) -> Self {
        Self {
            animation_time,
            runtime,
            state_storage: None,
        }
    }

    /// Attach the per-window state storage so unmounts dispatched from
    /// this context clean up the removed elements' state slots. Every
    /// producer that owns or can reach the storage must call this —
    /// skipping it turns each unmount reached from the context into a
    /// permanent `StateStorage` leak.
    #[inline]
    #[must_use]
    pub fn with_state_storage(
        mut self,
        storage: Option<Arc<parking_lot::RwLock<crate::state::StateStorage>>>,
    ) -> Self {
        self.state_storage = storage;
        self
    }

    /// Binding-owned timestamp for the frame currently being processed.
    #[inline]
    pub const fn animation_time(&self) -> Instant {
        self.animation_time
    }

    /// The runtime context associated with this lifecycle dispatch.
    ///
    /// See the type-level docs for the cancellation patterns built
    /// on top of this handle.
    #[inline]
    pub const fn runtime(&self) -> &RuntimeContext {
        &self.runtime
    }

    /// The per-window state storage, if attached. Unmount helpers pass
    /// this to [`crate::reconciler::Reconciler::unmount_tree_with_cleanup`]
    /// so removed subtrees drop their `use_state` slots.
    #[inline]
    pub fn state_storage(&self) -> Option<&Arc<parking_lot::RwLock<crate::state::StateStorage>>> {
        self.state_storage.as_ref()
    }
}

#[cfg(test)]
mod tests;
