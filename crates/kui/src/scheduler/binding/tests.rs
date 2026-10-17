//! `SchedulerBinding`'s typed-registration API (KUI v2 V1, demand-api).

use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::animation::{AnimationClock, FakeAnimationClock};
use crate::app::wake::{WakeReason, WakeSlot};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::interaction::ElementId;
use crate::scheduler::FrameRegistration;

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

/// L1 (B-1): a lane request signals only on its clear-to-pending edge. A
/// second request before the next `fire` rides the pending bit, and the
/// first request after the fire signals again. Lanes gate independently.
#[test]
fn a_repeated_request_before_fire_does_not_signal_again() {
    use crate::app::wake::WakeReason;

    let (binding, wake) = make_binding();
    binding.request_frame(Lane::Paint);
    assert_eq!(wake.take(), WakeReason::PAINT, "the first request signals");
    binding.request_frame(Lane::Paint);
    assert!(
        wake.take().is_empty(),
        "a request that finds its lane pending does not signal"
    );
    binding.request_frame(Lane::Rebuild);
    assert_eq!(
        wake.take(),
        WakeReason::REBUILD,
        "another lane has its own edge"
    );
    let fired = binding.fire_at(binding.current_frame_time());
    assert!(
        fired.lanes.contains(Lane::Paint),
        "the pending request fires"
    );
    assert!(fired.lanes.contains(Lane::Rebuild));
    binding.recycle(fired);
    binding.request_frame(Lane::Paint);
    assert_eq!(
        wake.take(),
        WakeReason::PAINT,
        "the first request after the fire signals again"
    );
}

/// The `request_layout` twin: a second target requested before the fire
/// does not signal, and the fire delivers both targets.
#[test]
fn a_repeated_layout_request_before_fire_does_not_signal_again() {
    use crate::app::wake::WakeReason;

    let (binding, wake) = make_binding();
    let (first, second) = (ElementId::new(), ElementId::new());
    binding.request_layout(first);
    assert_eq!(wake.take(), WakeReason::LAYOUT, "the first request signals");
    binding.request_layout(second);
    assert!(
        wake.take().is_empty(),
        "a second target rides the pending Layout bit"
    );
    let fired = binding.fire_at(binding.current_frame_time());
    assert!(fired.lanes.contains(Lane::Layout));
    assert_eq!(
        fired.layout_targets,
        vec![first, second],
        "both targets are delivered"
    );
    binding.recycle(fired);
    binding.request_layout(second);
    assert_eq!(
        wake.take(),
        WakeReason::LAYOUT,
        "the first request after the fire signals again"
    );
}

/// The edge gate never strands a request: a host that fires after every
/// non-empty take drains every request, however requests race its fires.
#[test]
fn a_request_racing_fire_is_never_stranded() {
    const REQUESTS: usize = 20_000;
    let (binding, wake) = make_binding();
    let requester = Arc::clone(&binding);
    let worker = std::thread::spawn(move || {
        for n in 0..REQUESTS {
            if n % 3 == 0 {
                requester.request_layout(ElementId::new());
            } else {
                requester.request_frame(Lane::Paint);
            }
        }
    });
    let t = binding.current_frame_time();
    // The host: a `fire` after every non-empty take.
    let serve = || {
        if wake.take().is_empty() {
            return 0;
        }
        let fired = binding.fire_at(t);
        let targets = fired.layout_targets.len();
        binding.recycle(fired);
        targets
    };
    let mut targets = 0;
    while !worker.is_finished() {
        targets += serve();
    }
    // `is_finished` orders nothing. The join makes every request happen
    // before this last take, which serves any the loop missed.
    worker.join().expect("requester thread");
    targets += serve();
    assert_eq!(
        binding.next_wake(),
        None,
        "a pending request was left without a wake"
    );
    assert_eq!(targets, REQUESTS.div_ceil(3), "every target was delivered");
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

/// A lane request is due now for `next_wake` but not a registration: the
/// window task reads it through `requested_lanes` as content demand, never
/// as a due registration.
#[test]
fn next_registration_wake_leaves_lane_requests_out() {
    let (binding, _rx) = make_binding();
    binding.request_frame(Lane::Paint);
    assert_eq!(binding.next_wake(), Some(binding.current_frame_time()));
    assert_eq!(binding.next_registration_wake(), None);
    let at = binding.current_frame_time() + Duration::from_millis(100);
    let parked = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    parked.resume_at(at);
    assert_eq!(binding.next_registration_wake(), Some((at, false)));
    assert_eq!(binding.next_wake(), Some(binding.current_frame_time()));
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

#[test]
fn k1_1_a_handle_outliving_its_binding_does_not_own_the_closure() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Flag(Arc<AtomicBool>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let (binding, _) = make_binding();
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = Flag(Arc::clone(&dropped));
    let handle = binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
        let _keep = &flag;
        ControlFlow::Continue
    });
    drop(binding);
    assert!(
        dropped.load(Ordering::SeqCst),
        "the registry owns the closure's last reference"
    );
    dropped.store(false, Ordering::SeqCst);
    drop(handle);
    assert!(
        !dropped.load(Ordering::SeqCst),
        "dropping the handle cannot run user Drop"
    );
}

#[test]
fn k1_5_stats_and_wake_use_the_frames_start_for_due_now() {
    let (binding, _) = make_binding();
    let begin = binding.current_frame_time();
    let now = begin + Duration::from_millis(4);
    let at = begin + Duration::from_millis(2);
    let parked = binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
        ControlFlow::WaitUntil(at)
    });
    binding.recycle(binding.fire_mid_slot(begin, now));
    assert_eq!(
        binding.current_frame_time(),
        begin,
        "animation samples stay on the grid"
    );
    assert_eq!(
        binding.registration_stats().waiting,
        0,
        "a deadline already reached is due"
    );
    assert_eq!(binding.registration_stats().finite, 1);
    parked.resume();
    assert_eq!(binding.next_registration_wake(), Some((now, true)));
    assert_eq!(binding.next_wake(), Some(now));
}

#[test]
fn k1_2_shutdown_drains_registrations_created_by_capture_destructors() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Flag(Arc<AtomicBool>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    struct RegisterOnDrop(Arc<SchedulerBinding>, Arc<AtomicBool>);
    impl Drop for RegisterOnDrop {
        fn drop(&mut self) {
            let own_binding = Arc::clone(&self.0);
            let flag = Flag(Arc::clone(&self.1));
            drop(
                self.0
                    .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                        let _keep = (&own_binding, &flag);
                        ControlFlow::Continue
                    }),
            );
        }
    }
    let (binding, _) = make_binding();
    let freed = Arc::new(AtomicBool::new(false));
    let capture = RegisterOnDrop(Arc::clone(&binding), Arc::clone(&freed));
    let _handle = binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
        let _keep = &capture;
        ControlFlow::Continue
    });
    binding.shutdown();
    assert!(
        freed.load(Ordering::SeqCst),
        "teardown must also free reentrant captures"
    );
    assert_eq!(binding.registration_cell_count(), 0);
}

#[test]
fn k3_register_drop_churn_reclaims_without_demand() {
    use crate::app::wake::WakeReason;
    use kui_frame::{Decision, FrameScheduler, SchedulerConfig, SchedulerEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountDrop(Arc<AtomicUsize>);
    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    for occluded in [false, true] {
        let (binding, wake) = make_binding();
        let now = binding.current_frame_time();
        let mut scheduler =
            FrameScheduler::new(SchedulerConfig::for_period(Duration::from_micros(8_333)));
        assert!(matches!(scheduler.step(now), Decision::Produce(_)));
        let period = Duration::from_micros(8_333);
        for slot in 1..=3 {
            scheduler.observe(SchedulerEvent::Link(kui_frame::LinkTick {
                timestamp: now + period * slot,
                target: now + period * (slot + 1),
                period,
                native_period: period,
            }));
        }
        assert!(!scheduler.wants_link(), "initial frame has settled");
        scheduler.observe(SchedulerEvent::Activity(crate::frame::ActivityState {
            occluded,
            ..crate::frame::FOREGROUND
        }));
        let freed = Arc::new(AtomicUsize::new(0));
        let mut high_water = 0;
        let mut wakes = 0;
        for n in 1..=100_000 {
            let capture = CountDrop(Arc::clone(&freed));
            let before = freed.load(Ordering::SeqCst);
            drop(
                binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    std::hint::black_box(&capture);
                    panic!("maintenance must not fire callbacks");
                }),
            );
            assert_eq!(
                freed.load(Ordering::SeqCst),
                before,
                "register/drop cannot destroy captures"
            );
            high_water = high_water.max(n - before);
            if n % 256 == 0 || n == 100_000 {
                let reasons = wake.take();
                assert!(reasons.contains(WakeReason::RECLAIM));
                assert!(reasons.lanes().is_empty());
                wakes += 1;
                binding.reclaim();
                assert_eq!(freed.load(Ordering::SeqCst), n);
                assert_eq!(binding.next_registration_wake(), None);
                scheduler.observe(SchedulerEvent::Registrations(ControlFlow::Break));
                assert_eq!(scheduler.step(now), Decision::Idle);
                assert!(!scheduler.wants_link());
                assert!(
                    wake.take().is_empty(),
                    "one batch needs exactly one reclaim wake"
                );
            }
        }
        assert_eq!(high_water, 256);
        assert_eq!(wakes, 100_000_usize.div_ceil(256));
        assert_eq!(binding.registration_cell_count(), 0);
    }
}

#[test]
fn k3_full_frame_churn_uses_no_reclaim_wake() {
    use crate::app::wake::WakeReason;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountDrop(Arc<AtomicUsize>);
    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let (binding, wake) = make_binding();
    let freed = Arc::new(AtomicUsize::new(0));
    let mut reclaim_wakes = 0;
    for frame in 0..16 {
        let frame_scope = binding.defer_reclaim();
        // Callback fire is followed by rebuild/unmount work. More than the
        // maintenance batch still rides this frame's final snapshot sweep.
        binding.recycle(binding.fire_at(binding.current_frame_time()));
        for _ in 0..4096 {
            let capture = CountDrop(Arc::clone(&freed));
            drop(
                binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    std::hint::black_box(&capture);
                    ControlFlow::Continue
                }),
            );
        }
        assert_eq!(freed.load(Ordering::SeqCst), frame * 4096);
        reclaim_wakes += usize::from(wake.take().contains(WakeReason::RECLAIM));
        drop(frame_scope);
        reclaim_wakes += usize::from(wake.take().contains(WakeReason::RECLAIM));
        assert_eq!(freed.load(Ordering::SeqCst), (frame + 1) * 4096);
    }
    assert_eq!(reclaim_wakes, 0);
}

/// Mutants M43 and M45: the same-frame STATE suppression must cover only
/// a full frame on this thread. A registration created by a destructor
/// during a reclaim pass (same thread, or another thread) arrives after
/// `observe_registrations` and right before the loop parks, so it needs
/// its STATE wake; suppressing it loses the registration until an
/// unrelated wake.
#[test]
fn k3r1_kill_a_registration_made_during_a_reclaim_pass_wakes_the_host() {
    use crate::animation::{AnimationClock, FakeAnimationClock};
    use crate::scheduler::SchedulerBinding;
    struct RegisterOnDrop {
        binding: Weak<SchedulerBinding>,
        other_thread: bool,
        keep: Arc<Mutex<Option<FrameRegistration>>>,
    }
    impl Drop for RegisterOnDrop {
        fn drop(&mut self) {
            let Some(binding) = self.binding.upgrade() else {
                return;
            };
            let register = move || {
                binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
                    ControlFlow::Continue
                })
            };
            let handle = if self.other_thread {
                thread::spawn(register).join().expect("registering thread")
            } else {
                register()
            };
            *self.keep.lock() = Some(handle);
        }
    }
    for other_thread in [false, true] {
        let wake = WakeSlot::new();
        let clock = Arc::new(FakeAnimationClock::new(Instant::now())) as Arc<dyn AnimationClock>;
        let binding = SchedulerBinding::new(clock, Arc::clone(&wake));
        let keep = Arc::new(Mutex::new(None));
        let capture = RegisterOnDrop {
            binding: Arc::downgrade(&binding),
            other_thread,
            keep: Arc::clone(&keep),
        };
        drop(
            binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            }),
        );
        assert!(wake.take().contains(WakeReason::RECLAIM));
        // The window task reclaims after `observe_registrations`, right
        // before it parks.
        binding.reclaim();
        assert!(keep.lock().is_some(), "the destructor registered");
        let reasons = wake.take();
        assert!(
            reasons.contains(WakeReason::STATE),
            "other_thread={other_thread}: a registration made during a reclaim pass \
             must wake the host, got {reasons:?}"
        );
        assert!(binding.next_registration_wake().is_some());
        drop(keep.lock().take());
        binding.shutdown();
    }
}

/// Mutant M44: the suppression must check the registry's identity, not
/// only that some full frame is running on this thread. A registration
/// on window B's binding made from inside window A's frame must wake B's
/// (parked) host; A's frame observes only A's registrations.
#[test]
fn k3r1_kill_a_registration_on_another_window_inside_a_full_frame_wakes_that_host() {
    use crate::animation::{AnimationClock, FakeAnimationClock};
    use crate::scheduler::SchedulerBinding;
    let make = || {
        let wake = WakeSlot::new();
        let clock = Arc::new(FakeAnimationClock::new(Instant::now())) as Arc<dyn AnimationClock>;
        (SchedulerBinding::new(clock, Arc::clone(&wake)), wake)
    };
    let (a, wake_a) = make();
    let (b, wake_b) = make();
    let frame = a.defer_reclaim();
    let own = a.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    assert!(
        !wake_a.take().contains(WakeReason::STATE),
        "A's own frame observes its registrations before parking"
    );
    let other = b.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    assert!(
        wake_b.take().contains(WakeReason::STATE),
        "window B's host is parked; A's frame cannot observe B's registration"
    );
    drop(frame);
    drop(own);
    drop(other);
    a.shutdown();
    b.shutdown();
}

/// M43's BUSY-only suppression incorrectly covers registration from a
/// different thread while the host owns this registry's full-frame region.
#[test]
fn k3f2_registration_from_another_thread_during_a_full_frame_wakes_the_host() {
    let (binding, wake) = make_binding();
    let frame = binding.defer_reclaim();
    assert!(wake.take().is_empty());
    let other = Arc::clone(&binding);
    let handle = thread::spawn(move || {
        other.on_frame(Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        })
    })
    .join()
    .expect("registering thread");
    assert!(
        wake.take().contains(WakeReason::STATE),
        "another thread cannot rely on the host's post-frame observation"
    );
    assert!(binding.next_registration_wake().is_some());
    drop(frame);
    drop(handle);
    binding.shutdown();
}

/// M36: a destructor's own wake must not reset the creating-generation count.
#[test]
fn k3f2_a_destructors_own_binding_wake_cannot_reset_its_generation_budget() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Reenter {
        binding: Weak<SchedulerBinding>,
        generations: Arc<AtomicUsize>,
        enabled: Arc<AtomicBool>,
    }
    impl Drop for Reenter {
        fn drop(&mut self) {
            self.generations.fetch_add(1, Ordering::SeqCst);
            if !self.enabled.load(Ordering::SeqCst) {
                return;
            }
            let Some(binding) = self.binding.upgrade() else {
                return;
            };
            binding.wake();
            let capture = Self {
                binding: self.binding.clone(),
                generations: Arc::clone(&self.generations),
                enabled: Arc::clone(&self.enabled),
            };
            drop(
                binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    std::hint::black_box(&capture);
                    ControlFlow::Continue
                }),
            );
        }
    }

    let (binding, wake) = make_binding();
    let generations = Arc::new(AtomicUsize::new(0));
    let enabled = Arc::new(AtomicBool::new(true));
    let capture = Reenter {
        binding: Arc::downgrade(&binding),
        generations: Arc::clone(&generations),
        enabled: Arc::clone(&enabled),
    };
    drop(
        binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
            std::hint::black_box(&capture);
            ControlFlow::Continue
        }),
    );
    let mut passes = 0;
    while wake.take().contains(WakeReason::RECLAIM) {
        binding.reclaim();
        passes += 1;
        if passes == 17 {
            break;
        }
    }
    // Disable recursion before assertions so a mutant failure tears down cleanly.
    enabled.store(false, Ordering::SeqCst);
    assert_eq!(
        passes, 16,
        "host-thread wake must preserve the generation budget"
    );
    assert_eq!(generations.load(Ordering::SeqCst), 16);
    binding.shutdown();
}
