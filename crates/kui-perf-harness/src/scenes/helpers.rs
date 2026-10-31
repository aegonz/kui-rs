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

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, LayoutCtx, RebuildOutcome, View,
};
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
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        element.dirty.clear_rebuild();
        let translate_changed = element.translate != self.translate;
        element.translate = self.translate;

        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        if !matched {
            ctx.unmount_tree(element.child.as_mut());
            element.child = self.child.build_any(ctx);
            return RebuildOutcome::StructureChanged;
        }
        let own = if translate_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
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

#[cfg(test)]
mod tests {
    use super::*;
    use kui::component::{RebuildOutcome, VisualModifiers};
    use kui::environment::Environment;
    use kui::state::Observable;
    use kui::style::Color;
    use kui::{Reactive, component::primitives::RectView};
    use kui_test::Harness;

    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn translate_change_is_content_and_records_its_layout_id() {
        let env = Environment::new();
        let fixture = kui::test_redraw::test_redraw_harness();
        let mut ctx = fixture.build_context(&env);
        let first = AnimatedTranslate {
            translate: (0.0, 0.0),
            child: RectView::filled(Color::RED).size(40.0, 40.0),
        };
        let mut element = first.build_any(&mut ctx);
        let changed = AnimatedTranslate {
            translate: (10.0, 0.0),
            child: first.child,
        };
        let (outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&changed, element.as_mut(), &mut ctx);
        assert!(matched);
        assert_eq!(outcome, RebuildOutcome::ContentChanged);
        assert!(fixture.registry.is_layout_changed(element.element_id()));
    }

    #[test]
    fn translate_tick_uses_incremental_layout_and_replays_boundary_delta() {
        let offset = Observable::new(0.0_f32);
        let layouts = Arc::new(AtomicUsize::new(0));
        let renders = Arc::new(AtomicUsize::new(0));
        let body = Counted {
            child: RectView::filled(Color::RED).size(40.0, 40.0),
            layouts: layouts.clone(),
            renders: renders.clone(),
        };
        let source = offset.clone();
        // Counts the layouts of the element the wrapper is a child of. Laying
        // that element out is what asks the wrapper for its size again.
        let around_layouts = Arc::new(AtomicUsize::new(0));
        let around = around_layouts.clone();
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(300.0, 100.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx| Counted {
                    child: AnimatedTranslate {
                        translate: (ctx.read(&source), 0.0),
                        child: body.clone().repaint_boundary(),
                    },
                    layouts: around.clone(),
                    renders: Arc::new(AtomicUsize::new(0)),
                }))
            });
        harness.pump_until_idle();
        let (_, _, first) = harness.render_owned_recording();
        assert_eq!(first.len(), 1);
        let capture = first[0].capture_id;
        let full = harness.full_relayout_passes();
        let structural = harness.structural_version();
        let content = harness.content_version();
        let layout_count = layouts.load(Ordering::Relaxed);
        let render_count = renders.load(Ordering::Relaxed);
        let around_count = around_layouts.load(Ordering::Relaxed);

        offset.set(12.0);
        harness.pump();
        let (_, _, moved) = harness.render_owned_recording();
        assert_eq!(
            harness.structural_version(),
            structural,
            "translate must not mutate topology"
        );
        assert_eq!(
            harness.full_relayout_passes(),
            full,
            "translate must not discard the layout owner cache"
        );
        assert!(
            harness.content_version() > content,
            "the translate frame must repaint"
        );
        assert!(
            around_layouts.load(Ordering::Relaxed) > around_count,
            "incremental layout must re-lay the path the wrapper is on"
        );
        assert_eq!(
            layouts.load(Ordering::Relaxed),
            layout_count,
            "the owner's cached child layout must hit"
        );
        assert_eq!(
            renders.load(Ordering::Relaxed),
            render_count,
            "the boundary child must not render again"
        );
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].capture_id, capture);
        assert_eq!(
            moved[0].replay_delta,
            Some(Transform2D::translate(12.0, 0.0))
        );
    }

    #[derive(Clone)]
    struct Counted<V> {
        child: V,
        layouts: Arc<AtomicUsize>,
        renders: Arc<AtomicUsize>,
    }

    struct CountedElement {
        id: ElementId,
        child: ElementNode,
        bounds: [Rect; 1],
        layouts: Arc<AtomicUsize>,
        renders: Arc<AtomicUsize>,
    }

    impl<V: View> View for Counted<V> {
        type Element = CountedElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            CountedElement {
                id: ElementId::new(),
                child: self.child.build_any(ctx),
                bounds: [Rect::ZERO],
                layouts: self.layouts.clone(),
                renders: self.renders.clone(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.rebuild_outcome(element, ctx).any_change()
        }

        fn rebuild_outcome(
            &self,
            element: &mut Self::Element,
            ctx: &mut BuildContext,
        ) -> RebuildOutcome {
            let (outcome, matched) =
                Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
            assert!(matched, "the counted child keeps its type");
            outcome
        }
    }

    impl Element for CountedElement {
        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
            self.layouts.fetch_add(1, Ordering::Relaxed);
            let size = ctx.layout_child(&mut self.child, constraints, true);
            self.bounds[0] = Rect::new(Point::ZERO, size);
            size
        }

        fn render(&self, ctx: &mut RenderContext, size: Size) {
            self.renders.fetch_add(1, Ordering::Relaxed);
            self.child.render(ctx, size);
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
            &self.bounds
        }
    }

    fn boundary_body(case: usize, canvas: &kui::component::CanvasView) -> Box<dyn AnyView> {
        use kui::HStack;
        use kui::component::LayoutModifiers;
        match case {
            0 => Box::new(canvas.clone()),
            1 => Box::new(canvas.clone().frame_size(40.0, 40.0)),
            2 => Box::new(HStack::new((canvas.clone(), canvas.clone()))),
            3 => Box::new(HStack::new((
                canvas.clone().frame_size(40.0, 40.0),
                canvas.clone().frame_size(40.0, 40.0),
            ))),
            4 => Box::new(RectView::filled(Color::RED).size(40.0, 40.0)),
            5 => Box::new(HStack::new((
                RectView::filled(Color::RED).size(40.0, 40.0),
                RectView::filled(Color::BLUE).size(40.0, 40.0),
            ))),
            _ => unreachable!(),
        }
    }

    fn check_body_translate(case: usize, name: &str) {
        use kui::DynView;
        use kui::component::CanvasView;
        let offset = Observable::new(0.0_f32);
        let source = offset.clone();
        let layouts = Arc::new(AtomicUsize::new(0));
        let renders = Arc::new(AtomicUsize::new(0));
        let observed_layouts = layouts.clone();
        let observed_renders = renders.clone();
        let canvas =
            CanvasView::new(|ctx, size| ctx.fill_rect(Rect::new(Point::ZERO, size), Color::RED));
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(300.0, 100.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx| {
                    let body = Counted {
                        child: DynView::new(boundary_body(case, &canvas)),
                        layouts: Arc::new(AtomicUsize::new(0)),
                        renders: observed_renders.clone(),
                    };
                    AnimatedTranslate {
                        translate: (ctx.read(&source), 0.0),
                        child: Counted {
                            child: body.repaint_boundary(),
                            layouts: observed_layouts.clone(),
                            renders: Arc::new(AtomicUsize::new(0)),
                        },
                    }
                }))
            });
        harness.pump_until_idle();
        let (_, _, slices) = harness.render_owned_recording();
        let capture = slices.first().map(|slice| slice.capture_id);
        assert_eq!(slices.len(), usize::from(case != 2), "{name}");
        let initial_layouts = layouts.load(Ordering::Relaxed);
        let initial_renders = renders.load(Ordering::Relaxed);
        let full = harness.full_relayout_passes();
        let structural = harness.structural_version();
        for tick in 1..=3 {
            offset.set(tick as f32 * 5.0);
            harness.pump();
            let (primitives, _, slices) = harness.render_owned_recording();
            assert_eq!(
                slices.first().map(|slice| slice.capture_id),
                capture,
                "{name}, tick {tick}"
            );
            assert_eq!(
                layouts.load(Ordering::Relaxed),
                initial_layouts,
                "{name}: boundary subtree layout must be skipped"
            );
            assert_eq!(
                renders.load(Ordering::Relaxed),
                initial_renders,
                "{name}: captured child must not render"
            );
            assert_eq!(harness.full_relayout_passes(), full, "{name}");
            assert_eq!(harness.structural_version(), structural, "{name}");
            if case == 2 {
                assert!(primitives.is_empty(), "unbounded canvases draw no body");
            }
        }
        eprintln!(
            "{name}: capture={capture:?}, no boundary subtree layouts or child renders across three translate ticks"
        );
    }

    #[test]
    fn six_bodies_keep_captures_without_boundary_layout_on_translate() {
        for (case, name) in [
            "canvas",
            "frame(canvas)",
            "hstack(canvas,canvas)",
            "hstack(frame(canvas),frame(canvas))",
            "rect",
            "hstack(rect,rect)",
        ]
        .into_iter()
        .enumerate()
        {
            check_body_translate(case, name);
        }
    }
}
