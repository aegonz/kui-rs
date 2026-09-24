//! T0: pipelining (+1 refresh of content age) only for registration-only
//! frames, only when p95 + m exceeds T, only with at most one frame in
//! flight; input and content frames never pipeline.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{FrameKind, LinkScript, SchedulerConfig};

/// u = 1 ms of UI work plus 7.5 ms of GPU: p95 + m = 10 ms > T.
fn heavy(sim: &mut Sim) {
    sim.work = Duration::from_millis(1);
    sim.costs = Some((
        Duration::from_millis(1),
        Duration::ZERO,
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
