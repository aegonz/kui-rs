//! Clip the child's rendering to the wrapper's resolved bounds.
//!
//! `.clipped()` never affects layout — a pure passthrough, so the
//! wrapper reports the child's natural size. It does bound rendering
//! AND hit testing (audit C-013): the visually cut-away part of the
//! subtree is not clickable or hoverable. Pair
//! it with `.frame_*()`, `.max_width()`, `.max_height()`, or any
//! parent that hands down a bounded proposal to actually produce a
//! rect that the child can overflow visually. Without that bound,
//! `.clipped()` clips to the child's own size and is a no-op.
//!
//! Use this when you want clipping but not the scrollbars or scroll
//! affordance that come with `ScrollView`.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A wrapper that clips its child's rendering to the wrapper's own
/// laid-out size. See the module docs for caveats.
///
/// # Example
///
/// ```ignore
/// use kui::component::ViewExt;
///
/// huge_content
///     .max_height(120.0)   // bounds the reported size
///     .clipped()           // bounds the rendering
/// ```
#[derive(Debug, Clone)]
pub struct Clipped<V> {
    child: V,
}

impl<V: View> Clipped<V> {
    #[inline]
    pub const fn new(child: V) -> Self {
        Self { child }
    }
}

impl<V: View> View for Clipped<V> {
    type Element = ClippedElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ClippedElement {
            id: ElementId::new(),
            child: ElementNode::from_view(&self.child, ctx),
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through so a deep
    /// structural change reaches the root while a content tick stays
    /// content. A child TYPE switch replaces the element — structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            child_outcome
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.child, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`Clipped`].
pub struct ClippedElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for ClippedElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent layout passthrough — `.clipped()` only bounds *rendering*
        // (see module docs). The child is laid out under the same constraints
        // (the owner caches it) and positioned at the local origin; a parent
        // that hands down a bounded box is what lets the child overflow visually.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render(ctx);
        let bounds = Rect::new(Point::ZERO, size);
        ctx.push_clip(bounds);
        self.child.render_culled(ctx, size);
        ctx.pop_clip();
    }

    /// `.clipped()` bounds rendering to the wrapper's rect, so hit
    /// testing clamps the subtree the same way (audit C-013): content
    /// that is visually cut away must not stay clickable or hoverable
    /// where it would be invisible.
    fn clips_content(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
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

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        self.child.wants_fill(axis)
    }

    // `ceilings_axis`: single-child wrapper — the `Element` default forwards
    // the child's ceiling property; `Clipped` itself fills a tight constraint.

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for ClippedElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ClippedElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::{Empty, RectView};
    use crate::component::{LayoutModifiers, VisualModifiers};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::render::Primitive;
    use crate::style::Color;

    #[test]
    fn clipped_build_produces_clipped_element() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = Empty.clipped();
        let _element: ClippedElement = view.build(&mut ctx);
    }

    #[test]
    fn clipped_layout_passes_child_size_through() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = RectView::new().size(50.0, 30.0).clipped();
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.width, 50.0);
        assert_eq!(size.height, 30.0);
    }

    #[test]
    fn clipped_render_emits_a_clipped_group_at_wrapper_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = RenderContext::new();

        // Child wants 200x200; outer frame caps to 50x50; .clipped()
        // wraps the cap so rendering is bounded too.
        let view = RectView::filled(Color::RED)
            .size(200.0, 200.0)
            .clipped()
            .frame_size(50.0, 50.0);
        let mut element = view.build(&mut build_ctx);

        // layout-v2: single-pass layout positions children; no separate
        // layout_children step.
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        Element::render(&element, &mut render_ctx, size);

        let primitives = render_ctx.primitives();
        let clipped_group = find_clipped_group(primitives)
            .expect("clipped() must emit a Group primitive with a clip rect");
        let clip = clipped_group.clip.expect("clip rect set");

        // The clip rect comes from `push_clip(bounds)` where bounds is
        // the wrapper's local size — i.e., 50x50. We don't pin the
        // exact origin (transforms may shift it) but width/height must
        // match the wrapper's resolved size, not the child's natural
        // 200x200.
        assert!(
            (clip.size.width - 50.0).abs() < 0.01,
            "clip width was {}, expected 50.0",
            clip.size.width,
        );
        assert!(
            (clip.size.height - 50.0).abs() < 0.01,
            "clip height was {}, expected 50.0",
            clip.size.height,
        );
    }

    fn find_clipped_group(primitives: &[Primitive]) -> Option<&crate::render::GroupPrimitive> {
        for primitive in primitives {
            if let Primitive::Group(group) = primitive {
                if group.clip.is_some() {
                    return Some(group);
                }
                if let Some(found) = find_clipped_group(&group.primitives) {
                    return Some(found);
                }
            }
        }
        None
    }
}
