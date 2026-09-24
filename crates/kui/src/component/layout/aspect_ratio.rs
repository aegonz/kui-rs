//! Aspect-ratio enforcing layout wrapper.
//!
//! [`AspectRatio`] forces the wrapped subtree to lay out at a specific
//! width-to-height ratio. The wrapper picks the largest (Fit) or smallest
//! (Fill) rectangle of that ratio that satisfies the parent's proposal,
//! then proposes that exact rectangle to the child.
//!
//! Mirrors SwiftUI's `.aspectRatio(_:contentMode:)`.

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

/// How the aspect-ratio'd content should be sized within the parent's proposal.
///
/// Mirrors SwiftUI's `ContentMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentMode {
    /// Pick the **largest** rectangle of the target ratio that fits **inside**
    /// the parent's proposal. The result is letterboxed: at least one of the
    /// proposed dimensions is met exactly, the other is smaller.
    #[default]
    Fit,
    /// Pick the **smallest** rectangle of the target ratio that **covers** the
    /// parent's proposal. At least one of the proposed dimensions is met
    /// exactly, the other extends beyond. Combine with `.clip_shape` (Phase 6)
    /// or `ScrollView` to control overflow.
    Fill,
}

/// View wrapper that forces its child to a specific width-to-height ratio.
#[derive(Debug, Clone)]
pub struct AspectRatio<V> {
    content: V,
    /// Width divided by height. Must be a finite, positive number.
    ratio: f32,
    mode: ContentMode,
}

impl<V: View> AspectRatio<V> {
    /// Wrap `content` so it always lays out at `ratio` (width / height).
    ///
    /// Non-finite or non-positive ratios are clamped to a minimum so the
    /// wrapper never produces NaN or negative sizes.
    #[inline]
    pub fn new(content: V, ratio: f32, mode: ContentMode) -> Self {
        let ratio = if ratio.is_finite() && ratio > 0.0 {
            ratio
        } else {
            f32::EPSILON
        };
        Self {
            content,
            ratio,
            mode,
        }
    }
}

impl<V: View> View for AspectRatio<V> {
    type Element = AspectRatioElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AspectRatioElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            ratio: self.ratio,
            mode: self.mode,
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
        let ratio_changed = (element.ratio - self.ratio).abs() > f32::EPSILON;
        let mode_changed = element.mode != self.mode;
        element.ratio = self.ratio;
        element.mode = self.mode;

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if ratio_changed || mode_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
        } else {
            let old = std::mem::replace(
                &mut element.child,
                crate::component::ElementNode::from_view(&self.content, ctx),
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

/// Element backing [`AspectRatio`].
pub struct AspectRatioElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    ratio: f32,
    mode: ContentMode,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl AspectRatioElement {
    /// Current target ratio (width / height).
    #[inline]
    pub const fn ratio(&self) -> f32 {
        self.ratio
    }

    /// Current content mode.
    #[inline]
    pub const fn content_mode(&self) -> ContentMode {
        self.mode
    }
}

impl Element for AspectRatioElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Pick the aspect-correct rectangle for the incoming constraints, then
        // propose it to the child as a tight box (the owner lays the child's
        // subtree out + caches it). The child is positioned at the local origin
        // at the aspect size.
        let size = compute_aspect_size_from_constraints(constraints, self.ratio, self.mode);
        let _ = ctx.layout_child(&mut self.child, BoxConstraints::tight(size), true);
        self.child_bounds = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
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

/// Compute the aspect-ratio'd size from [`BoxConstraints`]: reads the bounded
/// maxima off the constraints (∞ ⇒ unconstrained axis) and feeds them to
/// [`fit_into`].
fn compute_aspect_size_from_constraints(
    constraints: BoxConstraints,
    ratio: f32,
    mode: ContentMode,
) -> Size {
    let ratio = if ratio.is_finite() && ratio > 0.0 {
        ratio
    } else {
        f32::EPSILON
    };

    let bound_w = constraints
        .has_bounded_width()
        .then_some(constraints.max.width);
    let bound_h = constraints
        .has_bounded_height()
        .then_some(constraints.max.height);

    match (bound_w, bound_h) {
        (Some(max_w), Some(max_h)) => fit_into(max_w, max_h, ratio, mode),
        (Some(max_w), None) => Size::new(max_w, max_w / ratio),
        (None, Some(max_h)) => Size::new(max_h * ratio, max_h),
        (None, None) => Size::new(ratio, 1.0),
    }
}

fn fit_into(max_w: f32, max_h: f32, ratio: f32, mode: ContentMode) -> Size {
    let h_from_w = max_w / ratio;
    let w_from_h = max_h * ratio;
    match mode {
        ContentMode::Fit => {
            // Largest rect of `ratio` that fits inside (max_w, max_h).
            if h_from_w <= max_h {
                Size::new(max_w, h_from_w)
            } else {
                Size::new(w_from_h, max_h)
            }
        }
        ContentMode::Fill => {
            // Smallest rect of `ratio` that covers (max_w, max_h).
            if h_from_w >= max_h {
                Size::new(max_w, h_from_w)
            } else {
                Size::new(w_from_h, max_h)
            }
        }
    }
}

impl Lifecycle for AspectRatioElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for AspectRatioElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;

    fn assert_close(a: f32, b: f32) {
        assert!(
            (a - b).abs() < 0.001,
            "expected {a} ≈ {b} (diff = {})",
            (a - b).abs()
        );
    }

    #[test]
    fn fit_letterboxes_into_wider_box() {
        // 16:9 inside a 200x200 proposal → fits at 200x112.5
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            16.0 / 9.0,
            ContentMode::Fit,
        );
        assert_close(size.width, 200.0);
        assert_close(size.height, 200.0 * 9.0 / 16.0);
    }

    #[test]
    fn fit_letterboxes_into_taller_box() {
        // 16:9 inside a 100x300 proposal → fits at 100x56.25 (width is the
        // limiter since 16:9 is wider than the proposal box).
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::loose(Size::new(100.0, 300.0)),
            16.0 / 9.0,
            ContentMode::Fit,
        );
        assert_close(size.width, 100.0);
        assert_close(size.height, 100.0 * 9.0 / 16.0);
    }

    #[test]
    fn fill_covers_wider_box() {
        // 16:9 covering a 200x200 proposal → 355.55x200
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            16.0 / 9.0,
            ContentMode::Fill,
        );
        assert_close(size.width, 200.0 * 16.0 / 9.0);
        assert_close(size.height, 200.0);
    }

    #[test]
    fn fill_covers_taller_box() {
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::loose(Size::new(100.0, 300.0)),
            16.0 / 9.0,
            ContentMode::Fill,
        );
        assert_close(size.width, 300.0 * 16.0 / 9.0);
        assert_close(size.height, 300.0);
    }

    #[test]
    fn unconstrained_height_uses_width_to_drive_height() {
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::new(Size::new(0.0, 0.0), Size::new(120.0, f32::INFINITY)),
            2.0,
            ContentMode::Fit,
        );
        assert_close(size.width, 120.0);
        assert_close(size.height, 60.0);
    }

    #[test]
    fn unconstrained_width_uses_height_to_drive_width() {
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::new(Size::new(0.0, 0.0), Size::new(f32::INFINITY, 60.0)),
            2.0,
            ContentMode::Fit,
        );
        assert_close(size.width, 120.0);
        assert_close(size.height, 60.0);
    }

    #[test]
    fn fully_unconstrained_returns_unit_rect() {
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::unbounded(),
            16.0 / 9.0,
            ContentMode::Fit,
        );
        assert_close(size.width, 16.0 / 9.0);
        assert_close(size.height, 1.0);
    }

    #[test]
    fn invalid_ratio_is_clamped_not_panic() {
        let size = compute_aspect_size_from_constraints(
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            0.0,
            ContentMode::Fit,
        );
        assert!(size.width.is_finite());
        assert!(size.height.is_finite());

        let size = compute_aspect_size_from_constraints(
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            f32::NAN,
            ContentMode::Fit,
        );
        assert!(size.width.is_finite());
        assert!(size.height.is_finite());
    }

    #[test]
    fn aspect_ratio_view_layout_returns_aspect_size() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = AspectRatio::new(Empty, 16.0 / 9.0, ContentMode::Fit);
        let mut element = view.build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(160.0, 200.0)),
            &mut layout_ctx,
        );
        assert_close(size.width, 160.0);
        assert_close(size.height, 90.0);
    }

    #[test]
    fn rebuild_swaps_mode() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut element =
            AspectRatio::new(Empty, 16.0 / 9.0, ContentMode::Fit).build(&mut build_ctx);
        assert_eq!(element.content_mode(), ContentMode::Fit);

        AspectRatio::new(Empty, 16.0 / 9.0, ContentMode::Fill)
            .rebuild(&mut element, &mut build_ctx);
        assert_eq!(element.content_mode(), ContentMode::Fill);
    }

    #[test]
    fn rebuild_swaps_ratio() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut element =
            AspectRatio::new(Empty, 16.0 / 9.0, ContentMode::Fit).build(&mut build_ctx);
        assert_close(element.ratio(), 16.0 / 9.0);

        AspectRatio::new(Empty, 4.0 / 3.0, ContentMode::Fit).rebuild(&mut element, &mut build_ctx);
        assert_close(element.ratio(), 4.0 / 3.0);
    }
}
