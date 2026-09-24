//! Long-press must fire from a deadline, not from pointer jitter
//! (audit G3).
//!
//! The press-lifecycle recognizer evaluated long-press only inside
//! `process_move`, which the arena drives exclusively from `MouseMoved`
//! events. A press-and-hold with the mouse at rest produces zero moves,
//! so `Gesture::LongPress` never fired — the public `.on_long_press()`
//! modifier did not work for the canonical stationary hold, and the
//! timing of a non-stationary one was "wherever the next move happened
//! to land". Separately, `LongPressable::duration(..)` was dead config:
//! the arena always used the global 500 ms default.
//!
//! The fix arms a wall-clock deadline when a press starts (the
//! scrollbar idle-fade deadline pattern — a Rebuild-lane deadline
//! registration fires at the deadline, and the frame's rebuild pump
//! evaluates the arena's deadline), re-checks slop at fire time, emits
//! through the arena's normal dispatch, and honors a per-press
//! `RecognizerConfig` override sourced from the latched path's
//! `Element::long_press_duration()`.

use super::*;
use std::sync::atomic::AtomicU32;

/// Press-and-hold rig: a `RectView` (the canonical interactive leaf)
/// inside a fixed-size frame, wrapped by `.on_long_press(duration, f)`.
struct HoldRig {
    container: ViewContainer,
    fired: Arc<AtomicU32>,
}

fn hold_rig(duration: Duration) -> HoldRig {
    let fired = Arc::new(AtomicU32::new(0));
    let fired_for_factory = Arc::clone(&fired);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        let fired = Arc::clone(&fired_for_factory);
        Box::new(
            RectView::new()
                .frame_size(100.0, 100.0)
                .on_long_press(duration, move || {
                    fired.fetch_add(1, Ordering::SeqCst);
                }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    HoldRig { container, fired }
}

impl HoldRig {
    fn press_at(&mut self, x: f32, y: f32) {
        self.container.handle_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            modifiers: Modifiers::default(),
            timestamp: EventTimestamp::now(),
        });
    }

    fn release_at(&mut self, x: f32, y: f32) {
        self.container.handle_input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: false,
            x,
            y,
            modifiers: Modifiers::default(),
            timestamp: EventTimestamp::now(),
        });
    }

    fn move_to(&mut self, x: f32, y: f32) {
        self.container.handle_input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
    }

    /// Advance the frame clock `elapsed` past now and pump one frame's
    /// rebuild — the deadline-evaluation point the timer wake leads to.
    fn hold_for(&mut self, elapsed: Duration) {
        self.container
            .set_animation_time(std::time::Instant::now() + elapsed);
        self.container.rebuild();
    }

    fn fired(&self) -> u32 {
        self.fired.load(Ordering::SeqCst)
    }
}

/// THE stationary-hold regression: press, hold past the threshold with
/// the mouse perfectly at rest (zero `MouseMoved` events), pump a
/// frame. `Gesture::LongPress` must fire and the `.on_long_press()`
/// callback must run.
#[test]
fn stationary_hold_fires_long_press_without_any_mouse_move() {
    let mut rig = hold_rig(Duration::from_millis(500));

    rig.press_at(50.0, 50.0);
    assert_eq!(rig.fired(), 0, "the press alone must not fire");

    rig.hold_for(Duration::from_millis(600));
    assert_eq!(
        rig.fired(),
        1,
        "a stationary hold past long_press_min_duration must fire \
         Gesture::LongPress from the deadline — zero mouse moves arrived, \
         so the move-driven evaluation can never run"
    );

    // One-shot: further frames must not re-fire.
    rig.hold_for(Duration::from_millis(700));
    assert_eq!(rig.fired(), 1, "long-press fires exactly once per press");

    // Release after the fire is clean.
    rig.release_at(50.0, 50.0);
    assert_eq!(rig.fired(), 1);
}

/// `LongPressable::duration(..)` must be honored: a 100 ms threshold
/// fires at 150 ms held (well under the 500 ms global default the
/// arena used to hard-code).
#[test]
fn per_element_duration_shortens_the_long_press_threshold() {
    let mut rig = hold_rig(Duration::from_millis(100));

    rig.press_at(50.0, 50.0);
    rig.hold_for(Duration::from_millis(150));
    assert_eq!(
        rig.fired(),
        1,
        "LongPressable::duration(100ms) must override the 500ms default; \
         the per-element config was dead — the arena always used the \
         global RecognizerConfig"
    );
}

/// Symmetric guard: a 2 s threshold must NOT fire at 600 ms held (the
/// global default would have fired) — the override works in both
/// directions.
#[test]
fn per_element_duration_lengthens_the_long_press_threshold() {
    let mut rig = hold_rig(Duration::from_secs(2));

    rig.press_at(50.0, 50.0);
    rig.hold_for(Duration::from_millis(600));
    assert_eq!(
        rig.fired(),
        0,
        "duration(2s) must suppress the fire at 600ms even though the \
         global default (500ms) has elapsed"
    );

    rig.hold_for(Duration::from_millis(2100));
    assert_eq!(rig.fired(), 1, "and fire once its own threshold passes");
}

/// Slop is re-checked at the deadline: a drag past
/// `long_press_max_distance` before the threshold poisons the
/// long-press, and the due deadline must NOT fire.
#[test]
fn drag_past_slop_before_the_deadline_suppresses_the_fire() {
    let mut rig = hold_rig(Duration::from_millis(500));

    rig.press_at(50.0, 50.0);
    // 20 px exceeds long_press_max_distance (5 px): poisoned.
    rig.move_to(70.0, 50.0);

    rig.hold_for(Duration::from_millis(600));
    assert_eq!(
        rig.fired(),
        0,
        "a press that exceeded long-press slop must never fire LongPress, \
         even when the deadline elapses"
    );
}

/// Release before the threshold disarms the deadline: a later frame
/// past the would-be deadline must not fire.
#[test]
fn release_before_the_deadline_disarms_it() {
    let mut rig = hold_rig(Duration::from_millis(500));

    rig.press_at(50.0, 50.0);
    rig.release_at(50.0, 50.0);

    rig.hold_for(Duration::from_millis(600));
    assert_eq!(
        rig.fired(),
        0,
        "a released press must not fire a long-press from a stale deadline"
    );
}

/// The wall-clock deadline timer's lifecycle is symmetric with the
/// press lifecycle: armed while a press with a pending long-press is
/// active, dropped on release and on slop-poisoning (the timer would
/// otherwise wake the loop for a no-op evaluation).
#[test]
fn deadline_timer_is_armed_on_press_and_dropped_on_release_and_poison() {
    let mut rig = hold_rig(Duration::from_millis(500));
    assert!(
        rig.container.long_press_timer.is_none(),
        "no timer before any press"
    );

    rig.press_at(50.0, 50.0);
    assert!(
        rig.container.long_press_timer.is_some(),
        "press must arm the long-press deadline timer"
    );

    rig.release_at(50.0, 50.0);
    assert!(
        rig.container.long_press_timer.is_none(),
        "release must drop the deadline timer"
    );

    // Poison path: press, then drag past slop.
    rig.press_at(50.0, 50.0);
    assert!(rig.container.long_press_timer.is_some());
    rig.move_to(70.0, 50.0);
    assert!(
        rig.container.long_press_timer.is_none(),
        "exceeding long-press slop poisons the recognizer; the timer must \
         be dropped with it"
    );
}

/// The deadline registration is the live wake for a stationary hold (audit
/// G3): no input arrives, so only its firing at the deadline brings the
/// frame whose rebuild fires the gesture. It parks on the arena's deadline,
/// stays silent in the slot before it, and its firing at the deadline is
/// Rebuild demand.
#[test]
fn deadline_registration_parks_until_the_deadline_and_demands_its_rebuild() {
    use crate::frame::Lane;

    let mut rig = hold_rig(Duration::from_millis(500));
    rig.press_at(50.0, 50.0);
    let deadline = rig
        .container
        .long_press_deadline_armed
        .expect("the press arms the long-press deadline");
    let scheduler = Arc::clone(rig.container.scheduler());
    assert_eq!(
        scheduler.registration_stats().waiting,
        1,
        "the deadline registration parks until the deadline"
    );

    // The press's own input frame drains whatever the press requested, so
    // the slots below read only the deadline registration.
    let press_frame = scheduler.fire_at(scheduler.current_frame_time());
    scheduler.recycle(press_frame);
    assert_eq!(
        scheduler.next_wake(),
        Some(deadline),
        "the parked registration wakes the host exactly at the deadline"
    );

    let early = scheduler.fire_at(deadline - Duration::from_millis(1));
    assert!(
        !early.lanes.contains(Lane::Rebuild),
        "the slot before the deadline demands nothing"
    );
    scheduler.recycle(early);
    assert_eq!(scheduler.registration_stats().waiting, 1);
    assert_eq!(rig.fired(), 0);

    let due = scheduler.fire_at(deadline);
    assert!(
        due.lanes.contains(Lane::Rebuild),
        "the firing at the deadline is the frame's Rebuild demand"
    );
    scheduler.recycle(due);

    // That frame's rebuild runs the deadline pump.
    rig.container.set_animation_time(deadline);
    rig.container.rebuild();
    assert_eq!(rig.fired(), 1, "the woken rebuild fires the long-press");
    assert!(
        rig.container.long_press_timer.is_none(),
        "the consumed deadline drops its registration"
    );
}
