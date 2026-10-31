//! Verifies the per-side asymmetric `hit_test_margin` contract introduced
//! in ADR-017.
//!
//! Until ADR-017 landed, `Element::hit_test_margin` returned a scalar
//! `f32` and the spatial index expanded element bounds uniformly on all
//! four sides. That was good enough for the original use case (text-field
//! padding) but overshoots horizontally / undershoots asymmetrically for
//! resize handles and tooltip anchors — which need a forgiving region on
//! one specific edge, not a halo.
//!
//! The new contract returns `EdgeInsets`. This test pins the asymmetric
//! semantics: a margin of `{ right: 50.0, .. }` on an element with visual
//! bounds `(200, 200, 100, 100)` makes the hit region `(200, 200,
//! 150, 100)` — extended 50 px to the right but unchanged on the other
//! three sides.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, LayoutCtx, VStack, View,
};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, EdgeInsets, Rect, Size};
use kui::render::RenderContext;
use kui_test::Harness;

/// Element with `participates_in_hit_testing() == true` and an asymmetric
/// `hit_test_margin` (50 px on the right edge only). It records every
/// `on_event` mouse-button press so the test can distinguish "hit" from
/// "miss".
struct AsymmetricMarginElement {
    id: ElementId,
    margin: EdgeInsets,
    press_count: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct AsymmetricMarginView {
    id: ElementId,
    margin: EdgeInsets,
    press_count: Arc<AtomicUsize>,
}

impl View for AsymmetricMarginView {
    type Element = AsymmetricMarginElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        AsymmetricMarginElement {
            id: self.id,
            margin: self.margin,
            press_count: self.press_count.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.press_count = self.press_count.clone();
        element.dirty.clear_all();
        false
    }
}

impl Element for AsymmetricMarginElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(100.0, 100.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        self.margin
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for AsymmetricMarginElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if let InputEvent::MouseButton { pressed: true, .. } = event {
            self.press_count.fetch_add(1, Ordering::Relaxed);
            // Returning handled() (no PAINT) keeps this test focused on
            // hit-test geometry, not the ADR-016 auto-mark path.
            return EventOutcome::handled();
        }
        EventOutcome::ignored()
    }
}

/// Build a view that wraps the asymmetric-margin element in a VStack with
/// a 200 px leading spacer so the element lands at window origin (200,
/// 200) after a single layout pass. The spacer is a fixed-size invisible
/// element — keep this helper here rather than reaching for a layout
/// modifier to keep the test self-contained.
struct SpacerElement {
    id: ElementId,
    size: Size,
    dirty: DirtyFlags,
}

#[derive(Clone, Copy)]
struct SpacerView {
    id: ElementId,
    size: Size,
}

impl View for SpacerView {
    type Element = SpacerElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        SpacerElement {
            id: self.id,
            size: self.size,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.size != self.size;
        element.size = self.size;
        element.dirty.clear_all();
        changed
    }
}

impl Element for SpacerElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.size
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

#[test]
fn asymmetric_right_margin_extends_only_right_edge() {
    let element_id = ElementId::new();
    let press_count = Arc::new(AtomicUsize::new(0));

    let id_for_factory = element_id;
    let counter_for_factory = press_count.clone();
    let margin = EdgeInsets {
        top: 0.0,
        right: 50.0,
        bottom: 0.0,
        left: 0.0,
    };

    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        // VStack with a 200 px leading spacer parks the asymmetric
        // element at window y=200; in the default 800x600 viewport its
        // origin lands at (0, 200). To park it at (200, 200) we'd need a
        // surrounding HStack with a 200 px horizontal spacer too — but
        // for the asymmetric-margin assertion all we need is the
        // element's bounds returned by `bounds_of`, then we dispatch
        // relative to the actual origin. Pinning a specific window
        // coord is incidental.
        let asym: Box<dyn AnyView> = Box::new(AsymmetricMarginView {
            id: id_for_factory,
            margin,
            press_count: counter_for_factory.clone(),
        });
        let spacer: Box<dyn AnyView> = Box::new(SpacerView {
            id: ElementId::new(),
            size: Size::new(0.0, 200.0),
        });
        Box::new(VStack::new(vec![spacer, asym]))
    });
    h.pump_until_idle();
    let _ = h.render();

    let bounds = h
        .bounds_of(element_id)
        .expect("layout pass should have recorded bounds for the asymmetric element");

    // Sanity: layout produces a 100x100 element. The exact origin
    // doesn't matter for the asymmetry assertion — what matters is that
    // dispatching at `bounds.right + 30` (still inside the 50 px right
    // margin) hits and at `bounds.top - 30` (no top margin) misses.
    assert_eq!(bounds.width(), 100.0, "element should be 100 px wide");
    assert_eq!(bounds.height(), 100.0, "element should be 100 px tall");

    let inside_right_margin_x = bounds.origin.x + bounds.width() + 30.0;
    let inside_right_margin_y = bounds.origin.y + bounds.height() / 2.0;

    // Pump_until_idle here means the dispatch sees a settled layout.
    h.move_mouse(inside_right_margin_x, inside_right_margin_y);
    h.mouse_down(
        kui::input::MouseButton::Left,
        inside_right_margin_x,
        inside_right_margin_y,
    );
    h.mouse_up(
        kui::input::MouseButton::Left,
        inside_right_margin_x,
        inside_right_margin_y,
    );
    h.pump_until_idle();

    let presses_inside_right = press_count.load(Ordering::Relaxed);
    assert_eq!(
        presses_inside_right, 1,
        "point ({inside_right_margin_x}, {inside_right_margin_y}) sits 30 px right of \
         visual bounds — inside the 50 px right margin — and must hit; instead got \
         {presses_inside_right} presses",
    );

    // Now miss above the element: 30 px above the top edge, no top
    // margin, must NOT register a press.
    let above_top_x = bounds.origin.x + bounds.width() / 2.0;
    let above_top_y = bounds.origin.y - 30.0;

    h.move_mouse(above_top_x, above_top_y);
    h.mouse_down(kui::input::MouseButton::Left, above_top_x, above_top_y);
    h.mouse_up(kui::input::MouseButton::Left, above_top_x, above_top_y);
    h.pump_until_idle();

    let presses_total = press_count.load(Ordering::Relaxed);
    assert_eq!(
        presses_total,
        1,
        "point ({above_top_x}, {above_top_y}) sits 30 px above visual bounds with NO \
         top margin and must miss; instead got {} new presses after the above-top \
         click",
        presses_total - presses_inside_right,
    );
}
