//! Regression: returning `EventOutcome::redraw()` from a handler must
//! cause the framework to invalidate the source element's primitive
//! cache — i.e. flip `DirtyFlags::needs_paint` on the element whose
//! handler returned the PAINT outcome — even when the element uses no
//! `Binding`/`Observable` and no per-vsync ticker.
//!
//! The bug this protects against: scrubbar pan during pause did nothing
//! because the cached primitives were reused. The scrubbar's
//! `on_pointer_gesture` handler returned `EventOutcome::redraw()`, but
//! the framework never marked the scrubbar element paint-dirty, so the
//! retained primitive cache treated the next frame as a cache hit and
//! replayed stale primitives.
//!
//! Fix: dispatch sites in `event_dispatch/{pointer, capture, mod, focus,
//! gestures}.rs` auto-call `mark_source_paint_if_requested(elem, &result)`
//! immediately after the handler returns. See ADR-016.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventHandler, EventOutcome, EventTimestamp,
    LayoutCtx, PointerSignalEvent, View,
};
use kui::input::ScrollDelta;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::render::RenderContext;
use kui_test::Harness;

/// Element that:
///
/// - Holds a counter incremented every `render()` call (so the test can
///   tell whether the framework actually invoked render).
/// - Holds a shared `AtomicBool` set to `self.dirty.needs_paint` at the
///   start of every `render()` (so the test can observe the framework-
///   managed flag at the exact frame the cache decision is made).
/// - Returns `EventOutcome::redraw().stop_propagation()` from
///   `on_pointer_signal` but NEVER calls `self.dirty.mark_paint()`
///   itself — the whole point is that the framework should do it.
/// - Uses no `Binding`, no `Observable`, no ticker — exactly the
///   "raw fields + custom paint" shape the scrubbar relied on.
struct RawFieldElement {
    id: ElementId,
    render_count: Arc<AtomicUsize>,
    observed_needs_paint: Arc<AtomicBool>,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct RawFieldView {
    id: ElementId,
    render_count: Arc<AtomicUsize>,
    observed_needs_paint: Arc<AtomicBool>,
}

impl View for RawFieldView {
    type Element = RawFieldElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        RawFieldElement {
            id: self.id,
            render_count: self.render_count.clone(),
            observed_needs_paint: self.observed_needs_paint.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.render_count = self.render_count.clone();
        element.observed_needs_paint = self.observed_needs_paint.clone();
        // Clear all dirty flags as the initial-build paint flag (set
        // implicitly by `DirtyFlags::needs_rebuild()`) would otherwise
        // pollute the baseline observation in
        // `pointer_signal_redraw_marks_source_element_paint_dirty`.
        // The framework normally relies on layout/render passes
        // (handled by `RepaintBoundary` etc.) to clear `needs_paint`;
        // a leaf test element with no boundary wrapper must do it
        // itself.
        element.dirty.clear_all();
        false
    }
}

impl Element for RawFieldElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let size = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                100.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                100.0
            },
        );
        constraints.constrain(size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        // Snapshot framework-managed flag at the precise frame the
        // retained primitive cache would consult it; the test asserts
        // on the most recent observation.
        self.observed_needs_paint
            .store(self.dirty.needs_paint, Ordering::Relaxed);
        self.render_count.fetch_add(1, Ordering::Relaxed);
    }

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

impl EventHandler for RawFieldElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        // The handler signals "I changed visual state — invalidate
        // my cache" via PAINT. Crucially it does NOT call
        // `self.dirty.mark_paint()` itself — the framework must.
        EventOutcome::redraw().stop_propagation()
    }
}

#[test]
fn pointer_signal_redraw_marks_source_element_paint_dirty() {
    // `render_count` is wired up into the element via the closure so
    // each call to `render()` ticks it, but the test does NOT assert
    // on its value: `Harness::render()` always invokes the element's
    // render regardless of dirty state, so a count delta cannot
    // distinguish "framework correctly set needs_paint" from "harness
    // re-rendered anyway". The load-bearing assertion is
    // `observed_needs_paint`, which snapshots the flag the framework
    // is responsible for setting (the ADR-016 contract).
    let element_id = ElementId::new();
    let render_count = Arc::new(AtomicUsize::new(0));
    let observed_needs_paint = Arc::new(AtomicBool::new(false));

    let id_for_factory = element_id;
    let counter_for_factory = render_count.clone();
    let flag_for_factory = observed_needs_paint.clone();

    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(RawFieldView {
            id: id_for_factory,
            render_count: counter_for_factory.clone(),
            observed_needs_paint: flag_for_factory.clone(),
        })
    });
    h.pump_until_idle();

    // Baseline frame — observation should record `needs_paint = false`
    // because no handler has yet returned PAINT.
    let _ = h.render();
    assert!(
        !observed_needs_paint.load(Ordering::Relaxed),
        "before any PAINT-returning handler runs, the framework must \
         leave the element's needs_paint flag false",
    );

    // Dispatch a scroll event whose handler returns PAINT. With the
    // fix, the dispatcher auto-marks the leaf paint-dirty. Without it,
    // the leaf's `needs_paint` flag stays false.
    let _ = h.dispatch_pointer_signal(PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
        x: 50.0,
        y: 50.0,
        timestamp: EventTimestamp::now(),
    });

    let _ = h.render();
    assert!(
        observed_needs_paint.load(Ordering::Relaxed),
        "EventOutcome::redraw() returned from on_pointer_signal must \
         cause the framework to set needs_paint on the source element. \
         This is the ADR-016 contract — without it, custom-paint \
         elements with raw fields (scrubbar during pause) silently \
         reuse cached primitives across state mutations.",
    );
}
