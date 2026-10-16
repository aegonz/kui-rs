//! `.z_index(value)` modifier for sibling paint and hit-test ordering.
//!
//! Layered parents (currently [`crate::component::layout::ZStack`]) sort their
//! direct children by [`Element::z_index`] before scheduling paint and event
//! passes. Higher z paints later (visually on top) and is hit-tested first.
//! Equal values preserve declaration order via stable sort, matching SwiftUI's
//! `.zIndex(_:)` and CSS's `z-index` property.
//!
//! Non-layered parents (`VStack`, `HStack`, list-like containers) ignore the
//! z-index — their children do not overlap geometrically. The override is still
//! observable, but those parents have no reason to consult it.
//!
//! # Example
//!
//! ```ignore
//! ZStack::new((
//!     Background::filled(Color::WHITE),
//!     Badge::new("PRO").z_index(10), // paints above siblings, hit-tested first
//!     content,
//! ))
//! ```

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Stamp a sibling-order paint and hit-test bias on the wrapped subtree.
///
/// See module documentation for the full semantics.
#[derive(Debug, Clone)]
pub struct ZIndex<V> {
    content: V,
    z_index: i32,
}

impl<V: View> ZIndex<V> {
    /// Wrap `content` and assign it `z_index` for sibling paint/hit ordering.
    #[inline]
    pub const fn new(content: V, z_index: i32) -> Self {
        Self { content, z_index }
    }
}

impl<V: View> View for ZIndex<V> {
    type Element = ZIndexElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ZIndexElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            z_index: self.z_index,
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
        let z_changed = element.z_index != self.z_index;
        element.z_index = self.z_index;

        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx);
        let outcome = if matched {
            let own = if z_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.content, ctx),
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

/// Element backing [`ZIndex`].
pub struct ZIndexElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    z_index: i32,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl ZIndexElement {
    /// The configured z-index value.
    #[inline]
    pub const fn value(&self) -> i32 {
        self.z_index
    }
}

impl Element for ZIndexElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: pass constraints straight through, take the
        // child's size, and position the child at the local origin (the old
        // `layout_children` stored `Rect::new(ZERO, bounds.size)`).
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        child_size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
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
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn z_index(&self) -> i32 {
        self.z_index
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for ZIndexElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ZIndexElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;

    #[test]
    fn z_index_default_is_zero() {
        let element = Empty.build(&mut BuildContext::new(&Environment::new()));
        assert_eq!(Element::z_index(&element), 0);
    }

    #[test]
    fn z_index_wrapper_returns_configured_value() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = ZIndex::new(Empty, 5).build(&mut ctx);
        assert_eq!(element.z_index(), 5);
        assert_eq!(Element::z_index(&element), 5);
    }

    #[test]
    fn rebuild_updates_z_value() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = ZIndex::new(Empty, 1).build(&mut ctx);
        assert_eq!(element.z_index(), 1);

        let updated = ZIndex::new(Empty, -3);
        let _ = updated.rebuild(&mut element, &mut ctx);
        assert_eq!(element.z_index(), -3);
    }

    #[test]
    fn negative_z_is_supported() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = ZIndex::new(Empty, i32::MIN).build(&mut ctx);
        assert_eq!(element.z_index(), i32::MIN);
    }
}
