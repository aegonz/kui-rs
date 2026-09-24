//! `OverlayStack` — declarative pages-style overlay builder modifier.
//!
//! Where [`Popup`](super::Popup) and [`Modal`](super::Modal) each
//! declare a single overlay tied to a visibility flag, `OverlayStack`
//! lets one view declare an unbounded set of routes in one place,
//! emitting the full [`OverlayRoute`] vocabulary (barriers, focus
//! scopes, focus regions, pop-intercept, …) for each. The builder
//! closure runs on every overlay-collection pass; conditional pushes
//! map to routes appearing and disappearing from the stack on the
//! next reconcile.
//!
//! Routes are diffed by a caller-supplied `u64` key so conditional
//! pushes preserve identity across rebuilds. Keys are scoped per
//! `OverlayStackElement` instance — they don't collide with keys
//! from other overlay providers in the same tree.
//!
//! # Example
//!
//! ```ignore
//! use kui::overlay::OverlayRoute;
//!
//! const MODAL_KEY: u64 = 0;
//! const DROPDOWN_KEY: u64 = 1;
//!
//! view.overlay_stack(|b| {
//!     if state.show_modal {
//!         b.push(MODAL_KEY, OverlayRoute::modal(modal_factory.clone()));
//!     }
//!     if state.show_dropdown {
//!         b.push(
//!             DROPDOWN_KEY,
//!             OverlayRoute::popup(anchor, Placement::BottomStart, factory)
//!                 .focus_region_of(field_id),
//!         );
//!     }
//! })
//! ```

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use crate::component::{
    AnyView, BuildContext, Element, ElementNode, LayoutCtx, OverlayProvider, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

use super::route::OverlayRoute;
use super::types::{OverlayRequest, OverlayRequestKey};

/// Closure signature for the [`overlay_stack`](crate::component::ViewExt::overlay_stack)
/// builder. Runs every overlay-collection pass; pushes are translated
/// into [`OverlayRequest`]s.
pub type OverlayStackBuilderFn = Arc<dyn Fn(&mut OverlayStackBuilder) + Send + Sync>;

/// Mutable handle passed to the builder closure. Accumulates pushed
/// routes by user-supplied key.
pub struct OverlayStackBuilder {
    routes: Vec<(u64, OverlayRoute)>,
}

impl OverlayStackBuilder {
    /// Create an empty builder. Public so consumers can construct one
    /// in tests; production code receives one via the closure.
    #[must_use]
    pub fn new() -> Self {
        Self { routes: Vec::new() }
    }

    /// Push a route into the stack. `key` is a stable, caller-chosen
    /// identifier for the logical route. Subsequent rebuilds use this
    /// key to look up the route's framework-side
    /// [`OverlayRequestKey`], preserving the route's identity across
    /// rebuilds even when sibling routes appear or disappear.
    ///
    /// Pushing two routes with the same key inside one builder
    /// invocation is a programming error — only the last push wins
    /// (the entries share an [`OverlayRequestKey`] and the runtime
    /// would otherwise reconcile against the same overlay slot).
    pub fn push(&mut self, key: u64, route: OverlayRoute) {
        self.routes.push((key, route));
    }
}

impl Default for OverlayStackBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// View wrapper produced by
/// [`ViewExt::overlay_stack`](crate::component::ViewExt::overlay_stack).
/// Wraps `inner` and emits a stack of overlay routes alongside it.
pub struct OverlayStack<V> {
    inner: V,
    builder: OverlayStackBuilderFn,
}

impl<V> OverlayStack<V> {
    /// Internal constructor used by the modifier trait. Public so
    /// other modifiers can wrap a child in an `OverlayStack` directly.
    pub fn new<F>(inner: V, builder: F) -> Self
    where
        F: Fn(&mut OverlayStackBuilder) + Send + Sync + 'static,
    {
        Self {
            inner,
            builder: Arc::new(builder),
        }
    }
}

/// Element backing [`OverlayStack`]. Forwards layout and rendering to
/// the wrapped child, and implements [`OverlayProvider`] to emit the
/// declared routes each collection pass.
pub struct OverlayStackElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    builder: OverlayStackBuilderFn,
    /// Stable mapping from caller-supplied `u64` keys to framework
    /// [`OverlayRequestKey`]s. Allocated lazily inside
    /// `collect_overlay_requests`. Interior mutability is required
    /// because the method takes `&self`. The map grows monotonically
    /// over the element's lifetime; entries are never removed because
    /// routes can reappear after disappearing.
    request_keys: RefCell<HashMap<u64, OverlayRequestKey>>,
    /// Content generation stamped onto emitted requests (audit C-019).
    /// Bumped on every provider rebuild — the builder closure is
    /// replaced wholesale each rebuild and may capture fresh state — so
    /// the overlay sync runs the full fresh-props reconcile only across
    /// a generation change.
    content_generation: u64,
}

impl<V: View> View for OverlayStack<V> {
    type Element = OverlayStackElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        OverlayStackElement {
            id: ElementId::new(),
            child: self.inner.build_any(ctx),
            child_bounds: Rect::ZERO,
            builder: self.builder.clone(),
            request_keys: RefCell::new(HashMap::new()),
            content_generation: 0,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the inner child's outcome
    /// passes through; a type switch is structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        // The builder closure is replaced wholesale on each rebuild —
        // even closures that look identical at the call site are
        // freshly allocated, and we want the newest captures. Audit
        // C-019: those captures feed the emitted route content, so the
        // requests must cross the sync's generation gate.
        element.content_generation = element.content_generation.wrapping_add(1);
        element.builder = self.builder.clone();
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.inner, element.child.as_mut(), ctx);
        if type_matched {
            child_outcome
        } else {
            element.child = self.inner.build_any(ctx);
            crate::component::RebuildOutcome::StructureChanged
        }
    }
}

impl Element for OverlayStackElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward our constraints to the child, adopt its
        // size, and record the child's full-bleed LOCAL bounds.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        let own = constraints.constrain(size);
        self.child_bounds = Rect::new(Point::ZERO, own);
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.child.render(ctx, size);
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        Some(self)
    }
}

impl OverlayProvider for OverlayStackElement {
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        let mut builder = OverlayStackBuilder::new();
        (self.builder)(&mut builder);
        let mut keys = self.request_keys.borrow_mut();
        for (user_key, route) in builder.routes {
            // Allocate or reuse the framework-side OverlayRequestKey
            // so the runtime's per-key diff sees a stable identity
            // for this logical route across rebuilds.
            let kui_key = *keys.entry(user_key).or_default();
            let mut request = route.with_request_key(kui_key).into_request();
            request.content_generation = self.content_generation;
            requests.push(request);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::Empty;
    use crate::overlay::Placement;
    use crate::style::Color;

    fn rect_factory() -> super::super::types::OverlayViewFactory {
        Arc::new(|| Box::new(crate::component::RectView::new()) as Box<dyn AnyView>)
    }

    #[test]
    fn builder_records_routes_in_push_order() {
        let mut b = OverlayStackBuilder::new();
        b.push(7, OverlayRoute::modal(rect_factory()));
        b.push(
            42,
            OverlayRoute::popup(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Placement::BottomStart,
                rect_factory(),
            ),
        );
        assert_eq!(b.routes.len(), 2);
        assert_eq!(b.routes[0].0, 7);
        assert_eq!(b.routes[1].0, 42);
    }

    #[test]
    fn request_keys_are_stable_across_builder_invocations() {
        let element = OverlayStackElement {
            id: ElementId::new(),
            child: Empty.build_any(&mut empty_build_context()),
            child_bounds: Rect::ZERO,
            builder: Arc::new(|b| {
                b.push(11, OverlayRoute::modal(rect_factory()));
            }),
            request_keys: RefCell::new(HashMap::new()),
            content_generation: 0,
        };

        let mut first = Vec::new();
        element.collect_overlay_requests(&mut first);
        let mut second = Vec::new();
        element.collect_overlay_requests(&mut second);
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(
            first[0].key, second[0].key,
            "same user_key must map to the same framework OverlayRequestKey \
             across collection passes"
        );
    }

    #[test]
    fn different_user_keys_get_different_request_keys() {
        let _ = Color::BLACK; // silence unused style import in production builds
        let element = OverlayStackElement {
            id: ElementId::new(),
            child: Empty.build_any(&mut empty_build_context()),
            child_bounds: Rect::ZERO,
            builder: Arc::new(|b| {
                b.push(1, OverlayRoute::modal(rect_factory()));
                b.push(2, OverlayRoute::modal(rect_factory()));
            }),
            request_keys: RefCell::new(HashMap::new()),
            content_generation: 0,
        };

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        assert_eq!(requests.len(), 2);
        assert_ne!(requests[0].key, requests[1].key);
    }

    fn empty_build_context() -> BuildContext<'static> {
        use crate::environment::Environment;
        // Test-only static env used for build_any plumbing of the
        // child node. We don't need any subscriptions for the
        // OverlayStack route-key tests; just a build context that
        // satisfies the API.
        static ENV: std::sync::OnceLock<Environment> = std::sync::OnceLock::new();
        let env = ENV.get_or_init(Environment::new);
        BuildContext::new(env)
    }
}
