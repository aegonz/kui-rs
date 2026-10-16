//! [`ResponsiveFrame`] dimension-resolving frame.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::lifecycle::ElementNode;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::ResponsiveFrameSpec;

use super::shared::{AxisKind, clamp_dimension, resolve_length};

/// Clamp `value` from above by `max` only when the axis is bounded — the
/// single-axis form of the old `resolve_dimension_against_constraint`
/// (`Exact`/`AtMost` → `value.min(max)`, `Unconstrained` → `value`).
#[inline]
fn clamp_against_max(value: f32, bounded: bool, max: f32) -> f32 {
    if bounded { value.min(max) } else { value }
}

/// A frame whose dimensions resolve from typed responsive values.
#[derive(Clone, Debug)]
pub struct ResponsiveFrame<V> {
    child: V,
    spec: ResponsiveFrameSpec,
}

impl<V> ResponsiveFrame<V> {
    /// Create a responsive frame.
    #[inline]
    pub const fn new(child: V, spec: ResponsiveFrameSpec) -> Self {
        Self { child, spec }
    }
}

impl<V: View> View for ResponsiveFrame<V> {
    type Element = ResponsiveFrameElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ResponsiveFrameElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            spec: self.spec.clone(),
            child_size: Size::ZERO,
            child_bounds: Rect::ZERO,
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
        let spec_changed = element.spec != self.spec;
        element.spec = self.spec.clone();
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if spec_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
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
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ResponsiveFrame`].
pub struct ResponsiveFrameElement {
    id: ElementId,
    child: ElementNode,
    spec: ResponsiveFrameSpec,
    child_size: Size,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for ResponsiveFrameElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let style_ctx = ctx.style_context();
        let width = resolve_length(self.spec.width.as_ref(), &style_ctx, AxisKind::Inline);
        let height = resolve_length(self.spec.height.as_ref(), &style_ctx, AxisKind::Block);
        let min_width = self
            .spec
            .min_width
            .as_ref()
            .map(|value| *value.resolve(&style_ctx));
        let max_width = self
            .spec
            .max_width
            .as_ref()
            .map(|value| *value.resolve(&style_ctx));
        let min_height = self
            .spec
            .min_height
            .as_ref()
            .map(|value| *value.resolve(&style_ctx));
        let max_height = self
            .spec
            .max_height
            .as_ref()
            .map(|value| *value.resolve(&style_ctx));

        // Resolved fixed dimensions pin the child to a tight axis; otherwise
        // pass the parent's `[min, max]` on that axis through unchanged
        // (mirrors `width.map_or(proposal.width, Exact)`).
        let child_constraints = BoxConstraints::new(
            Size::new(
                width.unwrap_or(constraints.min.width),
                height.unwrap_or(constraints.min.height),
            ),
            Size::new(
                width.unwrap_or(constraints.max.width),
                height.unwrap_or(constraints.max.height),
            ),
        );

        self.child_size = ctx.layout_child(&mut self.child, child_constraints, true);
        let desired = Size::new(
            width.unwrap_or(self.child_size.width),
            height.unwrap_or(self.child_size.height),
        );
        // Clamp against the spec min/max, then against the parent's bounded
        // maxima (the old `resolve_dimension_against_constraint`, which only
        // bounds from above). `constraints.constrain` then enforces the
        // owner's `constrain(size) == size` invariant.
        let own = constraints.constrain(Size::new(
            clamp_against_max(
                clamp_dimension(desired.width, min_width, max_width),
                constraints.has_bounded_width(),
                constraints.max.width,
            ),
            clamp_against_max(
                clamp_dimension(desired.height, min_height, max_height),
                constraints.has_bounded_height(),
                constraints.max.height,
            ),
        ));
        self.child_bounds = Rect::new(Point::ZERO, own);
        own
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

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for ResponsiveFrameElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }
}

impl EventHandler for ResponsiveFrameElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
