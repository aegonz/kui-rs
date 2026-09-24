use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::animation::FakeAnimationClock;

use super::*;

fn make_binding() -> (Arc<SchedulerBinding>, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel(8);
    let clock =
        Arc::new(FakeAnimationClock::new(std::time::Instant::now())) as Arc<dyn AnimationClock>;
    (SchedulerBinding::new(clock, tx), rx)
}

#[test]
fn fresh_binding_has_no_scheduled_frame() {
    let (binding, _rx) = make_binding();
    assert!(!binding.has_scheduled_frame());
    assert_eq!(binding.transient_callback_count(), 0);
    assert_eq!(binding.layout_affecting_count(), 0);
}

#[test]
fn schedule_frame_sets_flag_and_pings_redraw_channel() {
    let (binding, mut rx) = make_binding();
    binding.schedule_frame();
    assert!(binding.has_scheduled_frame());
    // The redraw channel got one wake; repeated `schedule_frame` should
    // coalesce.
    binding.schedule_frame();
    binding.schedule_frame();
    let mut count = 0;
    while rx.try_recv().is_ok() {
        count += 1;
    }
    assert_eq!(count, 1, "schedule_frame must coalesce; got {count} pings");
}

#[test]
fn begin_frame_clears_scheduled_flag_and_updates_current_time() {
    let (binding, _rx) = make_binding();
    binding.schedule_frame();
    let t = std::time::Instant::now();
    binding.handle_begin_frame(t);
    assert_eq!(binding.current_frame_time(), t);
    assert!(!binding.has_scheduled_frame());
    binding.handle_post_frame_callbacks();
}

#[test]
fn end_frame_rearms_when_a_ticker_is_active() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_c = Arc::clone(&fired);
    let mut ticker = provider.create_ticker(
        Box::new(move |_| {
            fired_c.fetch_add(1, Ordering::Relaxed);
        }),
        true,
        Duration::ZERO,
        true, // continuous
    );
    ticker.start();
    let t = std::time::Instant::now();
    binding.handle_begin_frame(t);
    binding.handle_post_frame_callbacks();
    assert!(
        binding.has_scheduled_frame(),
        "binding must re-arm has_scheduled_frame while a ticker is active"
    );
    assert_eq!(fired.load(Ordering::Relaxed), 1);
}

#[test]
fn ticker_drop_unregisters_from_binding() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let mut ticker = provider.create_ticker(Box::new(|_| {}), true, Duration::ZERO, true);
    ticker.start();
    assert_eq!(binding.transient_callback_count(), 1);
    assert_eq!(binding.layout_affecting_count(), 1);
    drop(ticker);
    assert_eq!(binding.transient_callback_count(), 0);
    assert_eq!(binding.layout_affecting_count(), 0);
}

#[test]
fn ticker_callback_sees_monotonic_elapsed_duration() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let elapsed = Arc::new(parking_lot::Mutex::new(Vec::<Duration>::new()));
    let elapsed_c = Arc::clone(&elapsed);
    let mut ticker = provider.create_ticker(
        Box::new(move |dt| elapsed_c.lock().push(dt)),
        false,
        Duration::ZERO,
        true,
    );
    ticker.start();
    let t0 = std::time::Instant::now();
    binding.handle_begin_frame(t0);
    binding.handle_post_frame_callbacks();
    binding.handle_begin_frame(t0 + Duration::from_millis(16));
    binding.handle_post_frame_callbacks();
    binding.handle_begin_frame(t0 + Duration::from_millis(32));
    binding.handle_post_frame_callbacks();
    let samples = elapsed.lock();
    assert_eq!(samples.len(), 3);
    // First fire is at started_at == t0 in this test, so elapsed[0] is 0.
    assert!(samples[0] <= Duration::from_millis(1));
    assert!(samples[1] >= Duration::from_millis(15) && samples[1] <= Duration::from_millis(17));
    assert!(samples[2] >= Duration::from_millis(31) && samples[2] <= Duration::from_millis(33));
}

#[test]
fn ticker_started_between_frames_reports_zero_elapsed_on_first_fire() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    // Frame 1 stamps `current_frame_time`; the app then goes idle.
    let t0 = std::time::Instant::now();
    binding.handle_begin_frame(t0);
    binding.handle_post_frame_callbacks();

    // 30s pass with NO frames (idle window); nothing re-stamps
    // `current_frame_time`. An event handler then starts a ticker.
    let elapsed = Arc::new(parking_lot::Mutex::new(Vec::<Duration>::new()));
    let elapsed_c = Arc::clone(&elapsed);
    let mut ticker = provider.create_ticker(
        Box::new(move |dt| elapsed_c.lock().push(dt)),
        false,
        Duration::ZERO,
        true,
    );
    ticker.start();

    // The wake-up frame arrives after the 30s idle gap.
    binding.handle_begin_frame(t0 + Duration::from_secs(30));
    binding.handle_post_frame_callbacks();

    let samples = elapsed.lock();
    assert_eq!(samples.len(), 1);
    assert!(
        samples[0] <= binding.frame_interval(),
        "a ticker started between frames must anchor its epoch to the first \
         frame that fires it, not the stale pre-idle stamp; first elapsed = {:?}",
        samples[0],
    );
}

#[test]
fn min_interval_throttles_ticker_fires() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_c = Arc::clone(&fired);
    let mut ticker = provider.create_ticker(
        Box::new(move |_| {
            fired_c.fetch_add(1, Ordering::Relaxed);
        }),
        false,
        Duration::from_millis(100),
        true,
    );
    ticker.start();
    let t0 = std::time::Instant::now();
    // 5 frames at 16ms each = 80ms total — less than 100ms throttle, so
    // the ticker should only fire once (on the first frame, where
    // last_fired is None).
    for i in 0..5 {
        binding.handle_begin_frame(t0 + Duration::from_millis(i * 16));
        binding.handle_post_frame_callbacks();
    }
    let first = fired.load(Ordering::Relaxed);
    assert_eq!(first, 1, "ticker fired {first} times within 80ms");
    // After advancing past the throttle threshold, the next frame fires
    // again.
    binding.handle_begin_frame(t0 + Duration::from_millis(120));
    binding.handle_post_frame_callbacks();
    assert_eq!(fired.load(Ordering::Relaxed), 2);
}

#[test]
fn has_bounded_tickers_distinguishes_continuous_from_bounded() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let mut continuous = provider.create_ticker(
        Box::new(|_| {}),
        false,
        Duration::ZERO,
        /* is_continuous */ true,
    );
    let mut bounded = provider.create_ticker(
        Box::new(|_| {}),
        false,
        Duration::ZERO,
        /* is_continuous */ false,
    );
    continuous.start();
    assert!(!binding.has_bounded_tickers());
    bounded.start();
    assert!(binding.has_bounded_tickers());
    bounded.stop();
    assert!(!binding.has_bounded_tickers());
}

#[test]
fn frame_interval_seed_is_stored_verbatim_above_the_floor() {
    let (binding, _rx) = make_binding();
    // 30 Hz monitor → ~33 ms. Phase 1 deleted the bogus 32 ms ceiling
    // that previously forced 30 FPS even on 60 Hz displays; a real
    // 30 Hz seed must survive intact.
    binding.set_frame_interval(Duration::from_millis(33));
    assert_eq!(binding.frame_interval(), Duration::from_millis(33));
    // 60 Hz seed.
    binding.set_frame_interval(Duration::from_micros(16_667));
    assert_eq!(binding.frame_interval(), Duration::from_micros(16_667));
    // 120 Hz ProMotion seed.
    binding.set_frame_interval(Duration::from_micros(8_333));
    assert_eq!(binding.frame_interval(), Duration::from_micros(8_333));
}

#[test]
fn frame_interval_below_floor_is_lifted_to_the_floor() {
    let (binding, _rx) = make_binding();
    // Floor enforcement in release builds. Debug builds panic via
    // the debug_assert! in `set_frame_interval` — that path is the
    // intended fail-fast in development.
    if cfg!(debug_assertions) {
        // Skip in debug builds; the debug_assert! panics.
        return;
    }
    binding.set_frame_interval(Duration::from_micros(100));
    assert_eq!(binding.frame_interval(), MIN_FRAME_INTERVAL);
}

#[test]
fn post_frame_callback_runs_at_end_of_frame() {
    let (binding, _rx) = make_binding();
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_c = Arc::clone(&fired);
    binding.add_post_frame(move |_| {
        fired_c.fetch_add(1, Ordering::Relaxed);
    });
    binding.handle_begin_frame(std::time::Instant::now());
    assert_eq!(
        fired.load(Ordering::Relaxed),
        0,
        "post-frame must not fire during handle_begin_frame"
    );
    binding.handle_post_frame_callbacks();
    assert_eq!(fired.load(Ordering::Relaxed), 1);
    // Post-frame callbacks are one-shot.
    binding.handle_begin_frame(std::time::Instant::now());
    binding.handle_post_frame_callbacks();
    assert_eq!(fired.load(Ordering::Relaxed), 1);
}

#[test]
fn new_passive_ticker_produces_builder_with_default_axes_and_no_op_callback() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let ticker = provider.new_passive_ticker().start();
    assert!(ticker.schedules_layout());
    assert_eq!(ticker.min_interval(), Duration::ZERO);
    assert!(!ticker.is_continuous());
    assert!(ticker.is_active());
    assert_eq!(
        binding.transient_callback_count(),
        1,
        "passive ticker still registers with the binding so frames keep flowing",
    );
}

#[test]
fn new_ticker_builder_defaults_to_layout_scheduling_every_frame_bounded() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let ticker = provider.new_ticker(Box::new(|_| {})).build();
    assert!(ticker.schedules_layout());
    assert_eq!(ticker.min_interval(), Duration::ZERO);
    assert!(!ticker.is_continuous());
    assert!(!ticker.is_active(), "build() does not auto-start");
}

#[test]
fn new_ticker_builder_setters_override_each_axis() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let ticker = provider
        .new_ticker(Box::new(|_| {}))
        .render_only()
        .min_interval(Duration::from_millis(50))
        .continuous()
        .build();
    assert!(!ticker.schedules_layout());
    assert_eq!(ticker.min_interval(), Duration::from_millis(50));
    assert!(ticker.is_continuous());
}

#[test]
fn new_ticker_builder_start_returns_active_ticker_registered_with_binding() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let ticker = provider.new_ticker(Box::new(|_| {})).start();
    assert!(ticker.is_active());
    assert_eq!(binding.transient_callback_count(), 1);
    drop(ticker);
    assert_eq!(binding.transient_callback_count(), 0);
}

#[test]
fn next_due_at_is_none_when_nothing_pending() {
    let (binding, _rx) = make_binding();
    assert_eq!(binding.next_due_at(), None);
}

#[test]
fn end_frame_throttles_re_arm_when_only_distant_work_pending() {
    // A throttled ticker that just fired must NOT cause handle_post_frame_callbacks to
    // re-arm — its next fire is far away and the host loop should sleep.
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let mut ticker = provider.create_ticker(
        Box::new(|_| {}),
        false,
        // Far larger than any realistic monitor refresh-period seed
        // so the next fire is outside the "due within frame_interval"
        // window the post-frame re-arm uses.
        Duration::from_millis(500),
        true,
    );
    ticker.start();
    let t0 = std::time::Instant::now();
    binding.handle_begin_frame(t0);
    binding.handle_post_frame_callbacks();
    assert!(
        !binding.has_scheduled_frame(),
        "throttled ticker far from due must not re-arm has_scheduled_frame"
    );
    // The host loop still has visibility via next_due_at.
    assert!(binding.next_due_at().unwrap() > t0);
}

#[test]
fn request_layout_pass_is_consumed_once_per_raise() {
    let (binding, _rx) = make_binding();
    assert!(
        !binding.take_pending_layout(),
        "fresh binding has no signal"
    );
    binding.request_layout_pass();
    assert!(
        binding.has_scheduled_frame(),
        "request_layout_pass pings the host"
    );
    assert!(
        binding.take_pending_layout(),
        "take_pending_layout returns true exactly once after raise"
    );
    assert!(
        !binding.take_pending_layout(),
        "second take returns false — signal is one-shot"
    );
}

#[test]
fn request_layout_pass_signal_survives_unrelated_frame_cycles() {
    // The signal must persist until consumed — a frame that runs
    // without calling `take_pending_layout` should not lose it.
    let (binding, _rx) = make_binding();
    binding.request_layout_pass();
    let t0 = std::time::Instant::now();
    binding.handle_begin_frame(t0);
    binding.handle_post_frame_callbacks();
    assert!(
        binding.take_pending_layout(),
        "signal must survive a frame cycle that did not consume it"
    );
}

#[test]
fn persistent_callback_fires_each_frame_until_handle_dropped() {
    let (binding, _rx) = make_binding();
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_c = Arc::clone(&fired);
    let handle = binding.add_persistent(move |_| {
        fired_c.fetch_add(1, Ordering::Relaxed);
    });
    binding.handle_begin_frame(std::time::Instant::now());
    binding.handle_post_frame_callbacks();
    binding.handle_begin_frame(std::time::Instant::now());
    binding.handle_post_frame_callbacks();
    assert_eq!(fired.load(Ordering::Relaxed), 2);
    drop(handle);
    binding.handle_begin_frame(std::time::Instant::now());
    binding.handle_post_frame_callbacks();
    assert_eq!(fired.load(Ordering::Relaxed), 2);
}

#[test]
fn fresh_binding_phase_is_idle() {
    let (binding, _rx) = make_binding();
    assert_eq!(binding.phase(), SchedulerPhase::Idle);
}

#[test]
fn phase_cycles_idle_to_transient_to_idle_through_handle_begin_frame() {
    let (binding, _rx) = make_binding();
    let observed = Arc::new(std::sync::Mutex::new(Vec::<SchedulerPhase>::new()));
    let observed_c = Arc::clone(&observed);
    let binding_c = Arc::clone(&binding);
    // A persistent callback observes the phase from inside the
    // transient span. Captured value must be `TransientCallbacks`.
    let _handle = binding.add_persistent(move |_| {
        observed_c.lock().unwrap().push(binding_c.phase());
    });
    assert_eq!(binding.phase(), SchedulerPhase::Idle);
    binding.handle_begin_frame(std::time::Instant::now());
    assert_eq!(binding.phase(), SchedulerPhase::Idle);
    assert_eq!(
        observed.lock().unwrap().as_slice(),
        &[SchedulerPhase::TransientCallbacks],
        "persistent callback must observe the transient phase",
    );
    binding.handle_post_frame_callbacks();
}

#[test]
fn draw_phase_transitions_are_explicit() {
    let (binding, _rx) = make_binding();
    binding.handle_begin_frame(std::time::Instant::now());
    assert_eq!(binding.phase(), SchedulerPhase::Idle);
    binding.begin_draw_phase();
    assert_eq!(binding.phase(), SchedulerPhase::PersistentCallbacks);
    binding.end_draw_phase();
    assert_eq!(binding.phase(), SchedulerPhase::Idle);
    binding.handle_post_frame_callbacks();
    assert_eq!(binding.phase(), SchedulerPhase::Idle);
}

#[test]
fn post_frame_callbacks_observe_post_frame_phase() {
    let (binding, _rx) = make_binding();
    let observed = Arc::new(std::sync::Mutex::new(None));
    let observed_c = Arc::clone(&observed);
    let binding_c = Arc::clone(&binding);
    binding.add_post_frame(move |_| {
        *observed_c.lock().unwrap() = Some(binding_c.phase());
    });
    binding.handle_begin_frame(std::time::Instant::now());
    binding.handle_post_frame_callbacks();
    assert_eq!(
        *observed.lock().unwrap(),
        Some(SchedulerPhase::PostFrameCallbacks),
        "post-frame callback must observe the post-frame phase",
    );
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "phase transition")]
fn begin_draw_phase_outside_idle_panics() {
    let (binding, _rx) = make_binding();
    // Manually push into the transient phase to simulate a misuse
    // case (begin_draw_phase while a transient callback is still
    // running). Done by calling handle_begin_frame inside another
    // begin_draw_phase, but simpler: enter draw twice.
    binding.begin_draw_phase();
    // This second call must panic — we are already in the persistent
    // phase, not Idle.
    binding.begin_draw_phase();
}

// ====================================================================
// External-frame-request latch + pending-layout probe (audit C6)
// ====================================================================

/// Audit C6: `schedule_frame()` is the public "something outside the
/// ticker machinery needs a frame" entry — caret-blink timers, context
/// menu opens, async notifies. Those callers' work is not always
/// visible to the dirty registry, so the clean-frame gate must treat an
/// external request as render-forcing. The latch records it; the host
/// consumes it once per produced frame.
#[test]
fn schedule_frame_sets_the_external_request_latch() {
    let (binding, _rx) = make_binding();
    assert!(
        !binding.take_external_frame_request(),
        "fresh binding must not report an external request"
    );
    binding.schedule_frame();
    assert!(
        binding.take_external_frame_request(),
        "schedule_frame must latch an external frame request"
    );
    assert!(
        !binding.take_external_frame_request(),
        "take must consume the latch"
    );
}

/// The post-frame ticker re-arm is the ONE redraw ping that may be
/// gate-skipped: it exists purely to fire due tickers, whose effects
/// are visible to the gate through the dirty registry /
/// layout-affecting count. It must NOT set the external latch — that
/// would make the clean-frame gate unreachable for every-frame tickers
/// (the exact C6 finding).
#[test]
fn post_frame_ticker_rearm_does_not_set_the_external_latch() {
    let (binding, _rx) = make_binding();
    let t0 = std::time::Instant::now();

    // A passive, render-only, every-frame ticker (the pathological
    // C6 case): due again immediately after every frame.
    let _ticker = binding
        .new_passive_ticker()
        .schedules_layout(false)
        .continuous()
        .start();
    // Registration itself is an external event (it pings schedule_frame)
    // — consume that latch before measuring the re-arm path.
    assert!(binding.take_external_frame_request());

    binding.handle_begin_frame(t0);
    binding.begin_draw_phase();
    binding.end_draw_phase();
    binding.handle_post_frame_callbacks();

    assert!(
        binding.has_scheduled_frame(),
        "precondition: the due ticker re-armed a frame"
    );
    assert!(
        !binding.take_external_frame_request(),
        "the post-frame ticker re-arm must not latch an external request \
         — it is the one wake the clean-frame gate may skip"
    );
}

/// `request_layout_pass` timers signal through the same redraw channel;
/// the gate needs a NON-consuming probe (the consuming
/// `take_pending_layout` belongs to `ViewContainer::layout`).
#[test]
fn has_pending_layout_probes_without_consuming() {
    let (binding, _rx) = make_binding();
    assert!(!binding.has_pending_layout());
    binding.request_layout_pass();
    assert!(binding.has_pending_layout());
    assert!(
        binding.has_pending_layout(),
        "the probe must not consume the signal"
    );
    assert!(
        binding.take_pending_layout(),
        "the container's consuming read still observes the signal"
    );
    assert!(!binding.has_pending_layout());
}

/// Transitional (deleted with this file in demand-api Task 20): the legacy
/// counters fold in the typed registrations, so `pump_until_idle` and the
/// counter assertions keep their meaning while sites migrate.
#[test]
fn legacy_counters_fold_in_frame_registrations() {
    let (binding, _rx) = make_binding();
    let t0 = binding.current_frame_time();
    let parked = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    parked.resume_at(t0 + Duration::from_millis(100));
    assert_eq!(
        binding.next_due_at(),
        Some(t0 + Duration::from_millis(100)),
        "a parked registration is due at its deadline"
    );
    assert_eq!(
        binding.transient_callback_count(),
        0,
        "a parked registration does not fire next slot"
    );
    assert!(!binding.has_bounded_tickers());

    let finite = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    assert_eq!(binding.next_due_at(), Some(t0));
    assert_eq!(binding.transient_callback_count(), 1);
    assert!(
        binding.has_bounded_tickers(),
        "a finite registration keeps pump_until_idle pumping"
    );
    drop(finite);

    let _endless = binding
        .on_frame(Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        })
        .endless();
    assert_eq!(binding.transient_callback_count(), 1);
    assert!(
        !binding.has_bounded_tickers(),
        "an endless registration is not bounded work"
    );
}

/// Transitional: `next_due_at` is the earlier of the legacy tickers and the
/// registrations.
#[test]
fn next_due_at_takes_the_earlier_of_tickers_and_registrations() {
    let (binding, _rx) = make_binding();
    let provider = binding.clone();
    let mut ticker =
        provider.create_ticker(Box::new(|_| {}), false, Duration::from_millis(500), true);
    ticker.start();
    let t0 = binding.current_frame_time();
    binding.recycle(binding.fire_at(t0));
    let parked = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    parked.resume_at(t0 + Duration::from_millis(100));
    assert_eq!(
        binding.next_due_at(),
        Some(t0 + Duration::from_millis(100)),
        "the registration is due first"
    );
    parked.resume_at(t0 + Duration::from_millis(900));
    assert_eq!(
        binding.next_due_at(),
        Some(t0 + Duration::from_millis(500)),
        "the ticker is due first"
    );
}
