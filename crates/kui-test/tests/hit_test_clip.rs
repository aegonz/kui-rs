//! Clip-aware hit testing (audit C-013).
//!
//! Until C-013 landed, the spatial-index walks converted cached child
//! bounds to absolute coordinates with NO clip intersection: content
//! scrolled out of a `ScrollView`'s viewport kept its virtual-position
//! hit region, and — because pre-order DFS assigns later subtrees a
//! higher z — a phantom scrolled-out target could sit ON TOP of visible
//! UI and swallow its clicks and hover.
//!
//! These tests pin the corrected contract end-to-end through a real
//! `ScrollView`:
//!
//! 1. Content scrolled fully out of the viewport is NOT clickable at
//!    its virtual position; the visible element underneath receives
//!    the click.
//! 2. Half-scrolled-out content is clickable on its visible half only.
//! 3. Scrolled-out content is not hoverable either (hover resolves to
//!    the visible element underneath).
//! 4. Margin-vs-clip precedence: a `hit_test_margin` never extends a
//!    hit region past an ancestor clip — clip wins. (The margin still
//!    works normally INSIDE the clip.)
//!
//! Geometry (800x600 window, VStack is leading-aligned at the origin):
//!
//! ```text
//! y=0   ┌──────────────────────┐
//!       │ recorder B (300x100) │  visible sibling ABOVE the scroll view
//! y=100 ├──────────────────────┤
//!       │ ScrollView viewport  │  300x200, content 300x1000
//!       │  [A (300x100), ...]  │  recorder A is the first content row
//! y=300 └──────────────────────┘
//! ```
//!
//! Scrolling down moves A's absolute bounds UP: at offset 175 A spans
//! window-space y ∈ [-75, 25) — fully outside the viewport and squarely
//! on top of B. Recorder/harness idioms follow
//! `asymmetric_hit_test_margin.rs` and `scroll_chaining_and_edges.rs`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, LayoutCtx, LayoutModifiers, VStack, View,
};
use kui::composites::{ScrollPhysics, ScrollView};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, EdgeInsets, Rect, Size};
use kui::render::RenderContext;
use kui_test::Harness;

// ----------------------------------------------------------------------
// Press recorder (optionally with a hit-test margin).
// ----------------------------------------------------------------------

/// Fixed-size element that participates in hit testing and counts mouse
/// presses, with an optional `hit_test_margin` for the precedence test.
struct PressRecorderElement {
    id: ElementId,
    size: Size,
    margin: EdgeInsets,
    press_count: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct PressRecorderView {
    id: ElementId,
    size: Size,
    margin: EdgeInsets,
    press_count: Arc<AtomicUsize>,
}

impl PressRecorderView {
    fn new(id: ElementId, size: Size, press_count: Arc<AtomicUsize>) -> Self {
        Self {
            id,
            size,
            margin: EdgeInsets::ZERO,
            press_count,
        }
    }
}

impl View for PressRecorderView {
    type Element = PressRecorderElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PressRecorderElement {
            id: self.id,
            size: self.size,
            margin: self.margin,
            press_count: self.press_count.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.size != self.size;
        element.size = self.size;
        element.margin = self.margin;
        element.press_count = self.press_count.clone();
        element.dirty.clear_all();
        changed
    }
}

impl Element for PressRecorderElement {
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

impl EventHandler for PressRecorderElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if let InputEvent::MouseButton { pressed: true, .. } = event {
            self.press_count.fetch_add(1, Ordering::Relaxed);
            return EventOutcome::handled();
        }
        EventOutcome::ignored()
    }
}

// ----------------------------------------------------------------------
// Inert filler so the scroll content overflows the viewport.
// ----------------------------------------------------------------------

struct FillerElement {
    id: ElementId,
    size: Size,
    dirty: DirtyFlags,
}

#[derive(Clone, Copy)]
struct FillerView {
    id: ElementId,
    size: Size,
}

impl View for FillerView {
    type Element = FillerElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FillerElement {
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

impl Element for FillerElement {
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

// ----------------------------------------------------------------------
// Shared harness: B above a ScrollView whose first content row is A.
// ----------------------------------------------------------------------

const CONTENT_W: f32 = 300.0;
const B_H: f32 = 100.0;
const A_H: f32 = 100.0;
const VIEWPORT_H: f32 = 200.0;
const FILLER_H: f32 = 900.0;

/// Viewport top edge in window space (B sits above the scroll view).
const VIEWPORT_TOP: f32 = B_H;

/// Build the layout in the module docs and pump it to idle. Returns the
/// harness plus (A id, A press count, B id, B press count).
#[allow(clippy::type_complexity)]
fn scroll_harness() -> (
    Harness,
    ElementId,
    Arc<AtomicUsize>,
    ElementId,
    Arc<AtomicUsize>,
) {
    let a_id = ElementId::new();
    let b_id = ElementId::new();
    let a_count = Arc::new(AtomicUsize::new(0));
    let b_count = Arc::new(AtomicUsize::new(0));

    let a_count_f = a_count.clone();
    let b_count_f = b_count.clone();
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        let b: Box<dyn AnyView> = Box::new(PressRecorderView::new(
            b_id,
            Size::new(CONTENT_W, B_H),
            b_count_f.clone(),
        ));
        let a: Box<dyn AnyView> = Box::new(PressRecorderView::new(
            a_id,
            Size::new(CONTENT_W, A_H),
            a_count_f.clone(),
        ));
        let filler: Box<dyn AnyView> = Box::new(FillerView {
            id: ElementId::new(),
            size: Size::new(CONTENT_W, FILLER_H),
        });
        let scroll: Box<dyn AnyView> = Box::new(
            // Disabled physics: offsets track wheel deltas 1:1 with no
            // momentum or rubber-banding, so test geometry is exact.
            ScrollView::vertical(VStack::new(vec![a, filler]))
                .physics(ScrollPhysics::disabled())
                .frame_size(CONTENT_W, VIEWPORT_H),
        );
        Box::new(VStack::new(vec![b, scroll]))
    });
    h.pump_until_idle();
    let _ = h.render();
    (h, a_id, a_count, b_id, b_count)
}

/// Scroll the view down by `dy` pixels (wheel over the viewport center)
/// and settle.
fn scroll_down(h: &mut Harness, dy: f32) {
    h.scroll(
        0.0,
        -f64::from(dy),
        CONTENT_W / 2.0,
        VIEWPORT_TOP + VIEWPORT_H / 2.0,
    );
    h.pump_until_idle();
}

// ----------------------------------------------------------------------
// 1. Fully scrolled-out content is not clickable at its virtual position.
// ----------------------------------------------------------------------

#[test]
fn scrolled_out_content_is_not_clickable_at_virtual_position() {
    let (mut h, a_id, a_count, _b_id, b_count) = scroll_harness();

    // Offset 175: A's virtual bounds span y ∈ [-75, 25) — fully above
    // the viewport (top edge y=100) and on top of B (y ∈ [0, 100)).
    scroll_down(&mut h, 175.0);
    let a_bounds = h
        .bounds_of(a_id)
        .expect("A stays laid out while scrolled out");
    assert_eq!(
        a_bounds.origin.y,
        VIEWPORT_TOP - 175.0,
        "sanity: A's virtual bounds moved up by the scroll offset",
    );

    // Click inside A's virtual bounds AND inside visible B.
    h.click_at(CONTENT_W / 2.0, 10.0);

    assert_eq!(
        a_count.load(Ordering::Relaxed),
        0,
        "content scrolled out of the viewport must not receive clicks at \
         its virtual position (audit C-013)",
    );
    assert_eq!(
        b_count.load(Ordering::Relaxed),
        1,
        "the visible element under the phantom position must receive the click",
    );
}

// ----------------------------------------------------------------------
// 2. Half-visible content is clickable on its visible half only.
// ----------------------------------------------------------------------

#[test]
fn half_scrolled_out_content_is_clickable_on_visible_half_only() {
    let (mut h, _a_id, a_count, _b_id, b_count) = scroll_harness();

    // Offset 50: A spans y ∈ [50, 150); the viewport clips it to
    // [100, 150). Its top half overlaps B's visible y ∈ [50, 100).
    scroll_down(&mut h, 50.0);

    // Visible half: A receives the click.
    h.click_at(CONTENT_W / 2.0, 125.0);
    assert_eq!(
        a_count.load(Ordering::Relaxed),
        1,
        "the visible half of a partially scrolled-out element stays clickable",
    );
    assert_eq!(
        b_count.load(Ordering::Relaxed),
        0,
        "B untouched by the in-viewport click"
    );

    // Clipped-out half (over B): B receives the click, not A.
    h.click_at(CONTENT_W / 2.0, 75.0);
    assert_eq!(
        a_count.load(Ordering::Relaxed),
        1,
        "the clipped-out half must not steal clicks from the element it \
         visually sits under (audit C-013)",
    );
    assert_eq!(
        b_count.load(Ordering::Relaxed),
        1,
        "the visible element under the clipped-out half receives the click",
    );
}

// ----------------------------------------------------------------------
// 3. Scrolled-out content is not hoverable.
// ----------------------------------------------------------------------

#[test]
fn scrolled_out_content_is_not_hoverable() {
    let (mut h, a_id, _a_count, b_id, _b_count) = scroll_harness();

    // Baseline: hovering A inside the viewport resolves to A.
    h.move_mouse(CONTENT_W / 2.0, VIEWPORT_TOP + A_H / 2.0);
    assert_eq!(
        h.hovered(),
        Some(a_id),
        "sanity: A is hoverable at its real position inside the viewport",
    );

    scroll_down(&mut h, 175.0);

    // Hover A's virtual position (over visible B): must resolve to B.
    h.move_mouse(CONTENT_W / 2.0, 10.0);
    assert_eq!(
        h.hovered(),
        Some(b_id),
        "hover over a scrolled-out element's virtual position must resolve \
         to the visible element underneath (audit C-013)",
    );
}

// ----------------------------------------------------------------------
// 4. Margin-vs-clip precedence: clip wins.
// ----------------------------------------------------------------------

/// A `hit_test_margin` extends an element's hit region for forgiving
/// pointer targeting (ADR-017) — but it must never reach past an
/// ancestor's clip: the margin exists to make small VISIBLE targets
/// easier to hit, not to make clipped-away space interactive. Pin both
/// directions: the margin keeps working inside the clip, and dies at
/// the clip edge.
#[test]
fn hit_test_margin_does_not_escape_ancestor_clip() {
    let m_id = ElementId::new();
    let m_count = Arc::new(AtomicUsize::new(0));

    let m_count_f = m_count.clone();
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        // Content shorter than the viewport (150 + 40 = 190 < 200): the
        // ScrollView never scrolls; only its clip matters here.
        let filler: Box<dyn AnyView> = Box::new(FillerView {
            id: ElementId::new(),
            size: Size::new(CONTENT_W, 150.0),
        });
        let mut m = PressRecorderView::new(m_id, Size::new(CONTENT_W, 40.0), m_count_f.clone());
        m.margin = EdgeInsets {
            top: 0.0,
            right: 0.0,
            bottom: 120.0,
            left: 0.0,
        };
        let m: Box<dyn AnyView> = Box::new(m);
        Box::new(
            ScrollView::vertical(VStack::new(vec![filler, m]))
                .physics(ScrollPhysics::disabled())
                .frame_size(CONTENT_W, VIEWPORT_H),
        )
    });
    h.pump_until_idle();
    let _ = h.render();

    // ScrollView is the root: viewport y ∈ [0, 200). M spans [150, 190);
    // its bottom margin extends the hit region to [150, 310).
    let m_bounds = h.bounds_of(m_id).expect("M laid out");
    assert_eq!(m_bounds.origin.y, 150.0, "sanity: M sits at y=150");

    // Inside the margin AND inside the clip: the margin works.
    h.click_at(CONTENT_W / 2.0, 195.0);
    assert_eq!(
        m_count.load(Ordering::Relaxed),
        1,
        "a hit-test margin inside the ancestor clip keeps working",
    );

    // Inside the margin but PAST the clip's bottom edge: clip wins.
    h.click_at(CONTENT_W / 2.0, 250.0);
    assert_eq!(
        m_count.load(Ordering::Relaxed),
        1,
        "a hit-test margin must not extend past an ancestor clip \
         (clip wins over margin, audit C-013)",
    );
}
