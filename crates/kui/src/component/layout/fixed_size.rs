//! Fixed size modifier for using a view's ideal size.
//!
//! This module provides [`FixedSize`] which forces a view to use its
//! ideal (natural) size rather than expanding to fill available space.
//! This is equivalent to SwiftUI's `.fixedSize()` modifier.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A modifier that forces a view to use its ideal size.
///
/// By default, many views expand to fill available space. `FixedSize`
/// measures the child with unconstrained proposals to determine its
/// natural size, then uses that size instead of expanding.
///
/// # Example
///
/// ```ignore
/// // Force both dimensions to ideal size
/// RectView::new()
///     .overlay(TextView::new("Hello"))
///     .fixed_size()
///
/// // Only fix the horizontal dimension
/// TextView::new("A very long text...")
///     .fixed_size_horizontal()
/// ```
#[derive(Debug, Clone)]
pub struct FixedSize<V> {
    child: V,
    horizontal: bool,
    vertical: bool,
}

impl<V: View> FixedSize<V> {
    /// Create a fixed size wrapper that fixes both dimensions.
    #[inline]
    pub fn new(child: V) -> Self {
        Self {
            child,
            horizontal: true,
            vertical: true,
        }
    }

    /// Create a fixed size wrapper that only fixes the horizontal dimension.
    #[inline]
    pub fn horizontal(child: V) -> Self {
        Self {
            child,
            horizontal: true,
            vertical: false,
        }
    }

    /// Create a fixed size wrapper that only fixes the vertical dimension.
    #[inline]
    pub fn vertical(child: V) -> Self {
        Self {
            child,
            horizontal: false,
            vertical: true,
        }
    }
}

impl<V: View> View for FixedSize<V> {
    type Element = FixedSizeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FixedSizeElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            horizontal: self.horizontal,
            vertical: self.vertical,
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
        let constraints_changed =
            element.horizontal != self.horizontal || element.vertical != self.vertical;

        element.horizontal = self.horizontal;
        element.vertical = self.vertical;

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if constraints_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
        } else {
            // Type mismatch - unmount old, build new
            let old = std::mem::replace(
                &mut element.child,
                crate::component::ElementNode::from_view(&self.child, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`FixedSize`].
pub struct FixedSizeElement {
    id: ElementId,
    child: ElementNode,
    /// Whether horizontal dimension is fixed to ideal size.
    pub(crate) horizontal: bool,
    /// Whether vertical dimension is fixed to ideal size.
    pub(crate) vertical: bool,
    child_bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl Element for FixedSizeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Measure the child UNCONSTRAINED on the frozen axes to discover its
        // ideal size; pass the incoming constraint through on the unfrozen
        // axes. Frozen axes then snap to that ideal, unfrozen axes keep the
        // child's measured size.
        let child_constraints = BoxConstraints::new(
            Size::new(
                if self.horizontal {
                    0.0
                } else {
                    constraints.min.width
                },
                if self.vertical {
                    0.0
                } else {
                    constraints.min.height
                },
            ),
            Size::new(
                if self.horizontal {
                    f32::INFINITY
                } else {
                    constraints.max.width
                },
                if self.vertical {
                    f32::INFINITY
                } else {
                    constraints.max.height
                },
            ),
        );

        let ideal_size = ctx.layout_child(&mut self.child, child_constraints, true);

        // Use ideal size for fixed dimensions, respect the constraint for
        // others. On a frozen axis, clamp the ideal back into the parent's
        // range (mirrors the old `proposal.resolve(ideal)`); on an unfrozen
        // axis the child already honored the constraint, so adopt its size.
        let width = if self.horizontal {
            constraints.constrain_width(ideal_size.width)
        } else {
            ideal_size.width
        };

        let height = if self.vertical {
            constraints.constrain_height(ideal_size.height)
        } else {
            ideal_size.height
        };

        let own = constraints.constrain(Size::new(width, height));
        // Store LOCAL bounds (child fills entire container at origin 0,0).
        self.child_bounds = Rect::from_xywh(0.0, 0.0, own.width, own.height);
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        // Child renders at local origin - no transform needed (already at 0,0)
        self.child.render_culled(ctx, size);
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
        // Frozen axes can never fill — that's the whole point of FixedSize.
        // Un-frozen axes are transparent to the child's intent.
        let frozen = match axis {
            Axis::Horizontal => self.horizontal,
            Axis::Vertical => self.vertical,
        };
        if frozen {
            false
        } else {
            self.child.wants_fill(axis)
        }
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        // FixedSize's own `layout` ends with `constraints.constrain(...)`, so a
        // frozen axis honors (fills) a tight `Exact` rather than ceiling-sizing.
        // Un-frozen axes are transparent to the child's ceiling property.
        let frozen = match axis {
            Axis::Horizontal => self.horizontal,
            Axis::Vertical => self.vertical,
        };
        if frozen {
            false
        } else {
            self.child.ceilings_axis(axis)
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for FixedSizeElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for FixedSizeElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Pass ABSOLUTE bounds to child (child fills entire container)
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::RectView;
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;

    #[test]
    fn test_fixed_size_new() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = FixedSize::new(RectView::new());
        let element = view.build(&mut ctx);

        assert!(element.horizontal);
        assert!(element.vertical);
    }

    #[test]
    fn test_fixed_size_horizontal() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = FixedSize::horizontal(RectView::new());
        let element = view.build(&mut ctx);

        assert!(element.horizontal);
        assert!(!element.vertical);
    }

    #[test]
    fn test_fixed_size_vertical() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = FixedSize::vertical(RectView::new());
        let element = view.build(&mut ctx);

        assert!(!element.horizontal);
        assert!(element.vertical);
    }

    #[test]
    fn test_fixed_size_layout_uses_ideal() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // RectView with fixed size has an ideal size
        let view = FixedSize::new(RectView::new().size(50.0, 30.0));
        let mut element = view.build(&mut build_ctx);

        // Even with large proposal, should use ideal size
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.width, 50.0);
        assert_eq!(size.height, 30.0);
    }

    #[test]
    fn test_fixed_size_horizontal_only() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = FixedSize::horizontal(RectView::new().size(50.0, 30.0));
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // Width should be ideal (50), height should respect child's layout (30)
        assert_eq!(size.width, 50.0);
        assert_eq!(size.height, 30.0);
    }
}
