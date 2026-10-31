//! HEAD pacing regression net: cadence onset, pauses and irregular reports
//! beside an animation. Exact T0 pins are deliberate measurement fences,
//! not hardware latency gates. Print the table with `-- --nocapture`.

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{
    ControlFlow, Decision, FrameKind, FrameScheduler, HANDOFF_AND_ACQUIRE, InputRule,
    LATCH_RESERVE, LinkTick, SchedulerConfig, SchedulerEvent, latch_point, latch_reserve,
};

const WORK: Duration = Duration::from_millis(1);
const COST_SEED: u64 = 0x4c32_5f63_6f73_7473;

fn measured(rule: InputRule) -> FrameScheduler {
    let mut sched = FrameScheduler::new(SchedulerConfig::for_period(T120));
    sched.set_input_rule(rule);
    for _ in 0..8 {
        sched.observe(SchedulerEvent::StageCosts {
            u: WORK,
            r: Duration::ZERO,
            g: Duration::ZERO,
        });
    }
    sched
}

fn tick(at: Instant) -> SchedulerEvent {
    SchedulerEvent::Link(LinkTick {
        timestamp: at,
        target: at + T120,
        period: T120,
        native_period: T120,
    })
}

fn latch(at: Instant) -> Instant {
    at + T120 - (WORK + latch_reserve(LATCH_RESERVE))
}

fn publish(sched: &mut FrameScheduler, at: Instant, id: u64) {
    assert!(matches!(sched.step(at), Decision::Produce(_)));
    sched.observe(SchedulerEvent::Completed {
        published: Some(id),
    });
    sched.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
}

#[test]
fn r1_speed_up_receipt_rides_the_current_animation_slot() {
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        let mut s = measured(rule);
        let v = Instant::now();
        assert!(matches!(s.step(v), Decision::Produce(_)));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        for (id, ms) in [(2, 6), (3, 26)] {
            let receipt = v + Duration::from_millis(ms);
            let slot = u32::try_from(ms * 1_000_000 / 8_333_333).unwrap();
            s.observe(tick(v + T120 * slot));
            s.observe(SchedulerEvent::Input {
                at: receipt,
                received: receipt,
                pointer: true,
            });
            let at = match s.step(receipt) {
                Decision::WaitUntil(at) => at,
                Decision::Produce(_) => {
                    s.observe(SchedulerEvent::Completed {
                        published: Some(id),
                    });
                    continue;
                }
                Decision::Idle => panic!("pending receipt parked"),
            };
            assert!(matches!(s.step(at), Decision::Produce(_)));
            s.observe(SchedulerEvent::Completed {
                published: Some(id),
            });
        }
        s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        let begin4 = v + T120 * 4;
        s.observe(tick(begin4));
        assert_eq!(
            s.step(begin4),
            Decision::WaitUntil(latch(begin4)),
            "{rule:?}"
        );
        let receipt = begin4 + WORK;
        s.observe(SchedulerEvent::Input {
            at: receipt,
            received: receipt,
            pointer: true,
        });
        let Decision::Produce(frame) = s.step(receipt) else {
            panic!("{rule:?}: receipt must produce at once")
        };
        assert_eq!(frame.info.target, v + T120 * 5, "{rule:?}");
    }
}

#[test]
fn the_third_receipt_after_a_pause_rides_the_current_animation_slot() {
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        // Include the literal brief offsets and the lens's original traces,
        // whose base is V(60)+2 ms before adding [0,20,36], etc.
        for offsets in [
            [2, 20, 36],
            [0, 40, 68],
            [0, 24, 40],
            [2, 22, 38],
            [2, 42, 70],
            [2, 26, 42],
        ] {
            let mut sim = Sim::steady(100);
            sim.sched.set_input_rule(rule);
            sim.animate_forever();
            let base = sim.vsync(60);
            for ms in offsets {
                sim.pointer(base + Duration::from_millis(ms));
            }
            sim.run_until(sim.vsync(90));
            let receipt = base + Duration::from_millis(offsets[2]);
            let frame = sim.frames.iter().find(|f| f.at >= receipt).unwrap();
            let delay = if offsets == [0, 24, 40] {
                // This literal variant lands after L(64), unlike the lens
                // trace's +2 ms phase; HEAD waits until L(65).
                Duration::from_nanos(7_199_998)
            } else {
                Duration::ZERO
            };
            assert_eq!(frame.at - receipt, delay, "{rule:?}, {offsets:?}");
            let slot = u64::try_from(sim.physical_slot(receipt)).unwrap();
            assert_eq!(
                frame.info.target,
                sim.vsync(slot + if delay.is_zero() { 1 } else { 2 })
            );
        }
    }
}

/// Mutation blocking 1: retain the public sequence, omitting the original
/// private assertion that only the rejected narrow pacing window satisfies.
#[test]
fn registrations_cannot_pull_a_successor_wait_ahead_of_its_latch() {
    for rule in [InputRule::LateLatch, InputRule::Bypass] {
        let mut s = measured(rule);
        let v = Instant::now();
        publish(&mut s, v, 1);
        s.observe(SchedulerEvent::Input {
            at: v + WORK,
            received: v + WORK,
            pointer: true,
        });
        for slot in 1..=2 {
            let begin = v + T120 * slot;
            s.observe(tick(begin));
            assert_eq!(s.step(begin), Decision::WaitUntil(latch(begin)), "{rule:?}");
            publish(&mut s, latch(begin), u64::from(slot + 1));
        }
        s.observe(tick(v + T120 * 3));
        publish(&mut s, v + T120 * 3, 4);
        let report = v + T120 * 3 + Duration::from_millis(2);
        s.observe(SchedulerEvent::Input {
            at: report,
            received: report,
            pointer: true,
        });
        let begin4 = v + T120 * 4;
        assert_eq!(
            s.step(report),
            Decision::WaitUntil(latch(begin4)),
            "{rule:?}"
        );
        s.observe(tick(begin4));
        assert_eq!(
            s.step(begin4),
            Decision::WaitUntil(latch(begin4)),
            "{rule:?}"
        );
    }
}

#[test]
fn a_parked_registration_cannot_pull_a_late_latching_pointer_ahead_of_its_latch() {
    let mut s = measured(InputRule::LateLatch);
    let v = Instant::now();
    assert!(matches!(s.step(v), Decision::Produce(_)));
    s.observe(SchedulerEvent::Completed { published: Some(1) });
    s.observe(tick(v + T120));
    let first = v + T120 + WORK;
    s.observe(SchedulerEvent::Input {
        at: first,
        received: first,
        pointer: true,
    });
    assert!(matches!(s.step(first), Decision::Produce(_)));
    s.observe(SchedulerEvent::Completed { published: Some(2) });
    s.observe(SchedulerEvent::Input {
        at: v + T120 + Duration::from_millis(3),
        received: v + T120 + Duration::from_millis(3),
        pointer: true,
    });
    let begin2 = v + T120 * 2;
    s.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(
        begin2,
    )));
    s.observe(tick(begin2));
    assert_eq!(s.step(begin2), Decision::WaitUntil(latch(begin2)));
}

struct Lcg(u64);
impl Lcg {
    fn draw(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn unit(&mut self) -> f64 {
        f64::from(u32::try_from(self.draw() % 1_000_000).unwrap()) / 1_000_000.0
    }
}

#[derive(Clone, Copy, Debug)]
enum Trace {
    Onset,
    Missing60,
    Missing75,
    Grid30,
    Missing20,
    LogUniform,
    SpeedUp,
}
impl Trace {
    fn end(self) -> u32 {
        match self {
            Self::Onset => 900,
            Self::Missing60 | Self::Missing75 | Self::Missing20 => 420,
            _ => 700,
        }
    }

    fn events(self, from: Instant, to: Instant, phase: u64) -> Vec<Instant> {
        let (seed, missing, grid) = match self {
            Self::Missing60 => (0x9e37_79b9_7f4a_7c15, 60, 8),
            Self::Missing75 => (0x9e37_79b9_7f4a_7c15, 75, 8),
            Self::Missing20 => (0x9e37_79b9_7f4a_7c15, 25, 20),
            Self::Onset => (51 + phase, 0, 0),
            Self::Grid30 => (81 + phase, 0, 0),
            Self::LogUniform => (61 + phase, 0, 0),
            Self::SpeedUp => (11 + phase, 0, 0),
        };
        let mut rng = Lcg(seed);
        let mut at = from;
        let mut events = Vec::new();
        let mut index = 0;
        while at < to {
            if missing == 0 || rng.draw() % 100 >= missing {
                let jittered = if matches!(self, Self::LogUniform) {
                    at
                } else {
                    at + Duration::from_nanos(rng.draw() % 600_001) - Duration::from_micros(300)
                };
                events.push(jittered);
            }
            let gap = match self {
                Self::Onset => match index % 27 {
                    0 => 40,
                    1 => 28,
                    2 => 18,
                    3 => 12,
                    4 => 9,
                    26 => 200,
                    _ => 8,
                },
                Self::Grid30 => {
                    let mut reports = 1;
                    while rng.draw() % 1_000_000 > 300_000 {
                        reports += 1;
                    }
                    8 * reports
                }
                Self::LogUniform => {
                    let millis = 4.0 * 15.0_f64.powf(rng.unit());
                    // Pin the audit's deterministic log-uniform generator.
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let nanos = (millis * 1e6) as u64;
                    at += Duration::from_nanos(nanos);
                    index += 1;
                    continue;
                }
                Self::SpeedUp => match index % 150 {
                    0..=24 => 25,
                    25..=64 => 8,
                    65..=124 => 4,
                    _ => 25,
                },
                _ => grid,
            };
            at += Duration::from_millis(gap);
            index += 1;
        }
        events
    }
}

/// Exact measurements: events, lagged, compositor misses, produce p50/p99 ns,
/// registration-only frames produced at L(k).
#[derive(Debug, PartialEq, Eq)]
struct Pin(usize, usize, usize, u128, u128, usize);

fn sweep(trace: Trace, rule: InputRule, variable: bool) -> Pin {
    let mut delays = Vec::new();
    let (mut lagged, mut misses, mut paced) = (0, 0, 0);
    for phase in 0..34 {
        let mut sim = Sim::steady(u64::from(trace.end() + 80));
        sim.sched = FrameScheduler::new(SchedulerConfig {
            pipelining: false,
            ..sim.sched.config()
        });
        sim.sched.set_input_rule(rule);
        sim.animate_forever();
        if variable {
            sim.vary_work(COST_SEED);
        }
        let events = trace.events(
            sim.vsync(20) + Duration::from_micros(phase * 250),
            sim.vsync(u64::from(trace.end())),
            phase,
        );
        for &at in &events {
            sim.pointer(at);
        }
        sim.run_until(sim.vsync(u64::from(trace.end() + 20)));
        assert_eq!(sim.parks, 0);
        assert!(sim.published_per_slot().values().all(|n| *n == 1));
        for frame in sim.published_between(sim.vsync(40), sim.vsync(u64::from(trace.end()))) {
            let target = sim.vsync(u64::try_from(sim.physical_slot(frame.at) + 1).unwrap());
            misses +=
                usize::from(frame.at + frame.work + HANDOFF_AND_ACQUIRE > target - LATCH_RESERVE);
            let expected_latch = latch_point(
                frame.info.begin,
                frame.info.begin + frame.info.period,
                frame.serial_estimate,
                latch_reserve(LATCH_RESERVE),
            );
            paced +=
                usize::from(frame.info.kind == FrameKind::Animation && frame.at == expected_latch);
        }
        for at in events
            .into_iter()
            .filter(|at| *at >= sim.vsync(40) && *at < sim.vsync(u64::from(trace.end())))
        {
            let frame = &sim.frames[sim.frames.partition_point(|f| f.at < at)];
            let slot = u64::try_from(sim.physical_slot(at)).unwrap();
            let latest = if at < latch(sim.vsync(slot)) {
                sim.vsync(slot + 1)
            } else {
                sim.vsync(slot + 2)
            };
            lagged += usize::from(frame.info.target > latest);
            delays.push(frame.at - at);
        }
    }
    delays.sort_unstable();
    let percentile = |p: usize| delays[(p * delays.len()).div_ceil(100) - 1].as_nanos();
    Pin(
        delays.len(),
        lagged,
        misses,
        percentile(50),
        percentile(99),
        paced,
    )
}

#[test]
fn irregular_animation_pacing_pins() {
    let mut failures = Vec::new();
    for trace in [
        Trace::Onset,
        Trace::Missing60,
        Trace::Missing75,
        Trace::Grid30,
        Trace::Missing20,
        Trace::LogUniform,
        Trace::SpeedUp,
    ] {
        for rule in [InputRule::LateLatch, InputRule::Bypass] {
            for variable in [false, true] {
                let actual = sweep(trace, rule, variable);
                println!("PACING_PIN {trace:?} {rule:?} {variable}: {actual:?}");
                let expected = expected_pin(trace, rule, variable);
                if actual != expected {
                    failures.push(format!(
                        "{trace:?} {rule:?} variable={variable}: {actual:?} != {expected:?}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "lag pins:\n{}", failures.join("\n"));
}

// HEAD at 35aa8988. Updating these requires an explicit pacing/model decision.
fn expected_pin(trace: Trace, rule: InputRule, variable: bool) -> Pin {
    match (trace, rule, variable) {
        (Trace::Onset, InputRule::LateLatch, false) => Pin(13_947, 678, 0, 0, 12_788_456, 3078),
        (Trace::Onset, InputRule::LateLatch, true) => Pin(13_947, 2233, 261, 0, 11_600_290, 3087),
        (Trace::Onset, InputRule::Bypass, false) => Pin(13_947, 678, 0, 0, 12_788_456, 3078),
        (Trace::Onset, InputRule::Bypass, true) => Pin(13_947, 2233, 257, 0, 11_600_290, 3087),
        (Trace::Missing60, InputRule::LateLatch, false) => Pin(5406, 542, 0, 0, 13_202_044, 5631),
        (Trace::Missing60, InputRule::LateLatch, true) => {
            Pin(5406, 1116, 235, 916_422, 12_150_132, 5611)
        }
        (Trace::Missing60, InputRule::Bypass, false) => Pin(5406, 542, 0, 0, 13_166_640, 5631),
        (Trace::Missing60, InputRule::Bypass, true) => {
            Pin(5406, 1116, 235, 796_670, 12_108_540, 5611)
        }
        (Trace::Missing75, InputRule::LateLatch, false) => {
            Pin(2618, 587, 0, 987_965, 13_616_880, 5753)
        }
        (Trace::Missing75, InputRule::LateLatch, true) => {
            Pin(2618, 818, 212, 2_388_552, 12_616_880, 5737)
        }
        (Trace::Missing75, InputRule::Bypass, false) => {
            Pin(2618, 587, 0, 978_522, 13_607_272, 5753)
        }
        (Trace::Missing75, InputRule::Bypass, true) => {
            Pin(2618, 818, 212, 2_372_363, 12_607_272, 5737)
        }
        (Trace::Grid30, InputRule::LateLatch, false) => Pin(7048, 1149, 0, 0, 13_496_778, 10_631),
        (Trace::Grid30, InputRule::LateLatch, true) => {
            Pin(7048, 1895, 385, 1_941_789, 12_457_654, 10_569)
        }
        (Trace::Grid30, InputRule::Bypass, false) => Pin(7048, 1149, 0, 0, 13_453_628, 10_631),
        (Trace::Grid30, InputRule::Bypass, true) => {
            Pin(7048, 1895, 385, 1_879_965, 12_390_315, 10_569)
        }
        (Trace::Missing20, InputRule::LateLatch, false) => Pin(3814, 488, 0, 0, 13_557_213, 6717),
        (Trace::Missing20, InputRule::LateLatch, true) => {
            Pin(3814, 912, 179, 1_066_781, 12_557_213, 6714)
        }
        (Trace::Missing20, InputRule::Bypass, false) => Pin(3814, 488, 0, 0, 13_557_213, 6717),
        (Trace::Missing20, InputRule::Bypass, true) => {
            Pin(3814, 912, 179, 1_066_781, 12_557_213, 6714)
        }
        (Trace::LogUniform, InputRule::LateLatch, false) => {
            Pin(9068, 1445, 0, 536_648, 13_379_659, 10_696)
        }
        (Trace::LogUniform, InputRule::LateLatch, true) => {
            Pin(9068, 2426, 377, 2_718_996, 12_398_446, 10_639)
        }
        (Trace::LogUniform, InputRule::Bypass, false) => {
            Pin(9068, 1481, 0, 16_282, 13_280_678, 10_674)
        }
        (Trace::LogUniform, InputRule::Bypass, true) => {
            Pin(9068, 2452, 374, 2_369_009, 12_289_440, 10_623)
        }
        (Trace::SpeedUp, InputRule::LateLatch, false) => {
            Pin(15_402, 172, 0, 1_127_152, 8_758_155, 10_178)
        }
        (Trace::SpeedUp, InputRule::LateLatch, true) => {
            Pin(15_402, 2174, 456, 1_937_393, 8_320_765, 10_185)
        }
        (Trace::SpeedUp, InputRule::Bypass, false) => Pin(15_402, 2249, 0, 0, 8_749_481, 10_137),
        (Trace::SpeedUp, InputRule::Bypass, true) => {
            Pin(15_402, 4116, 365, 1_069_025, 8_375_712, 10_146)
        }
    }
}
