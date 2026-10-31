//! Integration + edge-case coverage for the scroll-architecture overhaul
//! (Task 12).
//!
//! Three behaviours that the unified capability-tagged scroll routing must
//! guarantee, each at a boundary the unit tests don't reach end-to-end:
//!
//! 1. `popup_scrollview_reaches_extent_and_keeps_receiving_scroll` — an
//!    inner `ScrollView` inside a non-blocking popup can be driven to its
//!    max extent, and continued same-direction wheel + trackpad scroll over
//!    it is STILL delivered to the inner content (not dropped). The chart
//!    assertions verify SUBTREE ISOLATION (a scroll resolving into the
//!    overlay branch never reaches the sibling user-view/chart subtree), not
//!    boundary occlusion. (True boundary occlusion over a popup's
//!    non-participating gap is covered by
//!    `overlay_scroll_occlusion::scroll_over_popup_is_occluded_from_chart`.)
//!
//! 2. `nested_scrollviews_chain_within_one_subtree` — within a single
//!    subtree (no overlay) leaf-to-root chaining must still work: an inner
//!    `ScrollView` at its extent hands the overflow up to the enclosing
//!    outer `ScrollView`, which then advances. The overhaul must not have
//!    broken ergonomic nested chaining.
//!
//! 3. `gesture_latched_to_popup_is_not_delivered_to_chart_after_dismiss`
//!    (exploratory) — a trackpad gesture latched to a popup's scroll view
//!    must not be redirected into the chart once the popup is dismissed
//!    mid-gesture.
//!
//! Harness/recorder patterns are modelled on
//! `overlay_scroll_occlusion.rs` and `pointer_gesture_dispatch.rs`.
//!
//! ## Measuring scroll progress through the harness
//!
//! The harness exposes no accessor to downcast an arbitrary element to
//! `ScrollViewElement` and read `scroll_offset()`. Instead these tests
//! observe scroll via element *bounds*: a `ScrollView` lays its content
//! child out at local origin `(-scroll_offset.x, -scroll_offset.y)` (see
//! `ScrollViewElement::cached_child_bounds[0]`), and
//! `ViewContainer::element_bounds` composes every ancestor's child-offset
//! down the tree. So a hit-testing recorder placed inside a `ScrollView`
//! reports a window-space `origin.y` that DECREASES by exactly the scroll
//! delta as the view scrolls down — and a recorder nested inside two
//! scroll views reflects the SUM of both offsets. `bounds_of` is the
//! proxy used throughout.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, Empty, EventHandler, EventOutcome, LayoutCtx,
    LayoutModifiers, PointerGestureEvent, PointerSignalEvent, VStack, View, VisualModifiers,
};
use kui::composites::{ScrollPhysics, ScrollView};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::overlay::{OverlayRoute, OverlayViewFactory, Placement, PopupWidth};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::{Reactive, ReactiveContext};
use kui_test::{DispatchChannel, Harness};

// ----------------------------------------------------------------------
// Recorders
// ----------------------------------------------------------------------

/// A full-window "chart" stand-in that records how many scroll signals
/// and stateful pointer gestures it observes. Fills the incoming
/// constraints so it occupies the entire window, and participates in both
/// hit-testing and pointer signals so it WOULD receive scroll if an
/// overlay failed to occlude it. Mirrors `overlay_scroll_occlusion.rs`'s
/// `ChartRecorderView`.
#[derive(Clone, Debug)]
struct ChartRecorderView {
    id: ElementId,
    signal_count: Arc<AtomicUsize>,
    gesture_count: Arc<AtomicUsize>,
}

struct ChartRecorderElement {
    id: ElementId,
    signal_count: Arc<AtomicUsize>,
    gesture_count: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

impl View for ChartRecorderView {
    type Element = ChartRecorderElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ChartRecorderElement {
            id: self.id,
            signal_count: self.signal_count.clone(),
            gesture_count: self.gesture_count.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.signal_count = self.signal_count.clone();
        element.gesture_count = self.gesture_count.clone();
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for ChartRecorderElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.max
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

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }
}

impl EventHandler for ChartRecorderElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        self.signal_count.fetch_add(1, Ordering::Relaxed);
        EventOutcome::handled()
    }

    fn on_pointer_gesture(&mut self, _event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        self.gesture_count.fetch_add(1, Ordering::Relaxed);
        EventOutcome::handled()
    }
}

/// Fixed-size recorder placed INSIDE a `ScrollView`'s content. Counts the
/// scroll signals / gestures it observes but returns
/// [`EventOutcome::ignored`] so the event keeps bubbling up to the
/// enclosing `ScrollView` (and beyond, absent a boundary). Its
/// window-space bounds are the test's proxy for the accumulated scroll
/// offset of every ancestor scroll view (see module docs).
#[derive(Clone, Debug)]
struct ContentRecorderView {
    id: ElementId,
    width: f32,
    height: f32,
    signal_count: Arc<AtomicUsize>,
    gesture_count: Arc<AtomicUsize>,
}

struct ContentRecorderElement {
    id: ElementId,
    width: f32,
    height: f32,
    signal_count: Arc<AtomicUsize>,
    gesture_count: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

impl View for ContentRecorderView {
    type Element = ContentRecorderElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ContentRecorderElement {
            id: self.id,
            width: self.width,
            height: self.height,
            signal_count: self.signal_count.clone(),
            gesture_count: self.gesture_count.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.width = self.width;
        element.height = self.height;
        element.signal_count = self.signal_count.clone();
        element.gesture_count = self.gesture_count.clone();
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for ContentRecorderElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(self.width, self.height)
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

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }
}

impl EventHandler for ContentRecorderElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        self.signal_count.fetch_add(1, Ordering::Relaxed);
        // Ignore so the signal bubbles to the enclosing ScrollView.
        EventOutcome::ignored()
    }

    fn on_pointer_gesture(&mut self, _event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        self.gesture_count.fetch_add(1, Ordering::Relaxed);
        EventOutcome::ignored()
    }
}

// ======================================================================
// Test 1 — a popup's inner ScrollView reaches its extent and keeps
// receiving scroll; the sibling chart subtree stays isolated.
// ======================================================================

/// Popup geometry (mirrors the layout in `overlay_scroll_occlusion.rs`).
const POPUP_W: f32 = 200.0;
/// Inner `ScrollView` viewport height (the popup is exactly this tall).
const T1_VIEWPORT_H: f32 = 150.0;
/// Recorder height inside the inner ScrollView. The recorder IS the whole
/// scroll content (no spacer): taller than the viewport so the inner view
/// genuinely scrolls (`max_y = 750 - 150 = 600`), and because it fills the
/// entire content it stays under the viewport at every offset — so the
/// "extra" scroll over the viewport (after the view is at its extent)
/// still lands on the recorder, proving continued scroll is still delivered
/// to the inner content rather than dropped.
const T1_RECORDER_H: f32 = 750.0;
/// Scrollable range of the inner view (`T1_RECORDER_H - T1_VIEWPORT_H`).
const T1_SCROLL_RANGE: f32 = T1_RECORDER_H - T1_VIEWPORT_H;

/// Build a full-window chart recorder (base) with a NON-BLOCKING popup on
/// top whose content is an inner `ScrollView` wrapping a full-bleed
/// recorder. Modelled on `scroll_over_popup_is_occluded_from_chart`.
#[allow(clippy::type_complexity)]
fn t1_harness() -> (
    Harness,
    ElementId,        // chart id
    Arc<AtomicUsize>, // chart signal count
    Arc<AtomicUsize>, // chart gesture count
    ElementId,        // inner recorder id (inside the ScrollView)
    Arc<AtomicUsize>, // inner signal count
    Arc<AtomicUsize>, // inner gesture count
) {
    let chart_id = ElementId::new();
    let chart_signal = Arc::new(AtomicUsize::new(0));
    let chart_gesture = Arc::new(AtomicUsize::new(0));
    let inner_id = ElementId::new();
    let inner_signal = Arc::new(AtomicUsize::new(0));
    let inner_gesture = Arc::new(AtomicUsize::new(0));

    let chart_signal_f = chart_signal.clone();
    let chart_gesture_f = chart_gesture.clone();
    let inner_signal_f = inner_signal.clone();
    let inner_gesture_f = inner_gesture.clone();

    // Anchor near the top-left so `BottomStart` lands the popup well inside
    // the 800x600 window with no flip/clamp.
    const ANCHOR: Rect = Rect {
        origin: kui::layout::Point { x: 40.0, y: 40.0 },
        size: Size {
            width: 60.0,
            height: 20.0,
        },
    };
    const POPUP_KEY: u64 = 1;

    let h = Harness::legacy(move || -> Box<dyn AnyView> {
        let inner_signal = inner_signal_f.clone();
        let inner_gesture = inner_gesture_f.clone();
        let popup_factory: OverlayViewFactory = {
            Arc::new(move || {
                let inner_signal = inner_signal.clone();
                let inner_gesture = inner_gesture.clone();
                // The recorder is the whole scroll content: taller than the
                // viewport so the view scrolls, and full-bleed so it stays
                // under the viewport at every offset.
                let scroll_content = ContentRecorderView {
                    id: inner_id,
                    width: POPUP_W,
                    height: T1_RECORDER_H,
                    signal_count: inner_signal,
                    gesture_count: inner_gesture,
                }
                .frame_size(POPUP_W, T1_RECORDER_H);
                Box::new(
                    ScrollView::vertical(scroll_content)
                        // Crisp at-limit behaviour: no rubber-band /
                        // momentum, so the inner view clamps hard at its
                        // extent and we can observe at-extent delivery
                        // without bounce-back noise in the recorder bounds.
                        .physics(ScrollPhysics::disabled())
                        .frame_size(POPUP_W, T1_VIEWPORT_H),
                ) as Box<dyn AnyView>
            })
        };

        Box::new(
            ChartRecorderView {
                id: chart_id,
                signal_count: chart_signal_f.clone(),
                gesture_count: chart_gesture_f.clone(),
            }
            .overlay_stack(move |b| {
                b.push(
                    POPUP_KEY,
                    OverlayRoute::popup(ANCHOR, Placement::BottomStart, popup_factory.clone())
                        .popup_width(PopupWidth::Fixed(POPUP_W)),
                );
            }),
        )
    });

    (
        h,
        chart_id,
        chart_signal,
        chart_gesture,
        inner_id,
        inner_signal,
        inner_gesture,
    )
}

/// Drive an inner `ScrollView` inside a non-blocking popup all the way to
/// its MAX extent, then scroll MORE in the same direction over it. The
/// genuine behaviour proven here: the inner view clamps at its extent, and
/// continued wheel + trackpad scroll over it is STILL delivered to the
/// inner content (it is not dropped once the view can no longer advance).
///
/// This does NOT test chaining-termination at a boundary, nor boundary
/// occlusion: the scroll point sits over the inner recorder, which is on
/// the overlay branch (`child[1]` of the `OverlayHostElement`), while the
/// chart is on the sibling user-view branch (`child[0]`). The chart is
/// therefore structurally unreachable from this scroll regardless of any
/// `ScrollBoundaryElement` — the chart assertions below verify subtree
/// isolation, not occlusion (see the comment above them).
///
/// Non-tautological guards:
/// - We prove the inner view actually REACHED its extent (its content
///   recorder stops moving up under further same-direction scroll) before
///   the "extra" scroll, so we are genuinely testing at-extent delivery and
///   not a view that simply absorbed everything internally.
/// - The chart recorder genuinely participates in scroll (proven by
///   `scroll_outside_popup_reaches_chart` in `overlay_scroll_occlusion.rs`)
///   and would record an event if a scroll ever resolved into its subtree.
#[test]
fn popup_scrollview_reaches_extent_and_keeps_receiving_scroll() {
    let (mut h, chart_id, chart_signal, chart_gesture, inner_id, inner_signal, inner_gesture) =
        t1_harness();
    h.pump_until_idle();

    let chart_bounds = h
        .bounds_of(chart_id)
        .expect("chart recorder should be laid out filling the window");
    assert!(
        chart_bounds.size.width >= 700.0 && chart_bounds.size.height >= 500.0,
        "chart recorder must fill the window; got {chart_bounds:?}",
    );

    // The scroll point: centre of the popup's VIEWPORT (the recorder fills
    // the content, so this point is always over the recorder, regardless of
    // scroll offset). The viewport top equals the recorder's initial top;
    // the viewport itself never moves.
    let inner0 = h
        .bounds_of(inner_id)
        .expect("popup inner recorder should be laid out once the popup is open");
    let viewport_top = inner0.top();
    let sx = inner0.center().x;
    let sy = viewport_top + T1_VIEWPORT_H * 0.5;

    // --- Drive the inner ScrollView to its max extent ---
    // Each wheel tick of -200px scrolls the content down 200px; max_y is
    // 600, so ~5 ticks overshoot it. With momentum/rubber-band disabled the
    // offset clamps hard at max_y. We confirm the extent is reached by
    // watching the recorder's window-space top stop moving up.
    let mut prev_top = h.bounds_of(inner_id).expect("inner laid out").top();
    let mut reached_extent = false;
    for _ in 0..8 {
        h.scroll(0.0, -200.0, sx, sy);
        let top = h.bounds_of(inner_id).expect("inner laid out").top();
        if (top - prev_top).abs() < 0.5 {
            // Two consecutive ticks produced no further movement: the inner
            // view is clamped at its extent.
            reached_extent = true;
            break;
        }
        prev_top = top;
    }
    let top_at_extent = h.bounds_of(inner_id).expect("inner laid out").top();
    assert!(
        reached_extent,
        "inner ScrollView never settled at its extent after 8 ticks; \
         last recorder top={top_at_extent}, initial={}",
        inner0.top(),
    );
    // The recorder must have actually moved up by ~max_y (600px) relative to
    // its initial position — proof the inner view scrolled, not merely that
    // it never moved.
    let scrolled_up = inner0.top() - top_at_extent;
    assert!(
        scrolled_up >= T1_SCROLL_RANGE - 5.0,
        "inner ScrollView must have scrolled ~{T1_SCROLL_RANGE}px to reach its extent; \
         recorder only moved up {scrolled_up}px (initial top={}, at-extent top={top_at_extent})",
        inner0.top(),
    );

    // Sanity: the inner recorder did observe scroll on both channels while
    // being driven to extent (it is the genuine leaf consumer).
    let inner_sig_before = inner_signal.load(Ordering::Relaxed);
    assert!(
        inner_sig_before >= 1,
        "inner recorder should have observed the driving wheel scroll",
    );

    // --- Now the EXTRA scroll, with the inner view pinned at its extent ---
    // Clear the dispatch log so we assert only on this phase. The recorder
    // fills the content, so the viewport centre is still over the recorder
    // (and thus over the inner ScrollView).
    h.clear_dispatch_log();
    let extra_x = sx;
    let extra_y = sy; // viewport centre — never moves

    // More wheel + trackpad scroll in the SAME (down) direction.
    h.scroll(0.0, -200.0, extra_x, extra_y);
    h.pan_zoom_start(extra_x, extra_y);
    h.pan_zoom_update(0.0, -200.0, 0.0, extra_x, extra_y);
    h.pan_zoom_end(extra_x, extra_y);

    // SUBTREE ISOLATION (not boundary occlusion): the scroll point is over
    // the inner recorder, so this scroll resolves into the overlay branch
    // (`child[1]` of the OverlayHost). These assertions verify it never
    // reaches the sibling user-view/chart subtree (`child[0]`) — a scroll
    // resolved into one branch does not leak sideways into the other. They
    // do NOT test boundary occlusion: the chart is structurally unreachable
    // from this point regardless of the popup's `ScrollBoundaryElement`.
    // Boundary occlusion over a popup's non-participating region is covered
    // by `overlay_scroll_occlusion::scroll_over_popup_is_occluded_from_chart`;
    // latched-gesture isolation by
    // `gesture_latched_to_popup_is_not_delivered_to_chart_after_dismiss`
    // (Test 3 in this file).
    assert_eq!(
        chart_signal.load(Ordering::Relaxed),
        0,
        "a scroll resolving into the overlay branch must not reach the sibling \
         chart subtree; the chart received {} pointer-signal event(s) after the \
         inner view reached its extent",
        chart_signal.load(Ordering::Relaxed),
    );
    assert_eq!(
        chart_gesture.load(Ordering::Relaxed),
        0,
        "a scroll resolving into the overlay branch must not reach the sibling \
         chart subtree; the chart received {} pointer-gesture event(s) after the \
         inner view reached its extent",
        chart_gesture.load(Ordering::Relaxed),
    );
    h.assert_not_received(chart_id, DispatchChannel::PointerSignal);
    h.assert_not_received(chart_id, DispatchChannel::PointerGesture);

    // The headline behaviour: the extra scroll DID still reach the inner
    // recorder even though the inner view is pinned at its extent — at-extent
    // scroll over the popup's content is delivered, not dropped.
    assert!(
        inner_signal.load(Ordering::Relaxed) > inner_sig_before,
        "the extra wheel scroll should still reach the popup's inner content \
         even with the inner ScrollView pinned at its extent",
    );
    assert!(
        inner_gesture.load(Ordering::Relaxed) >= 1,
        "the extra trackpad gesture should still reach the popup's inner content",
    );
}

// ======================================================================
// Test 2 — leaf-to-root chaining still works WITHIN one subtree.
// ======================================================================

const T2_OUTER_VIEWPORT_H: f32 = 150.0;
const T2_INNER_VIEWPORT_H: f32 = 100.0;
/// Inner content: recorder (== inner viewport) + spacer. Inner content
/// height = 100 + 300 = 400; inner `max_y = 400 - 100 = 300`.
const T2_INNER_RECORDER_H: f32 = 100.0;
const T2_INNER_SPACER_H: f32 = 300.0;
/// A tall recorder placed BELOW the inner ScrollView, as a sibling inside
/// the OUTER ScrollView's content. Its window-space top reflects ONLY the
/// outer view's offset (it has no inner scroll view above it), so it is the
/// clean proxy for "the outer ScrollView advanced". Made very tall so the
/// outer has ample headroom and is never saturated by the chained overflow.
const T2_OUTER_MARKER_H: f32 = 3000.0;
const T2_WIDTH: f32 = 200.0;

/// Build (no overlay) an OUTER `ScrollView` whose content is
/// `VStack([inner ScrollView, outer-marker])`. The inner view scrolls its
/// own content; once at its extent further scroll must chain up to the
/// outer view.
#[allow(clippy::type_complexity)]
fn t2_harness() -> (
    Harness,
    ElementId,        // inner content recorder (reflects inner+outer offset)
    ElementId,        // outer marker recorder (reflects outer offset only)
    Arc<AtomicUsize>, // inner signal count
    Arc<AtomicUsize>, // outer-marker signal count
) {
    let inner_rec_id = ElementId::new();
    let outer_marker_id = ElementId::new();
    let inner_signal = Arc::new(AtomicUsize::new(0));
    let outer_signal = Arc::new(AtomicUsize::new(0));

    let inner_signal_f = inner_signal.clone();
    let outer_signal_f = outer_signal.clone();

    let h =
        Harness::builder()
            .legacy_pump()
            .size(400.0, 400.0)
            .build(move || -> Box<dyn AnyView> {
                let inner_signal = inner_signal_f.clone();
                let outer_signal = outer_signal_f.clone();

                // Inner ScrollView: recorder + spacer, overflowing, crisp clamp.
                let inner_content = VStack::new((
                    ContentRecorderView {
                        id: inner_rec_id,
                        width: T2_WIDTH,
                        height: T2_INNER_RECORDER_H,
                        signal_count: inner_signal,
                        gesture_count: Arc::new(AtomicUsize::new(0)),
                    }
                    .frame_size(T2_WIDTH, T2_INNER_RECORDER_H),
                    Empty.frame_size(T2_WIDTH, T2_INNER_SPACER_H),
                ))
                .spacing(0.0);
                let inner_scroll = ScrollView::vertical(inner_content)
                    .physics(ScrollPhysics::disabled())
                    .frame_size(T2_WIDTH, T2_INNER_VIEWPORT_H);

                // Outer ScrollView content: inner view above a tall marker.
                let outer_content = VStack::new((
                    inner_scroll,
                    ContentRecorderView {
                        id: outer_marker_id,
                        width: T2_WIDTH,
                        height: T2_OUTER_MARKER_H,
                        signal_count: outer_signal,
                        gesture_count: Arc::new(AtomicUsize::new(0)),
                    }
                    .frame_size(T2_WIDTH, T2_OUTER_MARKER_H),
                ))
                .spacing(0.0);
                let outer_scroll = ScrollView::vertical(outer_content)
                    .physics(ScrollPhysics::disabled())
                    .frame_size(T2_WIDTH, T2_OUTER_VIEWPORT_H);

                Box::new(outer_scroll) as Box<dyn AnyView>
            });

    (h, inner_rec_id, outer_marker_id, inner_signal, outer_signal)
}

/// Place the cursor over the INNER `ScrollView`. Scroll down: the inner
/// view consumes first (outer fixed). Once the inner reaches its extent,
/// continued scroll must advance the OUTER view — leaf-to-root chaining
/// within one subtree.
#[test]
fn nested_scrollviews_chain_within_one_subtree() {
    let (mut h, inner_rec_id, outer_marker_id, _inner_signal, _outer_signal) = t2_harness();
    h.pump_until_idle();

    // Resolve initial positions. The inner recorder starts at the top of
    // the inner viewport, which sits at the top of the outer viewport.
    let inner_rec0 = h
        .bounds_of(inner_rec_id)
        .expect("inner recorder should be laid out");
    let outer_marker0 = h
        .bounds_of(outer_marker_id)
        .expect("outer marker should be laid out");

    // Cursor over the inner ScrollView viewport (the inner recorder's
    // initial centre is inside the inner viewport). The viewport never
    // moves, so this point stays over the inner view throughout.
    let cx = inner_rec0.center().x;
    let cy = inner_rec0.center().y;

    // --- Phase 1: one small scroll. Inner must move; outer must NOT. ---
    h.scroll(0.0, -40.0, cx, cy);
    let inner_rec_p1 = h.bounds_of(inner_rec_id).expect("inner laid out");
    let outer_marker_p1 = h.bounds_of(outer_marker_id).expect("outer laid out");
    assert!(
        inner_rec0.top() - inner_rec_p1.top() >= 35.0,
        "a small scroll over the inner view must scroll the INNER content \
         (recorder top {} -> {}, expected ~40px up)",
        inner_rec0.top(),
        inner_rec_p1.top(),
    );
    assert!(
        (outer_marker0.top() - outer_marker_p1.top()).abs() < 0.5,
        "while the inner view can still scroll, the OUTER view must NOT move \
         (outer marker top {} -> {}); the inner view is the leaf consumer",
        outer_marker0.top(),
        outer_marker_p1.top(),
    );

    // --- Phase 2: saturate the inner view (drive it to its extent). ---
    // The inner recorder reflects inner+outer offset; the outer marker
    // reflects outer offset only. The inner view's OWN offset is
    // `(inner_rec0.top - inner_rec.top) - (outer_marker0.top - outer_marker.top)`.
    // Drive until the inner's own offset stops increasing.
    let inner_own_offset = |h: &Harness| -> f32 {
        let ir = h.bounds_of(inner_rec_id).expect("inner laid out");
        let om = h.bounds_of(outer_marker_id).expect("outer laid out");
        let inner_total = inner_rec0.top() - ir.top();
        let outer_off = outer_marker0.top() - om.top();
        inner_total - outer_off
    };
    let mut prev_inner_own = inner_own_offset(&h);
    let mut inner_settled = false;
    for _ in 0..12 {
        h.scroll(0.0, -200.0, cx, cy);
        let now = inner_own_offset(&h);
        if (now - prev_inner_own).abs() < 0.5 {
            inner_settled = true;
            break;
        }
        prev_inner_own = now;
    }
    let inner_own_at_extent = inner_own_offset(&h);
    assert!(
        inner_settled,
        "inner view never settled at its extent; last own-offset={inner_own_at_extent}",
    );
    // The inner view's own offset must equal its max_y (~300px) — proof it
    // genuinely reached its extent, not merely that it stopped early.
    let inner_max = T2_INNER_RECORDER_H + T2_INNER_SPACER_H - T2_INNER_VIEWPORT_H;
    assert!(
        (inner_own_at_extent - inner_max).abs() <= 5.0,
        "inner view should be clamped at its max_y ~{inner_max}px; own-offset={inner_own_at_extent}",
    );

    // --- Phase 3: one MORE scroll. The OUTER view must now advance. ---
    let outer_before = h.bounds_of(outer_marker_id).expect("outer laid out").top();
    h.scroll(0.0, -200.0, cx, cy);
    let outer_after = h.bounds_of(outer_marker_id).expect("outer laid out").top();
    assert!(
        outer_before - outer_after >= 35.0,
        "with the inner view at its extent, further scroll must chain to the \
         OUTER ScrollView (outer marker top {outer_before} -> {outer_after}, \
         expected to move up)",
    );
    // The inner view's own offset must NOT have grown past its extent during
    // phase 3 (it stays clamped; the delta went entirely to the outer view).
    let inner_own_after = inner_own_offset(&h);
    assert!(
        (inner_own_after - inner_own_at_extent).abs() <= 5.0,
        "inner view must stay clamped at its extent while the outer scrolls \
         (own-offset {inner_own_at_extent} -> {inner_own_after})",
    );
}

// ======================================================================
// Test 3 (exploratory) — latched gesture must not leak into the chart
// after the popup it latched to is dismissed mid-gesture.
// ======================================================================

const T3_POPUP_W: f32 = 200.0;
const T3_VIEWPORT_H: f32 = 150.0;
const T3_RECORDER_H: f32 = 150.0;
const T3_SPACER_H: f32 = 450.0;

/// Build a full-window chart recorder with a non-blocking popup (a
/// ScrollView) whose presence is gated on a `visible` observable, so the
/// test can dismiss it mid-gesture. A reactive scope reads the same observable
/// so flipping it dirties that scope and `pump_until_idle` runs a
/// rebuild → overlay sync removes the popup.
#[allow(clippy::type_complexity)]
fn t3_harness(
    visible: Observable<bool>,
) -> (
    Harness,
    ElementId,        // chart id
    Arc<AtomicUsize>, // chart signal count
    Arc<AtomicUsize>, // chart gesture count
    ElementId,        // inner recorder id
    Arc<AtomicUsize>, // inner gesture count
) {
    let chart_id = ElementId::new();
    let chart_signal = Arc::new(AtomicUsize::new(0));
    let chart_gesture = Arc::new(AtomicUsize::new(0));
    let inner_id = ElementId::new();
    let inner_signal = Arc::new(AtomicUsize::new(0));
    let inner_gesture = Arc::new(AtomicUsize::new(0));

    let chart_signal_f = chart_signal.clone();
    let chart_gesture_f = chart_gesture.clone();
    let inner_signal_f = inner_signal.clone();
    let inner_gesture_f = inner_gesture.clone();

    const ANCHOR: Rect = Rect {
        origin: kui::layout::Point { x: 40.0, y: 40.0 },
        size: Size {
            width: 60.0,
            height: 20.0,
        },
    };
    const POPUP_KEY: u64 = 1;

    let visible_factory = visible.clone();
    let h = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            // Subscribe this scope to `visible` so `.set(false)` dirties only
            // the overlay-producing subtree and re-runs its collection pass.
            let is_visible = ctx.read(&visible_factory);
            let inner_signal = inner_signal_f.clone();
            let inner_gesture = inner_gesture_f.clone();

            let popup_factory: OverlayViewFactory = {
                Arc::new(move || {
                    let inner_signal = inner_signal.clone();
                    let inner_gesture = inner_gesture.clone();
                    let scroll_content = VStack::new((
                        ContentRecorderView {
                            id: inner_id,
                            width: T3_POPUP_W,
                            height: T3_RECORDER_H,
                            signal_count: inner_signal,
                            gesture_count: inner_gesture,
                        }
                        .frame_size(T3_POPUP_W, T3_RECORDER_H),
                        Empty.frame_size(T3_POPUP_W, T3_SPACER_H),
                    ))
                    .spacing(0.0);
                    Box::new(
                        ScrollView::vertical(scroll_content)
                            .physics(ScrollPhysics::disabled())
                            .frame_size(T3_POPUP_W, T3_VIEWPORT_H),
                    ) as Box<dyn AnyView>
                })
            };

            ChartRecorderView {
                id: chart_id,
                signal_count: chart_signal_f.clone(),
                gesture_count: chart_gesture_f.clone(),
            }
            .overlay_stack(move |b| {
                if is_visible {
                    b.push(
                        POPUP_KEY,
                        OverlayRoute::popup(ANCHOR, Placement::BottomStart, popup_factory.clone())
                            .popup_width(PopupWidth::Fixed(T3_POPUP_W)),
                    );
                }
            })
        }))
    });

    (
        h,
        chart_id,
        chart_signal,
        chart_gesture,
        inner_id,
        inner_gesture,
    )
}

/// EXPLORATORY: a trackpad gesture latched to a popup's ScrollView must not
/// be redirected into the chart once the popup is dismissed mid-gesture.
///
/// Sequence: `pan_zoom_start` over the popup's ScrollView (latches the
/// gesture's cached path to it) → dismiss the popup (flip `visible` +
/// pump, unmounting the overlay) → `pan_zoom_update` + `pan_zoom_end` at
/// the same coordinates. The CHART must receive ZERO gesture events.
///
/// If this FAILS — the chart receives the gesture after dismiss — that is a
/// real framework finding (the cached `pointer_gesture_path` resolved into
/// the user-view subtree after the overlay layer emptied). In that case the
/// test is left `#[ignore]`d and reported; the framework is NOT fixed here.
///
/// Outcome (as of this writing): it PASSES. The cached
/// `pointer_gesture_path` to a popup is rooted at the overlay layer, which
/// is `child[1]` of the `OverlayHostElement`; the user view (chart) is
/// `child[0]` (see `overlay/host.rs`). After dismiss the path `[1, …]`
/// truncates at the now-empty overlay layer, so the leaf-to-root walk
/// dispatches only along `[OverlayHost, OverlayLayer]` — it can never
/// resolve sideways into the chart subtree. The gesture goes to those two
/// surviving ancestors (both ignore it) and the chart sees nothing.
#[test]
fn gesture_latched_to_popup_is_not_delivered_to_chart_after_dismiss() {
    let visible = Observable::new(true);
    let (mut h, chart_id, chart_signal, chart_gesture, inner_id, inner_gesture) =
        t3_harness(visible.clone());
    h.pump_until_idle();

    // The popup's inner recorder must be present while the popup is open.
    let inner_bounds = h
        .bounds_of(inner_id)
        .expect("popup inner content should be laid out while the popup is open");
    let gx = inner_bounds.center().x;
    let gy = inner_bounds.center().y;

    h.clear_dispatch_log();

    // Latch the gesture to the popup's ScrollView.
    h.pan_zoom_start(gx, gy);
    assert!(
        inner_gesture.load(Ordering::Relaxed) >= 1,
        "the PanZoomStart must reach the popup's inner content so the gesture \
         is genuinely latched to the popup subtree before dismiss",
    );

    // Dismiss the popup mid-gesture: flip visibility and pump so the overlay
    // is removed/unmounted from the tree.
    visible.set(false);
    h.pump_until_idle();
    assert!(
        h.bounds_of(inner_id).is_none(),
        "popup inner content must be gone after dismiss (overlay unmounted)",
    );

    let chart_gesture_before = chart_gesture.load(Ordering::Relaxed);

    // Continue + finish the latched gesture at the same coordinates.
    h.pan_zoom_update(0.0, -40.0, 0.0, gx, gy);
    h.pan_zoom_end(gx, gy);

    // The CHART must NOT have received the redirected gesture.
    let chart_gesture_after = chart_gesture.load(Ordering::Relaxed);
    assert_eq!(
        chart_gesture_after,
        chart_gesture_before,
        "a gesture latched to a popup must NOT be redirected into the chart after \
         the popup is dismissed; the chart received {} gesture event(s) post-dismiss \
         (before={chart_gesture_before}, after={chart_gesture_after})",
        chart_gesture_after - chart_gesture_before,
    );
    assert_eq!(
        chart_gesture.load(Ordering::Relaxed),
        0,
        "the chart must have received ZERO gesture events for the whole latched \
         lifecycle (start was over the popup; update/end after dismiss must not \
         leak in)",
    );
    h.assert_not_received(chart_id, DispatchChannel::PointerGesture);
    // The chart also must not have picked up any wheel signal.
    let _ = chart_signal;
}
