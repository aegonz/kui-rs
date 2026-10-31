//! KUI v2 V2 HA2: kui-test's `Harness` on the production frame loop
//! (`kui::app::testing::HeadlessLoop`; test-spine map D2 (a), D3).
//!
//! - A pump runs one native slot of the default 120 Hz link; `pump_n(6)`
//!   covers 50 ms.
//! - A clean slot publishes nothing; `render()` and `inspect_frame` read
//!   the retained captured frame.
//! - `request_frame` is content demand: one frame, inside its slot.
//! - `advance_time` moves the clock and runs no frame.
//! - A click runs its input frame and settles.
//! - The dirty observer sees the marks a frame's rebuild drains.
//! - Pending work that asked for no frame fails loudly.
//! - `HarnessBuilder::link` sets the slot; `legacy_pump()` keeps V1's pump
//!   until HA6 deletes it.
//! - `is_idle`, `next_timestamp` and an occluded window's `pump_until_idle`
//!   (HA3).
//!
//! Run: `cargo test -p kui-test --test frame_core`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kui::accessibility::AccessibilityRole;
use kui::component::primitives::RectView;
use kui::composites::Button;
use kui::frame::{ActivityState, FOREGROUND, Lane};
use kui::interaction::ElementId;
use kui::layout::Size;
use kui::style::Color;
use kui_test::{Harness, HeadlessLink};

/// The default link's period, 120 Hz (map D3).
const PERIOD: Duration = Duration::from_nanos(8_333_333);

/// The wall clock's reading, taken after the FrameTimings epoch is pinned:
/// the frame loop's clock must not start before it (`HeadlessLoop::new`).
fn origin() -> Instant {
    let _ = kui_frame::timings::timing_epoch();
    Instant::now()
}

fn white_rect(origin: Instant) -> Harness {
    Harness::builder()
        .clock_start(origin)
        .build(|| Box::new(RectView::filled(Color::WHITE)))
}

#[test]
fn a_pump_runs_one_native_slot() {
    let origin = origin();
    let mut h = white_rect(origin);
    assert_eq!(h.now(), origin);
    h.pump();
    assert_eq!(
        h.frames_rendered(),
        1,
        "the first slot publishes the initial frame"
    );
    assert_eq!(h.now(), origin + PERIOD, "a pump ends on the next vsync");
    h.pump_n(6);
    assert_eq!(
        h.now(),
        origin + PERIOD * 7,
        "pump_n(6) covers six native slots, 50 ms (V1 covered 96 ms)"
    );
}

#[test]
fn a_clean_slot_publishes_nothing_and_render_reads_the_retained_frame() {
    let mut h = white_rect(origin());
    h.pump_until_idle();
    let published = h.frames_rendered();
    let recorded = h.render().len();
    assert!(recorded > 0, "a filled rect records");
    h.pump_n(30);
    assert_eq!(
        h.frames_rendered(),
        published,
        "clean slots publish nothing"
    );
    assert_eq!(
        h.render().len(),
        recorded,
        "render() reads the retained frame"
    );
    assert!(
        h.pump_with(|recorded| recorded.primitives().len())
            .is_none(),
        "a clean slot hands pump_with nothing"
    );
    let (primitives, ids) =
        h.inspect_frame(|recorded| (recorded.primitives().len(), recorded.ids().len()));
    assert_eq!(
        (primitives, ids),
        (recorded, recorded),
        "inspect_frame reads it too"
    );
}

#[test]
fn request_frame_produces_one_frame_inside_its_slot() {
    let mut h = white_rect(origin());
    h.pump_until_idle();
    h.request_frame(Lane::Paint);
    assert!(
        h.pump_with(|_| ()).is_some(),
        "content demand asked for at a vsync produces inside that slot"
    );
    assert!(h.last_fired_lanes().contains(Lane::Paint));
    assert!(h.pump_with(|_| ()).is_none(), "one request, one frame");
    assert!(
        h.last_fired_lanes().is_empty(),
        "a pump that fired nothing reports no lanes (T7)"
    );
}

#[test]
fn advance_time_moves_the_clock_and_runs_no_frame() {
    let mut h = white_rect(origin());
    h.pump_until_idle();
    let published = h.frames_rendered();
    let before = h.now();
    h.advance_time(Duration::from_millis(100));
    assert_eq!(h.now(), before + Duration::from_millis(100));
    assert_eq!(h.frames_rendered(), published, "advance_time runs no frame");
    h.request_frame(Lane::Paint);
    h.pump_until_idle();
    assert_eq!(
        h.frames_rendered(),
        published + 1,
        "the request after it does"
    );
}

#[test]
fn a_click_runs_its_input_frame_and_settles() {
    let clicks = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&clicks);
    let mut h = Harness::new(move || {
        let counter = Arc::clone(&counter);
        Box::new(Button::text("Buy").on_click(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }))
    });
    h.pump_until_idle();
    let published = h.frames_rendered();
    let button = h.find_by_role(AccessibilityRole::Button);
    h.click_handle(&button);
    assert_eq!(
        clicks.load(Ordering::Relaxed),
        1,
        "the click reached on_click"
    );
    assert!(
        h.frames_rendered() > published,
        "the press and release ran a frame"
    );
    assert!(!h.has_any_pending_dirty_work(), "and the harness settled");
}

#[test]
fn the_dirty_observer_sees_the_marks_a_frame_drains() {
    let mut h = white_rect(origin());
    h.pump_until_idle();
    let observer = h.observe_dirty();
    let marked = ElementId::new();
    // A mark signals the wake slot: the loop reads it as Rebuild demand.
    h.dirty_registry().mark_dirty(marked);
    h.pump_until_idle();
    assert!(
        observer.contains(marked),
        "the observer saw the mark before the rebuild drained it"
    );
    assert!(
        !h.is_rebuild_dirty(marked),
        "the frame's rebuild drained it"
    );
}

#[test]
#[should_panic(expected = "asked for no frame")]
fn pending_work_that_asked_for_no_frame_fails_loudly() {
    let mut h = white_rect(origin());
    h.pump_until_idle();
    // A resize straight on the container, inside the same size class
    // (Expanded from 400 wide), sets `needs_layout` and wakes nothing: a
    // window would never lay it out.
    h.container_mut().resize(Size::new(801.0, 600.0));
    h.pump_until_idle();
}

#[test]
fn the_link_sets_the_slot() {
    let origin = origin();
    let sixty = Duration::from_nanos(16_666_667);
    let mut h = Harness::builder()
        .clock_start(origin)
        .link(HeadlessLink::Steady(sixty))
        .build(|| Box::new(RectView::filled(Color::WHITE)));
    h.pump();
    assert_eq!(h.now(), origin + sixty);
}

#[test]
#[should_panic(expected = "needs the frame loop")]
fn a_link_on_the_legacy_pump_is_refused() {
    let _ = Harness::builder()
        .legacy_pump()
        .link(HeadlessLink::DEFAULT)
        .build(|| Box::new(RectView::filled(Color::WHITE)));
}

/// Deleted in HA6 with the marker.
#[test]
fn the_legacy_marker_keeps_the_v1_pump() {
    let origin = origin();
    let mut h = Harness::builder()
        .legacy_pump()
        .clock_start(origin)
        .build(|| Box::new(RectView::filled(Color::WHITE)));
    h.pump_n(6);
    assert_eq!(
        h.now(),
        origin + Duration::from_millis(96),
        "16 ms per pump"
    );
    assert!(
        h.pump_with(|_| ()).is_some(),
        "the legacy pump renders on every pump"
    );
}

#[test]
fn is_idle_tracks_pending_work() {
    let mut h = white_rect(origin());
    assert!(!h.is_idle(), "the initial frame is staged");
    h.pump_until_idle();
    assert!(h.is_idle());
    h.request_frame(Lane::Paint);
    assert!(!h.is_idle(), "a requested lane is pending work");
    h.pump();
    assert!(h.is_idle(), "the request's frame drained it");
}

#[test]
fn next_timestamp_reads_the_loop_clock() {
    let mut h = white_rect(origin());
    h.pump();
    let first = h.next_timestamp();
    let second = h.next_timestamp();
    assert_eq!(first.instant, h.now(), "a window stamps input at receipt");
    assert_eq!(
        second.instant, first.instant,
        "two events in one instant share it"
    );
    assert!(second.tick > first.tick, "the tick orders them");
}

#[test]
fn pump_until_idle_returns_at_once_while_occluded() {
    let mut h = white_rect(origin());
    h.pump_until_idle();
    h.set_activity(ActivityState {
        occluded: true,
        ..FOREGROUND
    });
    h.request_frame(Lane::Paint);
    let published = h.frames_rendered();
    h.pump_until_idle();
    assert_eq!(
        h.frames_rendered(),
        published,
        "an occluded window draws nothing"
    );
    assert!(!h.is_idle(), "the request waits for the window to show");
    h.set_activity(FOREGROUND);
    h.pump_until_idle();
    assert!(
        h.frames_rendered() > published,
        "it draws once the window shows"
    );
    assert!(h.is_idle());
}
