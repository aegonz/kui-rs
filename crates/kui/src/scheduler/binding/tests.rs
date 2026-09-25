//! `SchedulerBinding`'s typed-registration API (KUI v2 V1, demand-api).

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::animation::{AnimationClock, FakeAnimationClock};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::interaction::ElementId;

use super::SchedulerBinding;

fn make_binding() -> (Arc<SchedulerBinding>, Arc<crate::app::wake::WakeSlot>) {
    let tx = crate::app::wake::WakeSlot::new();
    let clock = Arc::new(FakeAnimationClock::new(Instant::now())) as Arc<dyn AnimationClock>;
    (SchedulerBinding::new(clock, Arc::clone(&tx)), tx)
}

/// ADR-047 rule 2: registering wakes the host so it can fire, but only a
/// firing is demand.
#[test]
fn registering_wakes_the_host_but_is_not_demand() {
    let (binding, rx) = make_binding();
    let _paint = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    assert!(!rx.take().is_empty(), "registration wakes the host");
    let paused = binding.on_frame(Lane::Layout, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    paused.pause();
    let fired = binding.fire_at(binding.current_frame_time());
    assert!(fired.lanes.contains(Lane::Paint));
    assert!(
        !fired.lanes.contains(Lane::Layout),
        "a paused registration is registered, not fired"
    );
    binding.recycle(fired);
    let _ = rx.take();
    paused.resume();
    assert!(!rx.take().is_empty(), "resuming wakes the host");
}

/// `fire` stamps the slot's frame time. It clears no wake latch: V1 deleted
/// it, and the window task drains the `WakeSlot` itself.
#[test]
fn fire_stamps_the_frame_time() {
    let (binding, rx) = make_binding();
    binding.request_frame(Lane::Paint);
    assert!(rx.take().contains(crate::app::wake::WakeReason::PAINT));
    let t = binding.current_frame_time() + Duration::from_millis(16);
    let _ = binding.fire_at(t);
    assert_eq!(binding.current_frame_time(), t);
    assert!(rx.take().is_empty(), "firing wakes nothing");
}

#[test]
fn requests_are_demand_for_the_next_slot_only() {
    let (binding, _rx) = make_binding();
    let id = ElementId::new();
    binding.request_frame(Lane::Rebuild);
    binding.request_layout(id);
    let t = binding.current_frame_time();
    let fired = binding.fire_at(t);
    assert!(fired.lanes.contains(Lane::Rebuild));
    assert!(fired.lanes.contains(Lane::Layout));
    assert_eq!(fired.layout_targets, vec![id]);
    binding.recycle(fired);
    assert!(binding.fire_at(t + Duration::from_millis(8)).is_empty());
}

/// PERF-41: a recycled `FiredDemand` hands its buffers to the next `fire`.
#[test]
fn recycled_demand_keeps_its_buffers() {
    let (binding, _rx) = make_binding();
    let _registrations: Vec<_> = (0..4)
        .map(|_| {
            binding.on_frame(
                Lane::Paint,
                Activity::Essential,
                Some(ElementId::new()),
                |_| ControlFlow::Continue,
            )
        })
        .collect();
    let t = binding.current_frame_time();
    let fired = binding.fire_at(t);
    let buffer = fired.paint_targets.as_ptr();
    binding.recycle(fired);
    let again = binding.fire_at(t + Duration::from_millis(8));
    assert_eq!(again.paint_targets.len(), 4);
    assert_eq!(
        again.paint_targets.as_ptr(),
        buffer,
        "the recycled buffer is reused"
    );
}

#[test]
fn next_wake_tracks_due_and_parked_registrations() {
    let (binding, _rx) = make_binding();
    assert_eq!(binding.next_wake(), None, "an idle window never wakes");
    let at = binding.current_frame_time() + Duration::from_millis(100);
    let parked = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    parked.resume_at(at);
    assert_eq!(binding.next_wake(), Some(at));
    let _due = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    assert_eq!(binding.next_wake(), Some(binding.current_frame_time()));
    assert_eq!(binding.registration_stats().waiting, 1);
    assert_eq!(binding.registration_stats().finite, 1);
}

/// A firing marks its target on the attached dirty registry, on its lane.
#[test]
fn fire_marks_targets_on_the_attached_registry() {
    let h = crate::test_redraw::test_redraw_harness();
    let (paint, layout, rebuild) = (ElementId::new(), ElementId::new(), ElementId::new());
    let _p = h
        .scheduler
        .on_frame(Lane::Paint, Activity::Essential, Some(paint), |_| {
            ControlFlow::Continue
        });
    let _l = h
        .scheduler
        .on_frame(Lane::Layout, Activity::Essential, Some(layout), |_| {
            ControlFlow::Continue
        });
    let _r = h
        .scheduler
        .on_frame(Lane::Rebuild, Activity::Essential, Some(rebuild), |_| {
            ControlFlow::Continue
        });
    let _ = h.scheduler.fire_at(h.scheduler.current_frame_time());
    assert!(h.registry.is_paint_only(paint));
    assert!(h.registry.is_layout_changed(layout));
    assert!(
        h.registry.is_paint_only(layout),
        "a relayout repaints its node"
    );
    assert!(h.registry.is_dirty(rebuild));
    assert!(!h.registry.is_dirty(paint), "a Paint firing never rebuilds");
}

#[test]
fn frame_interval_seed_is_stored_verbatim_above_the_floor() {
    let (binding, _rx) = make_binding();
    binding.set_frame_interval(Duration::from_millis(33));
    assert_eq!(binding.frame_interval(), Duration::from_millis(33));
    binding.set_frame_interval(Duration::from_micros(16_667));
    assert_eq!(binding.frame_interval(), Duration::from_micros(16_667));
    binding.set_frame_interval(Duration::from_micros(8_333));
    assert_eq!(binding.frame_interval(), Duration::from_micros(8_333));
}

#[test]
fn frame_interval_below_floor_is_lifted_to_the_floor() {
    let (binding, _rx) = make_binding();
    // The debug build asserts instead; the floor applies in release builds.
    if cfg!(debug_assertions) {
        return;
    }
    binding.set_frame_interval(Duration::from_micros(100));
    assert_eq!(binding.frame_interval(), super::MIN_FRAME_INTERVAL);
}

#[test]
fn a_frame_request_signals_its_lane_on_the_wake_slot() {
    use kui_frame::Lane;

    use crate::app::wake::{WakeReason, WakeSlot};

    let wake = WakeSlot::new();
    let clock = std::sync::Arc::new(crate::animation::FakeAnimationClock::new(
        std::time::Instant::now(),
    )) as std::sync::Arc<dyn crate::animation::AnimationClock>;
    let binding = SchedulerBinding::new(clock, std::sync::Arc::clone(&wake));
    binding.redraw_signal().notify(Lane::Layout);
    binding.redraw_signal().notify(Lane::Layout);
    let taken = wake.take();
    assert!(
        taken.contains(WakeReason::LAYOUT),
        "the request carries its lane"
    );
    assert!(!taken.contains(WakeReason::PAINT));
    assert!(
        wake.take().is_empty(),
        "repeated requests coalesce into one wake"
    );
    // A dirty-registry edge or a registration change wakes with no lane.
    binding.redraw_signal().wake();
    let taken = wake.take();
    assert!(taken.contains(WakeReason::STATE));
    assert!(
        taken.lanes().is_empty(),
        "a no-lane wake is not a lane request"
    );
}
