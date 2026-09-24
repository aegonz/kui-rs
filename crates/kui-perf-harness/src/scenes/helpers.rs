//! Shared scene helpers.
//!
//! `AnimatedTranslate` is a minimal custom View+Element that pushes a
//! translate transform around its child during render. Used by the
//! `animated_boundary*` scenes to drive an outer transform animation
//! over a `.repaint_boundary()` subtree.
//!
//! Kept in `kui-perf-harness` (not promoted to `kui`) because the kui
//! crate has no first-class `.transform()` modifier today — production
//! code threads transforms via layout containers' child positioning.
//! Promoting this to a public modifier is a separate design question
//! (see plan A6 / ADR-007).

use kui::component::{AnyView, BuildContext, DirtyFlags, Element, ElementNode, LayoutCtx, View};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use kui::reconciler::Reconciler;
use kui::render::RenderContext;

/// Wraps a child view in an outer transform that translates by
/// `translate` (x, y).
///
/// Rebuilding with a different translate updates the element in place;
/// the child is reconciled (so its dirty state is preserved across
/// outer rebuilds).
pub struct AnimatedTranslate<C: View> {
    pub translate: (f32, f32),
    pub child: C,
}

impl<C: View> View for AnimatedTranslate<C> {
    type Element = AnimatedTranslateElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AnimatedTranslateElement {
            id: ElementId::new(),
            translate: self.translate,
            child: self.child.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        let translate_changed = element.translate != self.translate;
        element.translate = self.translate;

        let (child_changed, matched) =
            Reconciler::reconcile_any(&self.child, element.child.as_mut(), ctx);
        if !matched {
            element.child = self.child.build_any(ctx);
            return true;
        }
        translate_changed || child_changed
    }
}

pub struct AnimatedTranslateElement {
    id: ElementId,
    translate: (f32, f32),
    child: ElementNode,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

impl Element for AnimatedTranslateElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        ctx.push_transform(Transform2D::translate(self.translate.0, self.translate.1));
        self.child.render(ctx, size);
        ctx.pop_transform();
    }

    fn element_id(&self) -> ElementId {
        self.id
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
}

/// Triangle-wave translate phase: sweeps `0..amplitude..0` over
/// `period` frames. Pure translate (no scale, no rotation) so the
/// Phase 4 translate-only fast path applies.
pub fn triangle_wave(tick: u64, period: u64, amplitude: f32) -> f32 {
    let phase = (tick % period) as f32;
    let half = period as f32 / 2.0;
    if phase < half {
        phase * (amplitude / half)
    } else {
        amplitude - (phase - half) * (amplitude / half)
    }
}
