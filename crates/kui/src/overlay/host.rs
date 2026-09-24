//! Synthetic overlay host wrapper.
//!
//! `OverlayHost` is a private `View` inserted by `ViewContainer` between the
//! user-supplied factory output and the reconciler root. Its element form,
//! `OverlayHostElement`, has exactly two children:
//!
//! - `child[0]` — the user view's element subtree (untouched by the host).
//! - `child[1]` — the `OverlayLayerElement` that owns active overlays.
//!
//! By stitching the host into the reconciler root, the unified spatial
//! index, layout walk, render walk, and dirty-marking traversal naturally
//! include overlay subtrees. Accessibility deliberately projects the user
//! slot and laid-out overlay entries through separate authoritative passes,
//! because each overlay entry owns an independent window-space bound and
//! stable identity namespace.

use crate::component::ElementNode;

use crate::component::context::LayoutCtx;
use crate::component::{
    AnyElement, AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler,
    EventOutcome, InputEvent, OverlayProvider, RebuildOutcome, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use crate::overlay::layer::{OverlayLayer, OverlayLayerElement};
use crate::overlay::types::OverlayRequest;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// View wrapper that stitches the user view together with the overlay
/// layer at the reconciler root.
pub(crate) struct OverlayHost {
    user_view: Box<dyn AnyView>,
}

impl OverlayHost {
    /// Wrap a user view. The wrapped view must be the boxed output of the
    /// container's `ViewFactory`.
    pub(crate) fn new(user_view: Box<dyn AnyView>) -> Self {
        Self { user_view }
    }
}

impl View for OverlayHost {
    type Element = OverlayHostElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let user_element = self.user_view.build_any(ctx);
        let layer_element = ElementNode::from_view(&OverlayLayer, ctx);
        OverlayHostElement {
            id: ElementId::new(),
            children: vec![user_element, layer_element],
            child_bounds: vec![Rect::ZERO, Rect::ZERO],
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Forward the wrapped user view's
    /// [`RebuildOutcome`] up to the reconciler. The host is a
    /// pass-through wrapper with two fixed children (user view + overlay
    /// layer); the layer rebuilds separately, the user view's outcome
    /// drives the host's reported outcome. Without this override the
    /// blanket `bool → StructureChanged` default would defeat the
    /// hit-test + dirty-path caches on every user-side content rewrite.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let (outcome, matched) = Reconciler::reconcile_any_with_outcome(
            self.user_view.as_ref(),
            element.children[0].as_mut(),
            ctx,
        );
        let outcome = if matched {
            outcome
        } else {
            // User view's root type changed — replace child[0] with a
            // fresh build. Deep-unmount the consumed subtree before dropping
            // it; the structural outcome below lets the reconciler's mount
            // walk mount the fresh managed node exactly once.
            let old = std::mem::replace(&mut element.children[0], self.user_view.build_any(ctx));
            let mut old = old;
            ctx.unmount_tree(old.as_element_mut());
            RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing `OverlayHost`. Two children: the user view and the
/// overlay layer. Acts purely as a structural pass-through — no
/// focus/cursor/accessibility contributions of its own.
pub struct OverlayHostElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

impl OverlayHostElement {
    /// Index of the user view's child.
    pub(crate) const USER_VIEW: usize = 0;
    /// Index of the overlay layer's child.
    const LAYER: usize = 1;

    // Keep child access behind named accessors so the host's fixed-slot
    // invariants live in one place.

    /// Borrow the overlay layer mutably. Returns `None` only if the layer
    /// child was somehow replaced with a non-layer element — which should
    /// never happen because the host always builds a layer at child[1].
    #[allow(dead_code)]
    pub(crate) fn overlay_layer_mut(&mut self) -> Option<&mut OverlayLayerElement> {
        self.children
            .get_mut(Self::LAYER)?
            .as_any_mut()
            .downcast_mut::<OverlayLayerElement>()
    }

    /// Immutable borrow of the overlay layer.
    #[allow(dead_code)]
    pub(crate) fn overlay_layer(&self) -> Option<&OverlayLayerElement> {
        self.children
            .get(Self::LAYER)?
            .as_any()
            .downcast_ref::<OverlayLayerElement>()
    }

    /// Borrow the user view subtree mutably.
    #[allow(dead_code)]
    pub(crate) fn user_view_mut(&mut self) -> &mut dyn AnyElement {
        self.children[Self::USER_VIEW].as_mut()
    }

    /// Immutable borrow of the user view subtree.
    #[allow(dead_code)]
    pub(crate) fn user_view(&self) -> &dyn AnyElement {
        self.children[Self::USER_VIEW].as_ref()
    }

    /// Cached layout bounds of the user view in host-local coordinates.
    pub(crate) fn user_view_bounds(&self) -> Rect {
        self.child_bounds[Self::USER_VIEW]
    }
}

impl Element for OverlayHostElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // The host fills the entire window so the layer's full-window
        // barrier and absolute overlay bounds resolve correctly even when
        // the user view is intrinsically smaller (e.g., an empty
        // placeholder during early lifecycle).
        //
        // Single-pass: lay the user view out under the incoming
        // constraints (the owner caches its subtree) and record its LOCAL
        // bounds at its intrinsic size; lay the layer out and record its
        // full-window bounds. The layer's overlay *content* is still laid
        // out separately by `OverlayLayerElement::layout_overlays`, driven
        // by `ViewContainer::layout`.
        let own = Size::new(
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
        let own = constraints.constrain(own);

        let user_size = ctx.layout_child(&mut self.children[Self::USER_VIEW], constraints, true);
        self.child_bounds[Self::USER_VIEW] = Rect::new(Point::ZERO, user_size);

        // The overlay layer always covers the full window, regardless of
        // the user view's size.
        let _ = ctx.layout_child(&mut self.children[Self::LAYER], constraints, true);
        self.child_bounds[Self::LAYER] = Rect::new(Point::ZERO, own);

        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // User view first, then the overlay layer paints on top.
        self.children[Self::USER_VIEW].render(ctx, size);
        ctx.push_transform(Transform2D::IDENTITY);
        self.children[Self::LAYER].render(ctx, size);
        ctx.pop_transform();
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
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

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl OverlayProvider for OverlayHostElement {
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        // Forward to children. The user view emits requests via its
        // declarative `Modal<V>` / `Popup<V, C>` / `Tooltip<V>` wrappers;
        // the layer never emits requests (it consumes them).
        for child in &self.children {
            child.collect_overlay_requests(requests);
        }
    }
}

impl EventHandler for OverlayHostElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Positional and focused routing use the unified container paths.
        // This root-level fallback forwards synthetic events to the user view.
        self.children[Self::USER_VIEW].on_event(event, ctx, bounds)
    }
}
