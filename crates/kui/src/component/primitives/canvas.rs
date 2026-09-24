//! Consumer-defined drawing surface.
//!
//! `CanvasView` is the escape hatch for app-specific decorative or data-driven
//! drawing that does not deserve a dedicated framework component. The framework
//! owns layout and primitive submission; the consumer owns the drawing closure.

use std::fmt;
use std::sync::Arc;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::traits::{Element, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};
use crate::render::RenderContext;

type DrawFn = dyn Fn(&mut RenderContext, Size) + Send + Sync;

/// A custom drawing view backed by a render closure.
///
/// The closure receives the local render context and final laid-out size, then
/// emits ordinary KUI render primitives. Use this for app-owned visuals such as
/// ambient backgrounds, sparklines, simple overlays, and debug surfaces.
#[derive(Clone)]
pub struct CanvasView {
    draw: Arc<DrawFn>,
}

impl CanvasView {
    /// Create a custom drawing view.
    pub fn new(draw: impl Fn(&mut RenderContext, Size) + Send + Sync + 'static) -> Self {
        Self {
            draw: Arc::new(draw),
        }
    }
}

impl fmt::Debug for CanvasView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CanvasView").finish_non_exhaustive()
    }
}

impl View for CanvasView {
    type Element = CanvasElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CanvasElement {
            id: ElementId::new(),
            draw: Arc::clone(&self.draw),
        }
    }

    /// Pointer-identity rebuild: if the incoming `CanvasView` carries the
    /// same `Arc<DrawFn>` as the element (e.g. the consumer holds the
    /// `CanvasView` on a struct and clones it across rebuilds), report
    /// `changed = false` so a wrapping `.repaint_boundary()` can keep
    /// its cache valid (`Layer`-tree `Arc::ptr_eq` short-circuit). A
    /// fresh closure — `CanvasView::new(move |...| ...)` constructed
    /// inline each rebuild — produces a fresh `Arc` and reports
    /// `changed = true` exactly as before.
    ///
    /// **Contract**: the draw closure's captures must be either
    /// immutable, or mutations to them must be *intended* not to
    /// trigger redraws. Closures that capture interior-mutable state
    /// (e.g. `Arc<Mutex<u64>>`) and mutate it externally between
    /// rebuilds will produce stale renders if the consumer holds the
    /// same `Arc<DrawFn>` across those rebuilds — construct a fresh
    /// `CanvasView::new(...)` whenever a redraw is intended, or hold
    /// the relevant state as a captured-by-value snapshot.
    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        if Arc::ptr_eq(&self.draw, &element.draw) {
            return false;
        }
        element.draw = Arc::clone(&self.draw);
        true
    }
}

/// Element backing [`CanvasView`].
#[derive(Clone)]
pub struct CanvasElement {
    id: ElementId,
    draw: Arc<DrawFn>,
}

impl fmt::Debug for CanvasElement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CanvasElement").finish_non_exhaustive()
    }
}

impl Element for CanvasElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Fill available space (zero on unbounded axes), matching the old
        // `proposal.to_finite(0.0, 0.0)`.
        let desired = Size::new(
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
        constraints.constrain(desired)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        (self.draw)(ctx, size);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::Environment;
    use crate::layout::{LayoutOwner, Point, Rect};
    use crate::render::Primitive;
    use crate::style::{Color, Stroke};

    #[test]
    fn canvas_layout_fills_proposed_space() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = CanvasView::new(|_, _| {}).build(&mut build_ctx);

        let size = element.layout(
            BoxConstraints::loose(Size::new(200.0, 150.0)),
            &mut layout_ctx,
        );

        assert_eq!(size, Size::new(200.0, 150.0));
    }

    #[test]
    fn canvas_render_invokes_consumer_draw_closure() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let view = CanvasView::new(|ctx, size| {
            ctx.draw_line(
                Point::ZERO,
                Point::new(size.width, size.height),
                Stroke::new(Color::WHITE, 1.0),
            );
        });
        let element = view.build(&mut build_ctx);
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, Size::new(100.0, 50.0));

        assert!(
            matches!(render_ctx.primitives(), [Primitive::Line(_)]),
            "canvas should emit the consumer's line primitive",
        );
    }

    #[test]
    fn canvas_rebuild_replaces_draw_closure() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut element = CanvasView::new(|ctx, _| {
            ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 1.0, 1.0), Color::RED);
        })
        .build(&mut build_ctx);
        let changed = CanvasView::new(|ctx, _| {
            ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 1.0, 1.0), Color::BLUE);
        })
        .rebuild(&mut element, &mut build_ctx);
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, Size::new(10.0, 10.0));

        assert!(changed);
        let [Primitive::Rect(rect)] = render_ctx.primitives() else {
            panic!("expected one rect primitive");
        };
        assert_eq!(rect.fill, Some(Color::BLUE.into()));
    }

    #[test]
    fn canvas_rebuild_with_same_arc_reports_unchanged() {
        // Pointer-identity rebuild contract: when the consumer holds a
        // `CanvasView` and clones it across rebuilds (same
        // `Arc<DrawFn>`), `rebuild` reports `changed = false` so a
        // wrapping `.repaint_boundary()` can keep its cache valid.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let view = CanvasView::new(|ctx, _| {
            ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 1.0, 1.0), Color::RED);
        });
        let mut element = view.build(&mut build_ctx);
        // Clone the view (same Arc) and rebuild — must report unchanged.
        let changed = view.clone().rebuild(&mut element, &mut build_ctx);
        assert!(!changed, "ptr_eq Arc must report rebuild as unchanged");
    }

    #[test]
    fn canvas_skips_zero_size() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let element = CanvasView::new(|ctx, _| {
            ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 1.0, 1.0), Color::WHITE);
        })
        .build(&mut build_ctx);
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, Size::ZERO);

        assert!(render_ctx.is_empty());
    }
}
