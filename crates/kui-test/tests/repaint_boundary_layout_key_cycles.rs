//! Returning to a known layout key must not replay a different key's pixels.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kui::component::{BuildContext, Element, LayoutCtx, View, VisualModifiers};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, EdgeInsets, Rect, Size};
use kui::render::{BoundaryCaptureId, RenderContext};
use kui::style::Color;
use kui_test::{Harness, PrimitiveSnapshot};

#[derive(Clone)]
struct LayoutMarker {
    safe_area: bool,
    renders: Arc<AtomicUsize>,
}

struct LayoutMarkerElement {
    id: ElementId,
    safe_area: bool,
    marker_x: f32,
    renders: Arc<AtomicUsize>,
}

impl View for LayoutMarker {
    type Element = LayoutMarkerElement;

    fn build(&self, _: &mut BuildContext) -> Self::Element {
        LayoutMarkerElement {
            id: ElementId::new(),
            safe_area: self.safe_area,
            marker_x: 0.0,
            renders: self.renders.clone(),
        }
    }

    fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
        false
    }
}

impl Element for LayoutMarkerElement {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.marker_x = if self.safe_area {
            ctx.safe_area_insets().left
        } else {
            constraints.max.width / 10.0
        };
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, ctx: &mut RenderContext, _: Size) {
        self.renders.fetch_add(1, Ordering::Relaxed);
        ctx.fill_rect(Rect::from_xywh(self.marker_x, 0.0, 8.0, 8.0), Color::RED);
    }
}

fn snapshot(harness: &mut Harness) -> (BoundaryCaptureId, Rect) {
    let (primitives, _, slices) = harness.render_owned_recording();
    assert_eq!(slices.len(), 1);
    let snapshot = PrimitiveSnapshot::new(primitives);
    let markers = snapshot.rects();
    assert_eq!(markers.len(), 1);
    (slices[0].capture_id, markers[0].world_bounds())
}

fn harness(safe_area: bool, renders: &Arc<AtomicUsize>) -> Harness {
    let renders = renders.clone();
    // VStack passes its child's laid-out 40x40 size to render, independent
    // of the window width. All three widths stay in the same size class.
    // The outer clip stays 40x40 too: expanding the window must not rescue
    // stale-key replay by independently expanding the capture's clip.
    Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            Box::new(kui::VStack::new((LayoutMarker {
                safe_area,
                renders: renders.clone(),
            }
            .repaint_boundary()
            .clipped(),)))
        })
}

#[test]
fn known_constraint_key_return_recaptures_same_sized_boundary() {
    let renders = Arc::new(AtomicUsize::new(0));
    let mut harness = harness(false, &renders);
    harness.pump_until_idle();
    let original = snapshot(&mut harness);

    harness.resize(250.0, 100.0);
    harness.pump_until_idle();
    let narrow = snapshot(&mut harness);
    assert_ne!(narrow.0, original.0);
    assert_ne!(narrow.1, original.1);
    let before_return = renders.load(Ordering::Relaxed);

    harness.resize(300.0, 100.0);
    harness.pump_until_idle();
    let returned = snapshot(&mut harness);
    assert_ne!(
        returned.0, narrow.0,
        "known key A must replace key B's capture"
    );
    assert_eq!(returned.1, original.1, "return to A restores A's marker");
    assert!(renders.load(Ordering::Relaxed) > before_return);
}

#[test]
fn known_safe_area_key_return_recaptures_same_sized_boundary() {
    let renders = Arc::new(AtomicUsize::new(0));
    let mut harness = harness(true, &renders);
    harness.pump_until_idle();
    let original = snapshot(&mut harness);

    harness
        .container_mut()
        .set_root_safe_area_insets(EdgeInsets::new(0.0, 0.0, 0.0, 9.0));
    harness.pump_until_idle();
    let inset = snapshot(&mut harness);
    assert_ne!(inset.0, original.0);
    assert_eq!(inset.1.origin.x, original.1.origin.x + 9.0);
    let before_return = renders.load(Ordering::Relaxed);

    harness
        .container_mut()
        .set_root_safe_area_insets(EdgeInsets::ZERO);
    harness.pump_until_idle();
    let returned = snapshot(&mut harness);
    assert_ne!(
        returned.0, inset.0,
        "known key A must replace key B's capture"
    );
    assert_eq!(returned.1, original.1, "return to A restores A's marker");
    assert!(renders.load(Ordering::Relaxed) > before_return);
}
