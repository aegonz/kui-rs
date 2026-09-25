//! View-level lifecycle hooks.
//!
//! kui exposes [`Lifecycle::on_mount`] / [`Lifecycle::on_unmount`] on the
//! **Element** trait. Custom elements use them directly. Typical view code,
//! which composes existing primitives via builder syntax, cannot easily hook
//! those events without dropping a layer.
//!
//! [`LifecycleScope`] wraps any [`View`] and attaches closures that fire when
//! the resulting element mounts / unmounts. It's the kui equivalent of
//! Flutter's [`StatefulWidget.initState`] / [`dispose`], usable directly on
//! any view via the [`ViewExt::on_mount`] / [`ViewExt::on_unmount`] modifiers.
//!
//! [`ViewExt::on_mount`]: crate::component::ViewExt::on_mount
//! [`ViewExt::on_unmount`]: crate::component::ViewExt::on_unmount
//! [`StatefulWidget.initState`]: https://api.flutter.dev/flutter/widgets/State/initState.html
//! [`dispose`]: https://api.flutter.dev/flutter/widgets/State/dispose.html
//!
//! Two related sugars live in the same wrapper:
//!
//! - [`ViewExt::task`](crate::component::ViewExt::task) — declarative
//!   async tasks. The closure is invoked once at mount time with a
//!   [`CancellationToken`]; the resulting future is supervised by the
//!   framework runtime and auto-cancelled when the element unmounts.
//!   SwiftUI's `.task { ... }` is the model.
//! - [`ViewExt::on_change`](crate::component::ViewExt::on_change) — bind
//!   an [`Observable`] subscription at mount time; the [`Subscription`]
//!   is dropped (and the callback unhooked) at unmount.
//!
//! All four hooks fire on the same element. Chaining
//! `.on_mount(...).task(...).on_change(...)` produces nested
//! [`LifecycleScope`] wrappers; each pass-through layer is cheap, but
//! configuring a single [`LifecycleScope`] via [`Self::task`] /
//! [`Self::on_change`] in code (rather than the modifier surface) is
//! preferred when several hooks share the same view.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::ViewExt;
//!
//! my_view
//!     .on_mount(|ctx| { /* spawn task, register subscription, ... */ })
//!     .on_unmount(|| { /* tear it down */ })
//! ```

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    AnyView, CommandProvider, Element, EventContext, EventHandler, EventOutcome, Focusable,
    InputEvent, Lifecycle, RebuildOutcome, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Flexibility, Rect, Size};
use crate::lifecycle::{CancellableTask, LifecycleContext, MountContext};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::state::{Observable, Subscription};

/// Closure type fired on element mount. Receives the framework's
/// [`MountContext`] so the handler can spawn tasks or access services.
pub type OnMountFn = Arc<dyn Fn(&mut MountContext) + Send + Sync + 'static>;

/// Closure type fired on element unmount. Receives a [`LifecycleContext`]
/// so handlers can reach the framework's runtime for async cleanup.
pub type OnUnmountFn = Arc<dyn Fn(&LifecycleContext) + Send + Sync + 'static>;

/// Factory for an element-owned async task. Called once at mount time
/// with a [`CancellationToken`]; the returned future is supervised by
/// the framework runtime and cancelled on unmount.
pub type TaskFactory = Arc<
    dyn Fn(CancellationToken) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
>;

/// Factory for an [`Observable`] subscription bound at mount time and
/// dropped at unmount. Each call returns a fresh [`Subscription`] —
/// the [`LifecycleScope`] element calls the factory once per mount.
pub type SubscriptionFactory = Arc<dyn Fn() -> Subscription + Send + Sync + 'static>;

/// View wrapper that attaches lifecycle hooks to a child view.
///
/// Constructed via [`ViewExt::on_mount`] / [`ViewExt::on_unmount`] /
/// [`ViewExt::task`] / [`ViewExt::on_change`].
///
/// [`ViewExt::on_mount`]: crate::component::ViewExt::on_mount
/// [`ViewExt::on_unmount`]: crate::component::ViewExt::on_unmount
/// [`ViewExt::task`]: crate::component::ViewExt::task
/// [`ViewExt::on_change`]: crate::component::ViewExt::on_change
pub struct LifecycleScope<V> {
    child: V,
    on_mount: Option<OnMountFn>,
    on_unmount: Option<OnUnmountFn>,
    tasks: Vec<TaskFactory>,
    subscriptions: Vec<SubscriptionFactory>,
}

impl<V> LifecycleScope<V> {
    /// Wrap a view with empty lifecycle hooks. Add hooks with the builder
    /// methods below.
    #[must_use]
    pub fn new(child: V) -> Self {
        Self {
            child,
            on_mount: None,
            on_unmount: None,
            tasks: Vec::new(),
            subscriptions: Vec::new(),
        }
    }

    /// Set the callback fired exactly once when the element mounts.
    #[must_use]
    pub fn on_mount<F>(mut self, f: F) -> Self
    where
        F: Fn(&mut MountContext) + Send + Sync + 'static,
    {
        self.on_mount = Some(Arc::new(f));
        self
    }

    /// Set the callback fired exactly once when the element unmounts.
    #[must_use]
    pub fn on_unmount<F>(mut self, f: F) -> Self
    where
        F: Fn(&LifecycleContext) + Send + Sync + 'static,
    {
        self.on_unmount = Some(Arc::new(f));
        self
    }

    /// Attach a supervised async task. The factory is invoked once at
    /// mount time with a [`CancellationToken`]; the returned future is
    /// spawned on the framework runtime via
    /// [`MountContext::spawn_cancellable_with_token`] and the resulting
    /// [`CancellableTask`] is held on the element so the task is
    /// cancelled when the element unmounts.
    ///
    /// Multiple `.task(...)` calls compose: each registered task spawns
    /// independently at mount and each unmounts independently.
    #[must_use]
    pub fn task<F, Fut>(mut self, factory: F) -> Self
    where
        F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let factory: TaskFactory = Arc::new(move |token| Box::pin(factory(token)));
        self.tasks.push(factory);
        self
    }

    /// Subscribe to changes on an [`Observable`] at mount time. The
    /// subscription is dropped (callback unhooked) at unmount via the
    /// `#[must_use]` RAII semantics of [`Subscription`].
    ///
    /// The callback fires synchronously on the writer thread per
    /// [`Observable::subscribe_changes`]; for UI-side reactions, prefer
    /// reading the observable through
    /// [`ReactiveContext::read`](crate::reactive::ReactiveContext::read) inside
    /// a [`Reactive`](super::Reactive) scope and relying on the dirty-registry
    /// rebuild path. Consumers that
    /// need initial state and future changes as one atomic binding must use
    /// [`Observable::subscribe_and_snapshot`].
    /// `.on_change` is for side effects (auto-save, derived storage,
    /// telemetry) that should not gate the view's render.
    #[must_use]
    pub fn on_change<T, F>(mut self, observable: Observable<T>, callback: F) -> Self
    where
        T: Clone + Send + Sync + 'static,
        F: Fn(&T) + Send + Sync + 'static,
    {
        let callback: Arc<dyn Fn(&T) + Send + Sync + 'static> = Arc::new(callback);
        let factory: SubscriptionFactory = Arc::new(move || {
            let cb = callback.clone();
            observable.subscribe_changes(move |value| cb(value))
        });
        self.subscriptions.push(factory);
        self
    }
}

impl<V: View + 'static> View for LifecycleScope<V> {
    type Element = LifecycleScopeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        LifecycleScopeElement {
            element_id: ElementId::new(),
            child: vec![self.child.build_any(ctx)],
            child_bounds: Rect::ZERO,
            dirty: DirtyFlags::needs_rebuild(),
            on_mount: self.on_mount.clone(),
            on_unmount: self.on_unmount.clone(),
            task_factories: self.tasks.clone(),
            subscription_factories: self.subscriptions.clone(),
            spawned_tasks: Vec::new(),
            active_subscriptions: Vec::new(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        // Update closures: rebuild with the View's latest closures (e.g. if
        // they capture state that changed between rebuilds). on_mount has
        // already fired by now (element is mounted); updating it is
        // effectively a no-op for the common case but the right semantics for
        // potential remounts.
        element.on_mount = self.on_mount.clone();
        element.on_unmount = self.on_unmount.clone();
        // task / on_change factories are bound at mount; we still refresh
        // the factory slots so a remount (e.g. after a key swap) picks up
        // the latest closure. Already-spawned tasks and active subscriptions
        // are left running — their cancellation/teardown is on_unmount.
        element.task_factories = self.tasks.clone();
        element.subscription_factories = self.subscriptions.clone();

        let child = element
            .child
            .first_mut()
            .expect("LifecycleScopeElement is built with one child slot");

        // Route the child through the reconciler's child-slot protocol
        // (audit C-003 sweep / C-006): dirty-skip for clean children,
        // current-element / slot-counter bookkeeping so use_state and
        // subscriptions attach to the child, and honest outcome
        // forwarding instead of the legacy-bool StructureChanged
        // escalation.
        let (outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, child.as_mut(), ctx);
        let outcome = if type_matched {
            outcome
        } else {
            // Type mismatch (shouldn't happen — V is fixed — but handle
            // defensively). The old node is consumed HERE and no later
            // host walk sees it, so it must go through the blessed deep
            // teardown (state slots, subscriptions, on_unmount) — same
            // as WatchElement's replace path.
            let mut new_child = self.child.build_any(ctx);
            let _ = Reconciler::reconcile_any(&self.child, new_child.as_mut(), ctx);
            let mut old = std::mem::replace(child, new_child);
            let lifecycle_ctx = ctx.lifecycle_context();
            Reconciler::unmount_tree_with_cleanup(
                old.as_mut(),
                ctx.state_storage(),
                lifecycle_ctx.runtime(),
            );
            RebuildOutcome::StructureChanged
        };

        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`LifecycleScope`].
///
/// Pure single-child wrapper that fires the user's lifecycle closures from its
/// own mount / unmount hooks. Layout, render, events, and accessibility all
/// pass through to the child.
pub struct LifecycleScopeElement {
    element_id: ElementId,
    child: Vec<ElementNode>,
    child_bounds: Rect,
    dirty: DirtyFlags,
    on_mount: Option<OnMountFn>,
    on_unmount: Option<OnUnmountFn>,
    /// Factory closures registered via [`LifecycleScope::task`]. Each one
    /// produces a fresh [`Future`] when invoked; the framework supervises
    /// the resulting [`CancellableTask`] via `spawned_tasks`.
    task_factories: Vec<TaskFactory>,
    /// Factory closures registered via [`LifecycleScope::on_change`].
    /// Each one creates a fresh [`Subscription`] when invoked; the
    /// element holds the returned subscription handles in
    /// `active_subscriptions`.
    subscription_factories: Vec<SubscriptionFactory>,
    /// Tasks currently spawned by this element. Cleared on unmount —
    /// `CancellableTask::Drop` signals cancellation.
    spawned_tasks: Vec<CancellableTask<()>>,
    /// Active observable subscriptions held by this element. Cleared on
    /// unmount — `Subscription::Drop` unhooks the callback.
    active_subscriptions: Vec<Subscription>,
}

impl LifecycleScopeElement {
    fn child_node(&self) -> Option<&ElementNode> {
        self.child.first()
    }

    fn child_node_mut(&mut self) -> Option<&mut ElementNode> {
        self.child.first_mut()
    }
}

impl Element for LifecycleScopeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass pass-through: measure the one child under the incoming
        // constraints (owner caches it) and record its LOCAL bounds at the
        // origin.
        let Some(child) = self.child.first_mut() else {
            self.child_bounds = Rect::ZERO;
            return constraints.constrain(Size::ZERO);
        };
        let size = ctx.layout_child(child, constraints, true);
        self.child_bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if let Some(child) = self.child_node() {
            child.render(ctx, size);
        }
    }

    fn children(&self) -> &[ElementNode] {
        &self.child
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.child
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        if self.child.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&self.child_bounds)
        }
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn flexibility(&self) -> Flexibility {
        self.child_node()
            .map_or(Flexibility::default(), |child| child.flexibility())
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }
}

impl Lifecycle for LifecycleScopeElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        if let Some(cb) = &self.on_mount {
            cb(ctx);
        }
        // Spawn registered tasks. Each factory produces a fresh future
        // bound to a child cancellation token, supervised by the
        // framework runtime. The returned `CancellableTask`s are
        // held on this element so dropping them on unmount auto-cancels.
        for factory in &self.task_factories {
            let factory = factory.clone();
            let task = ctx.spawn_cancellable_with_token(move |cancel| (factory)(cancel));
            self.spawned_tasks.push(task);
        }
        // Bind observable subscriptions. The `Subscription` is RAII —
        // its keep-alive `Arc` lives on this element and is dropped on
        // unmount.
        for factory in &self.subscription_factories {
            self.active_subscriptions.push((factory)());
        }
    }

    fn on_unmount(&mut self, ctx: &LifecycleContext) {
        if let Some(cb) = &self.on_unmount {
            cb(ctx);
        }
        // Tasks auto-cancel via `CancellableTask::Drop`; subscriptions
        // auto-unhook via `Subscription::Drop`. Clearing the Vecs makes
        // the teardown order deterministic and explicit.
        self.spawned_tasks.clear();
        self.active_subscriptions.clear();
    }
}

impl EventHandler for LifecycleScopeElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Some(child) = self.child_node_mut() {
            child.on_event(event, ctx, bounds)
        } else {
            EventOutcome::ignored()
        }
    }
}

impl Focusable for LifecycleScopeElement {
    fn focus_behavior(&self) -> crate::interaction::FocusBehavior {
        self.child_node()
            .map_or(crate::interaction::FocusBehavior::none(), |child| {
                child.focus_behavior()
            })
    }

    fn focus_restore_policy(&self) -> crate::interaction::FocusRestorePolicy {
        self.child_node()
            .map_or(crate::interaction::FocusRestorePolicy::Clear, |child| {
                child.focus_restore_policy()
            })
    }
}

impl CommandProvider for LifecycleScopeElement {
    fn scene_scope_id(&self) -> Option<crate::scene::SceneId> {
        self.child_node().and_then(|child| child.scene_scope_id())
    }

    fn scene_activation_id(&self) -> Option<crate::scene::SceneId> {
        self.child_node()
            .and_then(|child| child.scene_activation_id())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use parking_lot::RwLock;

    use super::*;
    use crate::component::primitives::TextView;
    use crate::component::traits::AnyElement;
    use crate::environment::Environment;
    use crate::reactive::DirtyRegistry;
    use crate::state::StateStorage;

    fn test_context(
        env: &Environment,
    ) -> (
        BuildContext<'_>,
        Arc<DirtyRegistry>,
        Arc<RwLock<StateStorage>>,
        crate::scheduler::RedrawSignal,
    ) {
        let h = crate::test_redraw::test_redraw_harness();
        let signal = h.signal.clone();
        (
            BuildContext::with_state_support(
                env,
                h.registry.clone(),
                h.storage.clone(),
                signal.clone(),
            ),
            h.registry,
            h.storage,
            signal,
        )
    }

    fn test_mount_context() -> (MountContext, Arc<crate::app::wake::WakeSlot>) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let handle = runtime.handle().clone();
        std::mem::forget(runtime);
        let h = crate::test_redraw::test_redraw_harness();
        (MountContext::new(handle, h.scheduler), h.wake)
    }

    #[test]
    fn on_mount_fires_once_on_first_build() {
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);
        let (mut mount_ctx, _rx) = test_mount_context();

        let mount_count = Arc::new(AtomicUsize::new(0));
        let mount_count_clone = mount_count.clone();

        let scope = LifecycleScope::new(TextView::new("hello")).on_mount(move |_ctx| {
            mount_count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = scope.build(&mut ctx);

        assert_eq!(mount_count.load(Ordering::SeqCst), 0);
        Lifecycle::on_mount(&mut element, &mut mount_ctx);
        assert_eq!(mount_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn on_unmount_fires_when_element_is_unmounted() {
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);

        let unmount_count = Arc::new(AtomicUsize::new(0));
        let unmount_count_clone = unmount_count.clone();

        let scope = LifecycleScope::new(TextView::new("hello")).on_unmount(move |_ctx| {
            unmount_count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = scope.build(&mut ctx);

        assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let lifecycle_ctx = LifecycleContext::new(
            std::time::Instant::now(),
            crate::lifecycle::RuntimeContext::new(runtime.handle().clone()),
        );
        Lifecycle::on_unmount(&mut element, &lifecycle_ctx);
        assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn on_mount_receives_mount_context() {
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);
        let (mut mount_ctx, rx) = test_mount_context();

        let scope = LifecycleScope::new(TextView::new("hello")).on_mount(|ctx| {
            ctx.request_redraw(crate::frame::Lane::Rebuild);
        });
        let mut element = scope.build(&mut ctx);

        Lifecycle::on_mount(&mut element, &mut mount_ctx);
        // request_redraw signals the wake slot; assert it was signalled.
        assert!(
            !rx.take().is_empty(),
            "on_mount should have requested redraw"
        );
    }

    #[test]
    fn children_expose_child_element_for_framework_walks() {
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);

        let scope = LifecycleScope::new(TextView::new("hello"));
        let element = scope.build(&mut ctx);

        // children() must return the child slice so the framework's
        // recursive mount/unmount walk reaches it.
        assert_eq!(Element::children(&element).len(), 1);
    }

    #[test]
    fn rebuild_preserves_child_and_updates_closures() {
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);

        let scope_a = LifecycleScope::new(TextView::new("a"));
        let mut element = scope_a.build(&mut ctx);
        let original_id = AnyElement::element_id(&element);

        let scope_b = LifecycleScope::new(TextView::new("b"));
        let _changed = scope_b.rebuild(&mut element, &mut ctx);

        // element_id is stable across rebuild
        assert_eq!(AnyElement::element_id(&element), original_id);
        // still has one child
        assert_eq!(Element::children(&element).len(), 1);
    }

    #[test]
    fn task_spawns_at_mount_and_cancels_at_unmount() {
        // Verify the .task wiring end-to-end: the factory's future runs
        // after mount, and an `on_unmount` drops the CancellableTask
        // which signals the cancel token. We use a CountDownLatch-style
        // tokio::sync::Notify to observe the future actually executing
        // and a separate Notify to observe cancellation.
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);
        let (mut mount_ctx, _rx) = test_mount_context();

        let started = Arc::new(tokio::sync::Notify::new());
        let cancelled_flag = Arc::new(AtomicUsize::new(0));

        let started_for_task = started.clone();
        let cancelled_for_task = cancelled_flag.clone();
        let scope = LifecycleScope::new(TextView::new("hello")).task(move |cancel| {
            let started = started_for_task.clone();
            let cancelled_flag = cancelled_for_task.clone();
            async move {
                started.notify_one();
                cancel.cancelled().await;
                cancelled_flag.fetch_add(1, Ordering::SeqCst);
            }
        });

        let mut element = scope.build(&mut ctx);
        Lifecycle::on_mount(&mut element, &mut mount_ctx);

        // Wait for the future to actually start so we know the runtime
        // spawned it. Block on a thread-local runtime to avoid hanging
        // the test if something is wired wrong.
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(1), started.notified())
                .await
                .expect("task future never started after mount");
        });

        // Trigger unmount and confirm the cancel side fires.
        let cleanup_runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let lifecycle_ctx = LifecycleContext::new(
            std::time::Instant::now(),
            crate::lifecycle::RuntimeContext::new(cleanup_runtime.handle().clone()),
        );
        Lifecycle::on_unmount(&mut element, &lifecycle_ctx);

        // Cancellation is observable from the parent runtime that
        // actually executed the task. Yield until the cancellation
        // branch runs (bounded by timeout).
        runtime.block_on(async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while cancelled_flag.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
        assert_eq!(
            cancelled_flag.load(Ordering::SeqCst),
            1,
            "task did not observe cancellation after unmount"
        );
    }

    #[test]
    fn on_change_subscribes_at_mount_and_unhooks_at_unmount() {
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);
        let (mut mount_ctx, _rx) = test_mount_context();

        let counter = Observable::new(0_u32);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();

        let scope = LifecycleScope::new(TextView::new("hello")).on_change(
            counter.clone(),
            move |new_value| {
                calls_clone.fetch_add(*new_value as usize, Ordering::SeqCst);
            },
        );
        let mut element = scope.build(&mut ctx);

        // Pre-mount writes are NOT observed — subscription is bound at mount.
        counter.set(1);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        Lifecycle::on_mount(&mut element, &mut mount_ctx);

        // Post-mount writes fire the callback synchronously.
        counter.set(5);
        assert_eq!(calls.load(Ordering::SeqCst), 5);

        counter.set(7);
        assert_eq!(calls.load(Ordering::SeqCst), 12);

        // Unmount drops the Subscription -> no further callbacks.
        let cleanup_runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let lifecycle_ctx = LifecycleContext::new(
            std::time::Instant::now(),
            crate::lifecycle::RuntimeContext::new(cleanup_runtime.handle().clone()),
        );
        Lifecycle::on_unmount(&mut element, &lifecycle_ctx);

        counter.set(100);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            12,
            "callback fired after unmount"
        );
    }

    #[test]
    fn multiple_tasks_and_subscriptions_compose() {
        // Two .task and two .on_change registrations on the same
        // LifecycleScope all activate at mount.
        let env = Environment::new();
        let (mut ctx, _registry, _storage, _tx) = test_context(&env);
        let (mut mount_ctx, _rx) = test_mount_context();

        let first_started = Arc::new(tokio::sync::Notify::new());
        let second_started = Arc::new(tokio::sync::Notify::new());
        let first_started_handle = first_started.clone();
        let second_started_handle = second_started.clone();

        let first_obs = Observable::new(0_u32);
        let second_obs = Observable::new(0_u32);
        let first_obs_calls = Arc::new(AtomicUsize::new(0));
        let second_obs_calls = Arc::new(AtomicUsize::new(0));
        let first_obs_calls_handle = first_obs_calls.clone();
        let second_obs_calls_handle = second_obs_calls.clone();

        let scope = LifecycleScope::new(TextView::new("hello"))
            .task(move |_| {
                let n = first_started_handle.clone();
                async move {
                    n.notify_one();
                    std::future::pending::<()>().await;
                }
            })
            .task(move |_| {
                let n = second_started_handle.clone();
                async move {
                    n.notify_one();
                    std::future::pending::<()>().await;
                }
            })
            .on_change(first_obs.clone(), move |_| {
                first_obs_calls_handle.fetch_add(1, Ordering::SeqCst);
            })
            .on_change(second_obs.clone(), move |_| {
                second_obs_calls_handle.fetch_add(1, Ordering::SeqCst);
            });

        let mut element = scope.build(&mut ctx);
        Lifecycle::on_mount(&mut element, &mut mount_ctx);

        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(1), first_started.notified())
                .await
                .expect("first task never started");
            tokio::time::timeout(std::time::Duration::from_secs(1), second_started.notified())
                .await
                .expect("second task never started");
        });

        first_obs.set(1);
        second_obs.set(1);
        second_obs.set(2);
        assert_eq!(first_obs_calls.load(Ordering::SeqCst), 1);
        assert_eq!(second_obs_calls.load(Ordering::SeqCst), 2);
    }

    // --- Audit C-003 (wrapper sweep) / C-006 fixtures ----------------
    // Dirty-tracked probe leaf with honest RebuildOutcome reporting and
    // build-context element-id capture (see memo.rs tests for the
    // rationale — same defect class, same pins).

    #[derive(Debug, Clone)]
    struct OutcomeProbeView {
        value: i32,
        rebuild_count: Arc<AtomicUsize>,
        rebuild_ids: Arc<parking_lot::Mutex<Vec<Option<crate::interaction::ElementId>>>>,
    }

    impl OutcomeProbeView {
        fn new(value: i32) -> Self {
            Self {
                value,
                rebuild_count: Arc::new(AtomicUsize::new(0)),
                rebuild_ids: Arc::new(parking_lot::Mutex::new(Vec::new())),
            }
        }

        fn with_shared(&self, value: i32) -> Self {
            Self {
                value,
                rebuild_count: self.rebuild_count.clone(),
                rebuild_ids: self.rebuild_ids.clone(),
            }
        }
    }

    struct OutcomeProbeElement {
        id: crate::interaction::ElementId,
        value: i32,
        dirty: crate::component::dirty::DirtyFlags,
    }

    impl crate::component::traits::Element for OutcomeProbeElement {
        fn layout(
            &mut self,
            _constraints: crate::layout::BoxConstraints,
            _ctx: &mut crate::component::LayoutCtx,
        ) -> crate::layout::Size {
            crate::layout::Size::ZERO
        }

        fn render(&self, _ctx: &mut crate::render::RenderContext, _size: crate::layout::Size) {}

        fn element_id(&self) -> crate::interaction::ElementId {
            self.id
        }

        fn dirty_flags(&self) -> crate::component::dirty::DirtyFlags {
            self.dirty
        }

        fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::dirty::DirtyFlags> {
            Some(&mut self.dirty)
        }
    }

    impl View for OutcomeProbeView {
        type Element = OutcomeProbeElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            OutcomeProbeElement {
                id: crate::interaction::ElementId::new(),
                value: self.value,
                dirty: crate::component::dirty::DirtyFlags::needs_rebuild(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.rebuild_outcome(element, ctx).any_change()
        }

        fn rebuild_outcome(
            &self,
            element: &mut Self::Element,
            ctx: &mut BuildContext,
        ) -> crate::component::traits::RebuildOutcome {
            self.rebuild_count.fetch_add(1, Ordering::SeqCst);
            self.rebuild_ids.lock().push(ctx.current_element_id());
            if element.value != self.value {
                element.value = self.value;
                crate::component::traits::RebuildOutcome::ContentChanged
            } else {
                crate::component::traits::RebuildOutcome::NoChange
            }
        }
    }

    fn clear_child_dirty(element: &mut LifecycleScopeElement) {
        element
            .child
            .first_mut()
            .and_then(|child| child.dirty_flags_mut())
            .expect("probe child is dirty-tracked")
            .clear_all();
    }

    /// Audit C-006: a content-only child change must surface as
    /// ContentChanged, not the legacy-bool StructureChanged escalation
    /// that voids the ADR-021 topology caches.
    #[test]
    fn scope_forwards_content_only_child_outcome() {
        let env = Environment::new();
        let (mut ctx, _reg, _store, _sig) = test_context(&env);

        let probe = OutcomeProbeView::new(1);
        let mut element = LifecycleScope::new(probe.clone()).build(&mut ctx);
        clear_child_dirty(&mut element);

        // A reactive mark lands on the child (dirty-path index), and the
        // fresh view carries new content.
        element
            .child
            .first_mut()
            .and_then(|child| child.dirty_flags_mut())
            .unwrap()
            .mark_rebuild();

        let outcome =
            LifecycleScope::new(probe.with_shared(2)).rebuild_outcome(&mut element, &mut ctx);
        assert_eq!(
            outcome,
            crate::component::traits::RebuildOutcome::ContentChanged,
            "content-only child change must not escalate to StructureChanged \
             (audit C-006)"
        );
    }

    /// Audit C-003 sweep: a clean dirty-tracked child must dirty-skip —
    /// the old direct `rebuild_any` bypass rebuilt it on every scope
    /// rebuild.
    #[test]
    fn scope_dirty_skips_clean_child() {
        let env = Environment::new();
        let (mut ctx, _reg, _store, _sig) = test_context(&env);

        let probe = OutcomeProbeView::new(1);
        let count = probe.rebuild_count.clone();
        let mut element = LifecycleScope::new(probe.clone()).build(&mut ctx);
        clear_child_dirty(&mut element);

        let _ = LifecycleScope::new(probe.with_shared(1)).rebuild(&mut element, &mut ctx);
        assert_eq!(
            count.load(Ordering::SeqCst),
            0,
            "a clean dirty-tracked child must dirty-skip through the \
             reconciler instead of being unconditionally rebuilt"
        );
    }

    /// Audit C-003 sweep: the child rebuild must run under the CHILD's
    /// element id so use_state slots and subscriptions attach correctly.
    #[test]
    fn scope_rebuilds_child_under_child_element_id() {
        let env = Environment::new();
        let (mut ctx, _reg, _store, _sig) = test_context(&env);

        let probe = OutcomeProbeView::new(1);
        let ids = probe.rebuild_ids.clone();
        let mut element = LifecycleScope::new(probe.clone()).build(&mut ctx);
        let child_id = element.child.first().unwrap().as_ref().element_id();
        clear_child_dirty(&mut element);
        element
            .child
            .first_mut()
            .and_then(|child| child.dirty_flags_mut())
            .unwrap()
            .mark_rebuild();

        // Drive through the reconciler as production does — this points
        // the context at the SCOPE element first.
        let (_, matched) = crate::reconciler::Reconciler::reconcile_any_with_outcome(
            &LifecycleScope::new(probe.with_shared(2)),
            &mut element,
            &mut ctx,
        );
        assert!(matched);

        assert_eq!(
            ids.lock().last().copied().flatten(),
            Some(child_id),
            "child rebuild must run under the child element id (audit C-003)"
        );
    }
}
