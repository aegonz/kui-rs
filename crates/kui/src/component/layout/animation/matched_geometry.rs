//! Matched-geometry wrapper for persistent element transitions.

use crate::animation::{
    AnimatedField, AnimationChannel, MatchedGeometryKey, MatchedGeometryRole, Transaction,
};
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{AnyView, Element, EventHandler, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use crate::render::RenderContext;

use super::reconcile_child;

/// Matched-geometry wrapper for persistent elements.
///
/// When two views share the same matched-geometry key across rebuilds (or
/// between source and destination roles), the framework records the rect
/// of the source in the layout pass and animates the destination's visual
/// transform from the source's rect to the destination's rect.
///
/// ## Visual contract
///
/// The wrapper guarantees that the rendered position and size interpolate
/// continuously, even if a *new* layout pass produces a different target
/// rect mid-flight (the in-flight value is preserved through velocity-
/// carrying retargeting). This is verified by the test
/// `matched_geometry_visual_transform_does_not_snap_under_mid_flight_relayout`.
///
/// ## Lookahead layout
///
/// Before delegating to the child's `layout_children`, the wrapper invokes
/// [`Element::lookahead_layout`](crate::component::traits::Element::lookahead_layout)
/// on the child with the destination bounds. Container elements forward
/// the call to their children; intrinsic-size-dependent leaves (such as
/// text) re-shape against the target width. The result is that text
/// glyphs are pre-shaped at the destination width throughout the
/// animation rather than reflowing the moment the bounds change. The
/// wrapping transform still animates from source to destination, so the
/// final visual is a smooth interpolation of the pre-shaped content.
#[derive(Debug, Clone)]
pub struct MatchedGeometryEffect<Content> {
    content: Content,
    key: MatchedGeometryKey,
    role: MatchedGeometryRole,
}

impl<Content: View> MatchedGeometryEffect<Content> {
    /// Create a matched-geometry wrapper.
    #[inline]
    pub fn new(content: Content, key: MatchedGeometryKey) -> Self {
        Self {
            content,
            key,
            role: MatchedGeometryRole::Automatic,
        }
    }

    /// Mark this matched geometry participant as the source side.
    #[must_use]
    pub const fn source(mut self) -> Self {
        self.role = MatchedGeometryRole::Source;
        self
    }

    /// Mark this matched geometry participant as the destination side.
    #[must_use]
    pub const fn destination(mut self) -> Self {
        self.role = MatchedGeometryRole::Destination;
        self
    }
}

impl<Content: View> View for MatchedGeometryEffect<Content> {
    type Element = MatchedGeometryElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        MatchedGeometryElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            key: self.key,
            role: self.role,
            child_bounds: [Rect::ZERO],
            current_rect: Rect::ZERO,
            visual_rect: AnimatedField::new(Rect::ZERO),
            pending_transaction: ctx.transaction(),
            has_layout: false,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let child_outcome = reconcile_child(
            &self.content,
            &mut element.child,
            element.child_bounds[0],
            &mut element.retained,
            ctx,
        );
        let key_changed = element.key != self.key || element.role != self.role;
        element.key = self.key;
        element.role = self.role;
        element.pending_transaction = ctx.transaction();
        element.dirty.clear_rebuild();
        let own = if key_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`MatchedGeometryEffect`].
pub struct MatchedGeometryElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) key: MatchedGeometryKey,
    pub(super) role: MatchedGeometryRole,
    pub(super) child_bounds: [Rect; 1],
    pub(super) current_rect: Rect,
    pub(super) visual_rect: AnimatedField<Rect>,
    pub(super) pending_transaction: Transaction,
    pub(super) has_layout: bool,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for MatchedGeometryElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: measure the child (the owner caches it and, because
        // `BoxConstraints` carries the real max-width down, text/intrinsic
        // content shapes at the final width in one pass — the old lookahead
        // pre-shape back-channel is gone). Then record the matched-geometry
        // rect and drive the visual_rect tween, as the old `layout_children`
        // did.
        //
        // UNCERTAIN: the old `layout_children` recorded the child's ABSOLUTE
        // `bounds` (parent-assigned origin + size) into the matched-geometry
        // registry and used it as the tween target. Single-pass `layout`
        // receives only `constraints` — the wrapper's own origin is assigned by
        // its parent afterward (via cached_child_bounds), so only the LOCAL
        // rect (origin ZERO + measured size) is available here. The registry
        // record + tween therefore now operate on the LOCAL rect rather than
        // the absolute one. Green-up must decide how matched-geometry recovers
        // the absolute rect under the single-pass owner (e.g. an owner-provided
        // accumulated transform); the absolute-rect animation semantics are not
        // reproducible by the mechanical recipe alone.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        let bounds = Rect::new(Point::ZERO, child_size);
        self.child_bounds[0] = bounds;

        let previous_rect = ctx.previous_matched_geometry_for_next_record(self.key, self.role);
        ctx.record_matched_geometry_with_role(self.key, bounds, self.role);

        if !self.has_layout {
            self.visual_rect.reset_to(previous_rect.unwrap_or(bounds));
            self.has_layout = true;
        }
        self.visual_rect.set_target(
            bounds,
            self.pending_transaction
                .effective_animation(AnimationChannel::Motion),
        );
        self.current_rect = bounds;

        child_size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let visual_rect = self.visual_rect.value();
        let delta = Point::new(
            visual_rect.origin.x - self.current_rect.origin.x,
            visual_rect.origin.y - self.current_rect.origin.y,
        );
        let scale_x = if self.current_rect.size.width.abs() > f32::EPSILON {
            visual_rect.size.width / self.current_rect.size.width
        } else {
            1.0
        };
        let scale_y = if self.current_rect.size.height.abs() > f32::EPSILON {
            visual_rect.size.height / self.current_rect.size.height
        } else {
            1.0
        };
        let transform =
            Transform2D::from_translation(delta).then(&Transform2D::scale(scale_x, scale_y));
        ctx.with_transform(transform, |ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render_culled(ctx, size);
        });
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
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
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
