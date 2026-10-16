//! Frosted-glass surface that wraps a child view with a translucent
//! backdrop-blurred rounded rect, optional fill, and optional border —
//! emitted in the only correct order so the GPU composite stays inside
//! the rounded shape.
//!
//! Use this instead of stacking `RectView::new().backdrop_blur(...)` and
//! `corner_radius(...)` manually. The leaf-primitive setter on `RectView`
//! makes the clip *optional* and order-dependent; consumers that compose
//! it incorrectly produce a wedge-shaped artifact past each rounded
//! corner because the composite quad bleeds the blurred backdrop. This
//! composite owns the composition order and forces the consumer to
//! think in terms of "frosted surface" rather than "rect with a blur
//! attribute," matching how Flutter's `ClipRRect(child: BackdropFilter)`
//! pattern enforces structural correctness.
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::frosted_surface;
//! use kui::style::{Color, Stroke};
//!
//! frosted_surface(content)
//!     .corner_radius(6.0)
//!     .blur(8.0)
//!     .fill(Color::rgba(0x12, 0x17, 0x22, 0xC0))
//!     .border(Stroke::new(Color::rgba(0x27, 0x32, 0x44, 0xFF), 1.0))
//! ```

use crate::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, InputEvent, Lifecycle, RetainedRemovals, View,
};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, CornerRadii, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::{BoxStyle, RenderContext};
use crate::style::{Paint, Stroke};

/// Wrap `content` in a frosted-glass surface (translucent
/// backdrop-blurred rounded rect with optional fill and border).
///
/// The defaults render no surface at all — call `.blur`, `.fill`, and/or
/// `.border` on the returned builder to make it visible. `.corner_radius`
/// applies to the fill, the backdrop-blur clip, and the border in one
/// call. See the [module docs](crate::composites::frosted_surface) for
/// why this composite exists.
#[inline]
pub fn frosted_surface<V: View>(content: V) -> FrostedSurface<V> {
    FrostedSurface::new(content)
}

/// View returned by [`frosted_surface`]. Builder pattern; all setters
/// take `self` by value.
#[derive(Debug, Clone)]
pub struct FrostedSurface<Content> {
    content: Content,
    corner_radii: CornerRadii,
    blur_radius: f32,
    fill: Option<Paint>,
    border: Option<Stroke>,
}

impl<Content: View> FrostedSurface<Content> {
    /// Create a frosted-surface wrapper with no surface chrome — set
    /// blur/fill/border via the builder methods.
    #[inline]
    pub fn new(content: Content) -> Self {
        Self {
            content,
            corner_radii: CornerRadii::ZERO,
            blur_radius: 0.0,
            fill: None,
            border: None,
        }
    }

    /// Set a uniform corner radius applied to the fill, the backdrop
    /// blur clip, and the border.
    #[inline]
    #[must_use]
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radii = CornerRadii::all(radius);
        self
    }

    /// Set per-corner radii.
    #[inline]
    #[must_use]
    pub fn corner_radii(mut self, radii: CornerRadii) -> Self {
        self.corner_radii = radii;
        self
    }

    /// Set the backdrop blur radius (in CSS pixels). `0.0` disables the
    /// blur entirely; any positive value enables it.
    #[inline]
    #[must_use]
    pub fn blur(mut self, radius: f32) -> Self {
        self.blur_radius = radius.max(0.0);
        self
    }

    /// Set the surface fill (typically a translucent token like
    /// `theme.colors.overlay`). Without a fill, the blurred backdrop
    /// shows through directly.
    #[inline]
    #[must_use]
    pub fn fill(mut self, paint: impl Into<Paint>) -> Self {
        self.fill = Some(paint.into());
        self
    }

    /// Set a 1-px-ish border stroke on the surface.
    #[inline]
    #[must_use]
    pub fn border(mut self, stroke: Stroke) -> Self {
        self.border = Some(stroke);
        self
    }
}

impl<Content: View> View for FrostedSurface<Content> {
    type Element = FrostedSurfaceElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FrostedSurfaceElement {
            id: ElementId::new(),
            children: vec![self.content.build_any(ctx)],
            child_bounds: vec![Rect::ZERO],
            corner_radii: self.corner_radii,
            blur_radius: self.blur_radius,
            fill: self.fill.clone(),
            border: self.border,
            content_size: Size::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): surface styling is
    /// content-level; the content's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let surface_changed = element.corner_radii != self.corner_radii
            || (element.blur_radius - self.blur_radius).abs() > f32::EPSILON
            || element.fill != self.fill
            || element.border != self.border;
        element.corner_radii = self.corner_radii;
        element.blur_radius = self.blur_radius;
        element.fill = self.fill.clone();
        element.border = self.border;

        let (content_outcome, matched) = Reconciler::reconcile_any_with_outcome(
            &self.content,
            element.children[0].as_mut(),
            ctx,
        );
        let child_outcome = if matched {
            content_outcome
        } else {
            let old = std::mem::replace(
                &mut element.children[0],
                Reconciler::build_settled(&self.content, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };

        let own = if surface_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        let outcome = own.merge(child_outcome);
        if outcome.any_change() {
            element.invalidate_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`FrostedSurface`].
///
/// One child: the content. Surface chrome (backdrop blur, fill, border)
/// is rendered directly by this element so the composition order
/// (blur → fill → border → content) is fixed and not subject to consumer
/// error.
pub struct FrostedSurfaceElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    corner_radii: CornerRadii,
    blur_radius: f32,
    fill: Option<Paint>,
    border: Option<Stroke>,
    content_size: Size,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl FrostedSurfaceElement {
    #[inline]
    pub fn invalidate_layout(&mut self) {
        self.dirty.mark_layout();
    }
}

impl Element for FrostedSurfaceElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward our constraints to the content child
        // (the owner caches the subtree), adopt its size, and record the
        // child's full-bleed LOCAL bounds.
        self.content_size = ctx.layout_child(&mut self.children[0], constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, self.content_size);
        constraints.constrain(self.content_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if size.width <= 0.0 || size.height <= 0.0 {
            // Still render content so layout-only consumers don't lose
            // their child paint when the wrapper is degenerate.
            self.children[0].render_culled(ctx, size);
            return;
        }

        let bounds = Rect::new(Point::ZERO, size);
        let radii = self.corner_radii.clamp_to_size(size);

        // Order is the entire point of this composite. Backdrop blur
        // emits a primitive whose composite reads the framebuffer behind
        // the surface; the corner radii passed here drive the SDF mask
        // in the composite shader (see render/shaders/blur.wgsl) so the
        // blurred output is clipped to the rounded shape — without
        // them the consumer's setup leaks a rectangular wedge past each
        // corner.
        if self.blur_radius > 0.0 {
            ctx.draw_backdrop_blur(bounds, radii, self.blur_radius);
        }
        if self.fill.is_some() || self.border.is_some() {
            ctx.draw_rect(
                bounds,
                &BoxStyle {
                    fill: self.fill.clone(),
                    stroke: self.border,
                    corner_radii: radii,
                    shadows: Vec::new(),
                },
            );
        }

        // Content paints on top of the surface.
        use crate::layout::Transform2D;
        ctx.push_transform(Transform2D::from_translation(self.child_bounds[0].origin));
        self.children[0].render_culled(ctx, self.child_bounds[0].size);
        ctx.pop_transform();
        self.retained.render(ctx);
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

    fn wants_fill(&self, axis: Axis) -> bool {
        self.children.first().is_some_and(|c| c.wants_fill(axis))
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        self.children.first().is_some_and(|c| c.ceilings_axis(axis))
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl EventHandler for FrostedSurfaceElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Forward events to the content child so wrapping a clickable
        // surface in a `frosted_surface(...)` does not silently swallow
        // input. The surface itself does not consume events.
        self.children[0].on_event(event, ctx, bounds)
    }
}

impl Lifecycle for FrostedSurfaceElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

#[cfg(test)]
mod tests {
    // Render-pipeline contract for `frosted_surface` (composition order,
    // corner_radii passed through to BackdropBlurPrimitive, multi-frame
    // pixel stability) is exercised by the GPU integration test in
    // `crates/kui-test/tests/backdrop_blur_feedback.rs`. The tests below
    // only cover the View/Element wiring that does not need a render
    // harness.

    use super::*;
    use crate::component::primitives::TextView;
    use crate::layout::CornerRadii;
    use crate::style::Color;

    #[test]
    fn builder_round_trips_surface_params() {
        let view = frosted_surface(TextView::new("hi"))
            .corner_radius(6.0)
            .blur(8.0)
            .fill(Color::rgba(0, 0, 0, 0xC0))
            .border(Stroke::new(Color::rgba(0xFF, 0xFF, 0xFF, 0x40), 1.0));
        assert_eq!(view.corner_radii, CornerRadii::all(6.0));
        assert!((view.blur_radius - 8.0).abs() < f32::EPSILON);
        assert!(view.fill.is_some());
        assert!(view.border.is_some());
    }

    #[test]
    fn defaults_have_no_surface_chrome() {
        // Without explicit blur/fill/border the wrapper is invisible —
        // only the child renders. Protects against accidental chrome
        // added by future "convenience" defaults.
        let view = frosted_surface(TextView::new("hi"));
        assert_eq!(view.corner_radii, CornerRadii::ZERO);
        assert_eq!(view.blur_radius, 0.0);
        assert!(view.fill.is_none());
        assert!(view.border.is_none());
    }

    #[test]
    fn negative_blur_clamps_to_zero() {
        // The composite shader treats radius as physical pixels and a
        // negative value would underflow the gaussian sample loop.
        let view = frosted_surface(TextView::new("hi")).blur(-5.0);
        assert_eq!(view.blur_radius, 0.0);
    }
}
