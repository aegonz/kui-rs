//! Regression tests for the stateful pointer-gesture channel
//! introduced in Phase 6 of the input-dispatch refactor.
//!
//! Locks the latching contract: a `PanZoomStart` hit-tested at widget
//! A must keep delivering every subsequent `PanZoomUpdate` to A — even
//! when the cursor's reported position lies inside a sibling widget B.
//! The container clears the latch on `PanZoomEnd` or `PanZoomCancel`, so a fresh gesture
//! re-hit-tests at its own start position. A start with no
//! participating target must NOT establish a latch.

use std::sync::{Arc, Mutex};

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventHandler, EventOutcome, HStack, LayoutCtx,
    PointerGestureEvent, PointerGesturePhase, View,
};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::render::RenderContext;
use kui_test::{DispatchChannel, Harness};

/// One recorded pointer-gesture event observed by a [`GestureRecorderElement`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GestureRecord {
    phase: PointerGesturePhase,
}

#[derive(Debug, Default)]
struct GestureLog(Vec<GestureRecord>);

#[derive(Clone, Debug)]
struct GestureRecorderView {
    /// Stable id so the test can fetch the element later via the
    /// dispatch log and so the harness can hand back a known
    /// [`ElementId`] for assert_received.
    id: ElementId,
    width: f32,
    height: f32,
    log: Arc<Mutex<GestureLog>>,
}

struct GestureRecorderElement {
    id: ElementId,
    width: f32,
    height: f32,
    log: Arc<Mutex<GestureLog>>,
    dirty: DirtyFlags,
}

impl View for GestureRecorderView {
    type Element = GestureRecorderElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        GestureRecorderElement {
            id: self.id,
            width: self.width,
            height: self.height,
            log: self.log.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.width = self.width;
        element.height = self.height;
        element.log = self.log.clone();
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for GestureRecorderElement {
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

impl EventHandler for GestureRecorderElement {
    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        self.log.lock().unwrap().0.push(GestureRecord {
            phase: event.phase(),
        });
        EventOutcome::handled()
    }
}

/// Two adjacent gesture recorders (left and right). Start a gesture
/// over the LEFT panel, then update at coordinates inside the RIGHT
/// panel, then end inside the RIGHT panel. The latching contract
/// requires every update + terminal event to land on the LEFT recorder, and the
/// RIGHT recorder must receive nothing.
#[test]
fn pan_zoom_latches_to_initial_target_even_after_cursor_leaves() {
    let left_id = ElementId::new();
    let right_id = ElementId::new();
    let left_log: Arc<Mutex<GestureLog>> = Arc::new(Mutex::new(GestureLog::default()));
    let right_log: Arc<Mutex<GestureLog>> = Arc::new(Mutex::new(GestureLog::default()));

    let left_for_factory = left_log.clone();
    let right_for_factory = right_log.clone();
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(HStack::new((
            GestureRecorderView {
                id: left_id,
                width: 100.0,
                height: 100.0,
                log: left_for_factory.clone(),
            },
            GestureRecorderView {
                id: right_id,
                width: 100.0,
                height: 100.0,
                log: right_for_factory.clone(),
            },
        )))
    });
    h.pump_until_idle();

    // Sanity: both elements must have known bounds after layout.
    let left_bounds = h
        .bounds_of(left_id)
        .expect("left recorder should be laid out");
    let right_bounds = h
        .bounds_of(right_id)
        .expect("right recorder should be laid out");
    assert!(
        left_bounds.origin.x + left_bounds.size.width <= right_bounds.origin.x + 0.5,
        "HStack layout assumed: left to the left of right; got left={:?} right={:?}",
        left_bounds,
        right_bounds,
    );

    h.clear_dispatch_log();

    // Start on the LEFT panel.
    let left_centre = left_bounds.center();
    h.pan_zoom_start(left_centre.x, left_centre.y);

    // Update at coordinates over the RIGHT panel — the cursor has
    // wandered off the original target mid-gesture. The dispatcher
    // must continue routing to the LEFT panel because the gesture is
    // latched.
    let right_centre = right_bounds.center();
    h.pan_zoom_update(5.0, 7.0, 0.0, right_centre.x, right_centre.y);

    // End at the same off-target position.
    h.pan_zoom_end(right_centre.x, right_centre.y);

    // The LEFT recorder must have observed Start, Update, End in
    // order. The RIGHT recorder must have observed nothing.
    let left_phases: Vec<PointerGesturePhase> =
        left_log.lock().unwrap().0.iter().map(|r| r.phase).collect();
    let right_phases: Vec<PointerGesturePhase> = right_log
        .lock()
        .unwrap()
        .0
        .iter()
        .map(|r| r.phase)
        .collect();
    assert_eq!(
        left_phases,
        vec![
            PointerGesturePhase::Start,
            PointerGesturePhase::Update,
            PointerGesturePhase::End,
        ],
        "left recorder must observe the full latched gesture lifecycle",
    );
    assert!(
        right_phases.is_empty(),
        "right recorder must not receive any pointer-gesture event \
         while the latch is held by the left recorder; got: {right_phases:?}",
    );

    // The dispatch-channel observer must also reflect the latching:
    // every gesture record routes to the LEFT id via PointerGesture.
    h.assert_received(left_id, DispatchChannel::PointerGesture);
    h.assert_not_received(right_id, DispatchChannel::PointerGesture);
}

/// A `PanZoomStart` whose position has NO participating target must
/// dispatch as ignored AND must not establish a latch. A follow-up
/// `PanZoomEnd` therefore touches no element — clearing a non-existent
/// latch must be a no-op.
#[test]
fn pan_zoom_start_without_target_clears_cleanly_on_end() {
    let recorder_id = ElementId::new();
    let log: Arc<Mutex<GestureLog>> = Arc::new(Mutex::new(GestureLog::default()));

    let for_factory = log.clone();
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        // Single small recorder at the origin. The gesture is sent far
        // outside its bounds, so the start finds no target.
        Box::new(GestureRecorderView {
            id: recorder_id,
            width: 50.0,
            height: 50.0,
            log: for_factory.clone(),
        })
    });
    h.pump_until_idle();

    let bounds = h
        .bounds_of(recorder_id)
        .expect("recorder should be laid out");

    h.clear_dispatch_log();

    // Position far from the recorder. The recorder occupies the
    // top-left 50x50 region; aim at (10_000, 10_000) so the start
    // misses everything that participates in pointer signals.
    let outside_x = bounds.origin.x + bounds.size.width + 10_000.0;
    let outside_y = bounds.origin.y + bounds.size.height + 10_000.0;
    h.pan_zoom_start(outside_x, outside_y);
    h.pan_zoom_update(1.0, 1.0, 0.0, outside_x, outside_y);
    h.pan_zoom_end(outside_x, outside_y);

    // The recorder must have received nothing — the start did not
    // establish a latch, so update / end have no target.
    let recorded: Vec<PointerGesturePhase> =
        log.lock().unwrap().0.iter().map(|r| r.phase).collect();
    assert!(
        recorded.is_empty(),
        "recorder must not receive gesture events when the start missed; got: {recorded:?}",
    );

    // Now run a successful gesture inside the bounds. The latch from
    // the previous (failed) start MUST be clear — otherwise this run
    // would route to the stale path. The success here is the proof
    // the failed start did not leave dangling state.
    h.clear_dispatch_log();
    let centre = bounds.center();
    h.pan_zoom_start(centre.x, centre.y);
    h.pan_zoom_update(2.0, 3.0, 0.0, centre.x, centre.y);
    h.pan_zoom_end(centre.x, centre.y);

    let recorded_after: Vec<PointerGesturePhase> =
        log.lock().unwrap().0.iter().map(|r| r.phase).collect();
    assert_eq!(
        recorded_after,
        vec![
            PointerGesturePhase::Start,
            PointerGesturePhase::Update,
            PointerGesturePhase::End,
        ],
        "follow-up gesture inside bounds must run cleanly after a missed start",
    );
    h.assert_received(recorder_id, DispatchChannel::PointerGesture);
}

#[test]
fn pan_zoom_cancel_is_terminal_and_clears_the_latch() {
    let recorder_id = ElementId::new();
    let log: Arc<Mutex<GestureLog>> = Arc::new(Mutex::new(GestureLog::default()));
    let for_factory = Arc::clone(&log);
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(GestureRecorderView {
            id: recorder_id,
            width: 100.0,
            height: 100.0,
            log: Arc::clone(&for_factory),
        })
    });
    h.pump_until_idle();
    let centre = h
        .bounds_of(recorder_id)
        .expect("recorder should be laid out")
        .center();

    h.pan_zoom_start(centre.x, centre.y);
    h.pan_zoom_update(1.0, 2.0, 0.0, centre.x, centre.y);
    h.pan_zoom_cancel(centre.x, centre.y);
    // A terminal cancel consumes the latch. This orphan update must not be
    // delivered until a new start establishes a new transaction.
    h.pan_zoom_update(3.0, 4.0, 0.0, centre.x, centre.y);
    h.pan_zoom_start(centre.x, centre.y);
    h.pan_zoom_end(centre.x, centre.y);

    let phases: Vec<_> = log.lock().unwrap().0.iter().map(|r| r.phase).collect();
    assert_eq!(
        phases,
        vec![
            PointerGesturePhase::Start,
            PointerGesturePhase::Update,
            PointerGesturePhase::Cancel,
            PointerGesturePhase::Start,
            PointerGesturePhase::End,
        ]
    );
}

#[test]
fn a_new_pan_zoom_start_cancels_the_previous_latched_target() {
    let left_id = ElementId::new();
    let right_id = ElementId::new();
    let left_log: Arc<Mutex<GestureLog>> = Arc::new(Mutex::new(GestureLog::default()));
    let right_log: Arc<Mutex<GestureLog>> = Arc::new(Mutex::new(GestureLog::default()));
    let left_for_factory = Arc::clone(&left_log);
    let right_for_factory = Arc::clone(&right_log);
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(HStack::new((
            GestureRecorderView {
                id: left_id,
                width: 100.0,
                height: 100.0,
                log: Arc::clone(&left_for_factory),
            },
            GestureRecorderView {
                id: right_id,
                width: 100.0,
                height: 100.0,
                log: Arc::clone(&right_for_factory),
            },
        )))
    });
    h.pump_until_idle();
    let left = h.bounds_of(left_id).expect("left bounds").center();
    let right = h.bounds_of(right_id).expect("right bounds").center();

    h.pan_zoom_start(left.x, left.y);
    h.pan_zoom_start(right.x, right.y);
    h.pan_zoom_end(right.x, right.y);

    let left_phases: Vec<_> = left_log
        .lock()
        .unwrap()
        .0
        .iter()
        .map(|record| record.phase)
        .collect();
    let right_phases: Vec<_> = right_log
        .lock()
        .unwrap()
        .0
        .iter()
        .map(|record| record.phase)
        .collect();
    assert_eq!(
        left_phases,
        vec![PointerGesturePhase::Start, PointerGesturePhase::Cancel],
    );
    assert_eq!(
        right_phases,
        vec![PointerGesturePhase::Start, PointerGesturePhase::End],
    );
}
