//! Flutter-shape `AnimatedBuilder` view.
//!
//! Subscribes to an [`Animation<T>`] and re-runs a builder closure each
//! frame the animation advances. Mirrors Flutter's
//! `AnimatedBuilder({required Listenable animation, required TransitionBuilder builder, Widget? child})`
//! (`packages/flutter/lib/src/widgets/transitions.dart:1223-1268`), with
//! one architectural difference: KUI's reconciler is structure-preserving,
//! so the explicit Flutter "child built once, reused per frame" perf
//! optimization is implicit here — if the builder returns the same
//! `View` shape each call, reconciliation updates only the changed
//! props on existing child elements.
//!
//! ## Why this exists
//!
//! Before `AnimatedBuilder`, every consumer animating a property had to
//! roll its own quartet (`AnimationController` + `Tween<T>` + `Animation<T>` +
//! `ListenerHandle`) — and a chart with N animated bars allocated N
//! controllers, N tickers, N listener fan-outs per frame. With this
//! view, a single shared controller can drive N children:
//!
//! ```ignore
//! let controller = AnimationController::new(&scheduler);
//! let spec = AnimationSpec::ease_out(Duration::from_millis(300))
//!     .resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
//!     .expect("normal motion resolves");
//! controller.animate_to(1.0, spec);
//!
//! let bars = (0..50).map(|i| {
//!     AnimatedBuilder::new(controller.animation(), move |t| {
//!         RectView::new()
//!             .fill(Color::BLUE.with_alpha(t as f32))
//!     })
//! });
//! ```
//!
//! One controller, one ticker, one listener fan-out — fifty rebuilds
//! per frame instead of fifty separate per-bar simulation loops.

use std::marker::PhantomData;
use std::sync::Arc;

use crate::animation::{Animation, ListenerHandle};
use crate::component::{AnyView, BuildContext, DirtyFlags, Element, ElementNode, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Re-runs `build` each time `animation` advances. The build closure
/// receives the current animation value and returns a child view.
///
/// `T: Send + Sync + Clone + 'static` — `Clone` because the listener
/// passes the value into the builder by value to keep the borrow
/// simple, and the typical types (`f32`, `f64`, `Color`, `Size`,
/// `Rect`) are all cheap to clone.
pub struct AnimatedBuilder<T, B, V>
where
    T: Send + Sync + Clone + 'static,
    B: Fn(T) -> V + Send + Sync + 'static,
    V: View,
{
    animation: Arc<dyn Animation<T>>,
    build: B,
    _view: PhantomData<fn() -> V>,
}

impl<T, B, V> AnimatedBuilder<T, B, V>
where
    T: Send + Sync + Clone + 'static,
    B: Fn(T) -> V + Send + Sync + 'static,
    V: View,
{
    /// Build an `AnimatedBuilder` driven by `animation`. The builder is
    /// invoked with the current animation value on every frame the
    /// animation advances.
    #[inline]
    pub fn new(animation: Arc<dyn Animation<T>>, build: B) -> Self {
        Self {
            animation,
            build,
            _view: PhantomData,
        }
    }
}

impl<T, B, V> View for AnimatedBuilder<T, B, V>
where
    T: Send + Sync + Clone + 'static,
    B: Fn(T) -> V + Send + Sync + 'static,
    V: View,
{
    type Element = AnimatedBuilderElement<T>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let initial = self.animation.value();
        let view = (self.build)(initial);
        let child = view.build_any(ctx);
        AnimatedBuilderElement {
            id: ElementId::new(),
            animation: Arc::clone(&self.animation),
            children: vec![child],
            child_bounds: vec![Rect::ZERO],
            _subscription: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own animation/config
    /// retargets are content-level; the child's outcome passes through
    /// (type switch replaces the element — structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let mut own_changed = false;
        if !Arc::ptr_eq(&element.animation, &self.animation) {
            element.animation = Arc::clone(&self.animation);
            own_changed = true;
        }
        let value = element.animation.value();
        let view = (self.build)(value);
        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&view, element.children[0].as_mut(), ctx);
        let child_outcome = if matched {
            child_outcome
        } else {
            element.children[0] = view.build_any(ctx);
            RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        let own = if own_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`AnimatedBuilder`].
pub struct AnimatedBuilderElement<T>
where
    T: Send + Sync + Clone + 'static,
{
    id: ElementId,
    animation: Arc<dyn Animation<T>>,
    /// Single-child slot; held as a `Vec` so [`Element::children`] can
    /// hand it back as a slice without juggling lifetimes.
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    _subscription: Option<ListenerHandle>,
    dirty: DirtyFlags,
}

impl<T> Lifecycle for AnimatedBuilderElement<T>
where
    T: Send + Sync + Clone + 'static,
{
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self._subscription = ctx.observe_animation(&self.animation);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self._subscription = None;
    }
}

impl<T> Element for AnimatedBuilderElement<T>
where
    T: Send + Sync + Clone + 'static,
{
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.children[0], constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.children[0].render(ctx, size);
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl<T> AnimatedBuilderElement<T>
where
    T: Send + Sync + Clone + 'static,
{
    /// Read the element's id. Useful for tests that drive the
    /// reconciler directly.
    #[inline]
    pub fn id(&self) -> ElementId {
        self.id
    }
}
