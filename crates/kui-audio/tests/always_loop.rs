//! `Scope::Always` loop slot, reserved voice, `always_live`, `SleepingIsAllowed`,
//! device loss/return, quit, bank unload, and stall-restart `Always` arm
//! (MT-D5 §2.4, §2.8, §2.10, §5 AU-3 tests 1–8).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_frame::counted::{Counted, unspoiled, until, while_running};

use kui_audio::testing::{
    FakeDeviceSpec, FakeOutput, FakeOutputConfig, FakePropertySource, HalCall,
};
use kui_audio::{
    Audio, AudioConfig, Clip, OutputLatency, PcmClip, RunState, Scope, Sent, Sound, SoundBank,
    Source, WindowSlot,
};

static ALWAYS_BANK: SoundBank = SoundBank {
    name: "always-test-bank",
    clips: &[
        Clip {
            name: "alarm_a",
            wav: &[],
        },
        Clip {
            name: "alarm_b",
            wav: &[],
        },
        Clip {
            name: "app_loop",
            wav: &[],
        },
        Clip {
            name: "alert",
            wav: &[],
        },
        Clip {
            name: "feel",
            wav: &[],
        },
    ],
};

static SECONDARY_BANK: SoundBank = SoundBank {
    name: "always-secondary-bank",
    clips: &[Clip {
        name: "alt_alarm",
        wav: &[],
    }],
};

const ALARM_A: Sound = Sound::new(&ALWAYS_BANK, 0);
const ALARM_B: Sound = Sound::new(&ALWAYS_BANK, 1);
const APP_LOOP: Sound = Sound::new(&ALWAYS_BANK, 2);
const ALERT: Sound = Sound::new(&ALWAYS_BANK, 3);
const FEEL: Sound = Sound::new(&ALWAYS_BANK, 4);
const ALT_ALARM: Sound = Sound::new(&SECONDARY_BANK, 0);

fn load_always_bank(audio: &Audio) {
    let clips = vec![
        PcmClip::mono(vec![0.4; 512]).expect("alarm_a"),
        PcmClip::mono(vec![0.7; 512]).expect("alarm_b"),
        PcmClip::mono(vec![0.2; 512]).expect("app_loop"),
        PcmClip::mono(vec![0.05; 1024]).expect("alert"),
        PcmClip::mono(vec![0.02; 1024]).expect("feel"),
    ];
    audio
        .load_pcm(&ALWAYS_BANK, clips)
        .expect("load ALWAYS_BANK");
}

fn load_secondary_bank(audio: &Audio) {
    let clips = vec![PcmClip::mono(vec![0.35; 512]).expect("alt_alarm")];
    audio
        .load_pcm(&SECONDARY_BANK, clips)
        .expect("load SECONDARY_BANK");
}

// ---------------------------------------------------------------------------
// AU-3 test 1: Always loop keeps playing hidden (mask == 0), stops == 0,
// control wakes once per idle_tail or every 500 ms for the stall check,
// whichever comes first
// ---------------------------------------------------------------------------

#[test]
fn always_loop_keeps_playing_hidden_with_zero_stops_and_bounded_control_wakes() {
    let clock = Arc::new(AtomicU64::new(100_000_000));
    let idle_tail = Duration::from_millis(80);
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail,
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: Some(Arc::clone(&clock)),
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);

    // Every window is hidden (`visible_mask == 0`).
    let tx = audio.tx();
    let _id = tx
        .start_loop(ALARM_A, Scope::Always)
        .expect("start Always loop");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // Drain initial command and establish steady-state callbacks across > 3 idle_tails.
    let mut t_ns = 100_000_000_u64;
    let (l, _, res) = fake.drive_callback(t_ns, t_ns, true);
    assert_eq!(res.drained, 1);
    assert!(!res.is_silence);
    assert!((l[16] - 0.4).abs() < 0.01, "expected 0.4, got {}", l[16]);

    let wakes_start = audio.control_wakes();
    // Run 3.5 idle_tails (280 ms wall time) driving callbacks every 10 ms,
    // the window's time counted (kui-frame's `while_running`).
    let ((), took) = while_running(|| {
        for _ in 0..28 {
            std::thread::sleep(Duration::from_millis(10));
            t_ns += 10_000_000;
            clock.store(t_ns, Ordering::Release);
            let (l, _, r) = fake.drive_callback(t_ns, t_ns, true);
            assert!(!r.is_silence, "Always loop must mix in every callback");
            assert!(
                (l[16] - 0.4).abs() < 0.01,
                "Always loop sample expected 0.4, got {}",
                l[16]
            );
        }
    });

    assert_eq!(audio.stats().stops, 0, "Always loop must never idle-stop");
    assert_eq!(audio.run_state(), RunState::Running);
    let wakes_delta = audio.control_wakes() - wakes_start;
    // 280 ms / 80 ms = 3.5 idle_tails -> at most 4 wakes (<= 1 per idle_tail + 1 boundary).
    // While running, the control thread's park is also capped by the 500 ms
    // stall check, so this bound is checked with an `idle_tail` below that cap;
    // at the 2 s default the thread wakes about every 500 ms. The bound is a
    // rate over the window's counted time, at least the 280 ms the window
    // takes unloaded: a stop of the test run stops the control thread too
    // (one wake at the resume, in the slack), and a starved test thread
    // that stretches the window gives the parked thread more idle_tails.
    let tails = took.counted.max(Duration::from_millis(280)).as_nanos() / idle_tail.as_nanos();
    let most = u64::try_from(tails).expect("a few tails") + 2;
    assert!(
        wakes_delta <= most,
        "expected at most ~1 control wake per idle_tail over {took:?}, at most {most}, got {wakes_delta}"
    );
}

// ---------------------------------------------------------------------------
// SleepingIsAllowed is written at a start and when it changes, not at every
// running wake; a start that fails writes nothing
// ---------------------------------------------------------------------------

#[test]
fn sleeping_is_allowed_is_written_on_change_not_at_every_running_wake() {
    let clock = Clock::new();
    let (audio, mut src) = open_property_source_on(Duration::from_millis(80), &clock);
    load_always_bank(&audio);
    let tx = audio.tx();
    let id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    assert!(counted(|| audio.run_state() == RunState::Running));
    assert_eq!(src.last_sleeping_allowed(), Some(false));
    let writes_at_start = src.sleeping_allowed_writes();
    assert_eq!(
        writes_at_start, 1,
        "the start writes once, its wake not again"
    );
    let stalls = audio.stats().stall_restarts;
    let wakes_start = audio.control_wakes();
    // About 5 idle_tails of running wakes, a callback every 10 ms.
    for _ in 0..40 {
        std::thread::sleep(TICK);
        let t = clock.step(TICK);
        let _ = src.drive_callback(t, t, true);
    }
    // No callback for 600 ms of the wall clock while the scripted clock
    // holds: what a stop of the machine or a starved test thread looks like
    // to the control thread. Its 500 ms stall check reads the clock, so it
    // finds nothing to restart.
    std::thread::sleep(Duration::from_millis(600));
    let t = clock.now();
    let _ = src.drive_callback(t, t, true);
    let wakes = audio.control_wakes() - wakes_start;
    assert!(wakes >= 3, "the control thread woke while running: {wakes}");
    assert_eq!(
        audio.stats().stall_restarts,
        stalls,
        "a stall restart ran: its stop and start write too"
    );
    assert_eq!(
        src.sleeping_allowed_writes(),
        writes_at_start,
        "no write while the value holds, over {wakes} running wakes"
    );

    // The loop stops: a change, so the next running wake writes 1 (and the
    // idle stop that follows writes 1 again).
    tx.stop_loop(id);
    let t = clock.step(TICK);
    let _ = src.drive_callback(t, t, true);
    assert!(
        counted(|| src.last_sleeping_allowed() == Some(true)),
        "SleepingIsAllowed returns to 1 once always_live clears"
    );
}

#[test]
fn sleeping_is_allowed_flips_at_running_wakes_while_the_output_stays_running() {
    let clock = Clock::new();
    let (audio, mut src) = open_property_source_on(Duration::from_millis(80), &clock);
    load_always_bank(&audio);
    audio.hold_warm(true);
    assert!(counted(|| audio.run_state() == RunState::Running));
    assert!(counted(|| src.last_sleeping_allowed() == Some(true)));
    let (starts, stops) = (audio.stats().starts, audio.stats().stops);
    let stalls = audio.stats().stall_restarts;
    let writes = src.sleeping_allowed_writes();
    assert_eq!(writes, 1, "the start writes once, its wake not again");

    // The output already runs, so no start writes the 0: a running wake does.
    let tx = audio.tx();
    let id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    for _ in 0..MOST_TICKS {
        let t = clock.step(TICK);
        let _ = src.drive_callback(t, t, true);
        if src.last_sleeping_allowed() == Some(false) {
            break;
        }
        std::thread::sleep(TICK);
    }
    assert_eq!(
        audio.stats().stall_restarts,
        stalls,
        "a stall restart ran: its stop and start write too"
    );
    assert_eq!(src.last_sleeping_allowed(), Some(false));
    assert_eq!(src.sleeping_allowed_writes(), writes + 1);

    // The loop stops; the output stays held warm, so a running wake writes 1.
    tx.stop_loop(id);
    for _ in 0..MOST_TICKS {
        let t = clock.step(TICK);
        let _ = src.drive_callback(t, t, true);
        if src.last_sleeping_allowed() == Some(true) {
            break;
        }
        std::thread::sleep(TICK);
    }
    assert_eq!(
        audio.stats().stall_restarts,
        stalls,
        "a stall restart ran: its stop and start write too"
    );
    assert_eq!(src.last_sleeping_allowed(), Some(true));
    assert_eq!(src.sleeping_allowed_writes(), writes + 2);
    assert_eq!(
        (audio.stats().starts, audio.stats().stops),
        (starts, stops),
        "the output ran throughout, so the writes were the running wakes'"
    );
}

/// A `SleepingIsAllowed` write the HAL refuses is not taken as written: the
/// next running wake tries it again, and once one lands the wakes stop
/// writing (F-765).
#[test]
fn a_refused_sleeping_write_is_tried_again_at_the_next_running_wake_then_not() {
    let clock = Clock::new();
    let (audio, mut src) = open_property_source_on(Duration::from_millis(80), &clock);
    load_always_bank(&audio);
    audio.hold_warm(true);
    assert!(counted(|| audio.run_state() == RunState::Running));
    assert!(counted(|| src.last_sleeping_allowed() == Some(true)));
    let stalls = audio.stats().stall_restarts;

    // The alarm starts while every write fails: each running wake tries.
    src.set_sleeping_write_fails(true);
    let tx = audio.tx();
    let _id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    let refused_from = src.sleeping_allowed_writes();
    let wakes_from = audio.control_wakes();
    // At least 30 ticks, and on until two tries, a counted minute at most.
    let mut ticks = 0;
    while (ticks < 30 || src.sleeping_allowed_writes() - refused_from < 2) && ticks < MOST_TICKS {
        std::thread::sleep(TICK);
        let t = clock.step(TICK);
        let _ = src.drive_callback(t, t, true);
        ticks += 1;
    }
    let tries = src.sleeping_allowed_writes() - refused_from;
    let wakes = audio.control_wakes() - wakes_from;
    assert!(tries >= 2, "{tries} tries over {wakes} running wakes");
    assert_eq!(src.last_sleeping_allowed(), Some(true), "none landed");

    // Writes land again: the next wake's lands, and later wakes write nothing.
    src.set_sleeping_write_fails(false);
    assert!(
        counted(|| src.last_sleeping_allowed() == Some(false)),
        "the 0 lands at a running wake"
    );
    let landed = src.sleeping_allowed_writes();
    let wakes_from = audio.control_wakes();
    // At least 30 ticks, and on until two wakes, a counted minute at most.
    let mut ticks = 0;
    while (ticks < 30 || audio.control_wakes() - wakes_from < 2) && ticks < MOST_TICKS {
        std::thread::sleep(TICK);
        let t = clock.step(TICK);
        let _ = src.drive_callback(t, t, true);
        ticks += 1;
    }
    assert!(audio.control_wakes() - wakes_from >= 2, "the thread woke");
    assert_eq!(
        audio.stats().stall_restarts,
        stalls,
        "a stall restart ran: its stop and start write too"
    );
    assert_eq!(
        src.sleeping_allowed_writes(),
        landed,
        "no write once it landed"
    );
}

/// A running output reads the UI-sound setting at its start, then at most
/// once a reread period, not at every wake; a changed setting shows within
/// one period and one wake (F-765). The period passes on the scripted clock,
/// which the test holds and steps (F-996).
#[test]
fn a_running_output_rereads_the_ui_sound_setting_once_a_period() {
    let clock = Clock::new();
    let (audio, mut src) = open_property_source_on(Duration::from_millis(40), &clock);
    let period = Duration::from_millis(250);
    src.set_ui_sound_reread(period);
    load_always_bank(&audio);
    audio.hold_warm(true);
    assert!(counted(|| audio.run_state() == RunState::Running));
    assert!(audio.ui_sounds_enabled());
    let stalls = audio.stats().stall_restarts;
    let reads_from = src.ui_sound_reads();

    // The clock holds: the control thread wakes (every 40 ms of the wall
    // clock) but no period passes, so no wake reads.
    let wakes_from = audio.control_wakes();
    let mut ticks = 0;
    while audio.control_wakes() - wakes_from < 8 && ticks < MOST_TICKS {
        std::thread::sleep(TICK);
        let t = clock.now();
        let _ = src.drive_callback(t, t, true);
        ticks += 1;
    }
    let wakes = audio.control_wakes() - wakes_from;
    assert!(wakes >= 8, "{wakes} wakes in {ticks} ticks");
    assert_eq!(
        src.ui_sound_reads(),
        reads_from,
        "a read with no period passed on the clock, over {wakes} wakes"
    );

    // 800 ms on the clock, a tick at a time: three periods pass.
    let from = clock.now();
    let wakes_from = audio.control_wakes();
    for _ in 0..80 {
        std::thread::sleep(TICK);
        let t = clock.step(TICK);
        let _ = src.drive_callback(t, t, true);
    }
    let passed = Duration::from_nanos(clock.now() - from);
    let reads = src.ui_sound_reads() - reads_from;
    let wakes = audio.control_wakes() - wakes_from;
    let periods = (passed.as_millis() / period.as_millis()) as usize;
    assert_eq!(
        audio.stats().stall_restarts,
        stalls,
        "a stall restart ran: its start reads too"
    );
    assert!(wakes >= 8, "{wakes} wakes in {passed:?} on the clock");
    assert!(
        (1..=periods + 1).contains(&reads),
        "{reads} reads in {passed:?} on the clock at one a period ({wakes} wakes)"
    );

    // The setting changes; the clock moves on a period and a tick, then
    // holds: a wake shows the change.
    src.set_ui_sounds_pref(Some(kui_audio::testing::UiSoundPref::Bool(false)));
    let changed_at = clock.now();
    let most = u64::try_from((period + TICK).as_nanos()).expect("a short period");
    let mut ticks = 0;
    while audio.ui_sounds_enabled() && ticks < MOST_TICKS {
        std::thread::sleep(TICK);
        if clock.now() - changed_at < most {
            clock.step(TICK);
        }
        let t = clock.now();
        let _ = src.drive_callback(t, t, true);
        ticks += 1;
    }
    assert!(
        !audio.ui_sounds_enabled(),
        "the change shows within a period on the clock ({ticks} ticks)"
    );
}

#[test]
fn a_failed_start_leaves_sleeping_is_allowed_unwritten() {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    src.set_start_fails(true);
    let tx = audio.tx();
    let _id = tx
        .start_loop(ALARM_A, Scope::Always)
        .expect("Always start answers Ok; the unit's start fails later");
    assert!(
        reaches(|now| src.wait_until_state(RunState::NoOutput, now)),
        "a failed start leaves the output in NoOutput"
    );
    assert_eq!(
        src.last_sleeping_allowed(),
        None,
        "no SleepingIsAllowed = 0 is left behind by a start that failed"
    );
    assert_eq!(src.sleeping_allowed_writes(), 0);
}

/// Polls `cond` until it holds, for up to [`MUST_COME`] of counted time.
fn wait_for(cond: impl Fn() -> bool) -> bool {
    until(MUST_COME, cond)
}

/// The fake's HAL calls as `('s', landed)` for a start and `('w', value)`
/// for a `SleepingIsAllowed` write.
fn call_kinds(calls: &[HalCall]) -> Vec<(char, bool)> {
    calls
        .iter()
        .map(|call| match *call {
            HalCall::Start { ok, .. } => ('s', ok),
            HalCall::SleepingWrite(value) => ('w', value),
        })
        .collect()
}

/// When each start was made, in order.
fn start_times(calls: &[HalCall]) -> Vec<Instant> {
    calls
        .iter()
        .filter_map(|call| match *call {
            HalCall::Start { at, .. } => Some(at),
            HalCall::SleepingWrite(_) => None,
        })
        .collect()
}

/// Waits until the fake has seen `starts` start calls, the last of them
/// landed, and the write that follows a landed start; returns the calls. The
/// output runs with no callback, so a stall restart may follow 500 ms on:
/// checks read a prefix, never a total.
fn wait_for_landed_start(src: &FakePropertySource, starts: usize) -> Vec<HalCall> {
    let landed = || {
        let calls = src.hal_calls();
        let nth = calls
            .iter()
            .enumerate()
            .filter(|(_, call)| matches!(call, HalCall::Start { .. }))
            .nth(starts - 1);
        nth.is_some_and(|(at, call)| {
            matches!(call, HalCall::Start { ok: true, .. }) && calls.len() > at + 1
        })
    };
    assert!(
        wait_for(landed),
        "start {starts} did not land: {:?}",
        call_kinds(&src.hal_calls())
    );
    src.hal_calls()
}

/// A unit start that fails while an `Always` loop is live, on a device that
/// stays present and alive and sends no event, is retried after 100, 200
/// and 400 ms, and the alarm then runs with SleepingIsAllowed = 0 written
/// once (F-768).
#[test]
fn a_failed_start_on_a_present_device_is_retried_until_the_alarm_runs() {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    src.fail_next_starts(3);
    let tx = audio.tx();
    let _id = tx
        .start_loop(ALARM_A, Scope::Always)
        .expect("Always start answers Ok; the unit's start fails later");
    let calls = wait_for_landed_start(&src, 4);
    assert_eq!(
        call_kinds(&calls)[..5],
        [
            ('s', false),
            ('s', false),
            ('s', false),
            ('s', true),
            ('w', false)
        ],
        "three failed starts, then one that landed; only it writes"
    );
    let starts = start_times(&calls);
    let took = starts[3] - starts[0];
    assert!(
        took >= Duration::from_millis(700),
        "the retries waited 100 + 200 + 400 ms: {took:?}"
    );
}

/// Waits until the failed starts' retries are spent (`calls` start calls
/// in all), then checks that over 1.1 s (past the 1 s cap) nothing starts
/// or wakes.
fn assert_retries_spent(audio: &Audio, src: &FakePropertySource, calls: usize) {
    assert!(
        wait_for(|| src.start_calls() >= calls),
        "{} of {calls} start calls",
        src.start_calls()
    );
    std::thread::sleep(Duration::from_millis(50));
    let (calls_now, wakes) = (src.start_calls(), audio.control_wakes());
    assert_eq!(calls_now, calls, "no start past the retries");
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(src.start_calls(), calls, "no retry once they are spent");
    assert_eq!(audio.control_wakes(), wakes, "and no wake");
    assert_eq!(audio.run_state(), RunState::NoOutput);
}

/// Once the `Always` loop stops, its failed start earns only the idle
/// retries (five in all), then the thread parks with no timeout. A new
/// `Always` start in `NoOutput` wakes it and the retry starts the unit
/// (F-768).
#[test]
fn failed_start_retries_end_after_the_loop_stops_and_a_new_start_wakes_them() {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    src.set_start_fails(true);
    let tx = audio.tx();
    let id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    assert!(
        wait_for(|| src.start_calls() >= 2),
        "the failed start is retried: {} starts",
        src.start_calls()
    );
    tx.stop_loop(id);
    // The first start and five retries: the stopped loop's start waits in
    // the ring, so each retry starts the unit.
    assert_retries_spent(&audio, &src, 6);

    src.set_start_fails(false);
    let _id = tx.start_loop(ALARM_B, Scope::Always).expect("start Always");
    assert!(
        reaches(|now| src.wait_until_state(RunState::Running, now)),
        "a new Always start wakes the parked thread, which retries"
    );
}

/// `hold_warm` is a live want: its failed start is retried, and once it is
/// released with nothing else wanted the next retry leaves the output
/// `Stopped`, which accepts sends again (F-768).
#[test]
fn failed_start_retries_follow_hold_warm() {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    src.set_start_fails(true);
    audio.hold_warm(true);
    assert!(
        wait_for(|| src.start_calls() >= 3),
        "the failed start is retried: {} starts",
        src.start_calls()
    );
    audio.hold_warm(false);
    assert!(
        reaches(|now| src.wait_until_state(RunState::Stopped, now)),
        "the next retry binds the device and, with nothing wanted, stops there"
    );
    let calls = src.start_calls();
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(src.start_calls(), calls, "no start with nothing wanted");

    src.set_start_fails(false);
    assert_eq!(
        audio.tx().play(ALERT),
        Sent::Queued,
        "Stopped accepts sends"
    );
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
}

/// A one-shot alert whose start fails earns the idle retries; once they are
/// spent, `hold_warm(true)` in `NoOutput` wakes the thread and the retry
/// starts the unit (F-768).
#[test]
fn hold_warm_wakes_a_no_output_whose_retries_are_spent() {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    src.set_start_fails(true);
    assert_eq!(audio.tx().play(ALERT), Sent::Queued);
    // The alert waits in the ring, so each of the five retries starts.
    assert_retries_spent(&audio, &src, 6);

    src.set_start_fails(false);
    audio.hold_warm(true);
    assert!(
        reaches(|now| src.wait_until_state(RunState::Running, now)),
        "hold_warm(true) wakes the parked thread, which retries"
    );
}

/// A live app loop with its window hidden is no live want, so its failed
/// start earns only the idle retries; showing the window then wakes the
/// thread and the retry starts the unit (F-768).
#[test]
fn a_window_shown_wakes_a_no_output_for_its_app_loop() {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    let tx = audio.tx();
    let slot = tx.window_slot().expect("window slot");
    let _id = tx
        .start_loop(APP_LOOP, Scope::App)
        .expect("start an app loop, window hidden");
    src.set_start_fails(true);
    assert_eq!(tx.play(ALERT), Sent::Queued);
    assert_retries_spent(&audio, &src, 6);

    src.set_start_fails(false);
    slot.visible(0);
    assert!(
        reaches(|now| src.wait_until_state(RunState::Running, now)),
        "a window shown with a live app loop wakes the parked thread"
    );
}

/// The case the release check named: a stall restart's start fails once on
/// a device that stays present; the retry restarts the alarm, and its
/// backoff starts again at 100 ms, since the output ran in between (F-768).
#[test]
fn a_failed_stall_restart_is_retried_and_the_alarm_runs_again() {
    unspoiled(a_failed_stall_restart_once);
}

/// The most of a stop [`a_failed_stall_restart_once`] lets pass: its gap's
/// bound (800 ms) less its floor (100 ms), so a gap stretched by a longer
/// stop is not judged.
const GAP_STOP_MOST: Duration = Duration::from_millis(700);

/// One try of [`a_failed_stall_restart_is_retried_and_the_alarm_runs_again`]:
/// `None` when a stop of the test run (its wall time past its counted time,
/// kui-frame's `while_running`) could have stretched the backoff gap it
/// judges on the fake's wall-clock call times.
fn a_failed_stall_restart_once() -> Option<()> {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    // The first start fails three times, so its backoff reached 800 ms. No
    // callback runs, so the stall restart comes 500 ms after the start that
    // landed: its start (the fifth) fails too.
    src.fail_start_calls(&[1, 2, 3, 5]);
    let tx = audio.tx();
    let _id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    let (calls, took) = while_running(|| wait_for_landed_start(&src, 6));
    if took.wall.saturating_sub(took.counted) >= GAP_STOP_MOST {
        return None;
    }
    // Read the count first: later stall restarts only add to the calls.
    let stall_restarts = audio.stats().stall_restarts;
    let calls_now = src.hal_calls();
    assert_eq!(
        call_kinds(&calls)[..9],
        [
            ('s', false),
            ('s', false),
            ('s', false),
            ('s', true),
            ('w', false),
            ('w', true),
            ('s', false),
            ('s', true),
            ('w', false),
        ],
        "the start's 0, the restart's stop's 1, its failed start nothing, the retry's 0"
    );
    let starts = start_times(&calls);
    let gap = starts[5] - starts[4];
    assert!(
        gap < Duration::from_millis(800),
        "the backoff starts again at 100 ms once the output ran, not at 800 ms: {gap:?}"
    );
    assert!(gap >= Duration::from_millis(100), "{gap:?}");
    let later_starts = start_times(&calls_now).len() - 6;
    assert!(
        usize::try_from(stall_restarts).expect("small") <= later_starts,
        "a failed restart counts none: {stall_restarts} counted, {later_starts} landed restarts since"
    );
    Some(())
}

/// A start retry binds the device again and so queues its rate each time;
/// a swap to that rate that already failed on these banks must not be tried
/// again at every retry (F-768).
#[test]
fn start_retries_do_not_respawn_a_failed_resample() {
    static BIG_BANK: SoundBank = SoundBank {
        name: "always-big-48k-bank",
        clips: &[
            Clip {
                name: "c0",
                wav: &[],
            },
            Clip {
                name: "c1",
                wav: &[],
            },
            Clip {
                name: "c2",
                wav: &[],
            },
        ],
    };
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    // 10.8 MiB at 48 kHz; at 96 kHz it would pass the 16 MiB bank cap.
    let big = || PcmClip::stereo(vec![0.1; 450_000], vec![0.1; 450_000]).expect("clip");
    audio
        .load_pcm(&BIG_BANK, vec![big(), big(), big()])
        .expect("load the big bank");
    let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook_spawns = Arc::clone(&spawns);
    src.set_on_resample_hook(Some(Arc::new(move |_| {
        hook_spawns.fetch_add(1, Ordering::AcqRel);
    })));
    let tx = audio.tx();
    let _id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));

    src.set_device_rate(10, 96_000);
    assert!(
        wait_for(|| spawns.load(Ordering::Acquire) == 1),
        "the 96 kHz resample runs once"
    );
    // The stall restart (no callbacks) fails; each retry binds the 96 kHz
    // device again.
    src.set_start_fails(true);
    assert!(
        wait_for(|| src.start_calls() >= 5),
        "the failed restart is retried: {} starts",
        src.start_calls()
    );
    assert_eq!(
        spawns.load(Ordering::Acquire),
        1,
        "the failed resample stays settled across the retries"
    );
    src.set_on_resample_hook(None);
}

/// With no device, `NoOutput` parks with no timeout even while an `Always`
/// loop is live: only a device notification wakes it (F-768).
#[test]
fn a_lost_device_parks_no_output_without_retries() {
    let (audio, src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    let tx = audio.tx();
    let _id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    src.set_device_alive(10, false);
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));
    std::thread::sleep(Duration::from_millis(50));
    let (calls, wakes) = (src.start_calls(), audio.control_wakes());
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(src.start_calls(), calls, "no start with no device");
    assert_eq!(audio.control_wakes(), wakes, "no wake with no device");
}

// ---------------------------------------------------------------------------
// AU-3 test 2: Plain App loop still parks beside live Always loop; after Always
// stops, output stops after idle_tail and takes 0 callbacks & 0 wakes
// ---------------------------------------------------------------------------

#[test]
fn app_loop_still_parks_beside_always_loop_and_output_idles_after_always_stops() {
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(60),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: None,
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);

    let tx = audio.tx();
    let slot = tx.window_slot().expect("window slot");
    slot.visible(0);

    let _app_id = tx.start_loop(APP_LOOP, Scope::App).expect("start App loop");
    let _always_id = tx
        .start_loop(ALARM_A, Scope::Always)
        .expect("start Always loop");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // Both play while visible: 0.2 + 0.4 = 0.6.
    let now = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, res) = fake.drive_callback(now, now, true);
    assert_eq!(res.drained, 2);
    assert!(
        (l[16] - 0.6).abs() < 0.02,
        "visible: expected App(0.2)+Always(0.4)=0.6, got {}",
        l[16]
    );

    // Hide the window: App loop must park (0.0) while Always loop keeps mixing (0.4).
    slot.hidden();
    let now2 = kui_frame::timings::stamp_ns(Instant::now());
    let (l2, _, res2) = fake.drive_callback(now2, now2, true);
    assert!(!res2.is_silence);
    assert!(
        (l2[16] - 0.4).abs() < 0.02,
        "hidden: App loop must park (0.0) while Always mixes (0.4), got {}",
        l2[16]
    );

    // Stop Always loop -> fades out over 64 samples, then silence -> output stops after idle_tail.
    tx.stop_loops(Scope::Always);
    let now3 = kui_frame::timings::stamp_ns(Instant::now());
    let (l3, _, _) = fake.drive_callback(now3, now3, true);
    // First 64 samples fade out, samples [64..128] are silent.
    assert!(
        l3[0] > 0.05 && l3[0] < 0.41,
        "expected fade tail at 0, got {}",
        l3[0]
    );
    assert!(
        l3[64].abs() < 1e-6,
        "expected silence after 64-sample fade, got {}",
        l3[64]
    );

    let now4 = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, res4) = fake.drive_callback(now4, now4, true);
    assert!(res4.is_silence);

    // Drive callbacks until control initiates Stopping and IO acknowledges Quiesced.
    let mut stop_counted = Counted::start();
    while audio.run_state() != RunState::Stopped && stop_counted.read() < MUST_COME {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let _ = fake.drive_callback(t, t, true);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        audio.run_state(),
        RunState::Stopped,
        "output must stop after idle_tail once Always stops"
    );

    // Confirm zero control wakes while idle and stopped, over more than three
    // `idle_tail`s (the fake takes no callback while the unit is stopped).
    std::thread::sleep(Duration::from_millis(30));
    let wakes_before = audio.control_wakes();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        audio.control_wakes(),
        wakes_before,
        "stopped output with parked App loop must take 0 control wakes"
    );
}

// ---------------------------------------------------------------------------
// AU-3 test 3: Stop paths (`stop_loop(id)`, `stop_loops(Always)` from a clone,
// stale id, 64-sample fade, immediate slot free, start+stop before drain,
// start A -> stop -> start B before drain)
// ---------------------------------------------------------------------------

#[test]
fn always_stop_paths_fade_tail_stale_id_and_pre_drain_generation_rules() {
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(60),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: None,
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);

    let tx1 = audio.tx();
    let tx_clone = tx1.clone();

    // 1. Start -> stop before first callback: places nothing (`stale` +1) and stops after idle_tail.
    let id_pre = tx1.start_loop(ALARM_A, Scope::Always).expect("start pre");
    tx1.stop_loop(id_pre);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    let now = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r_pre) = fake.drive_callback(now, now, true);
    assert_eq!(r_pre.drained, 1);
    assert!(
        r_pre.is_silence,
        "stopped-before-drain Always must place nothing"
    );
    assert_eq!(audio.stats().stale, 1);

    let mut stop_counted = Counted::start();
    while audio.run_state() != RunState::Stopped && stop_counted.read() < MUST_COME {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let _ = fake.drive_callback(t, t, true);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(audio.run_state(), RunState::Stopped);

    // 2. While stopped: start A -> stop -> start B before drain -> places ONLY B.
    let id_a = tx1.start_loop(ALARM_A, Scope::Always).expect("start A");
    tx_clone.stop_loops(Scope::Always);
    let _id_b = tx1.start_loop(ALARM_B, Scope::Always).expect("start B");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    let now = kui_frame::timings::stamp_ns(Instant::now());
    let (l_b, _, r_b) = fake.drive_callback(now, now, true);
    assert_eq!(r_b.drained, 2);
    assert!(
        (l_b[16] - 0.7).abs() < 0.01,
        "only ALARM_B (0.7) must play, got {}",
        l_b[16]
    );
    assert_eq!(audio.stats().stale, 2, "ALARM_A must drop as stale");

    // 3. Stale `id_a` stops NOTHING while `id_b` is live.
    tx1.stop_loop(id_a);
    let now = kui_frame::timings::stamp_ns(Instant::now());
    let (l_still_b, _, _) = fake.drive_callback(now, now, true);
    assert!(
        (l_still_b[16] - 0.7).abs() < 0.01,
        "stale id_a must not stop id_b, got {}",
        l_still_b[16]
    );

    // 4. `stop_loops(Scope::Always)` from a clone that never saw `id_b`:
    // frees slot AT ONCE (next start answers Ok) and ends `id_b` with 64-sample fade.
    tx_clone.stop_loops(Scope::Always);
    let id_c = tx1
        .start_loop(ALARM_A, Scope::Always)
        .expect("slot must free at once after stop_loops");
    let now = kui_frame::timings::stamp_ns(Instant::now());
    let (l_fade_and_c, _, _) = fake.drive_callback(now, now, true);
    // At sample 0: ALARM_B fade (~0.689) + ALARM_A (0.4) -> clamped to 1.0;
    // at sample 64 (after 64-sample fade finishes): strictly ALARM_A (0.4).
    assert!(
        l_fade_and_c[0] > 0.9,
        "fade tail + new loop expected >0.9 at 0, got {}",
        l_fade_and_c[0]
    );
    assert!(
        (l_fade_and_c[64] - 0.4).abs() < 0.01,
        "after 64-sample fade only ALARM_A (0.4) remains, got {}",
        l_fade_and_c[64]
    );

    // 5. `stop_loop(id_c)` ends it with 64-sample fade and lets output stop.
    tx1.stop_loop(id_c);
    let now = kui_frame::timings::stamp_ns(Instant::now());
    let (l_end, _, _) = fake.drive_callback(now, now, true);
    assert!(l_end[0] > 0.1 && l_end[0] < 0.41);
    assert!(l_end[64].abs() < 1e-6);

    let mut stop_counted = Counted::start();
    while audio.run_state() != RunState::Stopped && stop_counted.read() < MUST_COME {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let _ = fake.drive_callback(t, t, true);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(audio.run_state(), RunState::Stopped);

    // 6. `stop_loop(id)` frees the slot at once too: a start right after it
    // answers `Ok` with no callback in between.
    let id_d = tx1.start_loop(ALARM_A, Scope::Always).expect("start D");
    tx1.stop_loop(id_d);
    let id_e = tx1
        .start_loop(ALARM_B, Scope::Always)
        .expect("stop_loop must free the slot at once");
    assert_ne!(id_d, id_e);
    tx1.stop_loops(Scope::Always);
}

// ---------------------------------------------------------------------------
// AU-3 test 4 (headless): Cap of 1 (`Busy` + `always_refused`), 4 App loops
// alongside it, 4 parked App loops + Always, 8 feel + 24 alerts (32 shared
// voices full) + Always mixes on first draining callback without stealing
// ---------------------------------------------------------------------------

#[test]
fn always_cap_of_one_and_reserved_voice_outside_shared_32_pool() {
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: None,
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);

    let tx = audio.tx();
    let slot = tx.window_slot().expect("window slot");
    slot.visible(0);

    // Start 4 App loops while visible, then hide so all 4 park.
    let mut app_ids = Vec::new();
    for _ in 0..4 {
        app_ids.push(tx.start_loop(APP_LOOP, Scope::App).expect("app loop"));
    }
    assert_eq!(tx.start_loop(APP_LOOP, Scope::App), Err(Sent::Busy));
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r) = fake.drive_callback(t, t, true);
    assert_eq!(r.drained, 4);

    slot.hidden();
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r) = fake.drive_callback(t, t, true);
    assert!(r.is_silence, "all 4 parked app loops must be silent");

    // Start Always loop beside the 4 parked app loops: must mix with 0 refused_voice.
    let always_1 = tx.start_loop(ALARM_A, Scope::Always).expect("Always start");
    // Second concurrent Always start answers Busy and counts `always_refused`.
    assert_eq!(tx.start_loop(ALARM_B, Scope::Always), Err(Sent::Busy));
    assert_eq!(audio.stats().always_refused, 1);

    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r) = fake.drive_callback(t, t, true);
    assert_eq!(r.drained, 1, "Busy second Always must have pushed nothing");
    assert!((l[16] - 0.4).abs() < 0.01);
    assert_eq!(audio.stats().refused_voice, 0);
    // It mixes in every callback while the four app loops stay parked.
    for _ in 0..4 {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let (l, _, r) = fake.drive_callback(t, t, true);
        assert!(!r.is_silence);
        assert!(
            (l[16] - 0.4).abs() < 0.01,
            "only the Always loop mixes beside parked app loops, got {}",
            l[16]
        );
    }
    assert_eq!(audio.stats().refused_voice, 0);

    // Clear all loops, fill ALL 32 shared voices (8 feel + 24 alerts), then start Always.
    for id in app_ids {
        tx.stop_loop(id);
    }
    tx.stop_loop(always_1);
    // Drain fade tail.
    for _ in 0..2 {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let _ = fake.drive_callback(t, t, true);
    }

    for _ in 0..8 {
        assert_eq!(tx.cue_at_ns(FEEL, 0, Source::Feel), Sent::Queued);
    }
    for _ in 0..24 {
        assert_eq!(tx.play(ALERT), Sent::Queued);
    }
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r32) = fake.drive_callback(t, t, true);
    assert_eq!(r32.drained, 32);
    assert_eq!(r32.active_voices, 32);
    assert_eq!(audio.stats().stolen, 0);
    assert_eq!(audio.stats().refused_voice, 0);

    // Start the Always loop with all 32 shared voices busy. It must mix in the
    // first callback that drains it, steal nothing and be refused nothing. The
    // gains are lowered first so the sum is exact, not clamped:
    // 8*0.002 + 24*0.005 + 0.07 = 0.206 (0.136 without the Always loop).
    audio.set_gain(Source::App, 0.1);
    audio.set_gain(Source::Feel, 0.1);
    let _always_2 = tx
        .start_loop(ALARM_B, Scope::Always)
        .expect("Always start beside 32 busy voices");
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l33, _, r33) = fake.drive_callback(t, t, true);
    assert_eq!(r33.drained, 1);
    assert_eq!(
        r33.active_voices, 33,
        "32 shared voices + 1 reserved Always voice"
    );
    assert_eq!(audio.stats().stolen, 0, "Always loop must steal nothing");
    assert_eq!(
        audio.stats().refused_voice,
        0,
        "Always loop must never be refused"
    );
    assert!(
        (l33[16] - 0.206).abs() < 0.005,
        "first draining callback: expected 32 shared voices + Always = 0.206, got {}",
        l33[16]
    );

    // And in the next callback.
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l_next, _, r_next) = fake.drive_callback(t, t, true);
    assert_eq!(r_next.active_voices, 33);
    assert!(
        (l_next[16] - 0.206).abs() < 0.005,
        "expected 32 shared voices + Always = 0.206, got {}",
        l_next[16]
    );
}

// ---------------------------------------------------------------------------
// AU-3 test 5 + AU-1c test 11 Always arm + SleepingIsAllowed(0)/(1):
// lost/returned device with Always live, start during NoOutput, stall restart
// with Always live & every window hidden, and SleepingIsAllowed=0 while live
// ---------------------------------------------------------------------------

#[test]
fn always_lost_device_return_start_during_no_output_and_sleeping_is_allowed() {
    let dev = FakeDeviceSpec {
        id: 10,
        alive: true,
        sample_rate: 48_000,
        buffer_frames: 128,
        latency: OutputLatency {
            device_ns: 1_000_000,
            stream_ns: 500_000,
            unit_ns: 0,
            safety_offset_ns: 250_000,
            out_latency_ns: 1_500_000,
            buffer_frames: 128,
            sample_rate: 48_000,
        },
    };
    let (audio, mut src) = FakePropertySource::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(80),
            ..Default::default()
        },
        Some(dev),
        None,
    )
    .expect("open FakePropertySource");
    load_always_bank(&audio);
    let tx = audio.tx();

    // 1. Start Always loop hidden -> output starts and writes `SleepingIsAllowed = false (0)`.
    let id1 = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    assert_eq!(
        src.last_sleeping_allowed(),
        Some(false),
        "SleepingIsAllowed must be 0 (false) while always_live"
    );
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r) = src.drive_callback(t, t, true);
    assert_eq!(r.drained, 1);
    assert!((l[16] - 0.4).abs() < 0.01);

    // 2. Device dies -> NoOutput; kept Always voice survives; device returns ->
    // output auto-starts (because `always_live`) and resumes mixing!
    src.set_device_alive(10, false);
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));
    assert!(
        wait_sleeping_allowed(&src, true),
        "the unit's stop at the loss hands SleepingIsAllowed back to 1, got {:?}",
        src.last_sleeping_allowed()
    );

    src.set_device_alive(10, true);
    assert!(
        reaches(|now| src.wait_until_state(RunState::Running, now)),
        "returning device with always_live must auto-start output"
    );
    assert_eq!(src.last_sleeping_allowed(), Some(false));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l2, _, r2) = src.drive_callback(t, t, true);
    assert!(
        !r2.is_silence,
        "kept Always voice must resume mixing after device return"
    );
    assert!((l2[16] - 0.4).abs() < 0.01);

    // 3. Stop Always loop while running -> on next running wake, SleepingIsAllowed flips back to 1 (true).
    tx.stop_loop(id1);
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let _ = src.drive_callback(t, t, true); // fade tail
    let _ = wait_sleeping_allowed(&src, true);
    assert_eq!(
        src.last_sleeping_allowed(),
        Some(true),
        "SleepingIsAllowed must return to 1 (true) once always_live clears"
    );

    // 4. Arm 2: start Always loop DURING `NoOutput` -> answers Ok, wakes the
    // control thread once (F-768: with no device it parks again, no retry)
    // and mixes in the first callback after device returns!
    src.set_device_alive(10, false);
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));
    let wakes_before = audio.control_wakes();
    let _id2 = tx
        .start_loop(ALARM_B, Scope::Always)
        .expect("Always start during NoOutput must answer Ok");
    // A second start while that one is claimed answers `Busy`, during
    // `NoOutput` too.
    assert_eq!(tx.start_loop(ALARM_A, Scope::Always), Err(Sent::Busy));
    assert!(
        wait_for(|| audio.control_wakes() > wakes_before),
        "an Always start during NoOutput wakes control"
    );
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(
        audio.control_wakes(),
        wakes_before + 1,
        "once: with no device it parks again"
    );

    src.set_device_alive(10, true);
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    assert_eq!(src.last_sleeping_allowed(), Some(false));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l3, _, r3) = src.drive_callback(t, t, true);
    assert_eq!(r3.drained, 1);
    assert!(
        (l3[16] - 0.7).abs() < 0.01,
        "Always started during NoOutput must mix on first callback after return, got {}",
        l3[16]
    );

    // 5. Rate change (48 kHz -> 96 kHz) while Always loop plays hidden:
    // resamples banks, swaps table, scales `always_voice` position, and keeps mixing!
    src.set_device_rate(10, 96_000);
    assert!(
        reaches(|now| src.wait_until_sample_rate(96_000, now)),
        "rate change while Always plays hidden must commit 96 kHz"
    );
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l4, _, r4) = src.drive_callback(t, t, true);
    assert!(
        !r4.is_silence,
        "Always voice must keep mixing after 48 kHz -> 96 kHz rate swap"
    );
    assert!(
        (l4[16] - 0.7).abs() < 0.05,
        "Always voice sample expected ~0.7 after rate swap, got {}",
        l4[16]
    );
}

#[test]
fn stall_restart_always_loop_arm_with_every_window_hidden() {
    let clock = Arc::new(AtomicU64::new(1_000_000_000));
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(50),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: Some(Arc::clone(&clock)),
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);

    // No `hold_warm`, every window hidden (`visible_mask == 0`), only `Always` loop live.
    let tx = audio.tx();
    let _id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    let (l0, _, r0) = fake.drive_callback(1_000_000_000, 1_000_000_000, true);
    assert_eq!(r0.drained, 1);
    assert!((l0[16] - 0.4).abs() < 0.01);

    // Control 1: 400 ms gap restarts nothing.
    let starts_before = audio.stats().starts;
    clock.store(1_400_000_000, Ordering::Release);
    fake.wake_control();
    std::thread::sleep(Duration::from_millis(45));
    assert_eq!(audio.stats().stall_restarts, 0);

    // Control 2: device event at 1.4 s, then 300 ms later at 1.7 s restarts nothing.
    fake.inject_device_activity();
    std::thread::sleep(Duration::from_millis(25));
    clock.store(1_700_000_000, Ordering::Release);
    fake.wake_control();
    std::thread::sleep(Duration::from_millis(45));
    assert_eq!(audio.stats().stall_restarts, 0);

    // Trigger: advance to 1.9 s (500 ms past device event, 900 ms past last callback)
    // -> restarts through `Starting`, `stall_restarts == 1`, and loop mixes when callbacks return!
    clock.store(1_900_000_000, Ordering::Release);
    fake.wake_control();
    let _ = until(MUST_COME, || audio.stats().stall_restarts != 0);
    assert_eq!(audio.stats().stall_restarts, 1);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    assert_eq!(audio.stats().starts, starts_before + 1);

    let (l1, _, r1) = fake.drive_callback(1_900_000_000, 1_900_000_000, true);
    assert!(
        !r1.is_silence,
        "Always loop must keep mixing after stall restart"
    );
    assert!((l1[16] - 0.4).abs() < 0.01);
}

// ---------------------------------------------------------------------------
// AU-3 test 6: Quit (`Audio::drop`) while Always loop plays hidden
// ---------------------------------------------------------------------------

#[test]
fn audio_drop_with_live_always_loop_returns_promptly_and_closes_tx() {
    unspoiled(audio_drop_once);
}

/// The drop's 500 ms bound, judged on the drop thread's counted time.
const DROP_WITHIN: Duration = Duration::from_millis(500);

/// One try of [`audio_drop_with_live_always_loop_returns_promptly_and_closes_tx`]:
/// `None` when a stop of the test run spoiled the drop's bound (its wall
/// time reached [`DROP_WITHIN`] while its counted time did not).
fn audio_drop_once() -> Option<()> {
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_secs(10),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: None,
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);

    let tx = audio.tx();
    let _id = tx.start_loop(ALARM_A, Scope::Always).expect("start Always");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r) = fake.drive_callback(t, t, true);
    assert!(!r.is_silence);

    // Drop Audio on a helper thread, its time counted (kui-frame's
    // `while_running`), and wait for it for a counted minute, so a buggy
    // drop that waits for `wanted` to fall fails cleanly rather than hanging
    // forever, and a stop of the test run counts at most one poll gap.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let drop_thread = std::thread::spawn(move || {
        let ((), took) = while_running(|| drop(audio));
        let _ = done_tx.send(took);
    });
    let mut took = None;
    assert!(
        until(MUST_COME, || {
            took = took.or_else(|| done_rx.try_recv().ok());
            took.is_some()
        }),
        "Audio::drop with live Always loop must join within a counted minute"
    );
    drop_thread.join().expect("drop thread");
    let took = took.expect("the drop's time");
    if took.spoiled(DROP_WITHIN) {
        return None;
    }
    assert!(
        took.counted < DROP_WITHIN,
        "drop join took unexpectedly long: {took:?}"
    );
    assert!(
        fake.is_disposed(),
        "unit must be stopped and disposed on drop"
    );

    // Held SoundTx answers NoOutput for both play and Always start; stop_loops is a no-op.
    assert_eq!(tx.play(ALERT), Sent::NoOutput);
    assert_eq!(tx.start_loop(ALARM_B, Scope::Always), Err(Sent::NoOutput));
    tx.stop_loops(Scope::Always);
    Some(())
}

// ---------------------------------------------------------------------------
// AU-3 test 8: Bank unload of Always loop between start and drain frees slot,
// counts `unknown_at_io` and `always_dropped`, lets next start answer Ok and
// output stop after idle_tail
// ---------------------------------------------------------------------------

#[test]
fn always_bank_unload_between_start_and_drain_frees_slot_and_counts() {
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(60),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: None,
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);
    load_secondary_bank(&audio);

    let tx = audio.tx();
    // Start Always on SECONDARY_BANK, then immediately unload SECONDARY_BANK BEFORE drain!
    let _id = tx
        .start_loop(ALT_ALARM, Scope::Always)
        .expect("start ALT_ALARM");
    audio.unload(&SECONDARY_BANK);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // Drain callback drops the Always command (`unknown_at_io` +1, `always_dropped` +1)
    // and frees slot 4!
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r) = fake.drive_callback(t, t, true);
    assert_eq!(r.drained, 1);
    assert!(r.is_silence);
    let st = audio.stats();
    assert_eq!(st.unknown_at_io, 1);
    assert_eq!(st.always_dropped, 1);

    // With nothing else live, output must stop after `idle_tail` (slot was freed!).
    let mut stop_counted = Counted::start();
    while audio.run_state() != RunState::Stopped && stop_counted.read() < MUST_COME {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let _ = fake.drive_callback(t, t, true);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        audio.run_state(),
        RunState::Stopped,
        "dropped Always loop must free slot so output stops after idle_tail"
    );

    // Next Always start immediately answers Ok and plays cleanly!
    let next_id = tx
        .start_loop(ALARM_A, Scope::Always)
        .expect("slot must be free after always_dropped");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r2) = fake.drive_callback(t, t, true);
    assert_eq!(r2.drained, 1);
    assert!((l[16] - 0.4).abs() < 0.01);

    // Unloading the bank while `always_voice` is already playing keeps its old
    // table generation pinned until stopped!
    audio.unload(&ALWAYS_BANK);
    for _ in 0..4 {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let (l_held, _, r_held) = fake.drive_callback(t, t, true);
        assert!(
            !r_held.is_silence,
            "live Always voice must keep playing from old generation"
        );
        assert!((l_held[16] - 0.4).abs() < 0.01);
    }
    tx.stop_loop(next_id);
    for _ in 0..2 {
        let t = kui_frame::timings::stamp_ns(Instant::now());
        let _ = fake.drive_callback(t, t, true);
    }
}

// ---------------------------------------------------------------------------
// Fade tails: the Always loop is served first; with none free it is cut and
// counted (MT-D5 §2.8)
// ---------------------------------------------------------------------------

fn open_fake_with_four_app_loops_and_always(gain: f32) -> (Audio, FakeOutput, WindowSlot) {
    let (audio, fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: None,
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);
    audio.set_gain(Source::App, gain);
    let tx = audio.tx();
    let slot = tx.window_slot().expect("window slot");
    slot.visible(0);
    for _ in 0..4 {
        tx.start_loop(APP_LOOP, Scope::App).expect("app loop");
    }
    tx.start_loop(ALARM_A, Scope::Always).expect("Always loop");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    (audio, fake, slot)
}

#[test]
fn always_loop_gets_the_first_fade_tail_when_tails_run_short() {
    // 4 app loops (0.2) and the Always loop (0.4), all audible, at gain 0.5.
    let (audio, mut fake, _slot) = open_fake_with_four_app_loops_and_always(0.5);
    let tx = audio.tx();
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r) = fake.drive_callback(t, t, true);
    assert_eq!(r.drained, 5);
    assert!((l[16] - 0.6).abs() < 0.01, "expected 0.6, got {}", l[16]);

    // The quit sequence stops both scopes before one callback: five victims
    // for four tails. The Always loop must fade and one app loop is cut.
    tx.stop_loops(Scope::App);
    tx.stop_loops(Scope::Always);
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, _) = fake.drive_callback(t, t, true);
    assert_eq!(audio.stats().hard_cuts, 1);
    // First fade sample (63/64): Always 0.2 + three app loops 0.3 = 0.492.
    // With the Always loop cut instead it reads 4 x 0.1 x 63/64 = 0.394.
    assert!(
        (l[0] - 0.492).abs() < 0.005,
        "the Always loop must get a fade tail, got {}",
        l[0]
    );
    assert!(l[64].abs() < 1e-6, "tails end after 64 samples");
}

#[test]
fn always_loop_with_no_free_tail_is_cut_and_counted() {
    // 16-frame callbacks, so the app loops' 64-sample tails stay busy for four
    // callbacks.
    let (audio, mut fake, _slot) = open_fake_with_four_app_loops_and_always(0.25);
    let tx = audio.tx();
    let mut l = vec![0.0_f32; 16];
    let mut r = vec![0.0_f32; 16];
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let res = fake.drive_callback_into(t, t, true, &mut l, &mut r);
    assert_eq!(res.drained, 5);

    tx.stop_loops(Scope::App);
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let _ = fake.drive_callback_into(t, t, true, &mut l, &mut r);
    assert_eq!(audio.stats().hard_cuts, 0, "four tails for four app loops");

    tx.stop_loops(Scope::Always);
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let res = fake.drive_callback_into(t, t, true, &mut l, &mut r);
    assert_eq!(
        audio.stats().hard_cuts,
        1,
        "no free tail: the Always loop is cut and counted"
    );
    assert_eq!(res.active_voices, 4, "only the four app-loop tails remain");
    // Four app tails at about 3/4 of 0.05 each; the alarm (0.1) is gone.
    assert!(l[0] < 0.2, "the cut Always loop must not mix, got {}", l[0]);
}

// ---------------------------------------------------------------------------
// A loop stopped while the unit was not running leaves no fade at the next
// start (the fade would replay a sound the app already ended)
// ---------------------------------------------------------------------------

/// How long a wait for something that must come may run, in counted time
/// (kui-frame's `counted`): a stop of the test run, as a timing check's
/// freeze stops it whole, counts at most one poll gap.
const MUST_COME: Duration = Duration::from_mins(1);

/// Waits up to [`MUST_COME`] of counted time for a fake's `wait_until_*`
/// check to hold, asking it with a zero timeout (one look) each poll.
fn reaches(look: impl Fn(Duration) -> bool) -> bool {
    until(MUST_COME, || look(Duration::ZERO))
}

/// The step a test moves [`Clock`] by, beside each sleep of the same length.
const TICK: Duration = Duration::from_millis(10);

/// The most ticks a test waits for a wake or a read: at least a minute of
/// sleeps, and a stop of the machine counts as one tick.
const MOST_TICKS: u32 = 6_000;

/// Polls `cond` once a [`TICK`] until it holds, at most [`MOST_TICKS`]
/// ticks: a stop of the test run counts as one tick, not the wait's end.
fn counted(cond: impl Fn() -> bool) -> bool {
    for _ in 0..MOST_TICKS {
        if cond() {
            return true;
        }
        std::thread::sleep(TICK);
    }
    cond()
}

/// A scripted clock (stamp-domain ns, from 1 s) for
/// [`open_property_source_on`]: the control thread's 500 ms stall check and
/// its UI-sound reread read it, so time passes for them only as the test
/// steps it. A stop of the test process (a timing check's freeze, both
/// threads stopped together) or a starved test thread moves neither (F-996).
struct Clock(Arc<AtomicU64>);

impl Clock {
    fn new() -> Self {
        Self(Arc::new(AtomicU64::new(1_000_000_000)))
    }

    fn now(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    /// Moves the clock on by `by`; returns the new time.
    fn step(&self, by: Duration) -> u64 {
        let by = u64::try_from(by.as_nanos()).expect("a short step");
        self.0.fetch_add(by, Ordering::AcqRel) + by
    }
}

fn open_property_source(idle_tail: Duration) -> (Audio, FakePropertySource) {
    open_property_source_with(idle_tail, None)
}

/// [`open_property_source`] on `clock`.
fn open_property_source_on(idle_tail: Duration, clock: &Clock) -> (Audio, FakePropertySource) {
    open_property_source_with(idle_tail, Some(Arc::clone(&clock.0)))
}

fn open_property_source_with(
    idle_tail: Duration,
    clock: Option<Arc<AtomicU64>>,
) -> (Audio, FakePropertySource) {
    let dev = FakeDeviceSpec {
        id: 10,
        alive: true,
        sample_rate: 48_000,
        buffer_frames: 128,
        latency: OutputLatency {
            device_ns: 1_000_000,
            stream_ns: 500_000,
            unit_ns: 0,
            safety_offset_ns: 250_000,
            out_latency_ns: 1_500_000,
            buffer_frames: 128,
            sample_rate: 48_000,
        },
    };
    let config = AudioConfig {
        frames: 128,
        idle_tail,
        ..Default::default()
    };
    match clock {
        None => FakePropertySource::open(config, Some(dev), None),
        Some(clock) => FakePropertySource::open_scripted(config, Some(dev), None, clock),
    }
    .expect("open FakePropertySource")
}

/// Polls until the last `SleepingIsAllowed` write is `want`, for up to
/// [`MUST_COME`] of counted time. The run state changes before the control
/// thread's `stop` writes the property, so a read right after a state wait
/// can still see the previous value.
fn wait_sleeping_allowed(src: &FakePropertySource, want: bool) -> bool {
    until(MUST_COME, || src.last_sleeping_allowed() == Some(want))
}

/// Plays `sound` under `scope`, loses the device, stops the loop during
/// `NoOutput`, brings the device back (nothing wanted: `Stopped`), then plays
/// an alert and returns the first callback's left channel.
fn first_callback_after_loop_stopped_during_no_output(sound: Sound, scope: Scope) -> Vec<f32> {
    let (audio, mut src) = open_property_source(Duration::from_millis(80));
    load_always_bank(&audio);
    let tx = audio.tx();
    let slot = tx.window_slot().expect("window slot");
    if scope == Scope::App {
        slot.visible(0);
    }
    let id = tx.start_loop(sound, scope).expect("start loop");
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r) = src.drive_callback(t, t, true);
    assert_eq!(r.drained, 1);
    assert!(l[16] > 0.1, "the loop plays before the loss, got {}", l[16]);

    src.set_device_alive(10, false);
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));
    tx.stop_loop(id);
    src.set_device_alive(10, true);
    assert!(
        reaches(|now| src.wait_until_state(RunState::Stopped, now)),
        "nothing is wanted once the loop is stopped"
    );

    assert_eq!(tx.play(ALERT), Sent::Queued);
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, _) = src.drive_callback(t, t, true);
    assert_eq!(audio.stats().hard_cuts, 0);
    l
}

#[test]
fn loops_stopped_while_the_unit_was_not_running_leave_no_fade_at_the_next_start() {
    // The alert alone is 0.05 from its first sample. A 64-sample tail of the
    // stopped loop would add the loop's level (0.4 Always, 0.2 app) to it.
    for (sound, scope) in [(ALARM_A, Scope::Always), (APP_LOOP, Scope::App)] {
        let l = first_callback_after_loop_stopped_during_no_output(sound, scope);
        assert!(
            (l[0] - 0.05).abs() < 1e-4,
            "{scope:?}: the first callback must hold the alert only, got {}",
            l[0]
        );
        assert!((l[100] - 0.05).abs() < 1e-4);
    }
}

// ---------------------------------------------------------------------------
// A start refused for an unloaded bank or a full ring leaves the slot free
// ---------------------------------------------------------------------------

#[test]
fn always_start_on_unloaded_bank_or_full_ring_claims_nothing() {
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            ring: 2,
            frames: 128,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            scripted_clock: None,
            ..Default::default()
        },
    )
    .expect("open FakeOutput");
    load_always_bank(&audio);
    let tx = audio.tx();

    // Unloaded bank: `Unknown`, and the claim is released.
    assert_eq!(tx.start_loop(ALT_ALARM, Scope::Always), Err(Sent::Unknown));
    assert_eq!(audio.stats().unknown, 1);
    let id = tx
        .start_loop(ALARM_A, Scope::Always)
        .expect("an Unknown start must leave the slot free");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r) = fake.drive_callback(t, t, true);
    assert_eq!(r.drained, 1);
    assert!((l[16] - 0.4).abs() < 0.01);
    tx.stop_loop(id);
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let _ = fake.drive_callback(t, t, true);

    // Full ring (capacity 2): `Full`, and the claim is released.
    assert_eq!(tx.play(ALERT), Sent::Queued);
    assert_eq!(tx.play(ALERT), Sent::Queued);
    let full_before = audio.stats().full;
    assert_eq!(tx.start_loop(ALARM_A, Scope::Always), Err(Sent::Full));
    assert_eq!(audio.stats().full, full_before + 1);
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r) = fake.drive_callback(t, t, true);
    assert_eq!(r.drained, 2);
    tx.start_loop(ALARM_A, Scope::Always)
        .expect("a Full start must leave the slot free");
    assert_eq!(audio.stats().always_refused, 0);
}

// ---------------------------------------------------------------------------
// Rate swaps: the Always voice's position is scaled to the new rate, and a
// loop whose bank is missing from the new tables is dropped and frees its slot
// ---------------------------------------------------------------------------

static RAMP_BANK: SoundBank = SoundBank {
    name: "always-ramp-bank",
    clips: &[Clip {
        name: "ramp",
        wav: &[],
    }],
};

const RAMP: Sound = Sound::new(&RAMP_BANK, 0);

#[test]
fn always_rate_swap_scales_position_and_drops_a_loop_whose_bank_is_gone() {
    let (audio, mut src) = open_property_source(Duration::from_secs(5));
    load_always_bank(&audio);
    // A ramp, so the sample read tells the position: value = pos / 512.
    let ramp: Vec<f32> = (0..512).map(|i| i as f32 / 512.0).collect();
    audio
        .load_pcm(&RAMP_BANK, vec![PcmClip::mono(ramp).expect("ramp")])
        .expect("load RAMP_BANK");
    let tx = audio.tx();

    tx.start_loop(RAMP, Scope::Always).expect("start ramp");
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r) = src.drive_callback(t, t, true);
    assert_eq!(r.drained, 1);
    assert!(
        (l[64] - 0.125).abs() < 0.005,
        "pos 64 of 512, got {}",
        l[64]
    );

    // 48 kHz -> 96 kHz after 128 frames: position 128 of 512 becomes 256 of
    // 1024, so the next callback starts at 0.25 (0.125 if left unscaled).
    src.set_device_rate(10, 96_000);
    assert!(reaches(|now| src.wait_until_sample_rate(96_000, now)));
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, r) = src.drive_callback(t, t, true);
    assert!(!r.is_silence);
    assert!(
        (l[0] - 0.25).abs() < 0.02,
        "the Always voice's position must be scaled at the swap, got {}",
        l[0]
    );

    // Unload the ramp's bank, then swap back: the new tables lack it, so the
    // playing loop is dropped, cut and counted, and its slot is freed.
    audio.unload(&RAMP_BANK);
    src.set_device_rate(10, 48_000);
    assert!(reaches(|now| src.wait_until_sample_rate(48_000, now)));
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    let cuts_before = audio.stats().hard_cuts;
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (_, _, r) = src.drive_callback(t, t, true);
    assert!(r.is_silence);
    let st = audio.stats();
    assert_eq!(st.always_dropped, 1);
    assert_eq!(st.hard_cuts, cuts_before + 1);
    tx.start_loop(ALARM_A, Scope::Always)
        .expect("the dropped loop's slot must be free");
    let t = kui_frame::timings::stamp_ns(Instant::now());
    let (l, _, _) = src.drive_callback(t, t, true);
    assert!((l[16] - 0.4).abs() < 0.01);
}

// ---------------------------------------------------------------------------
// Real-device macOS AUHAL proof (`#[ignore]`, gain 0.0, zero windows)
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", not(feature = "force-stub")))]
mod macos_always_hardware {
    use std::time::{Duration, Instant};

    use kui_audio::testing::{MacosOutputWatch, macos_timing_snapshot};
    use kui_audio::{Audio, AudioConfig, RunState, Scope, Source};

    use super::{ALARM_A, load_always_bank};

    fn wait_state(audio: &Audio, target: RunState, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if audio.run_state() == target {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        audio.run_state() == target
    }

    #[test]
    #[ignore = "real macOS AUHAL Scope::Always hidden playback + stop_loops proof (gain 0.0)"]
    fn macos_real_device_always_loop_hidden_stays_running_and_stops_on_stop_loops() {
        let watch = MacosOutputWatch::start("au3a_always_hidden");
        let audio = Audio::open(AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(120),
            ..Default::default()
        })
        .expect("Audio::open macOS AUHAL");
        audio.set_gain(Source::App, 0.0);
        audio.set_gain(Source::Feel, 0.0);
        load_always_bank(&audio);

        let tx = audio.tx();
        let _id = tx
            .start_loop(ALARM_A, Scope::Always)
            .expect("start Always loop on real macOS AUHAL");
        assert!(wait_state(
            &audio,
            RunState::Running,
            Duration::from_secs(2)
        ));

        // Stay running across > 3 idle_tails (400 ms) with zero windows open.
        std::thread::sleep(Duration::from_millis(400));
        let cb_running = macos_timing_snapshot(&audio).callbacks;
        // A device change stops and restarts the output: no result.
        if watch.report_change() {
            return;
        }
        assert_eq!(audio.run_state(), RunState::Running);
        assert_eq!(audio.stats().stops, 0);
        assert!(
            cb_running > 10,
            "expected active IO callbacks, got {cb_running}"
        );

        // Stop via `stop_loops(Scope::Always)` -> must stop after `idle_tail`.
        tx.stop_loops(Scope::Always);
        let stopped = wait_state(&audio, RunState::Stopped, Duration::from_secs(2));
        if watch.report_change() {
            return;
        }
        assert!(
            stopped,
            "real AUHAL output must stop after stop_loops(Scope::Always)"
        );
        let cb_stopped = macos_timing_snapshot(&audio).callbacks;
        println!(
            "AU3A_MACOS_ALWAYS cb_running={cb_running} cb_stopped={cb_stopped} starts={} stops={}",
            audio.stats().starts,
            audio.stats().stops
        );
        assert_eq!(audio.stats().stops, 1);
    }
}
