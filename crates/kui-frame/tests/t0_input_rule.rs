//! T0: the V1-D09 input rule. Pointer input at or below the refresh rate
//! produces at once when its slot is free; while it arrives faster than the
//! refresh rate (2 or more events in the previous slot) the slot's one frame
//! waits for L(k) = V(k+1) − (p95(u+h+r+g) + m) and takes the newest event.
//! An event whose slot another frame took waits in the next slot for its
//! successor when that lands before L(k), so a pointer at the refresh rate
//! never locks one slot behind. Registration (animation) frames wait for
//! L(k) while the pointer is active (an event in the previous slot), so a
//! pointer event before L(k) produces at once in the animation's frame; an
//! idle pointer leaves them at the tick. Key input is immediate;
//! content-only demand produces at L(k); input frames never pipeline. At
//! 120 Hz injection both rules meet the K-latency gate over a phase sweep,
//! beside nothing, a content feed or an animation, and no event lags a full
//! slot.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T60, T120};
use kui_frame::{FrameKind, InputRule, LATCH_RESERVE, LinkScript, SchedulerConfig};

const WORK: Duration = Duration::from_millis(1);

/// The K-latency gate on input→present-call (ADR-046, ADR-047 rule 3),
/// which the model reads as (produce_at − event_at) + `WORK`: the frame's
/// UI produce cost, with h = r = g = 0.
const GATE_P50: Duration = Duration::from_millis(2);
const GATE_P99: Duration = Duration::from_millis(4);

/// The phase sweep's step through one refresh period.
const PHASE_STEP: Duration = Duration::from_micros(250);

/// RS-01's content feed: 50 ticks/s.
const CONTENT_EVERY: Duration = Duration::from_millis(20);

const HZ_1000: Duration = Duration::from_millis(1);

/// L(k) once the estimator holds `WORK` (reported as u; h = r = g = 0).
fn warm_latch(sim: &Sim, k: u64) -> Instant {
    sim.vsync(k + 1) - (WORK + LATCH_RESERVE)
}

fn frame_in(sim: &Sim, slot: u64) -> common::Frame {
    let slot = i64::try_from(slot).unwrap();
    let frames: Vec<_> = sim
        .frames
        .iter()
        .filter(|f| f.published && sim.physical_slot(f.at) == slot)
        .copied()
        .collect();
    assert_eq!(frames.len(), 1, "published frames in slot {slot}");
    frames[0]
}

/// Nearest-rank percentile `q` (in 0..=1) of `sorted`.
fn percentile(sorted: &[Duration], q: f64) -> Duration {
    assert!(!sorted.is_empty());
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// The frame that takes the pointer event at `at`: the first published
/// frame at or after it (the host observes every event due before it steps).
fn taking_frame(sim: &Sim, at: Instant) -> common::Frame {
    *sim.frames
        .iter()
        .find(|f| f.published && f.at >= at)
        .unwrap_or_else(|| panic!("no frame took the event at {at:?}"))
}

/// What runs beside the pointer in a phase sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Beside {
    Nothing,
    /// RS-01's content feed, 50 ticks/s, off the pointer grid so it visits
    /// 5 phases of its own.
    ContentFeed,
    /// An endless animation: a registration due every slot (a live chart
    /// under a crosshair).
    Animation,
}

/// 120 Hz injection: one pointer event per slot at V(k) + φ, for φ from 0
/// to T in `PHASE_STEP`s, beside nothing, a content feed or an animation.
///
/// - p99 holds at every phase, since a phase-locked injector sits at one φ.
/// - p50 and p99 hold over the whole sweep, the drifting injector AT-02
///   runs. p50 cannot hold at every phase beside content or an animation:
///   when that takes slot k at L(k), an event after L(k) can only ride slot
///   k+1's frame at its start, T − φ later (2 to 3.5 ms at φ from L(k) to
///   T − 1 ms), and each later event then does the same. Produced at once
///   after L(k), it would reach the same vsync, V(k+2).
/// - No event lags a full slot: one before L(k) lands on V(k+1), one after
///   it on V(k+2) at the latest.
fn assert_one_event_per_slot_meets_the_gate(rule: InputRule, beside: Beside) {
    let mut report = Vec::new();
    let mut failed = false;
    let mut pooled = Vec::new();
    let mut phase = Duration::ZERO;
    while phase < T120 {
        let mut sim = Sim::steady(300);
        sim.sched.set_input_rule(rule);
        sim.work = WORK;
        if beside == Beside::Animation {
            sim.animate_forever();
        }
        let events: Vec<Instant> = (20..220).map(|k| sim.vsync(k) + phase).collect();
        for &at in &events {
            sim.pointer(at);
        }
        if beside == Beside::ContentFeed {
            let (mut at, to) = (sim.vsync(20) + Duration::from_micros(100), sim.vsync(220));
            while at < to {
                sim.content(at);
                at += CONTENT_EVERY;
            }
        }
        let end = sim.vsync(240);
        sim.run_until(end);
        assert!(sim.published_per_slot().values().all(|n| *n == 1));
        // From slot 40 on the estimate is warm: L(k) = V(k) + 5.833 ms.
        let mut latencies = Vec::new();
        let mut lagged = Vec::new();
        for (k, &at) in (40..).zip(&events[20..]) {
            let frame = taking_frame(&sim, at);
            latencies.push(frame.at - at + WORK);
            let latest = if at < warm_latch(&sim, k) {
                sim.vsync(k + 1)
            } else {
                sim.vsync(k + 2)
            };
            if frame.info.target > latest {
                lagged.push(k);
            }
        }
        latencies.sort_unstable();
        let (p50, p99) = (percentile(&latencies, 0.50), percentile(&latencies, 0.99));
        let over = p99 > GATE_P99;
        failed |= over || !lagged.is_empty();
        report.push(format!(
            "φ {phase:?}: p50 {p50:?}, p99 {p99:?}{}{}",
            if over { "  <- p99 over the gate" } else { "" },
            if lagged.is_empty() {
                String::new()
            } else {
                format!("  <- {} events lag a full slot", lagged.len())
            }
        ));
        pooled.extend(latencies);
        phase += PHASE_STEP;
    }
    assert_eq!(report.len(), 34, "φ = 0, 0.25 ms, …, 8.25 ms");
    pooled.sort_unstable();
    let (p50, p99) = (percentile(&pooled, 0.50), percentile(&pooled, 0.99));
    failed |= p50 > GATE_P50 || p99 > GATE_P99;
    eprintln!(
        "{rule:?} beside {beside:?}: over the sweep p50 {p50:?}, p99 {p99:?}, max {:?}",
        pooled[pooled.len() - 1]
    );
    assert!(
        !failed,
        "{rule:?} beside {beside:?}: over the sweep p50 {p50:?} (gate {GATE_P50:?}), \
         p99 {p99:?} (gate {GATE_P99:?}); per phase:\n{}",
        report.join("\n")
    );
}

#[test]
fn a_pointer_at_the_refresh_rate_meets_the_latency_gate_over_a_phase_sweep() {
    assert_one_event_per_slot_meets_the_gate(InputRule::LateLatch, Beside::Nothing);
}

#[test]
fn a_pointer_at_the_refresh_rate_with_a_content_feed_meets_the_latency_gate_over_a_phase_sweep() {
    assert_one_event_per_slot_meets_the_gate(InputRule::LateLatch, Beside::ContentFeed);
}

#[test]
fn a_pointer_at_the_refresh_rate_over_an_animation_meets_the_latency_gate_over_a_phase_sweep() {
    assert_one_event_per_slot_meets_the_gate(InputRule::LateLatch, Beside::Animation);
}

#[test]
fn the_bypass_rule_meets_the_latency_gate_over_a_phase_sweep() {
    assert_one_event_per_slot_meets_the_gate(InputRule::Bypass, Beside::Nothing);
}

#[test]
fn the_bypass_rule_with_a_content_feed_meets_the_latency_gate_over_a_phase_sweep() {
    assert_one_event_per_slot_meets_the_gate(InputRule::Bypass, Beside::ContentFeed);
}

#[test]
fn the_bypass_rule_over_an_animation_meets_the_latency_gate_over_a_phase_sweep() {
    assert_one_event_per_slot_meets_the_gate(InputRule::Bypass, Beside::Animation);
}

#[test]
fn a_pointer_event_before_the_latch_point_rides_the_animation_frame() {
    // A live chart under a crosshair: while the pointer is active (an event
    // in the previous slot) the animation's frame waits for L(k), so the
    // pointer event at V(k) + 2 ms produces at once and the same frame
    // fires the animation. One frame per slot, at the event.
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    sim.animate_forever();
    let phase = Duration::from_millis(2);
    for k in 20..120 {
        let at = sim.vsync(k) + phase;
        sim.pointer(at);
    }
    let end = sim.vsync(140);
    sim.run_until(end);
    for k in 40..120 {
        let at = sim.vsync(k) + phase;
        assert!(at < warm_latch(&sim, k));
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, at, "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Input, "slot {k}");
        assert_eq!(frame.info.target, sim.vsync(k + 1), "slot {k}");
    }
}

#[test]
fn an_idle_pointer_leaves_animation_frames_at_their_tick() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    sim.animate_forever();
    let phase = Duration::from_millis(2);
    for k in 60..100 {
        let at = sim.vsync(k) + phase;
        sim.pointer(at);
    }
    let end = sim.vsync(160);
    sim.run_until(end);
    // Before the pointer moves (slot 60's event comes after its tick), each
    // animation frame takes its slot at the tick.
    for k in 20..=60 {
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, sim.vsync(k), "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Animation, "slot {k}");
    }
    // The slot after the last event still waits for L(k), for an event that
    // could come.
    let frame = frame_in(&sim, 100);
    assert_eq!(frame.at, warm_latch(&sim, 100));
    assert_eq!(frame.info.kind, FrameKind::Animation);
    // A quiet slot later, the animation is back at its tick.
    for k in 101..160 {
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, sim.vsync(k), "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Animation, "slot {k}");
    }
}

#[test]
fn the_first_pointer_event_after_a_quiet_slot_produces_at_once() {
    let mut sim = Sim::steady(100);
    sim.work = WORK;
    // A fast stream through slot 18 warms the estimate, so L(20) lies well
    // past the event below; slot 19 stays quiet.
    let (from, to) = (sim.vsync(2), sim.vsync(19));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    let at = sim.vsync(20) + Duration::from_micros(2_345);
    assert!(at < warm_latch(&sim, 20));
    sim.pointer(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    let frame = frame_in(&sim, 20);
    assert_eq!(frame.at, at);
    assert_eq!(frame.info.kind, FrameKind::Input);
}

#[test]
fn a_fast_pointer_produces_once_per_slot_at_the_latch_point() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    let (from, to) = (sim.vsync(20), sim.vsync(220));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    let end = sim.vsync(240);
    sim.run_until(end);
    // After 8 published frames the estimate is WORK; from then on every
    // slot's frame is produced exactly at L(k).
    for k in 40..219 {
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, warm_latch(&sim, k), "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Input);
        assert_eq!(frame.info.target, sim.vsync(k + 1));
    }
}

#[test]
fn a_pointer_at_the_refresh_rate_does_not_lock_one_slot_behind() {
    // A key press takes slot 30 just before that slot's pointer event, so
    // the event rides slot 31's frame. That frame waits for slot 31's own
    // event, due one period later and before L(31), and takes both. Taken
    // at slot 31's start instead, it would leave that event to ride slot
    // 32's start, and so on: every later event one slot late.
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        let mut sim = Sim::steady(300);
        sim.sched.set_input_rule(rule);
        sim.work = WORK;
        let phase = Duration::from_millis(2);
        for k in 20..120 {
            let at = sim.vsync(k) + phase;
            sim.pointer(at);
        }
        let key = sim.vsync(30) + Duration::from_micros(1_500);
        sim.key(key);
        let end = sim.vsync(140);
        sim.run_until(end);
        assert_eq!(frame_in(&sim, 30).at, key, "{rule:?}");
        for k in 31..120 {
            let frame = frame_in(&sim, k);
            assert_eq!(frame.at, sim.vsync(k) + phase, "{rule:?}, slot {k}");
            assert_eq!(frame.info.target, sim.vsync(k + 1), "{rule:?}, slot {k}");
        }
    }
}

#[test]
fn a_pointer_event_after_the_latch_point_produces_at_once() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    // One event per slot at V(k) + 7 ms: past L(k) = V(k) + 5.833 ms.
    for k in 20..220 {
        let at = sim.vsync(k) + Duration::from_millis(7);
        sim.pointer(at);
    }
    let end = sim.vsync(240);
    sim.run_until(end);
    for k in 40..220 {
        assert_eq!(
            frame_in(&sim, k).at,
            sim.vsync(k) + Duration::from_millis(7),
            "slot {k}"
        );
    }
}

#[test]
fn a_fast_pointer_meets_the_latency_gate_from_its_newest_event() {
    // 1000 Hz: each slot's frame waits for L(k) and takes the newest event,
    // which is less than 1 ms old there.
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    let (from, to) = (sim.vsync(20), sim.vsync(220));
    sim.pointer_stream(from, to, HZ_1000);
    let events: Vec<Instant> = std::iter::successors(Some(from), |at| Some(*at + HZ_1000))
        .take_while(|at| *at < to)
        .collect();
    let end = sim.vsync(240);
    sim.run_until(end);
    let mut latencies: Vec<Duration> = (40..219)
        .map(|k| {
            let frame = frame_in(&sim, k);
            let newest = events[events.partition_point(|at| *at <= frame.at) - 1];
            frame.at - newest + WORK
        })
        .collect();
    latencies.sort_unstable();
    let (p50, p99) = (percentile(&latencies, 0.50), percentile(&latencies, 0.99));
    assert!(p50 <= GATE_P50, "newest-event p50 {p50:?}");
    assert!(p99 <= GATE_P99, "newest-event p99 {p99:?}");
}

#[test]
fn a_pointer_at_the_refresh_rate_produces_at_once() {
    // One event per slot at V(k) + 2 ms, before L(k) = V(k) + 5.833 ms.
    // Waiting for L(k) would only age it: no newer event arrives, and the
    // frame makes V(k+1) either way.
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    for k in 20..220 {
        let at = sim.vsync(k) + Duration::from_millis(2);
        sim.pointer(at);
    }
    let end = sim.vsync(240);
    sim.run_until(end);
    for k in 40..220 {
        let at = sim.vsync(k) + Duration::from_millis(2);
        assert!(at < warm_latch(&sim, k));
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, at, "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Input);
        assert_eq!(frame.info.target, sim.vsync(k + 1));
    }
}

#[test]
fn the_bypass_rule_produces_at_the_start_of_every_slot() {
    let mut sim = Sim::steady(300);
    sim.sched.set_input_rule(InputRule::Bypass);
    assert_eq!(sim.sched.input_rule(), InputRule::Bypass);
    sim.work = WORK;
    let (from, to) = (sim.vsync(20) + Duration::from_micros(500), sim.vsync(220));
    sim.pointer_stream(from, to, Duration::from_millis(1));
    let end = sim.vsync(240);
    sim.run_until(end);
    // The first event (quiet) produces at once; every later slot's frame
    // takes the input queued since the previous frame at its tick, instead
    // of waiting for L(k).
    assert_eq!(frame_in(&sim, 20).at, from);
    for k in 21..219 {
        assert_eq!(frame_in(&sim, k).at, sim.vsync(k), "slot {k}");
    }
    assert!(sim.published_per_slot().values().all(|n| *n == 1));
}

#[test]
fn key_input_is_immediate_even_while_the_pointer_is_fast() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    let (from, to) = (sim.vsync(20), sim.vsync(120));
    sim.pointer_stream(from, to, Duration::from_millis(3));
    let key_at = sim.vsync(80) + Duration::from_micros(100);
    sim.key(key_at);
    let end = sim.vsync(140);
    sim.run_until(end);
    assert_eq!(frame_in(&sim, 80).at, key_at);
}

#[test]
fn a_frame_with_input_and_content_pending_is_an_input_frame() {
    // Kind priority: Initial, Resize, Input, Content, Animation.
    let mut sim = Sim::steady(100);
    let at = sim.vsync(20) + Duration::from_micros(300);
    sim.content(at);
    sim.key(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    let frame = frame_in(&sim, 20);
    assert_eq!(frame.at, at);
    assert_eq!(frame.info.kind, FrameKind::Input);
}

#[test]
fn content_only_demand_produces_at_the_latch_point() {
    let mut sim = Sim::steady(300);
    sim.work = WORK;
    for k in 20..120 {
        let at = sim.vsync(k) + Duration::from_micros(250);
        sim.content(at);
    }
    let end = sim.vsync(140);
    sim.run_until(end);
    for k in 40..120 {
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, warm_latch(&sim, k), "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Content);
    }
}

#[test]
fn before_any_sample_the_latch_point_is_seeded_from_the_period_budget() {
    // 120 Hz: seed 6.5 ms + m 1.5 ms leaves V(k) + 0.333 ms. The link is
    // stopped here, so the content arrives past the 250 µs jitter tolerance
    // to be sure slot 20 is the current slot.
    let mut sim = Sim::steady(100);
    let at = sim.vsync(20) + Duration::from_micros(300);
    sim.content(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    assert_eq!(
        frame_in(&sim, 20).at,
        sim.vsync(20) + Duration::from_nanos(333_333)
    );

    // 60 Hz: every budget doubles (seed 13 ms) but m does not: L = V(k) + 2.167 ms.
    let v0 = Instant::now() + Duration::from_millis(100);
    let mut sim = Sim::new(
        LinkScript::steady(v0, T60, 100),
        SchedulerConfig::for_period(T60),
    );
    let at = sim.vsync(20) + Duration::from_micros(300);
    sim.content(at);
    let end = sim.vsync(30);
    sim.run_until(end);
    let seed = sim.sched.budgets().serial();
    assert_eq!(
        frame_in(&sim, 20).at,
        sim.vsync(21) - (seed + LATCH_RESERVE)
    );
    assert!(sim.sched.serial_estimate() > Duration::from_millis(12));
}
