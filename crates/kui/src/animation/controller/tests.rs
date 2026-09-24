use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::task::{Poll, RawWaker, RawWakerVTable, Waker};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::animation::{
    AnimationChannel, AnimationClock, AnimationPolicy, AnimationSpec, BoundedFrictionSimulation,
    FakeAnimationClock, FrictionSimulation, ResolvedAnimationSpec, SimulationSample, Spring,
};
use crate::layout::Size;
use crate::scheduler::SchedulerBinding;

use super::*;

fn make_scheduler() -> (Arc<SchedulerBinding>, Instant) {
    let now = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(now));
    let (tx, _rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
    (binding, now)
}

fn pump(binding: &Arc<SchedulerBinding>, t: Instant) {
    binding.handle_begin_frame(t);
    binding.handle_post_frame_callbacks();
}

fn resolve(spec: &AnimationSpec) -> ResolvedAnimationSpec {
    spec.resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
        .expect("normal motion policy preserves a validated spec")
}

fn linear(duration: Duration) -> ResolvedAnimationSpec {
    resolve(&AnimationSpec::linear(duration))
}

#[test]
fn tween_f32_extrapolates_above_one_and_below_zero() {
    let tween = Tween::new(0.0_f32, 10.0_f32);

    assert_eq!(tween.lerp(-0.5), -5.0);
    assert_eq!(tween.lerp(1.5), 15.0);
}

#[test]
fn tween_size_preserves_spring_overshoot() {
    let tween = Tween::new(Size::new(10.0, 20.0), Size::new(30.0, 60.0));

    assert_eq!(tween.lerp(1.25), Size::new(35.0, 70.0));
}

fn spring() -> Spring {
    Spring::from_response_damping_ratio(0.4, 0.72).unwrap()
}

fn poll_once<F: Future>(future: &mut F) -> Option<F::Output> {
    const VTABLE: RawWakerVTable = RawWakerVTable::new(
        |_| RawWaker::new(std::ptr::null(), &VTABLE),
        |_| {},
        |_| {},
        |_| {},
    );
    // SAFETY: every vtable operation is a no-op over a null data pointer.
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    let mut context = std::task::Context::from_waker(&waker);
    // SAFETY: this borrow remains valid and stationary for the poll call.
    let pinned = unsafe { Pin::new_unchecked(future) };
    match pinned.poll(&mut context) {
        Poll::Ready(output) => Some(output),
        Poll::Pending => None,
    }
}

#[test]
fn animate_to_accepts_resolved_spec() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let spec = AnimationSpec::linear(Duration::from_millis(100))
        .delay(Duration::from_millis(20))
        .unwrap();

    controller.animate_to(10.0, resolve(&spec));
    assert_eq!(controller.status(), AnimationStatus::Forward);
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(20));
    assert_eq!(controller.value(), 0.0);
    pump(&binding, t0 + Duration::from_millis(120));
    assert_eq!(controller.value(), 10.0);
    assert_eq!(controller.status(), AnimationStatus::Completed);
}

#[test]
fn retargeted_spring_preserves_current_value_and_velocity() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    controller.animate_to(100.0, resolve(&AnimationSpec::spring(spring())));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(80));
    let value = controller.value();
    let velocity = controller.velocity();
    assert!(
        velocity.abs() > 1.0,
        "expected an in-flight spring velocity"
    );

    controller.animate_to(-40.0, resolve(&AnimationSpec::spring(spring())));
    assert_eq!(controller.value(), value);
    assert_eq!(controller.velocity(), velocity);
    pump(&binding, t0 + Duration::from_millis(80));
    assert_eq!(controller.value(), value);
    assert_eq!(controller.velocity(), velocity);
}

#[test]
fn animate_with_decay_hands_boundary_velocity_to_reentrant_spring() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::with_bounds(
        &binding,
        0.0,
        100.0,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let handed_velocity = Arc::new(AtomicU64::new(0));
    let handed_velocity_listener = Arc::clone(&handed_velocity);
    let driver = controller.clone();
    let installed = Arc::new(AtomicBool::new(false));
    let installed_listener = Arc::clone(&installed);
    let _status = controller.add_status_listener(move |status| {
        if status == AnimationStatus::Completed && !installed_listener.swap(true, Ordering::SeqCst)
        {
            handed_velocity_listener.store(driver.velocity().to_bits(), Ordering::SeqCst);
            driver.animate_to(80.0, resolve(&AnimationSpec::spring(spring())));
        }
    });
    controller.animate_with(BoundedFrictionSimulation::new(
        FrictionSimulation::new(0.5, 0.0, 500.0),
        0.0,
        100.0,
    ));

    pump(&binding, t0);
    for millis in 1..=1_000_u64 {
        pump(&binding, t0 + Duration::from_millis(millis));
        if installed.load(Ordering::SeqCst) {
            break;
        }
    }
    assert!(installed.load(Ordering::SeqCst));
    let velocity = f64::from_bits(handed_velocity.load(Ordering::SeqCst));
    assert!(velocity > 0.0, "boundary velocity was lost: {velocity}");
    assert_eq!(controller.velocity(), velocity);
    assert_eq!(binding.transient_callback_count(), 1);
}

#[test]
fn delayed_spring_does_not_reuse_stale_velocity() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    controller.animate_with(FrictionSimulation::new(1.0, 0.0, 200.0));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(20));
    assert!(controller.velocity() > 0.0);

    let delayed = AnimationSpec::spring(spring())
        .delay(Duration::from_millis(50))
        .unwrap();
    let held = controller.value();
    controller.animate_to(300.0, resolve(&delayed));
    assert_eq!(controller.velocity(), 0.0);
    pump(&binding, t0 + Duration::from_millis(20));
    pump(&binding, t0 + Duration::from_millis(69));
    assert_eq!(controller.value(), held);
    assert_eq!(controller.velocity(), 0.0);
}

#[test]
fn forever_spec_marks_ticker_continuous_automatically() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let forever = AnimationSpec::linear(Duration::from_millis(10))
        .repeat_forever(true)
        .unwrap();
    controller.animate_to(1.0, resolve(&forever));

    assert_eq!(binding.transient_callback_count(), 1);
    assert!(!binding.has_bounded_tickers());
}

#[test]
fn forever_animation_future_stays_pending_until_canceled() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let forever = AnimationSpec::linear(Duration::from_millis(10))
        .repeat_forever(true)
        .unwrap();
    let mut future = controller.animate_to(1.0, resolve(&forever));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_secs(5));
    assert_eq!(poll_once(&mut future), None);
    controller.stop();
    assert_eq!(poll_once(&mut future), Some(AnimationCompletion::Canceled));
}

#[test]
fn set_value_of_same_sample_still_cancels_active_animation() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let mut future = controller.animate_to(1.0, linear(Duration::from_millis(100)));
    controller.set_value(controller.value());

    assert_eq!(poll_once(&mut future), Some(AnimationCompletion::Canceled));
    assert_eq!(binding.transient_callback_count(), 0);
    assert_eq!(controller.velocity(), 0.0);
    assert!(!controller.is_animating());
}

#[test]
fn replacement_cancels_previous_future_exactly_once() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let mut first = controller.animate_to(1.0, linear(Duration::from_millis(100)));
    let mut second = controller.animate_to(2.0, linear(Duration::from_millis(100)));
    assert_eq!(poll_once(&mut first), Some(AnimationCompletion::Canceled));
    assert_eq!(poll_once(&mut second), None);
    controller.stop();
    assert_eq!(poll_once(&mut second), Some(AnimationCompletion::Canceled));
}

#[test]
fn stop_clears_cached_velocity() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    controller.animate_with(FrictionSimulation::new(1.0, 0.0, 200.0));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(20));
    assert!(controller.velocity() > 0.0);
    controller.stop();
    assert_eq!(controller.velocity(), 0.0);
    assert!(!controller.is_animating());
}

#[test]
fn zero_duration_spec_completes_without_registering_ticker() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let mut future = controller.animate_to(0.75, linear(Duration::ZERO));

    assert_eq!(controller.value(), 0.75);
    assert_eq!(controller.velocity(), 0.0);
    assert_eq!(controller.status(), AnimationStatus::Completed);
    assert_eq!(binding.transient_callback_count(), 0);
    assert_eq!(poll_once(&mut future), Some(AnimationCompletion::Completed));
}

#[test]
fn autoreverse_terminal_status_matches_final_leg() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let spec = AnimationSpec::linear(Duration::from_millis(10))
        .repeat(1, true)
        .unwrap();
    controller.animate_to(1.0, resolve(&spec));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(20));

    assert_eq!(controller.value(), 0.0);
    assert_eq!(controller.status(), AnimationStatus::Dismissed);
}

#[test]
fn status_listener_can_reentrantly_install_next_simulation() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let restarted = Arc::new(AtomicBool::new(false));
    let restarted_listener = Arc::clone(&restarted);
    let driver = controller.clone();
    let _status = controller.add_status_listener(move |status| {
        if status == AnimationStatus::Completed && !restarted_listener.swap(true, Ordering::SeqCst)
        {
            driver.animate_to(2.0, linear(Duration::from_millis(10)));
        }
    });

    controller.animate_to(1.0, linear(Duration::from_millis(10)));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(10));
    assert!(restarted.load(Ordering::SeqCst));
    assert_eq!(controller.status(), AnimationStatus::Forward);
    assert_eq!(binding.transient_callback_count(), 1);
    pump(&binding, t0 + Duration::from_millis(20));
    pump(&binding, t0 + Duration::from_millis(30));
    assert_eq!(controller.value(), 2.0);
}

#[test]
fn same_direction_replacement_does_not_repeat_the_status_notification() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&statuses);
    let _status = controller.add_status_listener(move |status| {
        observed.lock().push(status);
    });

    controller.animate_to(1.0, linear(Duration::from_millis(100)));
    controller.animate_to(2.0, linear(Duration::from_millis(100)));

    assert_eq!(&*statuses.lock(), &[AnimationStatus::Forward]);
}

#[test]
fn immediate_run_at_the_current_terminal_does_not_repeat_status() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    controller.set_value(1.0);
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&statuses);
    let _status = controller.add_status_listener(move |status| {
        observed.lock().push(status);
    });

    controller.animate_to(1.0, linear(Duration::ZERO));

    assert!(statuses.lock().is_empty());
}

#[test]
fn terminal_status_is_suppressed_when_value_listener_replaces_the_run() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&statuses);
    let _status = controller.add_status_listener(move |status| {
        observed.lock().push(status);
    });
    let replaced = Arc::new(AtomicBool::new(false));
    let replaced_listener = Arc::clone(&replaced);
    let driver = controller.clone();
    let _value = controller.add_listener(move || {
        if driver.value() == 1.0 && !replaced_listener.swap(true, Ordering::SeqCst) {
            driver.animate_to(2.0, linear(Duration::from_millis(10)));
        }
    });

    controller.animate_to(1.0, linear(Duration::from_millis(10)));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(10));

    assert!(replaced.load(Ordering::SeqCst));
    assert_eq!(controller.status(), AnimationStatus::Forward);
    assert_eq!(statuses.lock().last(), Some(&AnimationStatus::Forward));
}

#[test]
fn superseded_candidate_ticker_cannot_overwrite_the_current_run_ticker() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let (first_installed_tx, first_installed_rx) = std::sync::mpsc::channel();
    let release_first = Arc::new(Barrier::new(2));
    let release_hook = Arc::clone(&release_first);
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls_observer = Arc::clone(&hook_calls);
    controller.set_before_ticker_publish_hook(Some(Arc::new(move |_| {
        if hook_calls_observer.fetch_add(1, Ordering::SeqCst) == 0 {
            first_installed_tx.send(()).unwrap();
            release_hook.wait();
        }
    })));

    let first_driver = controller.clone();
    let first = std::thread::spawn(move || {
        first_driver.animate_to(1.0, linear(Duration::from_millis(100)))
    });
    first_installed_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("first run did not reach the deterministic publish barrier");

    let second_driver = controller.clone();
    let second = std::thread::spawn(move || {
        second_driver.animate_to(2.0, linear(Duration::from_millis(100)))
    });
    let mut second_future = second.join().unwrap();
    release_first.wait();
    let mut first_future = first.join().unwrap();
    controller.set_before_ticker_publish_hook(None);

    assert_eq!(
        poll_once(&mut first_future),
        Some(AnimationCompletion::Canceled)
    );
    assert_eq!(poll_once(&mut second_future), None);
    assert_eq!(binding.transient_callback_count(), 1);

    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(100));

    assert_eq!(
        poll_once(&mut second_future),
        Some(AnimationCompletion::Completed)
    );
    assert_eq!(controller.value(), 2.0);
    assert_eq!(binding.transient_callback_count(), 0);
}

#[test]
fn concurrent_starts_leave_exactly_one_progressing_owned_ticker() {
    const RUNS: usize = 16;
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let start = Arc::new(Barrier::new(RUNS + 1));
    let mut joins = Vec::with_capacity(RUNS);
    for index in 0..RUNS {
        let driver = controller.clone();
        let start = Arc::clone(&start);
        joins.push(std::thread::spawn(move || {
            start.wait();
            let target = (index + 1) as f64;
            let future = driver.animate_to(target, linear(Duration::from_millis(10)));
            (target, future)
        }));
    }
    start.wait();

    let mut runs: Vec<_> = joins.into_iter().map(|join| join.join().unwrap()).collect();
    let mut winner = None;
    let mut canceled = 0;
    for (index, (_, future)) in runs.iter_mut().enumerate() {
        match poll_once(future) {
            None => assert!(
                winner.replace(index).is_none(),
                "exactly one concurrent run must own state"
            ),
            Some(AnimationCompletion::Canceled) => canceled += 1,
            Some(AnimationCompletion::Completed) => {
                panic!("a nonzero-duration concurrent run completed before any frame")
            }
        }
    }
    assert_eq!(canceled, RUNS - 1);
    let winner = winner.expect("one concurrent run must remain pending");
    let winner_target = runs[winner].0;
    assert_eq!(binding.transient_callback_count(), 1);

    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(10));

    assert_eq!(
        poll_once(&mut runs[winner].1),
        Some(AnimationCompletion::Completed)
    );
    assert_eq!(controller.value(), winner_target);
    assert_eq!(binding.transient_callback_count(), 0);
}

fn assert_cancellation_racing_ticker_publication_leaves_no_orphan(
    cancel: impl FnOnce(AnimationController) + Send + 'static,
) {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let (run_ready_tx, run_ready_rx) = std::sync::mpsc::channel();
    let release_run = Arc::new(Barrier::new(2));
    let release_run_hook = Arc::clone(&release_run);
    controller.set_before_ticker_publish_hook(Some(Arc::new(move |_| {
        run_ready_tx.send(()).unwrap();
        release_run_hook.wait();
    })));

    let run_driver = controller.clone();
    let run =
        std::thread::spawn(move || run_driver.animate_to(1.0, linear(Duration::from_millis(100))));
    run_ready_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("run did not reach the deterministic publication barrier");

    let (ticker_checked_tx, ticker_checked_rx) = std::sync::mpsc::channel();
    let release_cancel = Arc::new(Barrier::new(2));
    let release_cancel_hook = Arc::clone(&release_cancel);
    controller.set_after_ticker_slot_check_hook(Some(Arc::new(move || {
        ticker_checked_tx.send(()).unwrap();
        release_cancel_hook.wait();
    })));
    let cancel_driver = controller.clone();
    let cancellation = std::thread::spawn(move || cancel(cancel_driver));
    ticker_checked_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("cancellation did not pass the empty ticker slot");

    // The cancellation has observed no published ticker, but has not yet
    // cleared the active run. Let that run publish before cancellation
    // resumes: the old ticker→state ordering orphaned this exact ticker.
    release_run.wait();
    let publish_deadline = Instant::now() + Duration::from_secs(1);
    while binding.transient_callback_count() == 0 {
        assert!(
            Instant::now() < publish_deadline,
            "run did not register its candidate ticker",
        );
        std::thread::yield_now();
    }
    assert_eq!(binding.transient_callback_count(), 1);

    release_cancel.wait();
    cancellation.join().expect("cancellation panicked");
    let mut run_future = run.join().expect("publishing run panicked");
    controller.set_before_ticker_publish_hook(None);
    controller.set_after_ticker_slot_check_hook(None);

    assert_eq!(
        poll_once(&mut run_future),
        Some(AnimationCompletion::Canceled)
    );
    assert!(!controller.is_animating());
    assert_eq!(
        binding.transient_callback_count(),
        0,
        "a canceled run must not leave a registered no-op ticker",
    );
}

#[test]
fn stop_racing_ticker_publication_leaves_no_orphan() {
    assert_cancellation_racing_ticker_publication_leaves_no_orphan(|controller| {
        controller.stop();
    });
}

#[test]
fn set_value_racing_ticker_publication_leaves_no_orphan() {
    assert_cancellation_racing_ticker_publication_leaves_no_orphan(|controller| {
        controller.set_value(0.25);
    });
}

#[test]
fn immediate_install_racing_ticker_publication_leaves_no_orphan() {
    assert_cancellation_racing_ticker_publication_leaves_no_orphan(|controller| {
        let mut immediate = controller.animate_to(0.75, linear(Duration::ZERO));
        assert_eq!(
            poll_once(&mut immediate),
            Some(AnimationCompletion::Completed),
        );
    });
}

struct CountingSimulation {
    samples: Arc<AtomicUsize>,
}

impl Simulation for CountingSimulation {
    fn sample(&self, elapsed: Duration) -> SimulationSample {
        self.samples.fetch_add(1, Ordering::Relaxed);
        SimulationSample {
            value: elapsed.as_secs_f64(),
            velocity: 1.0,
            finished: false,
        }
    }
}

#[test]
fn one_controller_tick_evaluates_simulation_exactly_once() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let samples = Arc::new(AtomicUsize::new(0));
    controller.animate_with(CountingSimulation {
        samples: Arc::clone(&samples),
    });
    let after_install = samples.load(Ordering::Relaxed);
    let run_id = controller.inner.state.lock().active_run_id().unwrap();
    tick_controller(&controller.inner, run_id, Duration::from_millis(16));
    assert_eq!(samples.load(Ordering::Relaxed), after_install + 1);
}

#[test]
fn common_listener_fanout_does_not_heap_allocate() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let fired = Arc::new(AtomicU32::new(0));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let fired = Arc::clone(&fired);
            controller.add_listener(move || {
                fired.fetch_add(1, Ordering::Relaxed);
            })
        })
        .collect();
    let samples = Arc::new(AtomicUsize::new(0));
    controller.animate_with(CountingSimulation {
        samples: Arc::clone(&samples),
    });
    let run_id = controller.inner.state.lock().active_run_id().unwrap();
    tick_controller(&controller.inner, run_id, Duration::from_millis(1));
    let before = crate::alloc_counter::thread_snapshot();
    tick_controller(&controller.inner, run_id, Duration::from_millis(2));
    let delta = crate::alloc_counter::thread_snapshot().delta_since(before);

    assert_eq!(
        delta.allocs, 0,
        "common listener snapshot allocated: {delta:?}"
    );
    assert_eq!(
        delta.deallocs, 0,
        "common listener snapshot freed: {delta:?}"
    );
    assert_eq!(fired.load(Ordering::Relaxed), 8);
    drop(handles);
}

#[test]
fn large_listener_fanout_uses_one_exact_snapshot_allocation() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let fired = Arc::new(AtomicU32::new(0));
    let handles: Vec<_> = (0..50)
        .map(|_| {
            let fired = Arc::clone(&fired);
            controller.add_listener(move || {
                fired.fetch_add(1, Ordering::Relaxed);
            })
        })
        .collect();
    let samples = Arc::new(AtomicUsize::new(0));
    controller.animate_with(CountingSimulation {
        samples: Arc::clone(&samples),
    });
    let run_id = controller.inner.state.lock().active_run_id().unwrap();
    tick_controller(&controller.inner, run_id, Duration::from_millis(1));
    let before = crate::alloc_counter::thread_snapshot();
    tick_controller(&controller.inner, run_id, Duration::from_millis(2));
    let delta = crate::alloc_counter::thread_snapshot().delta_since(before);

    assert_eq!(
        delta.allocs, 1,
        "large listener snapshots must reserve once, not grow geometrically: {delta:?}",
    );
    assert_eq!(delta.deallocs, 1, "snapshot storage must be released once");
    assert_eq!(fired.load(Ordering::Relaxed), 100);
    drop(handles);
}

#[test]
fn value_and_status_listeners_keep_drop_scoped_lifetimes() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let values = Arc::new(AtomicU32::new(0));
    let statuses = Arc::new(AtomicU32::new(0));
    let value_handle = {
        let values = Arc::clone(&values);
        controller.add_listener(move || {
            values.fetch_add(1, Ordering::Relaxed);
        })
    };
    let _status_handle = {
        let statuses = Arc::clone(&statuses);
        controller.add_status_listener(move |_| {
            statuses.fetch_add(1, Ordering::Relaxed);
        })
    };
    controller.animate_to(1.0, linear(Duration::from_millis(10)));
    pump(&binding, t0);
    drop(value_handle);
    pump(&binding, t0 + Duration::from_millis(10));
    assert_eq!(values.load(Ordering::Relaxed), 0);
    assert_eq!(statuses.load(Ordering::Relaxed), 2);
}

#[test]
fn always_stopped_animation_reports_a_terminal_status() {
    let stopped = AlwaysStoppedAnimation::new(0.0_f64);
    assert_eq!(stopped.status(), AnimationStatus::Dismissed);
}

#[test]
fn controller_starts_at_rest_on_its_lower_bound() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );

    assert_eq!(controller.value(), 0.0);
    assert_eq!(controller.velocity(), 0.0);
    assert_eq!(controller.status(), AnimationStatus::Dismissed);
    assert!(!controller.is_animating());
}

#[test]
fn finite_future_resolves_only_after_the_terminal_sample() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let mut future = controller.animate_to(1.0, linear(Duration::from_millis(20)));
    assert_eq!(poll_once(&mut future), None);

    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(19));
    assert_eq!(poll_once(&mut future), None);
    pump(&binding, t0 + Duration::from_millis(20));
    assert_eq!(poll_once(&mut future), Some(AnimationCompletion::Completed));
    assert_eq!(controller.value(), 1.0);
}

#[test]
fn set_value_to_terminal_cancels_the_run_and_publishes_terminal_status() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let mut future = controller.animate_to(0.5, linear(Duration::from_millis(100)));

    controller.set_value(1.0);

    assert_eq!(poll_once(&mut future), Some(AnimationCompletion::Canceled));
    assert_eq!(controller.status(), AnimationStatus::Completed);
    assert!(!controller.is_animating());
}

#[test]
fn dropping_the_last_controller_cancels_its_future() {
    let (binding, _t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let mut future = controller.animate_to(1.0, linear(Duration::from_millis(100)));

    drop(controller);

    assert_eq!(poll_once(&mut future), Some(AnimationCompletion::Canceled));
}

#[test]
fn dropped_value_listener_is_pruned_without_future_callbacks() {
    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let callbacks = Arc::new(AtomicU32::new(0));
    let callbacks_listener = Arc::clone(&callbacks);
    let handle = controller.add_listener(move || {
        callbacks_listener.fetch_add(1, Ordering::Relaxed);
    });
    controller.animate_to(1.0, linear(Duration::from_millis(20)));
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(5));
    let before_drop = callbacks.load(Ordering::Relaxed);
    assert!(before_drop > 0);

    drop(handle);
    pump(&binding, t0 + Duration::from_millis(10));
    pump(&binding, t0 + Duration::from_millis(20));
    assert_eq!(callbacks.load(Ordering::Relaxed), before_drop);
}

/// KUI v2 V1: a running controller fires the lane it was built with, and a
/// settled one is not demand.
#[test]
fn a_running_controller_fires_its_lane_until_it_settles() {
    use crate::frame::{Activity, Lane};

    let (binding, t0) = make_scheduler();
    let controller = AnimationController::new(&binding, Lane::Paint, Activity::Essential);
    drop(controller.animate_to(1.0, linear(Duration::from_millis(32))));
    let fired = binding.fire_at(t0);
    assert!(fired.lanes.contains(Lane::Paint));
    assert!(!fired.lanes.contains(Lane::Layout));
    let _ = binding.fire_at(t0 + Duration::from_millis(16));
    let _ = binding.fire_at(t0 + Duration::from_millis(32));
    assert!(!controller.is_animating());
    assert!(
        binding.fire_at(t0 + Duration::from_millis(48)).is_empty(),
        "a settled controller is not demand"
    );
}
