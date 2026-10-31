//! A boundary nested in flexible stacks and stretching frames keeps its
//! capture across full relayouts.
//!
//! Each level of nesting multiplies the distinct proposals one layout pass
//! hands the boundary. It keeps its capture while that number stays within
//! what its layout memo holds, so each case also pins the number.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, LayoutCtx, LayoutModifiers,
    RebuildOutcome, View, VisualModifiers,
};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::reconciler::Reconciler;
use kui::render::{BoundaryCaptureId, RenderContext};
use kui::state::Observable;
use kui::style::Color;
use kui::{HStack, Reactive, ReactiveContext, RectView, VStack};
use kui_test::Harness;

#[derive(Default)]
struct Counts {
    proposals: Mutex<Vec<BoxConstraints>>,
    renders: AtomicUsize,
}

#[derive(Clone)]
struct CensusLeaf(Arc<Counts>);

struct CensusElement {
    id: ElementId,
    counts: Arc<Counts>,
}

impl View for CensusLeaf {
    type Element = CensusElement;

    fn build(&self, _: &mut BuildContext) -> Self::Element {
        CensusElement {
            id: ElementId::new(),
            counts: self.0.clone(),
        }
    }

    fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
        false
    }
}

impl Element for CensusElement {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, _: &mut LayoutCtx) -> Size {
        self.counts.proposals.lock().unwrap().push(constraints);
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, cx: &mut RenderContext, size: Size) {
        self.counts.renders.fetch_add(1, Ordering::Relaxed);
        cx.fill_rect(Rect::new(Point::ZERO, size), Color::RED);
    }
}

// Changes only the reconciliation outcome: the authored subtree and its
// geometry remain equal. This produces a real full layout through the host,
// without environment invalidation, resizing, or touching the boundary.
struct FullRelayout<V> {
    child: V,
    generation: u32,
}

struct FullRelayoutElement {
    id: ElementId,
    child: ElementNode,
    generation: u32,
    bounds: [Rect; 1],
    dirty: DirtyFlags,
}

impl<V: View> View for FullRelayout<V> {
    type Element = FullRelayoutElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FullRelayoutElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            generation: self.generation,
            bounds: [Rect::ZERO],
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
        let (child, matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        assert!(matched);
        assert_eq!(child, RebuildOutcome::NoChange, "census subtree is equal");
        let changed = element.generation != self.generation;
        element.generation = self.generation;
        if changed {
            RebuildOutcome::StructureChanged
        } else {
            RebuildOutcome::NoChange
        }
    }
}

impl Element for FullRelayoutElement {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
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

    fn layout(&mut self, constraints: BoxConstraints, cx: &mut LayoutCtx) -> Size {
        let size = cx.layout_child(&mut self.child, constraints, true);
        self.bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, cx: &mut RenderContext, size: Size) {
        self.child.render(cx, size);
    }
}

fn capture(harness: &mut Harness) -> BoundaryCaptureId {
    let (_, _, slices) = harness.render_owned_recording();
    assert_eq!(slices.len(), 1);
    slices[0].capture_id
}

/// What one full relayout of an unchanged tree did to the boundary in it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Relayout {
    /// Different proposals the pass handed the boundary.
    distinct_proposals: usize,
    /// Whether the frame after it replayed the capture taken before it.
    replayed: bool,
}

/// Run ten full relayouts over the unchanged tree `make` builds around a
/// boundary and report each. A replay must leave the boundary's body
/// unrendered, and a new capture must render it.
fn ten_full_relayouts<V: View>(
    make: impl Fn(CensusLeaf) -> V + Send + Sync + 'static,
) -> Vec<Relayout> {
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let tick = Observable::new(0_u32);
    let state = tick.clone();
    let make = Arc::new(make);
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(360.0, 180.0)
        .build(move || {
            let state = state.clone();
            let observed = observed.clone();
            let make = make.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                FullRelayout {
                    child: make(CensusLeaf(observed.clone())),
                    generation: cx.read(&state),
                }
            }))
        });
    harness.pump_until_idle();
    let mut previous_capture = capture(&mut harness);
    let mut previous_renders = counts.renders.load(Ordering::Relaxed);

    (1..=10)
        .map(|generation| {
            counts.proposals.lock().unwrap().clear();
            let passes = harness.full_relayout_passes();
            tick.set(generation);
            harness.pump_until_idle();
            assert_eq!(harness.full_relayout_passes(), passes + 1);

            let mut unique = Vec::new();
            for proposal in counts.proposals.lock().unwrap().iter().copied() {
                if !unique.contains(&proposal) {
                    unique.push(proposal);
                }
            }

            let current_capture = capture(&mut harness);
            let current_renders = counts.renders.load(Ordering::Relaxed);
            let replayed = current_capture == previous_capture;
            assert_eq!(current_renders == previous_renders, replayed);
            previous_capture = current_capture;
            previous_renders = current_renders;
            Relayout {
                distinct_proposals: unique.len(),
                replayed,
            }
        })
        .collect()
}

/// Every one of the ten relayouts hands the boundary `distinct_proposals`
/// proposals and replays its capture.
fn keeps_capture_across_full_relayouts<V: View>(
    distinct_proposals: usize,
    make: impl Fn(CensusLeaf) -> V + Send + Sync + 'static,
) {
    let kept = Relayout {
        distinct_proposals,
        replayed: true,
    };
    assert_eq!(ten_full_relayouts(make), [kept; 10]);
}

#[test]
fn boundary_in_a_flexible_row_keeps_capture() {
    keeps_capture_across_full_relayouts(4, |leaf| {
        HStack::new((
            leaf.repaint_boundary()
                .fill_width()
                .fill_height()
                .flexible(),
            RectView::filled(Color::BLUE).size(40.0, 40.0),
        ))
        .spacing(8.0)
    });
}

#[test]
fn boundary_in_a_row_in_a_row_keeps_capture() {
    keeps_capture_across_full_relayouts(6, |leaf| {
        HStack::new((
            HStack::new((
                leaf.repaint_boundary()
                    .fill_width()
                    .fill_height()
                    .flexible(),
                RectView::filled(Color::BLUE).size(40.0, 40.0),
            ))
            .spacing(8.0)
            .fill_width()
            .fill_height()
            .flexible(),
            RectView::filled(Color::GREEN).size(60.0, 60.0),
        ))
        .spacing(12.0)
    });
}

#[test]
fn boundary_in_a_row_in_a_column_keeps_capture() {
    keeps_capture_across_full_relayouts(6, |leaf| {
        VStack::new((
            HStack::new((
                leaf.repaint_boundary()
                    .fill_width()
                    .fill_height()
                    .flexible(),
                RectView::filled(Color::BLUE).size(40.0, 40.0),
            ))
            .spacing(8.0)
            .fill_width()
            .fill_height()
            .flexible(),
            RectView::filled(Color::GREEN).size(60.0, 60.0),
        ))
        .spacing(12.0)
    });
}

#[test]
fn boundary_in_a_column_in_a_row_keeps_capture() {
    keeps_capture_across_full_relayouts(6, |leaf| {
        HStack::new((
            VStack::new((
                leaf.repaint_boundary()
                    .fill_width()
                    .fill_height()
                    .flexible(),
                RectView::filled(Color::BLUE).size(40.0, 40.0),
            ))
            .spacing(8.0)
            .fill_width()
            .fill_height()
            .flexible(),
            RectView::filled(Color::GREEN).size(60.0, 60.0),
        ))
        .spacing(12.0)
    });
}

#[test]
fn boundary_in_a_row_in_a_column_in_a_row_keeps_capture() {
    keeps_capture_across_full_relayouts(9, |leaf| {
        HStack::new((
            VStack::new((
                HStack::new((
                    leaf.repaint_boundary()
                        .fill_width()
                        .fill_height()
                        .flexible(),
                    RectView::filled(Color::BLUE).size(40.0, 40.0),
                ))
                .spacing(8.0)
                .fill_width()
                .fill_height()
                .flexible(),
                RectView::filled(Color::GREEN).size(60.0, 60.0),
            ))
            .spacing(12.0)
            .fill_width()
            .fill_height()
            .flexible(),
            RectView::filled(Color::WHITE).size(60.0, 60.0),
        ))
        .spacing(12.0)
    });
}

// Four levels hand the boundary more proposals than its memo holds. Some of
// them are unknown on every pass, and an unknown proposal drops the capture:
// the boundary captures again, which costs a render and is never stale.
#[test]
fn boundary_nested_four_deep_captures_again_on_each_full_relayout() {
    let relayouts = ten_full_relayouts(|leaf| {
        VStack::new((
            HStack::new((
                VStack::new((
                    HStack::new((
                        leaf.repaint_boundary()
                            .fill_width()
                            .fill_height()
                            .flexible(),
                        RectView::filled(Color::BLUE).size(40.0, 40.0),
                    ))
                    .spacing(8.0)
                    .fill_width()
                    .fill_height()
                    .flexible(),
                    RectView::filled(Color::GREEN).size(60.0, 60.0),
                ))
                .spacing(12.0)
                .fill_width()
                .fill_height()
                .flexible(),
                RectView::filled(Color::WHITE).size(60.0, 60.0),
            ))
            .spacing(12.0)
            .fill_width()
            .fill_height()
            .flexible(),
            RectView::filled(Color::WHITE).size(20.0, 20.0),
        ))
        .spacing(4.0)
    });
    let captured_again = Relayout {
        distinct_proposals: 12,
        replayed: false,
    };
    assert_eq!(relayouts, [captured_again; 10]);
}
