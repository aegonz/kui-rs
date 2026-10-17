//! T0: pipelining (+1 refresh of content age) only for registration-only
//! frames, only when p95 + m + h + a exceeds T, only with at most one frame in
//! flight; input and content frames never pipeline.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{
    ControlFlow, Decision, FrameDemand, FrameKind, FrameScheduler, LATCH_RESERVE, Lane, LinkScript,
    LinkTick, MIN_STAGE_COST_SAMPLES, SchedulerConfig, SchedulerEvent, latch_reserve,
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
fn heavy_animation_frames_target_two_refreshes_ahead() {
    let mut sim = Sim::steady(300);
    heavy(&mut sim);
    // A pipelined frame presents at V(k+2), so one frame is still in
    // flight at every produce.
    sim.present_delay = Some(T120 + Duration::from_millis(1));
    sim.animate_forever();
    let end = sim.vsync(200);
    sim.run_until(end);
    let steady = sim.published_between(sim.vsync(30), sim.vsync(190));
    assert!(!steady.is_empty());
    for frame in steady {
        assert_eq!(frame.info.kind, FrameKind::Animation);
        assert!(frame.info.is_pipelined(), "{frame:?}");
        assert_eq!(frame.info.target - frame.info.begin, T120 * 2);
        assert_eq!(
            frame.info.target - frame.info.deadline,
            Duration::from_micros(1_500)
        );
    }
}

#[test]
fn heavy_input_and_content_frames_never_pipeline() {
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
    assert!(frames.iter().all(|f| !f.info.is_pipelined()));
}

#[test]
fn pipelining_stops_while_two_frames_are_in_flight() {
    let mut sim = Sim::steady(300);
    heavy(&mut sim);
    sim.present_delay = None;
    sim.animate_forever();
    let end = sim.vsync(100);
    sim.run_until(end);
    assert_eq!(sim.sched.frames_in_flight(), 2);
    let late = sim.published_between(sim.vsync(30), sim.vsync(90));
    assert!(late.iter().all(|f| !f.info.is_pipelined()));
}

#[test]
fn light_frames_and_a_disabled_config_never_pipeline() {
    let mut light = Sim::steady(200);
    light.animate_forever();
    let end = light.vsync(150);
    light.run_until(end);
    assert!(light.frames.iter().all(|f| !f.info.is_pipelined()));

    let v0 = Instant::now() + Duration::from_millis(100);
    let config = SchedulerConfig {
        pipelining: false,
        ..SchedulerConfig::for_period(T120)
    };
    let mut off = Sim::new(LinkScript::steady(v0, T120, 200), config);
    heavy(&mut off);
    off.animate_forever();
    let end = off.vsync(150);
    off.run_until(end);
    assert!(off.frames.iter().all(|f| !f.info.is_pipelined()));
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
fn a_configured_latch_reserve_counts_in_the_pipelining_test() {
    // 6.2 + 1.5 + 0.3 = 8.0 ms fits T; 6.2 + 2.0 + 0.3 = 8.5 ms does not.
    let ui = Duration::from_micros(6_200);
    assert!(
        !registration_frame_after(ui, LATCH_RESERVE)
            .info
            .is_pipelined()
    );
    assert!(
        registration_frame_after(ui, Duration::from_millis(2))
            .info
            .is_pipelined()
    );
}

#[test]
fn a_chain_that_exactly_fills_the_period_does_not_pipeline() {
    let exact = T120 - latch_reserve(LATCH_RESERVE);
    assert!(
        !registration_frame_after(exact, LATCH_RESERVE)
            .info
            .is_pipelined()
    );
    let over = exact + Duration::from_nanos(1);
    assert!(
        registration_frame_after(over, LATCH_RESERVE)
            .info
            .is_pipelined()
    );
}
