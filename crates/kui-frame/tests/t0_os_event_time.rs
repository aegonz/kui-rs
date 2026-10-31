//! T0: input stamped with the OS event time is scheduled on its receive
//! time. The host stamps each input with the time the OS saw it, which
//! precedes the main thread's receipt by AppKit's dispatch delay, or by a
//! stall of the main thread, and passes both to the scheduler: the OS time
//! (`SchedulerEvent::Input::at`) for latency attribution only, the receipt
//! (`received`) for every scheduling decision. Fed the same receipts, the
//! scheduler produces the same frames whatever the OS times are.
//!
//! The property tests run each scripted host under each input rule with OS
//! times equal to the receipts, then with every OS time earlier by a lead
//! (AppKit's dispatch delay, a lead past the stage costs and the latch
//! reserve, stalls of about and of more than a period), then with the lead
//! varying from input to input, and require the same schedule each time:
//! every frame's produce time, slot labels and publish, and the loop's
//! parks and waits. The example tests pin what the receipt gives where the
//! OS time once moved a frame. The input-latency span still starts at the
//! OS time (kui's `HeadlessLoop` and `loop_t0_integration` tests).

mod common;

use std::time::{Duration, Instant};

use common::{Sim, T120};
use kui_frame::{FrameInfo, InputRule, LinkScript, SchedulerConfig, SchedulerEvent};

const WORK: Duration = Duration::from_millis(1);
/// How long before its receipt the OS saw an input: AppKit's dispatch
/// delay (0.2 and 0.7 ms); 2.9 ms, more than `WORK` and the latch reserve
/// (2.8 ms here), so a successor due a period after the OS time could land
/// before L(k) where one due a period after the receipt could not; and
/// main-thread stalls just under a period (8 ms) and past one (9.5 ms).
const OS_LEADS: [Duration; 5] = [
    Duration::from_micros(200),
    Duration::from_micros(700),
    Duration::from_micros(2_900),
    Duration::from_millis(8),
    Duration::from_micros(9_500),
];
const RULES: [InputRule; 2] = [InputRule::LateLatch, InputRule::Bypass];
/// A receipt 0.5 ms after a vsync.
const RECEIVED_AFTER_VSYNC: Duration = Duration::from_micros(500);
/// AppKit's dispatch delay in the example tests (estimate).
const DISPATCH_DELAY: Duration = Duration::from_micros(700);
const K: u64 = 40;

/// What the host feeds the scheduler for input the OS saw at `at` and the
/// main thread received at `received`.
fn input(at: Instant, received: Instant, pointer: bool) -> SchedulerEvent {
    SchedulerEvent::Input {
        at,
        received,
        pointer,
    }
}

/// How far each input's OS time precedes its receipt.
#[derive(Clone, Copy, Debug)]
enum Lead {
    /// Every input by the same lead.
    Each(Duration),
    /// The n-th input by `OS_LEADS[n % 5]`: dispatch delays and stalls
    /// mixed in one stream.
    Varying,
}

impl Lead {
    const fn of(self, n: usize) -> Duration {
        match self {
            Self::Each(lead) => lead,
            Self::Varying => OS_LEADS[n % OS_LEADS.len()],
        }
    }
}

/// A 120 Hz host with a perfect link whose inputs the OS saw `lead` before
/// the main thread received them. The scheduler takes each input at its
/// receipt (later while a frame's work runs).
struct Host {
    sim: Sim,
    lead: Lead,
    /// Every input's receipt, in script order.
    receipts: Vec<Instant>,
}

impl Host {
    /// `vsyncs` vsyncs from `v0`, under `rule`, each frame costing `WORK`.
    fn new(v0: Instant, vsyncs: u64, rule: InputRule, lead: Lead) -> Self {
        let mut sim = Sim::new(
            LinkScript::steady(v0, T120, vsyncs),
            SchedulerConfig::for_period(T120),
        );
        sim.sched.set_input_rule(rule);
        sim.work = WORK;
        Self {
            sim,
            lead,
            receipts: Vec::new(),
        }
    }

    /// A host for the example tests: 80 vsyncs from now.
    fn example(rule: InputRule, lead: Duration) -> Self {
        Self::new(
            Instant::now() + Duration::from_millis(100),
            80,
            rule,
            Lead::Each(lead),
        )
    }

    fn vsync(&self, k: u64) -> Instant {
        self.sim.vsync(k)
    }

    fn receive(&mut self, received: Instant, pointer: bool) {
        let at = received - self.lead.of(self.receipts.len());
        self.sim.at(received, input(at, received, pointer));
        self.receipts.push(received);
    }

    fn pointer(&mut self, received: Instant) {
        self.receive(received, true);
    }

    fn key(&mut self, received: Instant) {
        self.receive(received, false);
    }

    /// Keys in slots 1-16 fill the stage estimator with `WORK` (as
    /// `t0_input_rule.rs` warms it); quiet from slot 17 on.
    fn warm(&mut self) {
        for k in 1..=16 {
            self.key(self.vsync(k) + Duration::from_millis(1));
        }
    }

    /// The produce time of the first published frame at or after each
    /// receipt: the frame that takes the input.
    fn taking_frames(&self) -> Vec<Option<Instant>> {
        self.receipts
            .iter()
            .map(|received| {
                self.sim
                    .frames
                    .iter()
                    .find(|f| f.published && f.at >= *received)
                    .map(|f| f.at)
            })
            .collect()
    }

    fn taking_frame(&self, received: Instant) -> common::Frame {
        *self
            .sim
            .frames
            .iter()
            .find(|f| f.published && f.at >= received)
            .expect("a frame takes the input")
    }

    /// The one published frame produced in physical slot `slot`.
    fn frame_in(&self, slot: u64) -> common::Frame {
        let slot = i64::try_from(slot).unwrap();
        let frames: Vec<_> = self
            .sim
            .frames
            .iter()
            .filter(|f| f.published && self.sim.physical_slot(f.at) == slot)
            .copied()
            .collect();
        assert_eq!(frames.len(), 1, "published frames in slot {slot}");
        frames[0]
    }
}

/// What the scheduler made of a run: every frame (its produce time, slot
/// labels and publish), and the loop's parks and waits.
#[derive(Debug, PartialEq)]
struct Schedule {
    frames: Vec<(Instant, FrameInfo, bool)>,
    parks: u64,
    waits: u64,
}

impl Schedule {
    fn of(sim: &Sim) -> Self {
        Self {
            frames: sim
                .frames
                .iter()
                .map(|f| (f.at, f.info, f.published))
                .collect(),
            parks: sim.parks,
            waits: sim.waits,
        }
    }
}

/// One run of a script: its schedule, and the frame that took each input.
struct Run {
    schedule: Schedule,
    taken: Vec<Option<Instant>>,
}

fn run(script: &dyn Fn(&mut Host), v0: Instant, vsyncs: u64, rule: InputRule, lead: Lead) -> Run {
    let mut host = Host::new(v0, vsyncs, rule, lead);
    script(&mut host);
    Run {
        schedule: Schedule::of(&host.sim),
        taken: host.taking_frames(),
    }
}

/// How the run with OS times differs from the run with receipts.
fn describe(receipts: &Run, os: &Run) -> String {
    let (mut later, mut earlier, mut worst) = (0, 0, Duration::ZERO);
    for (by_receipt, by_os) in receipts.taken.iter().zip(&os.taken) {
        if let (Some(by_receipt), Some(by_os)) = (by_receipt, by_os) {
            if by_os > by_receipt {
                later += 1;
                worst = worst.max(*by_os - *by_receipt);
            } else if by_os < by_receipt {
                earlier += 1;
            }
        }
    }
    let (r, o) = (&receipts.schedule, &os.schedule);
    format!(
        "{later} of {} inputs taken later (worst +{worst:?}), {earlier} earlier; \
         {} frames against {}; parks {} against {}; waits {} against {}",
        receipts.taken.len(),
        o.frames.len(),
        r.frames.len(),
        o.parks,
        r.parks,
        o.waits,
        r.waits,
    )
}

/// Run `script` (on a link of `vsyncs` vsyncs) under each input rule with
/// OS times equal to the receipts, then with each lead, and describe every
/// run whose schedule differs from the receipts' run.
fn os_time_changes(name: &str, vsyncs: u64, script: &dyn Fn(&mut Host)) -> Vec<String> {
    let v0 = Instant::now() + Duration::from_millis(100);
    let leads = OS_LEADS.map(Lead::Each).into_iter().chain([Lead::Varying]);
    let mut changes = Vec::new();
    for rule in RULES {
        let receipts = run(script, v0, vsyncs, rule, Lead::Each(Duration::ZERO));
        for lead in leads.clone() {
            let os = run(script, v0, vsyncs, rule, lead);
            if os.schedule != receipts.schedule {
                changes.push(format!(
                    "{name}, {rule:?}, OS time {lead:?}: {}",
                    describe(&receipts, &os)
                ));
            }
        }
    }
    changes
}

fn assert_unchanged(changes: &[String]) {
    assert!(
        changes.is_empty(),
        "the OS time moved frames:\n{}",
        changes.join("\n")
    );
}

#[test]
fn registration_pacing_beside_an_animation_ignores_the_os_time() {
    let mut changes = Vec::new();
    for every in [2, 3, 4] {
        changes.extend(os_time_changes(
            &format!("a pointer every {every} slots beside an animation"),
            400,
            &|host| {
                host.sim.animate_forever();
                let mut k = 40;
                while k < 300 {
                    host.pointer(host.vsync(k) + RECEIVED_AFTER_VSYNC);
                    k += every;
                }
                host.sim.run_until(host.vsync(320));
            },
        ));
    }
    assert_unchanged(&changes);
}

#[test]
fn a_pointer_after_a_taken_slot_ignores_the_os_time() {
    // A key takes slot K - 1. The pointer is received in that slot after the
    // key's frame (2.3 ms before V(K)), or in slot K.
    let mut changes = Vec::new();
    for (label, offset_us) in [
        ("2.3 ms before V(K)", -2_300_i64),
        ("0.1 ms after V(K)", 100),
        ("0.5 ms after V(K)", 500),
        ("3 ms after V(K)", 3_000),
    ] {
        changes.extend(os_time_changes(
            &format!("a key in slot K - 1, a pointer received {label}"),
            80,
            &|host| {
                host.warm();
                host.key(host.vsync(K - 1) + RECEIVED_AFTER_VSYNC);
                let offset = Duration::from_micros(offset_us.unsigned_abs());
                let vsync = host.vsync(K);
                host.pointer(if offset_us < 0 {
                    vsync - offset
                } else {
                    vsync + offset
                });
                host.sim.run_until(host.vsync(K + 3));
            },
        ));
    }
    assert_unchanged(&changes);
}

#[test]
fn a_stalled_delivery_with_a_slow_cadence_ignores_the_os_time() {
    // A pointer every 4 slots, then one in slot K.
    assert_unchanged(&os_time_changes("a pointer every 4 slots", 80, &|host| {
        host.warm();
        for k in (20..=K).step_by(4) {
            host.pointer(host.vsync(k) + RECEIVED_AFTER_VSYNC);
        }
        host.sim.run_until(host.vsync(K + 3));
    }));
}

#[test]
fn a_refresh_rate_pointer_after_a_slot_start_key_frame_ignores_the_os_time() {
    // A pointer received 0.5 ms after each vsync; a key takes slot 30 before
    // that slot's pointer arrives, so the pointer rides slot 31's frame.
    assert_unchanged(&os_time_changes(
        "a pointer at the refresh rate, a key in slot 30",
        300,
        &|host| {
            for k in 20..120 {
                host.pointer(host.vsync(k) + RECEIVED_AFTER_VSYNC);
            }
            host.key(host.vsync(30) + Duration::from_micros(100));
            host.sim.run_until(host.vsync(140));
        },
    ));
}

#[test]
fn a_pointer_after_a_free_slot_ignores_the_os_time() {
    let mut changes = Vec::new();
    for after in [RECEIVED_AFTER_VSYNC, Duration::from_millis(4)] {
        changes.extend(os_time_changes(
            &format!("a pointer received {after:?} after V(K), slot K - 1 free"),
            80,
            &|host| {
                host.warm();
                host.pointer(host.vsync(K) + after);
                host.sim.run_until(host.vsync(K + 3));
            },
        ));
    }
    assert_unchanged(&changes);
}

#[test]
fn a_pointer_at_mouse_rates_ignores_the_os_time() {
    // 240 Hz and 125 Hz pointers, each receipt moved by a fixed pattern of
    // jitter: their events share slots, or fall near vsyncs.
    const JITTER_US: [u64; 4] = [0, 300, 100, 450];
    let mut changes = Vec::new();
    for every in [Duration::from_micros(4_200), Duration::from_millis(8)] {
        changes.extend(os_time_changes(
            &format!("a pointer every {every:?}"),
            200,
            &|host| {
                let end = host.vsync(120);
                let mut at = host.vsync(20);
                let mut n = 0;
                while at < end {
                    host.pointer(at + Duration::from_micros(JITTER_US[n % JITTER_US.len()]));
                    at += every;
                    n += 1;
                }
                host.sim.run_until(host.vsync(130));
            },
        ));
    }
    assert_unchanged(&changes);
}

#[test]
fn a_pointer_stamped_in_the_free_previous_slot_produces_at_delivery() {
    // The OS saw it 0.2 ms before V(K); the main thread received it 0.5 ms
    // after.
    let mut host = Host::example(InputRule::LateLatch, DISPATCH_DELAY);
    host.warm();
    let received = host.vsync(K) + RECEIVED_AFTER_VSYNC;
    host.pointer(received);
    host.sim.run_until(host.vsync(K + 3));
    assert_eq!(host.taking_frame(received).at, received);
    assert_eq!(host.sim.parks, 0);
}

#[test]
fn a_pointer_received_in_a_slot_another_frame_took_produces_at_the_next_vsync() {
    // A key takes slot K - 1. The OS sees the pointer after the key's frame,
    // 3 ms before V(K), and the main thread receives it 0.7 ms later. Its
    // successor, due a period after the receipt, lands after L(K), so the
    // frame takes slot K at V(K), where a successor due a period after the
    // OS time would have made it wait for L(K).
    let mut host = Host::example(InputRule::LateLatch, DISPATCH_DELAY);
    host.warm();
    let key = host.vsync(K - 1) + RECEIVED_AFTER_VSYNC;
    host.key(key);
    let received = host.vsync(K) - Duration::from_millis(3) + DISPATCH_DELAY;
    host.pointer(received);
    host.sim.run_until(host.vsync(K + 3));
    assert_eq!(host.taking_frame(key).at, key, "the key takes slot K - 1");
    assert_eq!(host.taking_frame(received).at, host.vsync(K));
    let produced: Vec<Instant> = host
        .sim
        .published_between(key, host.vsync(K + 1))
        .iter()
        .map(|f| f.at)
        .collect();
    assert_eq!(produced, [key, host.vsync(K)], "one frame in each slot");
    assert_eq!(host.sim.parks, 0);
}

#[test]
fn a_pointer_stamped_in_or_before_a_taken_slot_produces_at_delivery() {
    // A key takes slot K - 1; the main thread receives the pointer 0.5 ms
    // after V(K). The OS saw it in slot K - 1, 7.5 ms before V(K), or before
    // that slot, 9 ms before V(K).
    for rule in RULES {
        for lead in [Duration::from_millis(8), Duration::from_micros(9_500)] {
            let mut host = Host::example(rule, lead);
            host.warm();
            host.key(host.vsync(K - 1) + RECEIVED_AFTER_VSYNC);
            let received = host.vsync(K) + RECEIVED_AFTER_VSYNC;
            host.pointer(received);
            host.sim.run_until(host.vsync(K + 3));
            assert_eq!(
                host.taking_frame(received).at,
                received,
                "{rule:?}, OS time {lead:?} before the receipt"
            );
        }
    }
}

#[test]
fn a_stalled_pointer_at_a_slow_cadence_produces_at_delivery() {
    // A pointer every 4 slots, each seen by the OS 9.5 ms before the main
    // thread received it, before the slot ahead of the receipt's.
    for rule in RULES {
        let mut host = Host::example(rule, Duration::from_micros(9_500));
        host.warm();
        for k in (20..=K).step_by(4) {
            host.pointer(host.vsync(k) + RECEIVED_AFTER_VSYNC);
        }
        host.sim.run_until(host.vsync(K + 3));
        let received = host.vsync(K) + RECEIVED_AFTER_VSYNC;
        assert_eq!(host.taking_frame(received).at, received, "{rule:?}");
        assert_eq!(host.sim.parks, 0, "{rule:?}");
    }
}

#[test]
fn a_pointer_stamped_before_each_vsync_does_not_lock_one_slot_behind() {
    // A pointer at the refresh rate whose OS times fall 0.2 ms before each
    // vsync, received 0.5 ms after it. A key takes slot 30 before that
    // slot's pointer arrives, so that pointer rides slot 31's frame; every
    // later one produces at its receipt in its own slot.
    for rule in RULES {
        let mut host = Host::new(
            Instant::now() + Duration::from_millis(100),
            300,
            rule,
            Lead::Each(DISPATCH_DELAY),
        );
        for k in 20..120 {
            host.pointer(host.vsync(k) + RECEIVED_AFTER_VSYNC);
        }
        let key = host.vsync(30) + Duration::from_micros(100);
        host.key(key);
        host.sim.run_until(host.vsync(140));
        assert_eq!(host.frame_in(30).at, key, "{rule:?}");
        for k in 31..120 {
            let frame = host.frame_in(k);
            assert_eq!(
                frame.at,
                host.vsync(k) + RECEIVED_AFTER_VSYNC,
                "{rule:?}, slot {k}"
            );
            assert_eq!(frame.info.target, host.vsync(k + 1), "{rule:?}, slot {k}");
        }
    }
}

#[test]
fn a_key_stamped_in_the_previous_slot_produces_at_once() {
    let mut host = Host::example(InputRule::LateLatch, DISPATCH_DELAY);
    host.warm();
    let received = host.vsync(K) + RECEIVED_AFTER_VSYNC;
    host.key(received);
    host.sim.run_until(host.vsync(K + 3));
    assert_eq!(host.taking_frame(received).at, received);
}
