//! T0: every frame targets the next refresh, V(k+1), whatever its kind and
//! however long its serial chain. A chain that does not fit the slot
//! latches at V(k) and may miss the refresh; it never adds a refresh of
//! content age.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{
    ControlFlow, Decision, FrameDemand, FrameKind, FrameScheduler, LATCH_RESERVE, Lane, LinkTick,
    MIN_STAGE_COST_SAMPLES, SchedulerConfig, SchedulerEvent, latch_reserve,
};

/// u = 1 ms of UI work plus 7.5 ms of GPU: p95 + m + h + a = 10.3 ms > T.
fn heavy(sim: &mut Sim) {
    sim.work = Duration::from_millis(1);
    sim.costs = Some((
        Duration::from_millis(1),
        Duration::ZERO,
        Duration::from_micros(7_500),
    ));
    sim.present_delay = Some(Duration::from_millis(1));
}

#[test]
fn heavy_animation_frames_target_the_next_refresh() {
    let mut sim = Sim::steady(300);
    heavy(&mut sim);
    // One frame still in flight at every produce: the case in which such a
    // frame could once target V(k+2).
    sim.present_delay = Some(T120 + Duration::from_millis(1));
    sim.animate_forever();
    let end = sim.vsync(200);
    sim.run_until(end);
    let steady = sim.published_between(sim.vsync(30), sim.vsync(190));
    assert!(!steady.is_empty());
    for frame in steady {
        assert_eq!(frame.info.kind, FrameKind::Animation);
        assert_eq!(frame.info.target - frame.info.begin, T120, "{frame:?}");
        assert_eq!(frame.info.target - frame.info.deadline, LATCH_RESERVE);
    }
}

#[test]
fn heavy_input_and_content_frames_target_the_next_refresh() {
    let mut sim = Sim::steady(300);
    heavy(&mut sim);
    let (from, to) = (sim.vsync(20), sim.vsync(120));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    for k in 140..240 {
        let at = sim.vsync(k) + Duration::from_millis(2);
        sim.content(at);
    }
    let end = sim.vsync(260);
    sim.run_until(end);
    let frames = sim.published_between(sim.vsync(30), sim.vsync(240));
    assert!(frames.iter().any(|f| f.info.kind == FrameKind::Input));
    assert!(frames.iter().any(|f| f.info.kind == FrameKind::Content));
    assert!(
        frames
            .iter()
            .all(|f| f.info.target - f.info.begin == f.info.period)
    );
}

/// With no presented feedback, the two newest published frames stay in
/// flight.
#[test]
fn unpresented_frames_count_as_in_flight() {
    let mut sim = Sim::steady(300);
    heavy(&mut sim);
    sim.present_delay = None;
    sim.animate_forever();
    let end = sim.vsync(100);
    sim.run_until(end);
    assert_eq!(sim.sched.frames_in_flight(), 2);
}

fn tick_at(at: Instant) -> SchedulerEvent {
    SchedulerEvent::Link(LinkTick {
        timestamp: at,
        target: at + T120,
        period: T120,
        native_period: T120,
    })
}

fn produce(decision: Decision) -> kui_frame::Produce {
    match decision {
        Decision::Produce(produce) => produce,
        other => panic!("expected Produce, got {other:?}"),
    }
}

fn warm(scheduler: &mut FrameScheduler, ui: Duration) {
    for _ in 0..MIN_STAGE_COST_SAMPLES {
        scheduler.observe(SchedulerEvent::StageCosts {
            u: ui,
            r: Duration::ZERO,
            g: Duration::ZERO,
        });
    }
}

fn registration_frame_after(ui: Duration, reserve: Duration) -> kui_frame::Produce {
    let mut scheduler = FrameScheduler::new(SchedulerConfig {
        latch_reserve: reserve,
        ..SchedulerConfig::for_period(T120)
    });
    warm(&mut scheduler, ui);
    let v = Instant::now();
    scheduler.observe(tick_at(v));
    produce(scheduler.step(v));
    scheduler.observe(SchedulerEvent::Completed { published: Some(1) });
    scheduler.observe(tick_at(v + T120));
    scheduler.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
    produce(scheduler.step(v + T120))
}

#[test]
fn a_registration_frame_whose_chain_overflows_the_period_targets_the_next_refresh() {
    let exact = T120 - latch_reserve(LATCH_RESERVE);
    // A chain that exactly fills T, one 1 ns over it, and 6.2 + 2.0 + 0.3 =
    // 8.5 ms under a configured 2 ms reserve.
    for (ui, reserve) in [
        (exact, LATCH_RESERVE),
        (exact + Duration::from_nanos(1), LATCH_RESERVE),
        (Duration::from_micros(6_200), Duration::from_millis(2)),
    ] {
        let info = registration_frame_after(ui, reserve).info;
        assert_eq!(info.kind, FrameKind::Animation, "{ui:?} {reserve:?}");
        assert_eq!(info.target - info.begin, T120, "{ui:?} {reserve:?}");
    }
}

#[test]
fn a_configured_latch_reserve_moves_the_latch_point() {
    let mut scheduler = FrameScheduler::new(SchedulerConfig {
        latch_reserve: Duration::from_millis(2),
        ..SchedulerConfig::for_period(T120)
    });
    warm(&mut scheduler, Duration::from_millis(1));
    let v = Instant::now();
    scheduler.observe(tick_at(v));
    produce(scheduler.step(v));
    scheduler.observe(SchedulerEvent::Completed { published: Some(1) });
    scheduler.observe(tick_at(v + T120));
    scheduler.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
    // The configured 2 ms reserve joins 1 ms work and 0.3 ms handoff/acquire.
    assert_eq!(
        scheduler.step(v + T120),
        Decision::WaitUntil(v + T120 * 2 - Duration::from_micros(3_300))
    );
}
