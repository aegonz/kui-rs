//! `GeometryReader`: a closure-style layout container that exposes its own
//! resolved size (and safe-area insets) to its child builder.
//!
//! Mirrors SwiftUI's `GeometryReader`. Use it when a child needs to know how
//! much room it actually got — for example to size a custom canvas to its
//! parent, or to layout against the available viewport without first
//! rendering at a guess and then re-rendering.
//!
//! # Identity model
//!
//! On each layout pass `GeometryReader` resolves the proposal to a concrete
//! size, hands a [`GeometryProxy`] to the user-supplied builder, and
//! reconciles the returned view against the previously built child. As long
//! as the builder returns the same view *type* across calls, the child's
//! retained element (state, focus, animation) is preserved across resize.
//! When the type changes, the previous element is unmounted just like any
//! other reconciliation.
//!
//! # Sizing
//!
//! `GeometryReader` is greedy: it expands to fill the proposed size on both
//! axes, exactly like SwiftUI's behavior. A fully-unconstrained proposal
//! collapses to zero — wrap with `.frame_size`/`.expand` if you need
//! deterministic content size in that case.

use std::sync::Arc;

use parking_lot::RwLock;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, EdgeInsets, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reactive::DirtyRegistry;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::scheduler::RedrawSignal;
use crate::state::StateStorage;

/// Snapshot of geometry information passed to a [`GeometryReader`] builder.
///
/// Future fields will include the frame in window/global coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GeometryProxy {
    /// The size the parent allocated to the `GeometryReader`.
    pub size: Size,
    /// Safe-area insets in effect at this position. Read from
    /// [`LayoutCtx::safe_area_insets`]. Defaults to [`EdgeInsets::ZERO`]
    /// until window code (host title bars / system UI) populates the root
    /// context.
    pub safe_area_insets: EdgeInsets,
}

impl GeometryProxy {
    /// Convenience constructor for plain sizes.
    #[inline]
    pub const fn new(size: Size) -> Self {
        Self {
            size,
            safe_area_insets: EdgeInsets::ZERO,
        }
    }
}

type Builder = Arc<dyn Fn(GeometryProxy) -> Box<dyn AnyView> + Send + Sync>;

/// View wrapper that builds its child lazily once the resolved size is known.
pub struct GeometryReader {
    builder: Builder,
}

impl GeometryReader {
    /// Create a `GeometryReader` whose child is produced by `f`.
    ///
    /// `f` must be deterministic in the proxy: given the same
    /// [`GeometryProxy`], it must return a view of the same type.
    /// Returning a different type is allowed but unmounts and rebuilds
    /// the child, which can lose state.
    #[inline]
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(GeometryProxy) -> Box<dyn AnyView> + Send + Sync + 'static,
    {
        Self {
            builder: Arc::new(f),
        }
    }
}

impl Clone for GeometryReader {
    fn clone(&self) -> Self {
        Self {
            builder: Arc::clone(&self.builder),
        }
    }
}

impl std::fmt::Debug for GeometryReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeometryReader").finish_non_exhaustive()
    }
}

impl View for GeometryReader {
    type Element = GeometryReaderElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        GeometryReaderElement {
            id: ElementId::new(),
            builder: Arc::clone(&self.builder),
            child: None,
            child_bounds: Rect::ZERO,
            cached_proxy: None,
            cached_size: Size::ZERO,
            mount_ctx: None,
            state_storage: ctx.state_storage().cloned(),
            dirty_registry: ctx.dirty_registry().cloned(),
            redraw_signal: ctx.redraw_signal().cloned(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        // Refresh the layout-time state-support cache in case the parent's
        // BuildContext threading changed (the LazyVStack pattern).
        element.state_storage = ctx.state_storage().cloned();
        element.dirty_registry = ctx.dirty_registry().cloned();
        element.redraw_signal = ctx.redraw_signal().cloned();

        let builder_changed = !Arc::ptr_eq(&element.builder, &self.builder);
        if builder_changed {
            element.builder = Arc::clone(&self.builder);
            // The new builder may produce a different view for the same
            // proxy, so force the next layout to rebuild.
            element.cached_proxy = None;
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        builder_changed
    }
}

/// Element backing [`GeometryReader`].
pub struct GeometryReaderElement {
    id: ElementId,
    builder: Builder,
    child: Option<ElementNode>,
    child_bounds: Rect,
    cached_proxy: Option<GeometryProxy>,
    cached_size: Size,
    /// Mount context retained while this element is live (`Some`
    /// between `on_mount` and `on_unmount`, doubling as the mounted
    /// flag). The child is built during LAYOUT — after the
    /// reconciler's post-rebuild mount walk has passed — so
    /// `ensure_child_for` deep-mounts fresh subtrees itself via
    /// [`Reconciler::mount_tree`] with this context (audit A10; the
    /// LazyVStack A2 pattern). Without it, tickers and subscriptions
    /// in layout-built subtrees never start until the next structural
    /// rebuild's mount walk.
    mount_ctx: Option<MountContext>,
    /// State plumbing captured at build/rebuild so the layout-time child
    /// builder can construct a [`BuildContext::with_state_support`] —
    /// stateful children (`use_state`, observable reads, interactive
    /// composites) require it; a bare `BuildContext::new` panics on
    /// `use_state` and silently freezes subscriptions (audit C-024; the
    /// LazyVStack / VirtualGrid pattern).
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
    redraw_signal: Option<RedrawSignal>,
    dirty: DirtyFlags,
}

impl GeometryReaderElement {
    /// Most recent proxy passed to the builder, if a layout pass has run.
    #[inline]
    pub fn cached_proxy(&self) -> Option<GeometryProxy> {
        self.cached_proxy
    }

    fn ensure_child_for(&mut self, proxy: GeometryProxy, ctx: &mut LayoutCtx) {
        // Children are real subtrees (`use_state`, observable reads,
        // interactive composites), so promote the bare `BuildContext` to
        // `with_state_support` whenever the parent supplied the plumbing at
        // build/rebuild time — the LazyVStack / VirtualGrid layout-time
        // builder pattern (audit C-024). The environment is the SCOPED
        // layout env: since audit C-023 the env-scoping wrappers thread
        // their scope through the layout walk, so `ctx.environment()`
        // carries ancestor styling/theme/policy scopes here.
        let env = ctx.environment();
        let mut build_ctx = match (
            self.state_storage.as_ref(),
            self.dirty_registry.as_ref(),
            self.redraw_signal.as_ref(),
        ) {
            (Some(storage), Some(registry), Some(signal)) => BuildContext::with_state_support(
                env,
                registry.clone(),
                storage.clone(),
                signal.clone(),
            ),
            _ => BuildContext::new(env),
        };
        // Thread the per-window runtime + services from the layout context
        // so nested build-time lifecycle work runs against the production
        // runtime instead of the shared test fallback.
        build_ctx.set_runtime_context(ctx.runtime_context().cloned());
        build_ctx.consume_reconcile_outcomes_in_layout();
        if let Some(services) = ctx.services() {
            build_ctx.set_services(services.clone());
        }
        let view: Box<dyn AnyView> = (self.builder)(proxy);

        match self.child.as_mut() {
            Some(existing) => {
                // We only get here when the proxy (or builder) changed, so
                // the fresh views must reach every descendant: force the
                // retained subtree dirty first — dirty-skip would otherwise
                // swallow them — then reconcile through the reconciler's
                // child-slot protocol, which performs the current-element /
                // slot-counter bookkeeping the old raw `rebuild_any` bypass
                // skipped (audit C-024; the Memo / LifecycleScope C-003
                // pattern). `use_state` slots and subscriptions acquired
                // during the rebuild attach to the CHILD's id, not ours.
                Reconciler::mark_tree_dirty(existing.as_element_mut());
                let (_outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
                    view.as_ref(),
                    existing.as_mut(),
                    &mut build_ctx,
                );
                if !type_matched {
                    // Type mismatch — swap in the freshly built replacement,
                    // then deep-unmount the old subtree through the blessed
                    // walk (depth-first on_unmount + state-slot drop +
                    // observable unsubscribe per node). `ElementId`s never
                    // recycle, so a wholesale drop would leak the subtree's
                    // subscriptions and storage bookkeeping for the life of
                    // the process.
                    let mut old = std::mem::replace(existing, view.build_any(&mut build_ctx));
                    let lifecycle_ctx = ctx.lifecycle_context();
                    Reconciler::unmount_tree_with_cleanup(
                        old.as_mut(),
                        lifecycle_ctx.state_storage(),
                        lifecycle_ctx.runtime(),
                    );
                    // Built while live: the reconciler's mount walk has
                    // already passed, so deep-mount the replacement now
                    // (tickers, subscriptions, pointer sessions register
                    // in nested on_mounts) — audit A10.
                    if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                        Reconciler::mount_tree(existing.as_mut(), mount_ctx);
                    }
                }
            }
            None => {
                let mut node = view.build_any(&mut build_ctx);
                // Same A10 deep-mount for the INITIAL child: it is also
                // built during layout, after the mount walk reached the
                // (then childless) reader.
                if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                    Reconciler::mount_tree(node.as_mut(), mount_ctx);
                }
                self.child = Some(node);
            }
        }
        self.cached_proxy = Some(proxy);
    }
}

impl Element for GeometryReaderElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // GeometryReader is greedy: it consumes the proposal in full (zero on
        // any unbounded axis, matching the old `to_finite(0.0)`).
        let size = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                0.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                0.0
            },
        );

        let proxy = GeometryProxy {
            size,
            safe_area_insets: ctx.safe_area_insets(),
        };

        let needs_rebuild = self.cached_proxy != Some(proxy) || self.child.is_none();
        if needs_rebuild {
            self.ensure_child_for(proxy, ctx);
        }

        // Lay out the child at the resolved size (the owner caches it), then
        // record its LOCAL bounds (folded in from the old `layout_children`).
        if let Some(child) = self.child.as_mut() {
            let _ = ctx.layout_child(child, BoxConstraints::tight(size), true);
        }
        self.child_bounds = Rect::new(Point::ZERO, size);

        self.cached_size = size;
        self.dirty.needs_layout = false;
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if let Some(child) = self.child.as_ref() {
            child.render(ctx, size);
        }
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

    fn children(&self) -> &[ElementNode] {
        self.child.as_slice()
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        self.child.as_mut_slice()
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        if self.child.is_some() {
            std::slice::from_ref(&self.child_bounds)
        } else {
            &[]
        }
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for GeometryReaderElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        // Retain the context so children built after this point can be
        // deep-mounted the moment they are built — the child is built
        // during layout, AFTER the reconciler's mount walk (audit A10).
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.mount_ctx = None;
    }
}

impl EventHandler for GeometryReaderElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Some(child) = self.child.as_mut() {
            child.on_event(event, ctx, bounds)
        } else {
            EventOutcome::ignored()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::DirtyKind;
    use crate::component::primitives::{Empty, RectView};
    use crate::environment::Environment;
    use crate::reactive::DirtyRegistry;
    use crate::reactive::dependency::{DependencyLease, SubscriberTarget};
    use crate::state::{Observable, StateSlot};
    use crate::style::Color;
    use std::sync::Mutex;

    #[test]
    fn geometry_reader_passes_resolved_size_to_builder() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let captured = Arc::new(Mutex::new(None::<GeometryProxy>));
        let captured_for_builder = Arc::clone(&captured);

        let view = GeometryReader::new(move |proxy| {
            *captured_for_builder.lock().unwrap() = Some(proxy);
            Box::new(Empty) as Box<dyn AnyView>
        });

        let mut element = view.build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(320.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size, Size::new(320.0, 200.0));
        let proxy = captured
            .lock()
            .unwrap()
            .expect("builder should have been called");
        assert_eq!(proxy.size, Size::new(320.0, 200.0));
        assert_eq!(proxy.safe_area_insets, EdgeInsets::ZERO);
    }

    #[test]
    fn geometry_reader_caches_child_across_identical_layouts() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let call_count = Arc::new(Mutex::new(0_usize));
        let call_count_for_builder = Arc::clone(&call_count);

        let view = GeometryReader::new(move |_proxy| {
            *call_count_for_builder.lock().unwrap() += 1;
            Box::new(Empty) as Box<dyn AnyView>
        });

        let mut element = view.build(&mut build_ctx);
        let proposal = BoxConstraints::loose(Size::new(200.0, 100.0));
        Element::layout(&mut element, proposal, &mut layout_ctx);
        Element::layout(&mut element, proposal, &mut layout_ctx);

        assert_eq!(
            *call_count.lock().unwrap(),
            1,
            "builder should be called once when the proxy doesn't change",
        );
    }

    #[test]
    fn geometry_reader_rebuilds_when_proxy_changes() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let call_count = Arc::new(Mutex::new(0_usize));
        let call_count_for_builder = Arc::clone(&call_count);

        let view = GeometryReader::new(move |_proxy| {
            *call_count_for_builder.lock().unwrap() += 1;
            Box::new(Empty) as Box<dyn AnyView>
        });

        let mut element = view.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 100.0)),
            &mut layout_ctx,
        );
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(220.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            *call_count.lock().unwrap(),
            2,
            "builder should run again when the resolved size changes",
        );
    }

    #[test]
    fn geometry_reader_rebuild_swaps_builder() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);

        let view = GeometryReader::new(|_proxy| Box::new(Empty) as Box<dyn AnyView>);
        let mut element = view.build(&mut build_ctx);

        let new_view = GeometryReader::new(|_proxy| Box::new(Empty) as Box<dyn AnyView>);
        let changed = new_view.rebuild(&mut element, &mut build_ctx);
        assert!(
            changed,
            "swapping the builder must report a change so layout reruns",
        );
    }

    #[test]
    fn geometry_reader_renders_child_at_resolved_size() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = RenderContext::new();

        let view = GeometryReader::new(|_proxy| {
            Box::new(RectView::filled(Color::RED).size(40.0, 30.0)) as Box<dyn AnyView>
        });
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        Element::render(&element, &mut render_ctx, size);
        assert_eq!(
            render_ctx.len(),
            1,
            "GeometryReader's child must contribute render primitives",
        );
    }

    #[test]
    fn geometry_reader_surfaces_layout_context_safe_area_insets() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        // layout-v2: `LayoutCtx::for_test` always zeroes the safe-area insets,
        // so this test drives the crate-internal `LayoutCtx::new` directly to
        // inject the inset it asserts on.
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            std::time::Instant::now(),
            None,
            None,
            None,
            EdgeInsets::new(28.0, 0.0, 0.0, 0.0),
            false,
        );

        let captured = Arc::new(Mutex::new(None::<GeometryProxy>));
        let captured_for_builder = Arc::clone(&captured);

        let view = GeometryReader::new(move |proxy| {
            *captured_for_builder.lock().unwrap() = Some(proxy);
            Box::new(Empty) as Box<dyn AnyView>
        });

        let mut element = view.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        let proxy = captured.lock().unwrap().expect("builder ran");
        assert_eq!(proxy.safe_area_insets, EdgeInsets::new(28.0, 0.0, 0.0, 0.0));
    }

    /// Child body with a NESTED subscriber, for the A9 teardown test:
    /// the root element holds one leaf child whose id subscribes to
    /// `data` at build time — modelling a live-data child over an
    /// observable feed. The fixture carries its registry explicitly
    /// (pinning the subscription to the LEAF's id regardless of the
    /// build context's bookkeeping). Only a DEEP teardown walk can
    /// release the leaf's entries; a root-only hook (or a wholesale
    /// drop) cannot.
    struct LiveChildView {
        data: Observable<u32>,
        registry: Arc<DirtyRegistry>,
        leaf_id: Arc<Mutex<Option<ElementId>>>,
    }

    struct LiveChildElement {
        id: ElementId,
        children: Vec<ElementNode>,
    }

    struct LiveLeafElement {
        id: ElementId,
        _lease: DependencyLease,
    }

    impl View for LiveChildView {
        type Element = LiveChildElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            let id = ElementId::new();
            let (_, lease) = self
                .data
                .subscribe_dependency_and_snapshot(SubscriberTarget::new(
                    id,
                    Arc::downgrade(&self.registry),
                    DirtyKind::Rebuild,
                ));
            let leaf = LiveLeafElement { id, _lease: lease };
            *self.leaf_id.lock().unwrap() = Some(leaf.id);
            LiveChildElement {
                id: ElementId::new(),
                children: vec![ElementNode::new(leaf)],
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for LiveChildElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::new(10.0, 10.0))
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn children(&self) -> &[ElementNode] {
            &self.children
        }

        fn children_mut(&mut self) -> &mut [ElementNode] {
            &mut self.children
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    impl Element for LiveLeafElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    /// Audit A9 — the module docs promise the previous child is
    /// "unmounted just like any other reconciliation" when the builder
    /// returns a different view type. That means the deep teardown walk
    /// ([`crate::reconciler::Reconciler::unmount_tree_with_cleanup`]):
    /// `ElementId`s never recycle, so a wholesale drop leaks the
    /// replaced subtree's observable subscriptions and `StateStorage`
    /// bookkeeping for the life of the process.
    #[test]
    fn geometry_reader_type_change_deep_unmounts_replaced_subtree() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        // Drive the crate-internal `LayoutCtx::new` directly (like the
        // safe-area test) so the context carries the per-window state
        // storage, the way ViewContainer's production context does.
        let mut layout_ctx = crate::component::LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            std::time::Instant::now(),
            None,
            None,
            Some(&harness.storage),
            EdgeInsets::ZERO,
            false,
        );

        let data = Observable::new(0_u32);
        let leaf_id = Arc::new(Mutex::new(None::<ElementId>));
        let baseline = data.subscriber_count();

        let view = GeometryReader::new({
            let data = data.clone();
            let registry = Arc::clone(&harness.registry);
            let leaf_id = Arc::clone(&leaf_id);
            move |proxy| {
                if proxy.size.width > 250.0 {
                    Box::new(Empty) as Box<dyn AnyView>
                } else {
                    Box::new(LiveChildView {
                        data: data.clone(),
                        registry: Arc::clone(&registry),
                        leaf_id: Arc::clone(&leaf_id),
                    }) as Box<dyn AnyView>
                }
            }
        });

        let mut element = view.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 100.0)),
            &mut layout_ctx,
        );

        let leaf = leaf_id.lock().unwrap().expect("live child built");
        assert_eq!(
            data.subscriber_count(),
            baseline + 1,
            "precondition: the nested leaf subscribed at build",
        );
        // Seed a use_state slot on the nested leaf, like any descendant
        // that acquired state through a state-bearing path would hold.
        let _ = crate::state::get_or_init_state(
            &harness.storage,
            leaf,
            StateSlot::Positional(0),
            crate::state::OwnerInvalidation::Always,
            || 0_u32,
        );
        assert!(harness.storage.read().has_state_for(leaf));

        // Widen past the type-switch threshold: the proxy changes, the
        // builder returns a different view type, and `ensure_child_for`
        // replaces the child subtree.
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(300.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            data.subscriber_count(),
            baseline,
            "replaced subtree's observable subscriptions must be released",
        );
        assert!(
            !harness.storage.read().has_state_for(leaf),
            "replaced subtree's state slots must be dropped",
        );
    }

    /// Nested mount probe for the A10 deep-mount tests: the probe leaf
    /// (which counts `on_mount`/`on_unmount`) sits one level below the
    /// child's root, whose element has NO `Lifecycle` of its own — so
    /// the counters only move when a DEEP mount walk recurses into the
    /// subtree. Mirrors the LazyVStack A2 probe fixture.
    #[derive(Clone, Default)]
    struct MountCounters {
        mounts: Arc<std::sync::atomic::AtomicUsize>,
        unmounts: Arc<std::sync::atomic::AtomicUsize>,
    }

    struct MountProbeLeaf {
        id: ElementId,
        counters: MountCounters,
    }

    impl Element for MountProbeLeaf {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_lifecycle(&self) -> Option<&dyn crate::component::Lifecycle> {
            Some(self)
        }

        fn as_lifecycle_mut(&mut self) -> Option<&mut dyn crate::component::Lifecycle> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    impl crate::component::Lifecycle for MountProbeLeaf {
        fn on_mount(&mut self, _ctx: &mut MountContext) {
            self.counters
                .mounts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn on_unmount(&mut self, _ctx: &LifecycleContext) {
            self.counters
                .unmounts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Root WITHOUT `Lifecycle`; holds the probe leaf as a child.
    struct ProbeChildView {
        counters: MountCounters,
    }

    struct ProbeChildElement {
        id: ElementId,
        children: Vec<ElementNode>,
    }

    impl View for ProbeChildView {
        type Element = ProbeChildElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            ProbeChildElement {
                id: ElementId::new(),
                children: vec![ElementNode::new(MountProbeLeaf {
                    id: ElementId::new(),
                    counters: self.counters.clone(),
                })],
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for ProbeChildElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::new(10.0, 10.0))
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn children(&self) -> &[ElementNode] {
            &self.children
        }

        fn children_mut(&mut self) -> &mut [ElementNode] {
            &mut self.children
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    /// Audit A10 — children are built during LAYOUT, after the
    /// reconciler's post-rebuild mount walk has passed. A mounted
    /// reader must deep-mount layout-built subtrees itself (initial
    /// build AND type-switch replacement); otherwise tickers and
    /// subscriptions registered in nested `on_mount`s never start
    /// until the next structural rebuild. Mirrors LazyVStack's A2.
    #[test]
    fn geometry_reader_deep_mounts_layout_built_subtrees_when_live() {
        use std::sync::atomic::Ordering;

        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            std::time::Instant::now(),
            None,
            None,
            Some(&harness.storage),
            EdgeInsets::ZERO,
            false,
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut mount_ctx = MountContext::new(runtime.handle().clone(), harness.scheduler.clone());

        let narrow = MountCounters::default();
        let wide = MountCounters::default();
        let view = GeometryReader::new({
            let narrow = narrow.clone();
            let wide = wide.clone();
            move |proxy| {
                if proxy.size.width > 250.0 {
                    // Different view TYPE on the wide side, so crossing
                    // the threshold exercises the replacement arm.
                    Box::new(crate::component::layout::ZStack::new((ProbeChildView {
                        counters: wide.clone(),
                    },))) as Box<dyn AnyView>
                } else {
                    Box::new(ProbeChildView {
                        counters: narrow.clone(),
                    }) as Box<dyn AnyView>
                }
            }
        });

        let mut element = view.build(&mut build_ctx);
        // The post-rebuild mount walk reaches the reader BEFORE any
        // layout has built its child.
        crate::component::Lifecycle::on_mount(&mut element, &mut mount_ctx);

        // Initial child build happens during layout, after the walk.
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            narrow.mounts.load(Ordering::SeqCst),
            1,
            "layout-built initial subtree must be deep-mounted while live"
        );

        // Type-switch replacement: the fresh subtree must mount, the
        // replaced one must deep-unmount.
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(300.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            wide.mounts.load(Ordering::SeqCst),
            1,
            "layout-built replacement subtree must be deep-mounted while live"
        );
        assert_eq!(
            narrow.unmounts.load(Ordering::SeqCst),
            1,
            "replaced subtree must be deep-unmounted"
        );

        // After unmount the retained context is gone: layout-built
        // children stay unmounted (the next mount walk owns them).
        let lifecycle_ctx = layout_ctx.lifecycle_context();
        crate::component::Lifecycle::on_unmount(&mut element, &lifecycle_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            narrow.mounts.load(Ordering::SeqCst),
            1,
            "children built after unmount must NOT mount (no live context)"
        );
    }

    #[test]
    fn geometry_reader_collapses_to_zero_when_unconstrained() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = GeometryReader::new(|_proxy| Box::new(Empty) as Box<dyn AnyView>);
        let mut element = view.build(&mut build_ctx);
        let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
        assert_eq!(size, Size::ZERO);
    }

    // ================================================================
    // State-supporting child builds (audit C-024)
    // ================================================================

    /// Child view that exercises `use_state` at build time — the
    /// framework's own documented state pattern. Records the value it
    /// got back and the element id the slot attached to.
    struct StatefulChildView {
        seen_value: Arc<Mutex<Option<u32>>>,
        state_id: Arc<Mutex<Option<ElementId>>>,
    }

    struct StatefulChildElement {
        id: ElementId,
    }

    impl View for StatefulChildView {
        type Element = StatefulChildElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            let (_signal, value) = ctx.element_state(0, || 7_u32);
            *self.seen_value.lock().unwrap() = Some(value);
            *self.state_id.lock().unwrap() = ctx.current_element_id();
            StatefulChildElement {
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for StatefulChildElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    /// Audit C-024: a GeometryReader child using `use_state` must not
    /// panic. The old `BuildContext::new(env)` path had no state
    /// storage, so the documented state pattern died inside the
    /// framework's own container; the promoted `with_state_support`
    /// context (the LazyVStack/VirtualGrid pattern) carries it.
    #[test]
    fn geometry_reader_child_use_state_works() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            std::time::Instant::now(),
            None,
            None,
            Some(&harness.storage),
            EdgeInsets::ZERO,
            false,
        );

        let seen_value = Arc::new(Mutex::new(None));
        let state_id = Arc::new(Mutex::new(None));
        let view = GeometryReader::new({
            let seen_value = Arc::clone(&seen_value);
            let state_id = Arc::clone(&state_id);
            move |_proxy| {
                Box::new(StatefulChildView {
                    seen_value: Arc::clone(&seen_value),
                    state_id: Arc::clone(&state_id),
                }) as Box<dyn AnyView>
            }
        });

        let mut element = view.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            *seen_value.lock().unwrap(),
            Some(7),
            "use_state must initialize and return the value (audit C-024)"
        );
        let id = state_id
            .lock()
            .unwrap()
            .expect("build ran under an element id");
        assert!(
            harness.storage.read().has_state_for(id),
            "the use_state slot must land in the per-window storage"
        );
    }

    /// Child view that reads an observable through `Observable::get`,
    /// which subscribes the current element via the context's dirty
    /// registry — the documented reactive-read pattern.
    struct ObservingChildView {
        data: Observable<u32>,
        own_id: Arc<Mutex<Option<ElementId>>>,
    }

    struct ObservingChildElement {
        id: ElementId,
        value: u32,
        _lease: DependencyLease,
    }

    impl View for ObservingChildView {
        type Element = ObservingChildElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            let id = ElementId::new();
            let registry = ctx
                .dirty_registry()
                .expect("observing fixture requires a dirty registry");
            let (value, lease) =
                self.data
                    .subscribe_dependency_and_snapshot(SubscriberTarget::new(
                        id,
                        Arc::downgrade(registry),
                        DirtyKind::Rebuild,
                    ));
            *self.own_id.lock().unwrap() = Some(id);
            ObservingChildElement {
                id,
                value,
                _lease: lease,
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let value = self.data.peek();
            let changed = element.value != value;
            element.value = value;
            changed
        }
    }

    impl Element for ObservingChildElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    /// Audit C-024: a GeometryReader child subscribing to an Observable
    /// must actually subscribe — the bare-context path had no dirty
    /// registry, so `Observable::get`/`ctx.subscribe` silently no-oped
    /// and observable-driven children froze at their first value.
    #[test]
    fn geometry_reader_child_observable_subscription_is_live() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            std::time::Instant::now(),
            None,
            None,
            Some(&harness.storage),
            EdgeInsets::ZERO,
            false,
        );

        let data = Observable::new(0_u32);
        let own_id = Arc::new(Mutex::new(None));
        let baseline = data.subscriber_count();
        let view = GeometryReader::new({
            let data = data.clone();
            let own_id = Arc::clone(&own_id);
            move |_proxy| {
                Box::new(ObservingChildView {
                    data: data.clone(),
                    own_id: Arc::clone(&own_id),
                }) as Box<dyn AnyView>
            }
        });

        let mut element = view.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            data.subscriber_count(),
            baseline + 1,
            "the child's observable read must subscribe it (audit C-024)"
        );
        let id = own_id.lock().unwrap().expect("build ran under an id");
        data.set(42);
        assert!(
            harness.registry.is_dirty(id),
            "an observable change must mark the subscribed child dirty"
        );
    }

    /// Child view capturing the foreground color its build environment
    /// carries — pins that ancestor styling scopes reach layout-built
    /// GeometryReader children.
    struct EnvReadingChildView {
        seen_color: Arc<Mutex<Option<crate::style::Color>>>,
    }

    struct EnvReadingChildElement {
        id: ElementId,
    }

    impl View for EnvReadingChildView {
        type Element = EnvReadingChildElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            *self.seen_color.lock().unwrap() = ctx
                .environment()
                .get::<crate::environment::ForegroundColor>()
                .map(|c| c.0);
            EnvReadingChildElement {
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for EnvReadingChildElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    /// Audits C-023 + C-024: a styling scope ABOVE a GeometryReader must
    /// reach the children the reader builds during layout. Needs both
    /// halves — the scope threading its env through the layout walk, and
    /// the reader building children from the (now scoped) layout env.
    /// GeometryReader children never self-heal via rebuild, so a wrong
    /// build env here is permanent.
    #[test]
    fn styling_scope_above_geometry_reader_reaches_children() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let seen_color = Arc::new(Mutex::new(None));
        let view = crate::component::layout::StylingScope::new(
            GeometryReader::new({
                let seen_color = Arc::clone(&seen_color);
                move |_proxy| {
                    Box::new(EnvReadingChildView {
                        seen_color: Arc::clone(&seen_color),
                    }) as Box<dyn AnyView>
                }
            }),
            crate::environment::ForegroundColor(crate::style::Color::RED),
        );

        let mut scope = View::build(&view, &mut build_ctx);
        Element::layout(
            &mut scope,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            *seen_color.lock().unwrap(),
            Some(crate::style::Color::RED),
            "a styling scope above a GeometryReader must reach its \
             layout-built children (audits C-023/C-024)"
        );
    }

    /// Same-type child view recording the `current_element_id` its
    /// rebuild runs under — pins the reconciler child-slot protocol.
    struct IdProbeView {
        rebuild_ids: Arc<Mutex<Vec<Option<ElementId>>>>,
    }

    struct IdProbeElement {
        id: ElementId,
    }

    impl View for IdProbeView {
        type Element = IdProbeElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            IdProbeElement {
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.rebuild_ids
                .lock()
                .unwrap()
                .push(ctx.current_element_id());
            false
        }
    }

    impl Element for IdProbeElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    /// Audit C-024 (C-003 defect class): the child reconcile must run
    /// through the reconciler's child-slot protocol, under the CHILD's
    /// element id — the old raw `rebuild_any` bypass left
    /// `current_element_id` unset, so `use_state` slots and observable
    /// subscriptions acquired during rebuild were misattributed.
    #[test]
    fn geometry_reader_child_reconcile_runs_under_child_id() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let rebuild_ids = Arc::new(Mutex::new(Vec::new()));
        let view = GeometryReader::new({
            let rebuild_ids = Arc::clone(&rebuild_ids);
            move |_proxy| {
                Box::new(IdProbeView {
                    rebuild_ids: Arc::clone(&rebuild_ids),
                }) as Box<dyn AnyView>
            }
        });

        let mut element = view.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 100.0)),
            &mut layout_ctx,
        );
        let child_id = Element::children(&element)[0].element_id();

        // Resize: the proxy changes, so ensure_child_for reconciles the
        // same-type child.
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(220.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            rebuild_ids.lock().unwrap().last().copied().flatten(),
            Some(child_id),
            "the child's reconcile must run under the child's element id \
             (audit C-024, the C-003 protocol)"
        );
    }
}
