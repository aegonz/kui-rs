//! T0: the V1-D09 input rule. Pointer input at or below the refresh rate
//! produces at once when its slot is free; under LateLatch, while it
//! arrives faster than the refresh rate (2 or more events in the previous
//! slot), the slot's one frame waits for L(k) = V(k+1) − (p95(u+h+r+g) + m)
//! and takes the newest event. An event whose slot another frame took
//! waits for its successor instead when that may land before L(k) in the
//! slot its frame would take (predicted from the pointer's smoothed
//! cadence, give or take its jitter, in a window that opens no later than
//! T after the event), so a pointer never locks one slot behind. Under
//! LateLatch an event in its own slot waits the same way, but only while
//! the pointer's cadence is well faster than the refresh rate (a smoothed
//! gap under 7/8 T). Registration (animation) frames wait for L(k) while
//! the pointer is active (an event in the previous two slots, or its next
//! event may land before L(k)), so a pointer event before L(k) produces at
//! once in the animation's frame; an idle pointer leaves them at the tick.
//! Key input is immediate; content-only demand produces at L(k); input
//! frames never pipeline. Over phase sweeps beside nothing, a content feed
//! or an animation, under both rules: at 60, 100 and 120 Hz injection the
//! K-latency gate holds, and at those rates and 125 Hz no event lags a full
//! slot, periodic or jittered by up to ±1 ms. The jittered sweeps draw one
//! fixed pseudo-random sequence of offsets, so they show it for that
//! sequence, not for every pattern of jitter. Beside nothing, a 125 Hz mouse
//! that drops reports produces at once in its own free slot, and so do a
//! 125 Hz and a 120 Hz pointer jittered by ±1 ms. Over the fixed sequence,
//! the 125 Hz pointer's smoothed gap stays between 7/8 T and T; the 120 Hz
//! one's straddles T (at or over it about half the time) and stays above
//! 7/8 T.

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

/// Input→produce p90 for a pointer slower than the refresh rate, which
/// produces at once in its own slot: `WORK`, and a successor wait only
/// where another frame took its slot.
const SKIPPING_P90: Duration = Duration::from_millis(2);

/// Input→produce p99 (`WORK` included) for the events of a pointer whose
/// smoothed gap is at least 7/8 T that find their slot free: each produces
/// at once, after the rest of a frame in progress when it arrives.
const OWN_SLOT_P99: Duration = Duration::from_millis(2);

/// The phase sweep's step through one refresh period.
const PHASE_STEP: Duration = Duration::from_micros(250);

/// RS-01's content feed: 50 ticks/s.
const CONTENT_EVERY: Duration = Duration::from_millis(20);

const HZ_1000: Duration = Duration::from_millis(1);
const HZ_240: Duration = Duration::from_nanos(4_166_667);
const HZ_125: Duration = Duration::from_millis(8);
const HZ_100: Duration = Duration::from_millis(10);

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

/// Whether the pointer event at `at` found its slot free: no published
/// frame was produced in its physical slot before it.
fn found_its_slot_free(sim: &Sim, at: Instant) -> bool {
    let before = sim.frames.partition_point(|f| f.at < at);
    sim.frames[..before]
        .iter()
        .rev()
        .find(|f| f.published)
        .is_none_or(|f| sim.physical_slot(f.at) != sim.physical_slot(at))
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

/// A pointer sweep's injection: one report every `every` from V(20) + φ
/// until V(220), `missing` percent of them dropped and each other moved by
/// up to ±`jitter` (a fixed pseudo-random sequence), for φ from 0 to T in
/// `PHASE_STEP`s.
#[derive(Clone, Copy, Debug)]
struct Injection {
    every: Duration,
    jitter: Duration,
    missing: u64,
}

impl Injection {
    const fn periodic(every: Duration) -> Self {
        Self::jittered(every, Duration::ZERO)
    }

    const fn jittered(every: Duration, jitter: Duration) -> Self {
        Self {
            every,
            jitter,
            missing: 0,
        }
    }

    fn events(self, sim: &Sim, phase: Duration) -> Vec<Instant> {
        let (from, to) = (sim.vsync(20) + phase, sim.vsync(220));
        let jitter_ns = u64::try_from(self.jitter.as_nanos()).unwrap();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut draw = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed >> 33
        };
        std::iter::successors(Some(from), |at| Some(*at + self.every))
            .take_while(|at| *at < to)
            .filter_map(|at| {
                if self.missing > 0 && draw() % 100 < self.missing {
                    return None;
                }
                if jitter_ns == 0 {
                    return Some(at);
                }
                let offset = Duration::from_nanos(draw() % (2 * jitter_ns + 1));
                Some(at + offset - self.jitter)
            })
            .collect()
    }
}

/// One phase sweep's outcome, from slot 40 on (the estimate is warm there:
/// L(k) = V(k) + 5.833 ms).
struct Sweep {
    /// One line per phase: its p50 and p99, flagged when the p99 is over
    /// the gate or an event lags a full slot.
    report: Vec<String>,
    /// Every phase's input→produce latencies, sorted.
    pooled: Vec<Duration>,
    /// The latencies of the events that found their slot free (no
    /// published frame produced in it before them), sorted.
    own_slot: Vec<Duration>,
    /// Whether some phase's p99 is over the gate.
    over: bool,
    /// Events, over the sweep, that lag a full slot: one before L(k) must
    /// land on V(k+1), one after it on V(k+2) at the latest.
    lagged: usize,
}

impl Sweep {
    fn run(rule: InputRule, beside: Beside, injection: Injection) -> Self {
        let mut report = Vec::new();
        let (mut pooled, mut own_slot) = (Vec::new(), Vec::new());
        let (mut over, mut lagged_total) = (false, 0);
        let mut phase = Duration::ZERO;
        while phase < T120 {
            let mut sim = Sim::steady(300);
            sim.sched.set_input_rule(rule);
            sim.work = WORK;
            if beside == Beside::Animation {
                sim.animate_forever();
            }
            let events = injection.events(&sim, phase);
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
            let mut latencies = Vec::new();
            let mut lagged = 0;
            for &at in &events {
                let k = u64::try_from(sim.physical_slot(at)).unwrap();
                if k < 40 {
                    continue;
                }
                let frame = taking_frame(&sim, at);
                latencies.push(frame.at - at + WORK);
                if found_its_slot_free(&sim, at) {
                    own_slot.push(frame.at - at + WORK);
                }
                let latest = if at < warm_latch(&sim, k) {
                    sim.vsync(k + 1)
                } else {
                    sim.vsync(k + 2)
                };
                if frame.info.target > latest {
                    lagged += 1;
                }
            }
            latencies.sort_unstable();
            let (p50, p99) = (percentile(&latencies, 0.50), percentile(&latencies, 0.99));
            let phase_over = p99 > GATE_P99;
            over |= phase_over;
            lagged_total += lagged;
            report.push(format!(
                "φ {phase:?}: p50 {p50:?}, p99 {p99:?}{}{}",
                if phase_over {
                    "  <- p99 over the gate"
                } else {
                    ""
                },
                if lagged == 0 {
                    String::new()
                } else {
                    format!("  <- {lagged} events lag a full slot")
                }
            ));
            pooled.extend(latencies);
            phase += PHASE_STEP;
        }
        assert_eq!(report.len(), 34, "φ = 0, 0.25 ms, …, 8.25 ms");
        pooled.sort_unstable();
        own_slot.sort_unstable();
        eprintln!(
            "{rule:?} beside {beside:?}, {injection:?}: over the sweep p50 {:?}, p99 {:?}, \
             max {:?}; {lagged_total} of {} events lag a full slot",
            percentile(&pooled, 0.50),
            percentile(&pooled, 0.99),
            pooled[pooled.len() - 1],
            pooled.len()
        );
        Self {
            report,
            pooled,
            own_slot,
            over,
            lagged: lagged_total,
        }
    }

    fn p50(&self) -> Duration {
        percentile(&self.pooled, 0.50)
    }

    fn p99(&self) -> Duration {
        percentile(&self.pooled, 0.99)
    }
}

/// The K-latency gate over a phase sweep, and no event lags a full slot.
///
/// - p99 holds at every phase, since a phase-locked injector sits at one φ.
/// - p50 and p99 hold over the whole sweep, the drifting injector AT-02
///   runs. p50 cannot hold at every phase beside content or an animation:
///   when that takes slot k at L(k), an event after L(k) can only ride slot
///   k+1's frame at its start, T − φ later (2 to 3.5 ms at φ from L(k) to
///   T − 1 ms), and each later event then does the same. Produced at once
///   after L(k), it would reach the same vsync, V(k+2).
fn assert_the_sweep_meets_the_gate(rule: InputRule, beside: Beside, injection: Injection) {
    let sweep = Sweep::run(rule, beside, injection);
    let (p50, p99) = (sweep.p50(), sweep.p99());
    assert!(
        !sweep.over && sweep.lagged == 0 && p50 <= GATE_P50 && p99 <= GATE_P99,
        "{rule:?} beside {beside:?}, {injection:?}: over the sweep p50 {p50:?} (gate \
         {GATE_P50:?}), p99 {p99:?} (gate {GATE_P99:?}), {} events lag a full slot; per \
         phase:\n{}",
        sweep.lagged,
        sweep.report.join("\n")
    );
}

/// 120 Hz injection: one pointer event per slot at V(k) + φ.
fn assert_one_event_per_slot_meets_the_gate(rule: InputRule, beside: Beside) {
    assert_the_sweep_meets_the_gate(rule, beside, Injection::periodic(T120));
}

/// No event lags a full slot over a phase sweep, and p50 holds. p99 cannot
/// hold for every injection. Slightly faster than the refresh rate
/// (125 Hz), the pointer's phase drifts across L(k) once every 25 slots,
/// and the event that waits for its successor there carries that wait (up
/// to 8 ms) in its input→produce latency. With receipt jitter, an event
/// whose successor may land before L(k) waits the same way. Either still
/// lands on the vsync it could make.
fn assert_no_event_lags_a_full_slot(rule: InputRule, beside: Beside, injection: Injection) {
    let sweep = Sweep::run(rule, beside, injection);
    let p50 = sweep.p50();
    assert!(
        sweep.lagged == 0 && p50 <= GATE_P50,
        "{rule:?} beside {beside:?}, {injection:?}: over the sweep p50 {p50:?} (gate \
         {GATE_P50:?}), {} events lag a full slot; per phase:\n{}",
        sweep.lagged,
        sweep.report.join("\n")
    );
}

/// Pointer rates at and below the refresh rate that a phase sweep injects:
/// 60, 100, 120 and 125 Hz.
const RATES: [Duration; 4] = [T60, HZ_100, T120, HZ_125];

/// Every rate at or below the refresh rate, jittered by up to ±`jitter`,
/// under both rules, beside nothing, a content feed or an animation.
fn assert_a_jittered_pointer_never_lags_a_full_slot(jitter: Duration) {
    for every in RATES {
        for rule in [InputRule::LateLatch, InputRule::Bypass] {
            for beside in [Beside::Nothing, Beside::ContentFeed, Beside::Animation] {
                assert_no_event_lags_a_full_slot(rule, beside, Injection::jittered(every, jitter));
            }
        }
    }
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
fn a_125_hz_pointer_never_lags_a_full_slot_over_a_phase_sweep() {
    // The most common USB mouse rate, one event every 8 ms on a 120 Hz
    // display: its phase drifts 0.33 ms per slot across L(k). The event
    // just after L(k-1) rides slot k's frame, and its successor lands 8 ms
    // later, before L(k): that frame must wait for it, or the successor
    // finds slot k taken and lands one vsync late.
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        for beside in [Beside::Nothing, Beside::ContentFeed, Beside::Animation] {
            assert_no_event_lags_a_full_slot(rule, beside, Injection::periodic(HZ_125));
        }
    }
}

#[test]
fn a_pointer_below_the_refresh_rate_meets_the_latency_gate_over_a_phase_sweep() {
    // 60 Hz and 100 Hz leave a slot without an event every 2 or 6 slots.
    // The animation must still wait for L(k) there, or it takes the slot at
    // its tick and the next event rides the slot after.
    for injection in [T60, HZ_100].map(Injection::periodic) {
        for rule in [InputRule::LateLatch, InputRule::Bypass] {
            for beside in [Beside::Nothing, Beside::ContentFeed, Beside::Animation] {
                assert_the_sweep_meets_the_gate(rule, beside, injection);
            }
        }
    }
}

#[test]
fn a_jittered_pointer_never_lags_a_full_slot_over_a_phase_sweep() {
    // Receipt jitter moves events across L(k), so a successor predicted
    // just after L(k) can land just before it, and across the slot
    // boundary, which leaves some slots without an event. The successor
    // window widens by the pointer's own jitter to cover both.
    assert_a_jittered_pointer_never_lags_a_full_slot(Duration::from_micros(300));
}

#[test]
fn a_badly_jittered_pointer_never_lags_a_full_slot_over_a_phase_sweep() {
    assert_a_jittered_pointer_never_lags_a_full_slot(Duration::from_millis(1));
}

#[test]
fn a_jittered_pointer_faster_than_the_refresh_rate_never_lags_a_full_slot_over_a_phase_sweep() {
    // 240 Hz: with jitter a slot sometimes gets one event, so the next is
    // not fast. Its first event must still wait when the second may land
    // before L(k). Each frame waits for L(k) or for the last event before
    // it, so p50 over every event is not the gate's measure: the gate reads
    // the newest event (`a_fast_pointer_meets_the_latency_gate_from_its_newest_event`).
    for jitter in [Duration::from_micros(300), Duration::from_millis(1)] {
        for beside in [Beside::Nothing, Beside::ContentFeed, Beside::Animation] {
            let injection = Injection::jittered(HZ_240, jitter);
            let sweep = Sweep::run(InputRule::LateLatch, beside, injection);
            assert_eq!(
                sweep.lagged,
                0,
                "beside {beside:?}, {injection:?}: events lag a full slot; per phase:\n{}",
                sweep.report.join("\n")
            );
        }
    }
}

#[test]
fn a_pointer_that_skips_reports_produces_at_once_in_its_own_slot() {
    // A 125 Hz mouse moved slowly drops reports: here 40% of them, and each
    // other is jittered by ±0.3 ms. Its cadence is slower than the refresh
    // rate, so an event in its own free slot produces at once. Each dropped
    // report widens the pointer's jitter envelope, and with it the window
    // in which a successor may land before L(k), but holding the event for
    // one would only age it: the frame reaches the same vsync either way.
    // The p90 leaves room for events whose slot another frame took, which
    // still wait for a successor.
    let injection = Injection {
        missing: 40,
        ..Injection::jittered(HZ_125, Duration::from_micros(300))
    };
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        let sweep = Sweep::run(rule, Beside::Nothing, injection);
        let p90 = percentile(&sweep.pooled, 0.90);
        assert!(
            sweep.lagged == 0 && p90 <= SKIPPING_P90,
            "{rule:?}, {injection:?}: over the sweep p90 {p90:?} (at most {SKIPPING_P90:?}), \
             {} events lag a full slot; per phase:\n{}",
            sweep.lagged,
            sweep.report.join("\n")
        );
    }
}

#[test]
fn a_pointer_near_the_refresh_rate_produces_at_once_in_its_own_slot() {
    // 125 Hz and 120 Hz, both jittered by ±1 ms. Over the fixed sequence the
    // 125 Hz pointer's smoothed gap stays between 7/8 T and T (7.5 to 8.3
    // ms), and the 120 Hz one's straddles T (7.8 to 8.6 ms, at or over T
    // about half the time): neither falls under 7/8 T. An event's successor
    // then lands in the event's own slot before L(k) only through the
    // jitter margin, so an event that found its slot free and waited for it
    // would reach the same vsync, only older. Each produces at once, under
    // either rule.
    for every in [HZ_125, T120] {
        for rule in [InputRule::LateLatch, InputRule::Bypass] {
            let injection = Injection::jittered(every, Duration::from_millis(1));
            let sweep = Sweep::run(rule, Beside::Nothing, injection);
            let p99 = percentile(&sweep.own_slot, 0.99);
            assert!(
                sweep.lagged == 0 && p99 <= OWN_SLOT_P99,
                "{rule:?}, {injection:?}: events that found their slot free: p99 {p99:?} \
                 (at most {OWN_SLOT_P99:?}), {} events lag a full slot; per phase:\n{}",
                sweep.lagged,
                sweep.report.join("\n")
            );
        }
    }
}

#[test]
fn a_pointer_slower_than_half_the_refresh_rate_never_lags_a_full_slot_over_a_phase_sweep() {
    // 50 and 40 Hz, jittered by ±0.3 ms: 2 to 3 slots between events, more
    // than the two slots an event keeps the pointer active. Beside an
    // animation, only the cadence then paces the slot of the next event at
    // L(k); unpaced, the animation takes it at its tick and every event
    // lands one vsync late. So the first gap seeds the cadence whatever its
    // length, although it is longer than two periods.
    for every in [Duration::from_millis(20), Duration::from_millis(25)] {
        for rule in [InputRule::LateLatch, InputRule::Bypass] {
            for beside in [Beside::Nothing, Beside::ContentFeed, Beside::Animation] {
                let injection = Injection::jittered(every, Duration::from_micros(300));
                assert_no_event_lags_a_full_slot(rule, beside, injection);
            }
        }
    }
}

#[test]
fn a_slow_pointer_that_speeds_up_does_not_lock_one_slot_behind() {
    // A 60 Hz pointer (every other slot at V(k) + 2 ms) until slot 40, whose
    // slot a key press takes first, then 120 Hz. Its cadence says the next
    // event is 2 periods away, but a successor is never predicted later
    // than one: slot 41's frame waits for the event at V(41) + 2 ms, the
    // first at the new rate, and both land on V(42). The change of rate
    // widens the jitter envelope, so for a few slots each frame waits for
    // L(k); once it decays, each produces at its event.
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        let mut sim = Sim::steady(300);
        sim.sched.set_input_rule(rule);
        sim.work = WORK;
        let phase = Duration::from_millis(2);
        for k in (20..=40).step_by(2).chain(41..80) {
            let at = sim.vsync(k) + phase;
            sim.pointer(at);
        }
        let key = sim.vsync(40) + Duration::from_micros(1_500);
        sim.key(key);
        let end = sim.vsync(100);
        sim.run_until(end);
        assert_eq!(frame_in(&sim, 40).at, key, "{rule:?}");
        let first = sim.vsync(40) + phase;
        assert_eq!(
            taking_frame(&sim, first).info.target,
            sim.vsync(42),
            "{rule:?}"
        );
        for k in 41..80 {
            let at = sim.vsync(k) + phase;
            let frame = taking_frame(&sim, at);
            assert_eq!(frame.info.target, sim.vsync(k + 1), "{rule:?}, slot {k}");
            if k >= 60 {
                assert_eq!(frame.at, at, "{rule:?}, slot {k}");
            }
        }
    }
}

#[test]
fn a_pointer_that_resumes_after_a_pause_does_not_lock_one_slot_behind() {
    // Beside an animation the pointer pauses from slot 40 to 80, so slot
    // 80's animation takes its tick and the event at V(80) + 2 ms rides
    // slot 81's frame. A gap of 40 slots is a pause, so the cadence starts
    // over and predicts the successor one period later: slot 81's frame
    // waits for the event at V(81) + 2 ms and takes both.
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        let mut sim = Sim::steady(300);
        sim.sched.set_input_rule(rule);
        sim.work = WORK;
        sim.animate_forever();
        let phase = Duration::from_millis(2);
        for k in (20..40).chain(80..120) {
            let at = sim.vsync(k) + phase;
            sim.pointer(at);
        }
        let end = sim.vsync(140);
        sim.run_until(end);
        let frame = frame_in(&sim, 80);
        assert_eq!(frame.at, sim.vsync(80), "{rule:?}");
        assert_eq!(frame.info.kind, FrameKind::Animation, "{rule:?}");
        for k in 81..120 {
            let frame = frame_in(&sim, k);
            assert_eq!(frame.at, sim.vsync(k) + phase, "{rule:?}, slot {k}");
            assert_eq!(frame.info.target, sim.vsync(k + 1), "{rule:?}, slot {k}");
        }
    }
}

#[test]
fn a_pointer_event_before_the_latch_point_rides_the_animation_frame() {
    // A live chart under a crosshair: while the pointer is active the
    // animation's frame waits for L(k), so the pointer event at V(k) + 2 ms
    // produces at once and the same frame fires the animation. One frame
    // per slot, at the event.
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
    // The two slots after the last event still wait for L(k), for an event
    // that could come (a pointer below the refresh rate skips slots).
    for k in [100, 101] {
        let frame = frame_in(&sim, k);
        assert_eq!(frame.at, warm_latch(&sim, k), "slot {k}");
        assert_eq!(frame.info.kind, FrameKind::Animation, "slot {k}");
    }
    // Two quiet slots later, the animation is back at its tick.
    for k in 102..160 {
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
