//! T0 at every native rate (the native-rate contract, ADR-047 as amended
//! on 2026-09-25). The mean produce period is T ± 1.2% of T at
//! c ∈ {0.12T, 0.36T, 0.72T}, with one frame per slot and 0 parks, for T at
//! 60, 120, 144, 165 and 240 Hz. The link misbehaves in proportion to T:
//! ±0.6% of T timestamp jitter, callbacks up to 12% of T late, every 13th
//! 36% of T later still, and every 29th vsync skipped. At 120 Hz the scaled
//! parameters match `t0_period` within 1 ns. Pipelining is off, as in the
//! window task (loop-input decision 4).

mod common;

use std::time::{Duration, Instant};

use common::{Frame, Sim, T60, T120};
use kui_frame::{LATCH_RESERVE, LinkScript, SchedulerConfig, StageBudgets};

const RATES_HZ: [u64; 5] = [60, 120, 144, 165, 240];

fn period_of(hz: u64) -> Duration {
    Duration::from_nanos(1_000_000_000 / hz)
}

/// The T0 link at `period`, its misbehaviour scaled from the 120 Hz script.
fn scaled_script(period: Duration, vsyncs: u64, seed: u64) -> LinkScript {
    let v0 = Instant::now() + Duration::from_millis(100);
    LinkScript {
        timestamp_jitter: period * 6 / 1000,
        max_callback_delay: period * 12 / 100,
        late_by: period * 36 / 100,
        ..LinkScript::jittered(v0, period, vsyncs, seed)
    }
}

fn mean_period(frames: &[Frame]) -> Duration {
    let first = frames.first().expect("frames").at;
    let last = frames.last().expect("frames").at;
    (last - first) / u32::try_from(frames.len() - 1).unwrap()
}

fn run(hz: u64, work_per_mille: u32, seed: u64) {
    let period = period_of(hz);
    let config = SchedulerConfig {
        pipelining: false,
        ..SchedulerConfig::for_period(period)
    };
    let mut sim = Sim::new(scaled_script(period, 1_200, seed), config);
    sim.work = period * work_per_mille / 1000;
    sim.animate_forever();
    let end = sim.vsync(1_190);
    sim.run_until(end);
    let steady = sim.published_between(sim.vsync(20), sim.vsync(1_180));
    let mean = mean_period(&steady);
    let tolerance = period * 12 / 1000;
    assert!(
        mean.abs_diff(period) <= tolerance,
        "{hz} Hz, c = {:?}: mean period {mean:?}, want {period:?} ± {tolerance:?}",
        sim.work
    );
    let per_slot = sim.published_per_slot();
    for slot in 20..1_180 {
        assert_eq!(
            per_slot.get(&slot),
            Some(&1),
            "{hz} Hz: published frames in slot {slot}"
        );
    }
    assert_eq!(sim.parks, 0, "{hz} Hz");
}

#[test]
fn mean_period_is_t_at_every_native_rate() {
    let mut seed = 100;
    for hz in RATES_HZ {
        for work_per_mille in [120, 360, 720] {
            seed += 1;
            run(hz, work_per_mille, seed);
        }
    }
}

#[test]
fn a_skipped_tick_at_240_hz_gets_only_a_native_quarter_period_of_grace() {
    let period = period_of(240);
    let v0 = Instant::now() + Duration::from_millis(100);
    let script = LinkScript {
        timestamp_jitter: period * 6 / 1000,
        skip_every: 29,
        seed: 240,
        ..LinkScript::steady(v0, period, 100)
    };
    let mut sim = Sim::new(
        script,
        SchedulerConfig {
            pipelining: false,
            ..SchedulerConfig::for_period(period)
        },
    );
    sim.work = period * 12 / 100;
    sim.animate_forever();
    sim.run_until(sim.vsync(95));

    // LinkScript counts skipped callbacks from one: V(28), V(57), V(86).
    // Without each tick, the previous timestamp anchors the fallback timer,
    // so its timestamp jitter is the entire tolerance on the native T/4.
    for slot in [28, 57, 86] {
        let frames = sim.published_between(sim.vsync(slot), sim.vsync(slot + 1));
        assert_eq!(frames.len(), 1, "slot {slot}");
        let delay = frames[0].at - sim.vsync(slot);
        assert!(
            delay <= period / 4 + script.timestamp_jitter,
            "slot {slot}: fallback delay {delay:?} exceeds native T/4 + jitter"
        );
    }
    assert!(sim.published_per_slot().values().all(|count| *count == 1));
    assert_eq!(sim.parks, 0);
}

/// S-02: a 120 Hz display whose link the OS runs at 60 Hz (Low Power Mode,
/// a thermal cap). Frames pace on the 60 Hz cadence, one per slot, while
/// the budgets stay the native period's: 2.0 / 2.0 / 2.5 ms.
#[test]
fn an_underclocked_link_keeps_the_native_budgets() {
    let v0 = Instant::now() + Duration::from_millis(100);
    let script = LinkScript {
        native_period: Some(T120),
        ..LinkScript::steady(v0, T60, 200)
    };
    let config = SchedulerConfig {
        pipelining: false,
        ..SchedulerConfig::for_period(T120)
    };
    let mut sim = Sim::new(script, config);
    sim.work = Duration::from_millis(1);
    sim.animate_forever();
    sim.run_until(sim.vsync(190));
    let steady = sim.published_between(sim.vsync(20), sim.vsync(180));
    assert!(!steady.is_empty());
    for frame in &steady {
        assert_eq!(frame.info.period, T60);
        assert_eq!(frame.info.native_period, T120);
        assert_eq!(frame.budget, Duration::from_millis(2));
    }
    assert_eq!(sim.sched.config().period, T120);
    assert_eq!(
        sim.sched.budgets(),
        StageBudgets::for_period(T120, LATCH_RESERVE)
    );
    let per_slot = sim.published_per_slot();
    for slot in 20..180 {
        assert_eq!(per_slot.get(&slot), Some(&1), "slot {slot}");
    }
    assert_eq!(sim.parks, 0);
}
