//! Transactional, independently invalidated reactive scopes.
//!
//! A [`ReactiveScope`] owns the exact source leases read by its factory. A
//! successful pass atomically replaces that dependency set only after the
//! fresh child description has reconciled. An unwind drops newly installed
//! routes and preserves the previously committed set.

use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::{DirtyFlags, DirtyKind};
use crate::component::traits::{AnyView, Element, Lifecycle, RebuildOutcome, View};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, FlexItemStyle, Flexibility, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::ReactiveContext;
use crate::reactive::dependency::{DependencyCapture, DependencySet, SubscriberTarget};
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use crate::reactive::diagnostics::GraphDiagnosticsRecorder;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::StyleContext;

/// Namespace for constructing independently invalidated reactive scopes.
pub struct Reactive;

impl Reactive {
    /// Create a scope whose factory reruns only when one of its tracked reads
    /// changes.
    #[must_use]
    pub fn scope<F, V>(factory: F) -> ReactiveScope<F, V>
    where
        F: Fn(&mut ReactiveContext<'_>) -> V + Send + 'static,
        V: View,
    {
        ReactiveScope {
            factory,
            _view: PhantomData,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            graph_diagnostics: None,
        }
    }
}

/// A view-description boundary with one transactional dependency set.
pub struct ReactiveScope<F, V> {
    factory: F,
    _view: PhantomData<fn() -> V>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    graph_diagnostics: Option<GraphDiagnosticsRecorder>,
}

impl<F, V> ReactiveScope<F, V> {
    /// Attribute graph work from this scope to an explicit diagnostic capture.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn with_graph_diagnostics(mut self, recorder: GraphDiagnosticsRecorder) -> Self {
        self.graph_diagnostics = Some(recorder);
        self
    }

    fn dependency_set(&self) -> DependencySet {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        if let Some(recorder) = &self.graph_diagnostics {
            return DependencySet::with_graph_diagnostics(recorder.clone());
        }
        DependencySet::default()
    }
}

impl<F, V> ReactiveScope<F, V>
where
    F: Fn(&mut ReactiveContext<'_>) -> V + Send + 'static,
    V: View,
{
    fn target(scope_id: ElementId, ctx: &BuildContext<'_>) -> SubscriberTarget {
        let registry = ctx
            .dirty_registry()
            .expect("Reactive::scope requires a configured DirtyRegistry");
        SubscriberTarget::new(scope_id, Arc::downgrade(registry), DirtyKind::Rebuild)
    }

    fn build_child(
        &self,
        scope_id: ElementId,
        dependencies: &mut DependencySet,
        ctx: &mut BuildContext<'_>,
    ) -> (Box<dyn AnyView>, ElementNode) {
        let target = Self::target(scope_id, ctx);
        let capture = DependencyCapture::new(dependencies, target);
        let mut reactive = ReactiveContext::new(scope_id, capture, ctx);
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        if let Some(recorder) = &self.graph_diagnostics {
            recorder.record_scope_factory_run();
        }
        let child_view: Box<dyn AnyView> = Box::new((self.factory)(&mut reactive));
        let mut child = child_view.build_any(ctx);

        // The capture intentionally spans child reconciliation. A child panic
        // cannot publish a partially observed replacement dependency set.
        let _ = Reconciler::reconcile_any(child_view.as_ref(), child.as_mut(), ctx);
        reactive.commit();
        (child_view, child)
    }

    fn rebuild_fresh(
        &self,
        element: &mut ReactiveElement,
        ctx: &mut BuildContext<'_>,
    ) -> RebuildOutcome {
        let target = Self::target(element.element_id, ctx);
        let capture = DependencyCapture::new(&mut element.dependencies, target);
        let mut reactive = ReactiveContext::new(element.element_id, capture, ctx);
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        if let Some(recorder) = &self.graph_diagnostics {
            recorder.record_scope_factory_run();
        }
        let child_view: Box<dyn AnyView> = Box::new((self.factory)(&mut reactive));
        let child = element
            .child
            .first_mut()
            .expect("ReactiveElement is built with one child slot");

        // A directly dirty scope has a genuinely fresh description. Force it
        // through every retained child so clean-child dirty skipping cannot
        // discard the new values.
        Reconciler::mark_tree_dirty(child.as_element_mut());
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(child_view.as_ref(), child.as_mut(), ctx);

        let outcome = if type_matched {
            child_outcome
        } else {
            let mut new_child = child_view.build_any(ctx);
            let _ = Reconciler::reconcile_any(child_view.as_ref(), new_child.as_mut(), ctx);
            let mut old = std::mem::replace(child, new_child);
            ctx.unmount_tree(old.as_mut());
            RebuildOutcome::StructureChanged
        };

        // Publication comes last. If the factory, build, reconcile, or
        // teardown above panics, `reactive` drops and rolls back only new
        // routes while the former committed leases remain live.
        reactive.commit();
        element.cached_view = Some(child_view);
        outcome
    }

    fn with_scope_id<R>(
        scope_id: ElementId,
        ctx: &mut BuildContext<'_>,
        operation: impl FnOnce(&mut BuildContext<'_>) -> R,
    ) -> R {
        let previous = ctx.current_element_id();
        ctx.set_current_element(Some(scope_id));
        let result = catch_unwind(AssertUnwindSafe(|| operation(ctx)));
        ctx.set_current_element(previous);
        match result {
            Ok(value) => value,
            Err(payload) => {
                // A panicking nested `AnyView::build_any` cannot restore its
                // pending-build TLS. The scope boundary knows its own id was
                // already consumed, so no prior pending id remains to retain.
                let _ = ElementId::set_pending_for_build(None);
                resume_unwind(payload)
            }
        }
    }
}

impl<F, V> View for ReactiveScope<F, V>
where
    F: Fn(&mut ReactiveContext<'_>) -> V + Send + 'static,
    V: View,
{
    type Element = ReactiveElement;

    fn build(&self, ctx: &mut BuildContext<'_>) -> Self::Element {
        let scope_id = ElementId::new();
        let mut dependencies = self.dependency_set();
        let (cached_view, child) = Self::with_scope_id(scope_id, ctx, |ctx| {
            self.build_child(scope_id, &mut dependencies, ctx)
        });

        ReactiveElement {
            element_id: scope_id,
            child: vec![child],
            child_bounds: Rect::ZERO,
            dirty: DirtyFlags::new(),
            cached_view: Some(cached_view),
            dependencies,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext<'_>) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext<'_>,
    ) -> RebuildOutcome {
        debug_assert_eq!(
            ctx.current_element_id(),
            Some(element.element_id),
            "reconciler must install the ReactiveScope element id"
        );

        if element.dirty.rebuild_needed() {
            return Self::with_scope_id(element.element_id, ctx, |ctx| {
                self.rebuild_fresh(element, ctx)
            });
        }

        // ADR-023 quiet-descendant path: this scope was reached only because a
        // descendant is dirty. Reuse the exact cached description, do not open
        // a capture, and let ordinary dirty skipping walk only the dirty path.
        let child_view = element
            .cached_view
            .as_ref()
            .expect("a mounted ReactiveElement retains its child description");
        let child = element
            .child
            .first_mut()
            .expect("ReactiveElement is built with one child slot");
        let (outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(child_view.as_ref(), child.as_mut(), ctx);
        debug_assert!(
            type_matched,
            "cached child description must retain its type"
        );
        outcome
    }
}

/// Mounted backing element for a [`ReactiveScope`].
pub struct ReactiveElement {
    element_id: ElementId,
    child: Vec<ElementNode>,
    child_bounds: Rect,
    dirty: DirtyFlags,
    cached_view: Option<Box<dyn AnyView>>,
    dependencies: DependencySet,
}

impl ReactiveElement {
    #[inline]
    fn child_element(&self) -> Option<&ElementNode> {
        self.child.first()
    }

    #[cfg(any(test, feature = "test-introspection"))]
    #[inline]
    pub fn dependency_count(&self) -> usize {
        self.dependencies.len()
    }
}

impl Element for ReactiveElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx<'_>) -> Size {
        let Some(child) = self.child.first_mut() else {
            self.child_bounds = Rect::ZERO;
            return constraints.constrain(Size::ZERO);
        };
        let size = ctx.layout_child(child, constraints, true);
        self.child_bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if let Some(child) = self.child_element() {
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
        self.child_element()
            .map_or(Flexibility::Fixed, |child| child.flexibility())
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        self.child_element()
            .is_some_and(|child| child.wants_fill(axis))
    }

    fn min_main_size(&self, axis: Axis) -> Option<f32> {
        self.child_element()
            .and_then(|child| child.min_main_size(axis))
    }

    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        self.child_element()
            .and_then(|child| child.flex_item_style(ctx))
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

impl Lifecycle for ReactiveElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        // A descendant unmount hook may write one of this scope's tracked
        // sources. Detach before descending so that cleanup cannot enqueue a
        // stale dirty mark or redraw for a scope already leaving the tree.
        self.dependencies.clear();
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        // Dropping the committed set performs exactly k direct token removals.
        // Keep the final hook idempotent for direct lifecycle test fixtures
        // that call it without the reconciler's pre-descendant seam.
        self.dependencies.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::alloc_counter::AllocSnapshot;
    use crate::component::data::LifecycleScope;
    use crate::component::primitives::{Empty, TextView};
    use crate::component::{Element, View};
    use crate::environment::Environment;
    use crate::layout::{FlexItemStyle, LayoutOwner, Length};
    use crate::reactive::ReactiveContext;
    use crate::state::{Binding, Observable, OwnerInvalidation, StateSlot};

    fn build_context<'a>(
        environment: &'a Environment,
        harness: &crate::test_redraw::TestRedrawHarness,
    ) -> BuildContext<'a> {
        harness.build_context(environment)
    }

    #[test]
    fn tracked_binding_marks_the_scope_that_read_it() {
        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let owner = ElementId::new();
        let (signal, _) = crate::state::get_or_init_state(
            &harness.storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || 7_i32,
        );
        let binding = Binding::new(signal, harness.state_ref.clone());
        let binding_for_scope = binding.clone();
        let scope = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            TextView::new(format!(
                "b={}",
                ctx.read(&binding_for_scope).unwrap_or_default()
            ))
        });
        let mut context = build_context(&environment, &harness);
        let element = scope.build(&mut context);

        harness.registry.clear();
        binding.set(99);

        assert!(
            harness.registry.is_dirty(element.element_id),
            "a tracked binding write must invalidate its exact scope",
        );
    }

    struct FlexProjectionView;

    struct FlexProjectionElement {
        id: ElementId,
    }

    impl View for FlexProjectionView {
        type Element = FlexProjectionElement;

        fn build(&self, _ctx: &mut BuildContext<'_>) -> Self::Element {
            FlexProjectionElement {
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext<'_>) -> bool {
            false
        }
    }

    impl Element for FlexProjectionElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx<'_>) -> Size {
            constraints.constrain(Size::new(80.0, 40.0))
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }

        fn wants_fill(&self, axis: Axis) -> bool {
            axis == Axis::Vertical
        }

        fn min_main_size(&self, axis: Axis) -> Option<f32> {
            (axis == Axis::Vertical).then_some(72.0)
        }

        fn flex_item_style(&self, _ctx: &StyleContext) -> Option<FlexItemStyle> {
            Some(FlexItemStyle {
                grow: 2.5,
                shrink: 0.25,
                basis: Length::Px(48.0),
                min_width: Some(32.0),
                max_width: Some(640.0),
                min_height: Some(72.0),
                max_height: Some(480.0),
            })
        }
    }

    #[test]
    fn scope_forwards_layout_flex_style_and_cached_child_bounds() {
        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut context = build_context(&environment, &harness);
        let scope = Reactive::scope(|_: &mut ReactiveContext<'_>| FlexProjectionView);
        let mut element = scope.build(&mut context);

        assert!(Element::wants_fill(&element, Axis::Vertical));
        assert!(!Element::wants_fill(&element, Axis::Horizontal));
        assert_eq!(Element::min_main_size(&element, Axis::Vertical), Some(72.0));
        assert_eq!(
            Element::flex_item_style(&element, &StyleContext::default()),
            Some(FlexItemStyle {
                grow: 2.5,
                shrink: 0.25,
                basis: Length::Px(48.0),
                min_width: Some(32.0),
                max_width: Some(640.0),
                min_height: Some(72.0),
                max_height: Some(480.0),
            }),
        );

        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout = LayoutCtx::for_test(&mut owner, &environment, &transaction);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 60.0)),
            &mut layout,
        );
        assert_eq!(
            Element::cached_child_bounds(&element),
            &[Rect::new(crate::layout::Point::ZERO, size)]
        );
    }

    #[test]
    fn quiet_descendant_scope_rebuilds_stay_under_allocation_threshold() {
        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut context = build_context(&environment, &harness);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_scope = Arc::clone(&calls);
        let scope = Reactive::scope(move |_: &mut ReactiveContext<'_>| {
            calls_for_scope.fetch_add(1, Ordering::SeqCst);
            TextView::new("ok")
        });
        let mut element = scope.build(&mut context);
        let scope_id = element.element_id;
        context.set_current_element(Some(scope_id));

        // Settle the fresh element once; subsequent direct rebuild calls model
        // a clean scope reached only while walking to a dirty descendant.
        let _ = scope.rebuild(&mut element, &mut context);
        let baseline_calls = calls.load(Ordering::SeqCst);
        let before = AllocSnapshot::current_thread();
        for _ in 0..100 {
            let _ = scope.rebuild(&mut element, &mut context);
        }
        let delta = AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(calls.load(Ordering::SeqCst), baseline_calls);
        assert!(
            delta.allocs <= 5,
            "100 quiet scope walks must reuse the cached description; got {} allocations",
            delta.allocs,
        );
    }

    struct StatefulInnerView {
        data: Observable<u32>,
    }

    struct StatefulInnerElement {
        id: ElementId,
        children: Vec<ElementNode>,
    }

    impl View for StatefulInnerView {
        type Element = StatefulInnerElement;

        fn build(&self, ctx: &mut BuildContext<'_>) -> Self::Element {
            let _ = ctx.element_state(0, || 0_u32);
            let id = ElementId::new();
            let data = self.data.clone();
            let nested = Reactive::scope(move |reactive: &mut ReactiveContext<'_>| {
                let _nested_state = reactive.state(0, || 0_u32);
                let _ = reactive.read(&data);
                Empty
            });
            StatefulInnerElement {
                id,
                children: vec![ElementNode::new(nested.build(ctx))],
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, ctx: &mut BuildContext<'_>) -> bool {
            let _ = ctx.element_state(0, || 0_u32);
            false
        }
    }

    impl Element for StatefulInnerElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx<'_>) -> Size {
            constraints.constrain(Size::ZERO)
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

    #[test]
    fn type_switch_deep_unmounts_state_and_subscriptions() {
        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut context = build_context(&environment, &harness);
        let data = Observable::new(0_u32);
        let data_for_initial = data.clone();
        let initial = Reactive::scope(move |_: &mut ReactiveContext<'_>| StatefulInnerView {
            data: data_for_initial.clone(),
        });
        let mut element = initial.build(&mut context);

        let inner_root_id = element.children()[0].as_element().element_id();
        let nested_scope_id = element.children()[0].as_element().children()[0]
            .as_element()
            .element_id();
        assert!(harness.storage.read().has_state_for(inner_root_id));
        assert!(harness.storage.read().has_state_for(nested_scope_id));
        assert_eq!(data.subscriber_count(), 1);

        let replacement =
            Reactive::scope(|_: &mut ReactiveContext<'_>| TextView::new("replacement"));
        context.set_current_element(Some(element.element_id));
        element.dirty.mark_rebuild();
        assert!(replacement.rebuild(&mut element, &mut context));

        assert!(!harness.storage.read().has_state_for(inner_root_id));
        assert!(!harness.storage.read().has_state_for(nested_scope_id));
        assert_eq!(data.subscriber_count(), 0);
    }

    #[test]
    fn scope_detaches_before_a_child_unmount_hook_writes_its_source() {
        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut context = build_context(&environment, &harness);
        let runtime = crate::lifecycle::shared_test_runtime_handle();
        context.set_runtime_context(Some(crate::lifecycle::RuntimeContext::new(runtime.clone())));
        let mut mount = crate::MountContext::new(runtime, harness.scheduler.clone());
        let source = Observable::new(0_u32);
        let source_for_scope = source.clone();
        let view = Reactive::scope(move |reactive: &mut ReactiveContext<'_>| {
            let _ = reactive.read(&source_for_scope);
            let source_for_unmount = source_for_scope.clone();
            LifecycleScope::new(Empty).on_unmount(move |_| source_for_unmount.set(1))
        });
        let mut reconciler = Reconciler::for_test_only();
        reconciler.set_state_storage(harness.storage.clone());
        reconciler.reconcile(&view, &mut context, &mut mount);
        let scope_id = reconciler.root().expect("scope root").element_id();
        assert_eq!(source.subscriber_count(), 1);
        harness.registry.clear();

        reconciler.clear();

        assert_eq!(source.peek(), 1, "child unmount hook must have run");
        assert_eq!(source.subscriber_count(), 0);
        assert!(
            !harness.registry.is_dirty(scope_id),
            "the child hook wrote after the scope edge should have detached",
        );
        assert!(
            !harness.registry.has_dirty(),
            "unmount must not leave a stale redraw request for the removed scope",
        );
    }
}
