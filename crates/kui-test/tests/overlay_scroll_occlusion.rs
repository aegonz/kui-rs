//! End-to-end regression: a modal `BarrierElement` must occlude SCROLL
//! (wheel + trackpad) the same way it occludes clicks.
//!
//! A scroll dispatched over the modal's backdrop (i.e. over the
//! full-window content behind the modal, but outside the centered modal
//! content) must be consumed by the barrier and must NOT fall through to
//! the content behind the modal.
//!
//! Pre-fix, the barrier participated only in hit-testing (clicks) and was
//! invisible to the scroll hit-test query, so a backdrop scroll leaked
//! through to the chart recorder below. The barrier now also tags itself
//! with the `SCROLL | OPAQUE` capabilities (`participates_in_pointer_signals` +
//! `occludes_pointer_signals`) and returns `EventOutcome::handled()` from
//! `on_pointer_signal` / `on_pointer_gesture`, so the scroll is absorbed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventHandler, EventOutcome, LayoutCtx,
    PointerGestureEvent, PointerSignalEvent, View, VisualModifiers,
};
use kui::composites::{ScrollPhysics, ScrollView};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::overlay::{BarrierBehavior, OverlayRoute, Placement, PopupWidth};
use kui::render::RenderContext;
use kui_test::{DispatchChannel, Harness};

/// A full-window "chart" stand-in that records how many scroll signals
/// and stateful pointer gestures it observes. It fills the incoming
/// constraints so it occupies the entire window, and participates in
/// both hit-testing and pointer signals so it WOULD receive a backdrop
/// scroll if the barrier failed to occlude it.
#[derive(Clone, Debug)]
struct ChartRecorderView {
    id: ElementId,
    /// Count of `on_pointer_signal` (wheel / trackpad scroll) deliveries.
    signal_count: Arc<AtomicUsize>,
    /// Count of `on_pointer_gesture` (stateful pan/zoom) deliveries.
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
        // Fill the window: take the full bounded extent on each axis.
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

/// A backdrop scroll (wheel + trackpad) over a modal must be consumed by
/// the barrier and never reach the chart recorder behind the modal.
#[test]
fn modal_barrier_occludes_backdrop_scroll() {
    let recorder_id = ElementId::new();
    let signal_count = Arc::new(AtomicUsize::new(0));
    let gesture_count = Arc::new(AtomicUsize::new(0));

    let signal_for_factory = signal_count.clone();
    let gesture_for_factory = gesture_count.clone();
    // 800x600 (harness default). The chart recorder fills the window; the
    // modal content (a trivial Empty view) centers near (400, 300).
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(
            ChartRecorderView {
                id: recorder_id,
                signal_count: signal_for_factory.clone(),
                gesture_count: gesture_for_factory.clone(),
            }
            .with_modal(true, || kui::component::Empty),
        )
    });
    h.pump_until_idle();

    let recorder_bounds = h
        .bounds_of(recorder_id)
        .expect("chart recorder should be laid out filling the window");
    // Sanity: the recorder really does fill (most of) the 800x600 window
    // so the chosen backdrop point lands on it.
    assert!(
        recorder_bounds.size.width >= 700.0 && recorder_bounds.size.height >= 500.0,
        "chart recorder must fill the window for this test to be meaningful; got {recorder_bounds:?}",
    );

    h.clear_dispatch_log();

    // A point near the top-left corner: unambiguously inside the
    // full-window recorder (backdrop) but far from the centered modal
    // content near (400, 300).
    let x = recorder_bounds.origin.x + 40.0;
    let y = recorder_bounds.origin.y + 40.0;

    // Wheel scroll.
    h.scroll(0.0, -40.0, x, y);

    // Trackpad pan.
    h.pan_zoom_start(x, y);
    h.pan_zoom_update(0.0, -40.0, 0.0, x, y);
    h.pan_zoom_end(x, y);

    assert_eq!(
        signal_count.load(Ordering::Relaxed),
        0,
        "modal barrier must occlude wheel scroll over the backdrop; the chart \
         recorder behind the modal received {} pointer-signal event(s)",
        signal_count.load(Ordering::Relaxed),
    );
    assert_eq!(
        gesture_count.load(Ordering::Relaxed),
        0,
        "modal barrier must occlude trackpad pan over the backdrop; the chart \
         recorder behind the modal received {} pointer-gesture event(s)",
        gesture_count.load(Ordering::Relaxed),
    );

    // The dispatch-channel observer must agree: nothing routed to the
    // recorder on either scroll channel.
    h.assert_not_received(recorder_id, DispatchChannel::PointerSignal);
    h.assert_not_received(recorder_id, DispatchChannel::PointerGesture);
}

#[derive(Clone, Copy)]
enum RouteGeometry {
    Modal,
    Popup,
}

fn custom_barrier_over_chart_harness(
    geometry: RouteGeometry,
    barrier: BarrierBehavior,
) -> (Harness, ElementId, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let chart_id = ElementId::new();
    let chart_signal = Arc::new(AtomicUsize::new(0));
    let chart_gesture = Arc::new(AtomicUsize::new(0));
    let chart_signal_f = Arc::clone(&chart_signal);
    let chart_gesture_f = Arc::clone(&chart_gesture);

    let harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(
            ChartRecorderView {
                id: chart_id,
                signal_count: Arc::clone(&chart_signal_f),
                gesture_count: Arc::clone(&chart_gesture_f),
            }
            .overlay_stack(move |stack| {
                let content: kui::overlay::OverlayViewFactory =
                    Arc::new(|| Box::new(kui::component::Empty));
                let route = match geometry {
                    RouteGeometry::Modal => OverlayRoute::modal(content),
                    RouteGeometry::Popup => OverlayRoute::popup(
                        Rect::from_xywh(320.0, 240.0, 80.0, 40.0),
                        Placement::BottomStart,
                        content,
                    ),
                };
                stack.push(1, route.barrier(barrier));
            }),
        )
    });

    (harness, chart_id, chart_signal, chart_gesture)
}

fn dispatch_backdrop_scroll(harness: &mut Harness, chart_id: ElementId) {
    harness.pump_until_idle();
    let chart_bounds = harness
        .bounds_of(chart_id)
        .expect("chart recorder should fill the window");
    let x = chart_bounds.origin.x + 40.0;
    let y = chart_bounds.origin.y + 40.0;
    harness.clear_dispatch_log();
    harness.scroll(0.0, -40.0, x, y);
    harness.pan_zoom_start(x, y);
    harness.pan_zoom_update(0.0, -40.0, 0.0, x, y);
    harness.pan_zoom_end(x, y);
}

#[test]
fn modal_with_no_barrier_allows_backdrop_scroll_to_reach_chart() {
    let (mut harness, chart_id, signal_count, gesture_count) =
        custom_barrier_over_chart_harness(RouteGeometry::Modal, BarrierBehavior::None);

    dispatch_backdrop_scroll(&mut harness, chart_id);

    assert!(
        signal_count.load(Ordering::Relaxed) >= 1,
        "BarrierBehavior::None on modal geometry must not install a full-window scroll occluder"
    );
    assert!(
        gesture_count.load(Ordering::Relaxed) >= 1,
        "BarrierBehavior::None on modal geometry must pass through trackpad pan"
    );
    harness.assert_received(chart_id, DispatchChannel::PointerSignal);
    harness.assert_received(chart_id, DispatchChannel::PointerGesture);
}

#[test]
fn popup_with_modal_barrier_occludes_full_window_backdrop_scroll() {
    let (mut harness, chart_id, signal_count, gesture_count) = custom_barrier_over_chart_harness(
        RouteGeometry::Popup,
        BarrierBehavior::Modal { backdrop: None },
    );

    dispatch_backdrop_scroll(&mut harness, chart_id);

    assert_eq!(
        signal_count.load(Ordering::Relaxed),
        0,
        "BarrierBehavior::Modal must install a full-window scroll barrier even for popup geometry"
    );
    assert_eq!(
        gesture_count.load(Ordering::Relaxed),
        0,
        "BarrierBehavior::Modal must occlude full-window trackpad pan even for popup geometry"
    );
    harness.assert_not_received(chart_id, DispatchChannel::PointerSignal);
    harness.assert_not_received(chart_id, DispatchChannel::PointerGesture);
}

// ----------------------------------------------------------------------
// Non-blocking popup scroll occlusion.
//
// A NON-BLOCKING popup (no modal barrier) must occlude scroll over its
// own bounds so a wheel/trackpad gesture there cannot bleed to the chart
// behind it — yet a `ScrollView` *inside* the popup must still scroll.
// The mechanism is `ScrollBoundaryElement`: the overlay layer wraps a
// non-blocking overlay's already-mounted content in that opaque-to-scroll
// boundary, which sits ABOVE the popup's `ScrollView` in the subtree and
// absorbs only the scroll that bubbled up past the content.
// ----------------------------------------------------------------------

/// Content recorder that lives INSIDE the popup's `ScrollView`. Records
/// every scroll signal / gesture it observes but returns
/// [`EventOutcome::ignored`] so the signal continues bubbling up to the
/// enclosing `ScrollView` (and, absent the boundary, beyond). Tall on the
/// vertical axis so the `ScrollView` has room to scroll; narrow enough to
/// keep the popup a bounded sub-region of the window.
#[derive(Clone, Debug)]
struct InnerRecorderView {
    id: ElementId,
    width: f32,
    height: f32,
    signal_count: Arc<AtomicUsize>,
    gesture_count: Arc<AtomicUsize>,
}

struct InnerRecorderElement {
    id: ElementId,
    width: f32,
    height: f32,
    signal_count: Arc<AtomicUsize>,
    gesture_count: Arc<AtomicUsize>,
    dirty: DirtyFlags,
}

impl View for InnerRecorderView {
    type Element = InnerRecorderElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        InnerRecorderElement {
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

impl Element for InnerRecorderElement {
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

impl EventHandler for InnerRecorderElement {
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

/// Width of the popup (and the inner `ScrollView` viewport). Fixed so the
/// popup occupies a known bounded sub-region of the 800x600 window.
const POPUP_W: f32 = 200.0;
/// Height of the inner `ScrollView` viewport (the TOP region of the popup).
const POPUP_VIEWPORT_H: f32 = 150.0;
/// Height of the [`InnerRecorderView`] inside the `ScrollView`. Equal to the
/// viewport so the recorder (the only in-popup pointer-signal participant)
/// fills exactly the visible viewport at scroll offset 0 — it does NOT
/// overflow into the gap below. (The spatial index does not clip overflow,
/// so a recorder taller than the viewport would cover the gap and defeat
/// the bleed; see `POPUP_GAP_H`.)
const POPUP_RECORDER_H: f32 = 150.0;
/// Height of a non-participating spacer below the recorder INSIDE the
/// `ScrollView`. Recorder + spacer overflow the viewport so the `ScrollView`
/// genuinely scrolls; the spacer is an `Empty` so it adds no signal
/// participant.
const POPUP_SCROLL_SPACER_H: f32 = 450.0;
/// Height of the transparent GAP region below the `ScrollView` in the popup.
/// The popup content is `VStack([ScrollView, gap])`; the gap is a plain
/// `Empty` that does NOT participate in pointer signals. A scroll over the
/// gap therefore has no in-popup signal participant: absent the scroll
/// boundary, the topmost `SCROLL` entry there is the full-window chart
/// BEHIND the popup, so the scroll bleeds to the chart. The boundary — an
/// opaque-to-scroll wrapper spanning the WHOLE popup (ScrollView + gap) at
/// the popup's z-level — becomes the topmost `SCROLL | OPAQUE` entry over
/// the gap and absorbs the scroll instead. This gap is what makes the
/// occlusion test fail before the wire-in and pass after.
const POPUP_GAP_H: f32 = 150.0;

/// Build a harness with a full-window chart recorder as the base and a
/// NON-BLOCKING popup on top whose content is a vertical `ScrollView`
/// wrapping an [`InnerRecorderView`]. Returns the harness plus the ids and
/// counters for both recorders. The popup is anchored to a small trigger
/// at the top-left so `Placement::BottomStart` lands it inside the chart.
#[allow(clippy::type_complexity)]
fn popup_over_chart_harness() -> (
    Harness,
    ElementId,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    ElementId,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    use kui::component::{Empty, LayoutModifiers, VStack};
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

    // Anchor the popup explicitly near the top-left so `BottomStart` lands
    // its content at a known spot well inside the 800x600 window — far from
    // every edge so no flip/clamp moves it. An explicit anchor `Rect` (via
    // `OverlayRoute::popup`) keeps the chart the bounded root view while
    // giving the popup deterministic placement.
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
        // Factory for the popup content: a `[ScrollView, gap]` VStack. The
        // ScrollView (top) wraps the overflowing inner recorder; the gap
        // (bottom) is a plain non-participating `Empty`.
        let popup_factory: kui::overlay::OverlayViewFactory = {
            let inner_signal = inner_signal.clone();
            let inner_gesture = inner_gesture.clone();
            Arc::new(move || {
                let inner_signal = inner_signal.clone();
                let inner_gesture = inner_gesture.clone();
                // Scroll content: recorder (exactly the viewport tall, so it
                // does not overflow into the gap) above a non-participating
                // spacer that makes the content overflow so the ScrollView
                // scrolls.
                let scroll_content = VStack::new((
                    InnerRecorderView {
                        id: inner_id,
                        width: POPUP_W,
                        height: POPUP_RECORDER_H,
                        signal_count: inner_signal,
                        gesture_count: inner_gesture,
                    }
                    .frame_size(POPUP_W, POPUP_RECORDER_H),
                    Empty.frame_size(POPUP_W, POPUP_SCROLL_SPACER_H),
                ))
                .spacing(0.0);
                let scroll_view = ScrollView::vertical(scroll_content)
                    // Disable rubber-band/momentum so the ScrollView's own
                    // at-limit behavior is crisp for the "popup still
                    // scrolls" assertion.
                    .physics(ScrollPhysics::disabled())
                    .frame_size(POPUP_W, POPUP_VIEWPORT_H);
                Box::new(
                    VStack::new((
                        scroll_view,
                        // Transparent gap: a plain Empty that does NOT
                        // participate in pointer signals. See `POPUP_GAP_H`.
                        Empty.frame_size(POPUP_W, POPUP_GAP_H),
                    ))
                    .spacing(0.0),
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
                    // `PopupWidth::Fixed` keeps the popup horizontally
                    // bounded to POPUP_W (not the full window) so a point
                    // outside the popup but over the chart exists on the
                    // same row.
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

/// Scroll (wheel + trackpad) at a point INSIDE a non-blocking popup must
/// be occluded from the chart behind it, while still reaching the popup's
/// own `ScrollView` content.
///
/// The popup content is `VStack([ScrollView, gap])` over a full-window
/// chart. The gap is a non-participating `Empty`, so a scroll over the gap
/// has no in-popup pointer-signal participant.
///
/// Pre-wire-in this FAILS: the spatial-index scroll query at the gap point
/// finds no popup participant, so the topmost `SCROLL` entry there is the
/// full-window chart BEHIND the popup — the scroll bleeds straight to the
/// chart. Wrapping the non-blocking overlay's content in a
/// `ScrollBoundaryElement` (opaque to scroll, spanning the whole popup at
/// the popup's z-level) makes the boundary the topmost `SCROLL | OPAQUE`
/// entry over the gap, so the scroll is absorbed and the chart never sees
/// it. The boundary is an ANCESTOR of the popup's `ScrollView`, so a scroll
/// over the ScrollView still reaches it — the popup keeps scrolling.
#[test]
fn scroll_over_popup_is_occluded_from_chart() {
    let (mut h, chart_id, chart_signal, chart_gesture, inner_id, inner_signal, inner_gesture) =
        popup_over_chart_harness();
    h.pump_until_idle();

    // The chart fills the window behind the popup.
    let chart_bounds = h
        .bounds_of(chart_id)
        .expect("chart recorder should be laid out filling the window");
    assert!(
        chart_bounds.size.width >= 700.0 && chart_bounds.size.height >= 500.0,
        "chart recorder must fill the window for this test to be meaningful; got {chart_bounds:?}",
    );

    // The popup's inner recorder must be laid out at the popup's top, sized
    // to the viewport (no overflow). Its bounds anchor both scroll points.
    let inner_bounds = h
        .bounds_of(inner_id)
        .expect("popup inner content should be laid out once the popup is open");
    assert!(
        inner_bounds.size.width <= POPUP_W + 0.5
            && (inner_bounds.size.height - POPUP_RECORDER_H).abs() < 1.0,
        "popup recorder must be POPUP_W x POPUP_RECORDER_H (no overflow); got {inner_bounds:?}",
    );

    // ---- Part 1: scroll over the popup's GAP must be occluded ----
    h.clear_dispatch_log();
    // A point below the ScrollView viewport, inside the popup's transparent
    // gap (and over the full-window chart behind it).
    let gap_x = inner_bounds.center().x;
    let gap_y = inner_bounds.bottom() + POPUP_GAP_H * 0.5;

    h.scroll(0.0, 40.0, gap_x, gap_y);
    h.pan_zoom_start(gap_x, gap_y);
    h.pan_zoom_update(0.0, 40.0, 0.0, gap_x, gap_y);
    h.pan_zoom_end(gap_x, gap_y);

    // The chart behind the popup must have received nothing on either
    // scroll channel.
    assert_eq!(
        chart_signal.load(Ordering::Relaxed),
        0,
        "non-blocking popup must occlude wheel scroll over its bounds; the chart \
         recorder behind it received {} pointer-signal event(s)",
        chart_signal.load(Ordering::Relaxed),
    );
    assert_eq!(
        chart_gesture.load(Ordering::Relaxed),
        0,
        "non-blocking popup must occlude trackpad pan over its bounds; the chart \
         recorder behind it received {} pointer-gesture event(s)",
        chart_gesture.load(Ordering::Relaxed),
    );
    h.assert_not_received(chart_id, DispatchChannel::PointerSignal);
    h.assert_not_received(chart_id, DispatchChannel::PointerGesture);

    // ---- Part 2: scroll over the popup's ScrollView still scrolls it ----
    // The boundary occludes only what bubbles PAST the inner scroll-view; a
    // scroll over the ScrollView must still reach the popup's content. The
    // inner recorder sits inside the ScrollView and must see both channels.
    h.clear_dispatch_log();
    let sv_x = inner_bounds.center().x;
    let sv_y = inner_bounds.center().y;

    h.scroll(0.0, -40.0, sv_x, sv_y);
    h.pan_zoom_start(sv_x, sv_y);
    h.pan_zoom_update(0.0, -40.0, 0.0, sv_x, sv_y);
    h.pan_zoom_end(sv_x, sv_y);

    assert!(
        inner_signal.load(Ordering::Relaxed) >= 1,
        "scroll over the popup must reach its inner ScrollView content (wheel)",
    );
    assert!(
        inner_gesture.load(Ordering::Relaxed) >= 1,
        "scroll over the popup must reach its inner ScrollView content (trackpad)",
    );
    h.assert_received(inner_id, DispatchChannel::PointerSignal);
    h.assert_received(inner_id, DispatchChannel::PointerGesture);
    // And that scroll must NOT have leaked to the chart either.
    h.assert_not_received(chart_id, DispatchChannel::PointerSignal);
    h.assert_not_received(chart_id, DispatchChannel::PointerGesture);
}

/// A non-blocking popup must NOT block scroll OUTSIDE its own bounds: a
/// scroll over the chart but outside the popup must reach the chart. This
/// holds both before and after the wire-in (the boundary only wraps the
/// popup's own content, leaving the rest of the window untouched).
#[test]
fn scroll_outside_popup_reaches_chart() {
    let (mut h, chart_id, chart_signal, chart_gesture, inner_id, _inner_signal, _inner_gesture) =
        popup_over_chart_harness();
    h.pump_until_idle();

    let chart_bounds = h
        .bounds_of(chart_id)
        .expect("chart recorder should be laid out filling the window");
    let inner_bounds = h
        .bounds_of(inner_id)
        .expect("popup inner content should be laid out once the popup is open");

    h.clear_dispatch_log();

    // A point well to the RIGHT of the popup (popup is bounded to POPUP_W
    // at the left edge) but still inside the full-window chart, on the same
    // vertical row as the popup so it is unambiguously outside the popup.
    let x = inner_bounds.right() + 200.0;
    let y = inner_bounds.center().y;
    assert!(
        x < chart_bounds.right() && !inner_bounds.contains(kui::layout::Point::new(x, y)),
        "outside point must be over the chart yet outside the popup; \
         x={x}, chart={chart_bounds:?}, popup={inner_bounds:?}",
    );

    h.scroll(0.0, 40.0, x, y);

    h.pan_zoom_start(x, y);
    h.pan_zoom_update(0.0, 40.0, 0.0, x, y);
    h.pan_zoom_end(x, y);

    // The chart must have received the scroll outside the popup.
    assert!(
        chart_signal.load(Ordering::Relaxed) >= 1,
        "non-blocking popup must not block wheel scroll outside its own bounds; \
         chart received {} pointer-signal event(s)",
        chart_signal.load(Ordering::Relaxed),
    );
    assert!(
        chart_gesture.load(Ordering::Relaxed) >= 1,
        "non-blocking popup must not block trackpad pan outside its own bounds; \
         chart received {} pointer-gesture event(s)",
        chart_gesture.load(Ordering::Relaxed),
    );
    h.assert_received(chart_id, DispatchChannel::PointerSignal);
    h.assert_received(chart_id, DispatchChannel::PointerGesture);
}
