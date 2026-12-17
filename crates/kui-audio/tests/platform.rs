//! AU-1c macOS AUHAL output, HAL listener paths, UI-sound preference reader,
//! stall restart, stub backend and real-device hardware proofs (MT-D5 §5 AU-1c
//! tests 1–11).
//!
//! Real-device tests are `#[ignore]` and run strictly at gain `0.0` with no
//! windows opened. Each prints the default output first (`AUDIO_PROOF_OUTPUT`:
//! name, transport, latency terms; F-766). Latency and host-time bounds count
//! only on the built-in output or a wired one named in
//! `KUI_AUDIO_PINNED_OUTPUT`; a run that sees the default output change prints
//! `AUDIO_PROOF_DEVICE_CHANGED` and stops there instead of failing. Such a run
//! passes, so read its output: one that printed `AUDIO_PROOF_DEVICE_CHANGED`
//! or `AU1C_TIMING_NOT_COUNTED` proves nothing and is run again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_frame::counted::until;

use kui_audio::testing::{
    FakeDeviceSpec, FakeOutput, FakeOutputConfig, FakePropertySource, UiSoundPref,
    interpret_ui_sound_pref,
};
use kui_audio::{
    Audio, AudioConfig, Clip, OutputLatency, PcmClip, RunState, Scope, Sent, Sound, SoundBank,
    Source,
};

/// How long a wait for something that must come may run, in counted time
/// (kui-frame's `counted`): a stop of the test run, as a timing check's
/// freeze stops it whole, counts at most one poll gap.
const MUST_COME: Duration = Duration::from_mins(1);

/// Waits up to [`MUST_COME`] of counted time for a fake's `wait_until_*`
/// check to hold, asking it with a zero timeout (one look) each poll.
fn reaches(look: impl Fn(Duration) -> bool) -> bool {
    until(MUST_COME, || look(Duration::ZERO))
}

static PLAT_BANK: SoundBank = SoundBank {
    name: "platform-test-bank",
    clips: &[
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

const PLAT_ALERT: Sound = Sound::new(&PLAT_BANK, 0);
const PLAT_FEEL: Sound = Sound::new(&PLAT_BANK, 1);

fn load_plat_bank(audio: &Audio) {
    audio
        .load_pcm(
            &PLAT_BANK,
            vec![
                PcmClip::mono(vec![0.5; 256]).expect("alert clip"),
                PcmClip::mono(vec![0.25; 256]).expect("feel clip"),
            ],
        )
        .expect("load_pcm");
}

// ---------------------------------------------------------------------------
// AU-1c test 8: stub backend (`open_stub` and `--features force-stub`)
// ---------------------------------------------------------------------------

#[test]
fn stub_backend_builds_and_answers_no_output() {
    #[cfg(any(not(target_os = "macos"), feature = "force-stub"))]
    let audio = Audio::open(AudioConfig::default()).expect("open stub via Audio::open");
    #[cfg(all(target_os = "macos", not(feature = "force-stub")))]
    let audio = Audio::open_stub(AudioConfig::default()).expect("open_stub");

    assert_eq!(audio.run_state(), RunState::NoOutput);
    load_plat_bank(&audio);
    let tx = audio.tx();
    assert_eq!(tx.play(PLAT_ALERT), Sent::NoOutput);
    assert_eq!(tx.warm(), Sent::NoOutput);
    assert_eq!(tx.start_loop(PLAT_ALERT, Scope::App), Err(Sent::NoOutput));
    // No device will ever drain the stub's ring, so an `Always` loop answers
    // `NoOutput` too, however many times it is tried: its commands never
    // fill the ring (which would answer `Full`).
    for _ in 0..300 {
        assert_eq!(
            tx.start_loop(PLAT_ALERT, Scope::Always),
            Err(Sent::NoOutput)
        );
        tx.stop_loops(Scope::Always);
    }
    assert!(audio.stats().no_output >= 303);
}

// ---------------------------------------------------------------------------
// AU-1c test 5: HAL listener paths through `FakePropertySource`
// ---------------------------------------------------------------------------

#[test]
fn fake_property_source_overload_device_change_alive_return_and_service_reset() {
    let dev1 = FakeDeviceSpec {
        id: 10,
        alive: true,
        sample_rate: 48_000,
        buffer_frames: 128,
        latency: OutputLatency {
            device_ns: 1_200_000,
            stream_ns: 400_000,
            unit_ns: 100_000,
            safety_offset_ns: 300_000,
            out_latency_ns: 1_700_000,
            buffer_frames: 128,
            sample_rate: 48_000,
        },
    };
    let dev2 = FakeDeviceSpec {
        id: 20,
        alive: true,
        sample_rate: 96_000,
        buffer_frames: 256,
        latency: OutputLatency {
            device_ns: 2_000_000,
            stream_ns: 500_000,
            unit_ns: 0,
            safety_offset_ns: 400_000,
            out_latency_ns: 2_500_000,
            buffer_frames: 256,
            sample_rate: 96_000,
        },
    };

    let (audio, mut src) = FakePropertySource::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        Some(dev1),
        None,
    )
    .expect("open FakePropertySource");
    load_plat_bank(&audio);

    assert_eq!(audio.run_state(), RunState::Stopped);
    assert_eq!(src.system_listener_regs(), 1);
    assert_eq!(src.device_listener_attaches(10), 1);
    assert_eq!(src.buffer_size_requests(10), 1);
    assert_eq!(src.latency_reads(10), 1);
    assert_eq!(audio.output_latency().out_latency_ns, 1_700_000);

    // Wait briefly so the initial startup unpark settles before measuring wakes.
    std::thread::sleep(Duration::from_millis(20));
    let wakes_before_overload = audio.control_wakes();

    // 1. Overload on callback thread increments `stats.overloads` and NEVER
    // wakes the control thread.
    for _ in 0..5 {
        src.fire_overload();
    }
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(audio.stats().overloads, 5);
    assert_eq!(
        audio.control_wakes(),
        wakes_before_overload,
        "overload listener must never wake the control thread"
    );

    // 2. `hold_warm(true)` on a stopped unit starts it and writes
    // `SleepingIsAllowed = 1`.
    audio.hold_warm(true);
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    assert!(src.sleeping_allowed_writes() >= 1);
    assert_eq!(src.last_sleeping_allowed(), Some(true));

    // 3. Default-device change detaches old listeners, attaches new listeners,
    // re-requests buffer size, re-reads latencies, and swaps to the new rate.
    src.switch_default_device(Some(dev2));
    assert!(reaches(|now| src.wait_until_sample_rate(96_000, now)));
    assert_eq!(src.device_listener_detaches(10), 1);
    assert_eq!(src.device_listener_attaches(20), 1);
    assert_eq!(src.buffer_size_requests(20), 1);
    assert!(src.latency_reads(20) >= 1);
    assert_eq!(audio.output_latency().out_latency_ns, 2_500_000);
    assert_eq!(audio.output_latency().buffer_frames, 256);

    // 4. Dead device (`DeviceIsAlive = false`) transitions to `NoOutput`.
    audio.hold_warm(false);
    src.set_device_alive(20, false);
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));
    let tx = audio.tx();
    assert_eq!(tx.play(PLAT_ALERT), Sent::NoOutput);

    // 5. Device returns with nothing wanted: state reads `Stopped`, `starts`
    // is unchanged, and a later `play` answers `Queued`, starts, and plays!
    let starts_before_return = audio.stats().starts;
    src.set_device_alive(20, true);
    assert!(reaches(|now| src.wait_until_state(RunState::Stopped, now)));
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(
        audio.stats().starts,
        starts_before_return,
        "returning with nothing wanted must stay Stopped without starting"
    );
    assert_eq!(tx.play(PLAT_ALERT), Sent::Queued);
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    assert_eq!(audio.stats().starts, starts_before_return + 1);
    let (l, _, res) = src.drive_callback(10_000_000, 10_000_000, true);
    assert_eq!(res.drained, 1);
    assert!(
        (l[32] - 0.5).abs() < 0.05,
        "alert must play after device return + play, got {}",
        l[32]
    );

    // 6. Service reset re-adds system & device listeners, restarts the unit
    // while Running without inflating `stall_restarts`, and a later device
    // loss still reaches `NoOutput`.
    let sys_regs_before = src.system_listener_regs();
    let attaches_before = src.device_listener_attaches(20);
    let starts_before = audio.stats().starts;
    let stall_before = audio.stats().stall_restarts;
    src.fire_service_restarted();
    let _ = until(MUST_COME, || audio.stats().starts != starts_before);
    assert_eq!(audio.stats().starts, starts_before + 1);
    assert_eq!(
        audio.stats().stall_restarts,
        stall_before,
        "ServiceRestarted must restart the unit without incrementing stall_restarts"
    );
    assert!(src.system_listener_regs() > sys_regs_before);
    assert!(src.device_listener_attaches(20) > attaches_before);

    src.set_device_alive(20, false);
    assert!(
        reaches(|now| src.wait_until_state(RunState::NoOutput, now)),
        "device loss after service restart must still reach NoOutput"
    );
}

// ---------------------------------------------------------------------------
// AU-1c test 6: UI-sound preference reader
// ---------------------------------------------------------------------------

#[test]
fn ui_sound_preference_silences_feel_never_app_and_absent_reads_on() {
    assert!(interpret_ui_sound_pref(None));
    assert!(interpret_ui_sound_pref(Some(UiSoundPref::Bool(true))));
    assert!(!interpret_ui_sound_pref(Some(UiSoundPref::Bool(false))));
    assert!(!interpret_ui_sound_pref(Some(UiSoundPref::Int(0))));
    assert!(interpret_ui_sound_pref(Some(UiSoundPref::Int(1))));
    assert!(interpret_ui_sound_pref(Some(UiSoundPref::Other)));

    #[cfg(target_os = "macos")]
    {
        // Real CoreFoundation `CFPreferencesCopyAppValue` lookup on a key that
        // is absent must read as enabled (`true`, MT-D5 §2.9, §5 AU-1c test 6).
        assert!(
            kui_audio::testing::read_macos_cf_ui_sound_pref(
                "com.kui.absent.uiaudio.key.test",
                "com.apple.systemsound"
            ),
            "absent CFPreferences key must default to enabled"
        );
    }

    // Absent preference opens enabled (`true`).
    let (audio, mut src) = FakePropertySource::open(
        AudioConfig {
            frames: 64,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        Some(FakeDeviceSpec::default()),
        None,
    )
    .expect("open");
    load_plat_bank(&audio);
    assert!(audio.ui_sounds_enabled());

    // Setting OS pref to `false` refreshes on start: silences `Feel`, NEVER `App`.
    src.set_ui_sounds_pref(Some(UiSoundPref::Bool(false)));
    audio.hold_warm(true);
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    assert!(!audio.ui_sounds_enabled());

    let tx = audio.tx();
    assert_eq!(tx.cue_at_ns(PLAT_FEEL, 0, Source::Feel), Sent::Queued);
    let (l_feel_off, _, _) = src.drive_callback(1_000_000, 1_000_000, true);
    assert!(
        l_feel_off.iter().all(|&s| s == 0.0),
        "UI-sound off must silence Source::Feel"
    );

    assert_eq!(tx.play(PLAT_ALERT), Sent::Queued);
    let (l_app_on, _, _) = src.drive_callback(5_000_000, 5_000_000, true);
    assert!(
        (l_app_on[16] - 0.5).abs() < 0.01,
        "UI-sound off must NEVER silence Source::App, got {}",
        l_app_on[16]
    );
}

// ---------------------------------------------------------------------------
// AU-1c test 11: stall restart (500 ms triggers; 400 ms & 300 ms post-event do not)
// ---------------------------------------------------------------------------

#[test]
fn stall_restart_triggers_at_500ms_and_not_at_400ms_or_300ms_after_device_event() {
    let clock = Arc::new(AtomicU64::new(1_000_000_000));
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 64,
            idle_tail: Duration::from_millis(15),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            scripted_clock: Some(Arc::clone(&clock)),
            ..Default::default()
        },
    )
    .expect("open");
    load_plat_bank(&audio);

    audio.hold_warm(true);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // Run one callback at t = 1.0 s so `last_entry_ns = 1_000_000_000`, then
    // withhold further callbacks while queuing an alert.
    let (_, _, _) = fake.drive_callback(1_000_000_000, 1_000_000_000, true);
    let tx = audio.tx();
    assert_eq!(tx.play(PLAT_ALERT), Sent::Queued);
    let starts_before = audio.stats().starts;

    // Control 1: 400 ms gap with no callbacks restarts nothing.
    clock.store(1_400_000_000, Ordering::Release);
    fake.wake_control();
    std::thread::sleep(Duration::from_millis(45));
    assert_eq!(
        audio.stats().stall_restarts,
        0,
        "400 ms gap must not trigger stall restart"
    );

    // Control 2: device event at t = 1.4 s, then wake 300 ms later at t = 1.7 s
    // (700 ms past last callback, but only 300 ms past device event) restarts nothing.
    fake.inject_device_activity();
    std::thread::sleep(Duration::from_millis(25));
    clock.store(1_700_000_000, Ordering::Release);
    fake.wake_control();
    std::thread::sleep(Duration::from_millis(45));
    assert_eq!(
        audio.stats().stall_restarts,
        0,
        "device event 300 ms before wake must suppress stall restart"
    );

    // Trigger: advance to t = 1.9 s (500 ms past last device event and 900 ms
    // past last callback) -> must restart through `Starting` and count 1.
    clock.store(1_900_000_000, Ordering::Release);
    fake.wake_control();
    let _ = until(MUST_COME, || audio.stats().stall_restarts != 0);
    assert_eq!(
        audio.stats().stall_restarts,
        1,
        "500 ms stall must restart output once"
    );
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    assert_eq!(audio.stats().starts, starts_before + 1);

    // Once callbacks return, the queued alert that sat in the ring across the
    // stall restart plays intact!
    let (l, _, res) = fake.drive_callback(1_900_000_000, 1_900_000_000, true);
    assert_eq!(res.drained, 1, "queued alert must survive stall restart");
    assert!(
        (l[16] - 0.5).abs() < 0.01,
        "queued alert must mix after stall restart, got {}",
        l[16]
    );
}

/// Council regression (AU-1c #2, #4, #7): returning from `NoOutput` to a device
/// with a different nominal sample rate while `wanted` must configure AUHAL at
/// the active bank/client rate (`48 kHz`) until bank resampling commits
/// (`96 kHz`), `FLAG_DEVICE_ALIVE` return must refresh buffer/latency, and
/// `ServiceRestarted` from `NoOutput` must not double-restart.
#[test]
fn no_output_return_at_new_rate_starts_at_old_bank_rate_until_resample_commits() {
    use std::sync::Barrier;

    let dev10 = FakeDeviceSpec {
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
    let (audio, src) = FakePropertySource::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        Some(dev10),
        None,
    )
    .expect("open FakePropertySource");
    load_plat_bank(&audio);
    audio.hold_warm(true);
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    assert_eq!(src.applied_rates(), vec![48_000]);

    // Device dies -> NoOutput while `hold_warm(true)` stays wanted.
    src.set_device_alive(10, false);
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));

    // Pause the 96 kHz resample worker on a barrier so we can observe the exact
    // client stream format applied when leaving `NoOutput`.
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let hook_entered = Arc::clone(&entered);
    let hook_release = Arc::clone(&release);
    src.set_on_resample_hook(Some(Arc::new(move |_rate| {
        hook_entered.wait();
        hook_release.wait();
    })));

    let dev20 = FakeDeviceSpec {
        id: 20,
        alive: true,
        sample_rate: 96_000,
        buffer_frames: 256,
        latency: OutputLatency {
            device_ns: 2_000_000,
            stream_ns: 500_000,
            unit_ns: 0,
            safety_offset_ns: 300_000,
            out_latency_ns: 2_500_000,
            buffer_frames: 256,
            sample_rate: 96_000,
        },
    };
    src.switch_default_device(Some(dev20));

    // Wait for resample worker to enter barrier and control to start the unit.
    entered.wait();
    let became_running = reaches(|now| src.wait_until_state(RunState::Running, now));
    let rates_before_commit = src.applied_rates();
    // Always release the resample worker BEFORE asserting so a failure unwinds
    // without deadlocking `Audio::drop` on the background worker join.
    release.wait();

    assert!(became_running);
    // While resampling to 96 kHz is in flight, AUHAL MUST have been configured
    // at the old bank rate (48 kHz), NEVER at the not-yet-resampled 96 kHz!
    assert_eq!(
        rates_before_commit,
        vec![48_000, 48_000],
        "NoOutput -> Returned at a new device rate must configure client format at old bank rate first"
    );

    // Resampler now commits 96 kHz banks and switches AUHAL format to 96 kHz.
    assert!(reaches(|now| src.wait_until_sample_rate(96_000, now)));
    assert_eq!(src.applied_rates(), vec![48_000, 48_000, 96_000]);

    // `FLAG_DEVICE_ALIVE` false -> true refreshes buffer size and latency.
    src.set_on_resample_hook(None);
    let buf_reqs_before = src.buffer_size_requests(20);
    let lat_reads_before = src.latency_reads(20);
    src.set_device_alive(20, false);
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));
    src.set_device_alive(20, true);
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    assert!(
        src.buffer_size_requests(20) > buf_reqs_before,
        "FLAG_DEVICE_ALIVE return must re-request buffer frames"
    );
    assert!(
        src.latency_reads(20) > lat_reads_before,
        "FLAG_DEVICE_ALIVE return must re-read latency"
    );

    // `ServiceRestarted` while recovering from `NoOutput` starts once, not twice.
    let dev30_dead = FakeDeviceSpec {
        id: 30,
        alive: false,
        ..dev20
    };
    src.switch_default_device(Some(dev30_dead));
    assert!(reaches(|now| src.wait_until_state(RunState::NoOutput, now)));
    let starts_before_sr = audio.stats().starts;
    src.set_device_alive_silent(30, true);
    src.fire_service_restarted();
    assert!(reaches(|now| src.wait_until_state(RunState::Running, now)));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        audio.stats().starts,
        starts_before_sr + 1,
        "ServiceRestarted recovering from NoOutput must not double-restart"
    );
}

/// Council regression (AU-1c #3, #6): with a long `idle_tail` (30 s), a stalled
/// `Running` output still wakes and restarts within the ~500 ms stall budget
/// (not 30 s!), and `run_unit_restart` bumps `start_epoch` so queued feel cues
/// deduplicate newest-per-sound on the first callback after restart.
#[test]
fn stall_restart_under_long_idle_tail_wakes_within_stall_budget() {
    use kui_frame::timings::stamp_ns;

    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 128,
            idle_tail: Duration::from_secs(30),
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
    load_plat_bank(&audio);
    audio.hold_warm(true);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // Drive one real-time callback, then withhold callbacks WITHOUT waking
    // control manually — the park timeout itself must clamp to `STALL_THRESHOLD_NS`.
    let now_ns = stamp_ns(Instant::now());
    let _ = fake.drive_callback(now_ns, now_ns, true);

    // Queue three identical feel cues while callbacks are stalled.
    let tx = audio.tx();
    for _ in 0..3 {
        assert_eq!(tx.cue_at_ns(PLAT_FEEL, 0, Source::Feel), Sent::Queued);
    }

    let wait_start = Instant::now();
    let deadline = wait_start + Duration::from_millis(1_500);
    while audio.stats().stall_restarts == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        audio.stats().stall_restarts >= 1,
        "stalled Running output with 30 s idle_tail must restart within 1.5 s (elapsed {:?})",
        wait_start.elapsed()
    );
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // First callback after stall restart sees the bumped `start_epoch` and
    // deduplicates the 3 queued feel cues to 1 live voice.
    let resume_ns = stamp_ns(Instant::now());
    let (_, _, res) = fake.drive_callback(resume_ns, resume_ns, true);
    assert_eq!(res.drained, 3);
    assert_eq!(
        res.active_voices, 1,
        "stall restart must bump start_epoch so queued feel cues deduplicate to 1 voice"
    );
}

/// F-766: latency and host-time reads count on the built-in output, or on a
/// wired output pinned by name; never on Bluetooth or AirPlay, pinned or not.
#[cfg(target_os = "macos")]
#[test]
fn real_device_timing_counts_only_on_built_in_or_a_pinned_wired_output() {
    use kui_audio::testing::MacosOutput;
    let output = |transport: &str| MacosOutput {
        id: 1,
        name: "Wired".to_owned(),
        transport: transport.to_owned(),
        latency: OutputLatency::default(),
    };
    assert!(output("bltn").counts_with_pin(None));
    assert!(!output("usb ").counts_with_pin(None));
    assert!(output("usb ").counts_with_pin(Some("Wired")));
    assert!(!output("usb ").counts_with_pin(Some("Other")));
    for wireless in ["blue", "blea", "airp"] {
        assert!(
            !output(wireless).counts_with_pin(Some("Wired")),
            "{wireless}"
        );
    }
}

// ---------------------------------------------------------------------------
// Real-device macOS AUHAL proofs (`#[ignore]`, gain 0.0, zero windows)
// MT-D5 §5 AU-1c tests 1, 2, 3, 4, 9 and 10
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "macos", not(feature = "force-stub")))]
mod macos_hardware {
    use std::time::{Duration, Instant};

    use kui_audio::testing::{
        MacosOutputWatch, enable_macos_timing, macos_builtin_output_latency,
        macos_probe_stop_barrier, macos_timing_snapshot, reset_macos_timing,
    };
    use kui_audio::{
        Audio, AudioConfig, PcmClip, RunState, Sent, Source, TRACE_CAPACITY, VoiceTrace,
    };
    use kui_frame::timings::{stamp_ns, timing_epoch};
    use kui_frame::vsync::macos::host_time::HostClock;

    use super::{PLAT_ALERT, PLAT_BANK, load_plat_bank};

    fn wait_state(audio: &Audio, target: RunState, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if audio.run_state() == target {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        audio.run_state() == target
    }

    /// AU-1c tests 1, 2 and 9: real macOS AUHAL open, start, callback timing
    /// bounds (`0 < buf_hw_ns - entry_ns < 3 buffers`, `entry_ns` within
    /// `2 µs + bracket` of `stamp_ns(Instant::now())`), monotonic traces,
    /// idle stop, and latency term logging at gain `0.0`.
    #[test]
    #[ignore = "real macOS audio hardware proof (gain 0.0)"]
    fn macos_real_device_open_start_place_stop_timing_and_latency_log() {
        let watch = MacosOutputWatch::start("au1c_open_start_place_stop");
        let audio = Audio::open(AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(150),
            ..Default::default()
        })
        .expect("Audio::open macOS AUHAL");
        audio.set_gain(Source::App, 0.0);
        audio.set_gain(Source::Feel, 0.0);
        assert_eq!(
            audio.run_state(),
            RunState::Stopped,
            "expected live default macOS output device in Stopped state"
        );

        let lat = audio.output_latency();
        println!(
            "AU1C_LATENCY sample_rate={} buffer_frames={} device_ns={} stream_ns={} unit_ns={} out_latency_ns={} safety_offset_ns={}",
            lat.sample_rate,
            lat.buffer_frames,
            lat.device_ns,
            lat.stream_ns,
            lat.unit_ns,
            lat.out_latency_ns,
            lat.safety_offset_ns
        );
        if let Some(builtin) = macos_builtin_output_latency() {
            println!(
                "AU1C_BUILTIN_LATENCY sample_rate={} buffer_frames={} device_ns={} stream_ns={} unit_ns={} out_latency_ns={} safety_offset_ns={}",
                builtin.sample_rate,
                builtin.buffer_frames,
                builtin.device_ns,
                builtin.stream_ns,
                builtin.unit_ns,
                builtin.out_latency_ns,
                builtin.safety_offset_ns
            );
        }
        assert!(lat.sample_rate > 0);
        assert!(lat.buffer_frames > 0);
        assert_eq!(
            lat.out_latency_ns,
            lat.device_ns
                .saturating_add(lat.stream_ns)
                .saturating_add(lat.unit_ns)
        );

        load_plat_bank(&audio);
        enable_macos_timing(&audio, true);
        let tx = audio.tx();
        for _ in 0..3 {
            assert_eq!(tx.play(PLAT_ALERT), Sent::Queued);
            std::thread::sleep(Duration::from_millis(25));
        }

        let stopped = wait_state(&audio, RunState::Stopped, Duration::from_secs(3));
        if watch.report_change() {
            return;
        }
        assert!(stopped, "output must stop after idle_tail");

        let mut traces = [VoiceTrace::default(); TRACE_CAPACITY];
        let n = audio.trace(&mut traces);
        assert!(n >= 3, "expected >= 3 placed traces, got {n}");
        for pair in traces[..n].windows(2) {
            assert!(
                pair[1].buf_hw_ns >= pair[0].buf_hw_ns,
                "trace buf_hw_ns must rise monotonically: {:?} -> {:?}",
                pair[0],
                pair[1]
            );
        }

        let snap = macos_timing_snapshot(&audio);
        let buf_period_ns = ((u128::from(lat.buffer_frames) * 1_000_000_000)
            / u128::from(lat.sample_rate.max(1))) as i64;
        println!(
            "AU1C_TIMING callbacks={} samples={} min_lead_ns={} max_lead_ns={} three_buf_ns={} max_entry_err_ns={} start_bracket_ns={}",
            snap.callbacks,
            snap.timing_samples,
            snap.min_lead_ns,
            snap.max_lead_ns,
            3 * buf_period_ns,
            snap.max_entry_err_ns,
            snap.last_start_bracket_ns
        );
        assert!(snap.callbacks > 0);
        assert!(snap.timing_samples > 0);
        if !watch.counts_for_timing() {
            println!(
                "AU1C_TIMING_NOT_COUNTED: the lead and entry bounds count only on the built-in output or a pinned wired one"
            );
            return;
        }
        assert!(
            snap.min_lead_ns > 0,
            "expected 0 < buf_hw_ns - entry_ns, got min={}",
            snap.min_lead_ns
        );
        assert!(
            snap.max_lead_ns < 3 * buf_period_ns,
            "expected buf_hw_ns - entry_ns < 3 buffers ({}), got max={}",
            3 * buf_period_ns,
            snap.max_lead_ns
        );
        assert!(
            snap.max_entry_err_ns <= 2_000 + snap.last_start_bracket_ns,
            "entry_ns vs stamp_ns(Instant::now()) exceeded 2us + bracket ({} + {}): got {}",
            2_000,
            snap.last_start_bracket_ns,
            snap.max_entry_err_ns
        );
    }

    /// AU-1c test 3: two `HostClock` pairs 10 s apart agree on `epoch_host_ns`
    /// within 2 µs (asserted on pairs whose bracket met 2 µs).
    #[test]
    #[ignore = "10-second real macOS HostClock stability proof"]
    fn macos_host_clock_pairs_ten_seconds_apart_agree_within_2us() {
        // Reads no output device; the line keeps every real-device proof's
        // record alike.
        let _watch = MacosOutputWatch::start("au1c_host_clock_10s");
        let epoch = timing_epoch();
        let sample_tight = || {
            for _ in 0..32 {
                let (pair, width) = HostClock::sample_with_bracket();
                if width <= HostClock::MAX_BRACKET_NS {
                    return (pair, width);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            HostClock::sample_with_bracket()
        };

        let (p1, w1) = sample_tight();
        std::thread::sleep(Duration::from_secs(10));
        let (p2, w2) = sample_tight();

        let e1 = p1.to_host_ns(epoch);
        let e2 = p2.to_host_ns(epoch);
        let diff = e1.abs_diff(e2);
        println!("AU1C_HOST_CLOCK_10S w1_ns={w1} w2_ns={w2} e1={e1} e2={e2} diff_ns={diff}");
        assert!(
            w1 <= HostClock::MAX_BRACKET_NS && w2 <= HostClock::MAX_BRACKET_NS,
            "could not obtain <= 2us brackets: w1={w1}, w2={w2}"
        );
        assert!(
            diff <= 2_000,
            "HostClock pairs 10 s apart differed by {diff} ns (> 2000 ns)"
        );
    }

    /// AU-1c test 4: 5 s idle has 0 callbacks and 0 control wakes (`hold_warm`
    /// as positive control), `hold_warm(true)` starts a stopped unit, and a
    /// cold push after idle reports `audio/first_sound_after_idle` with H apart.
    #[test]
    #[ignore = "5-second real macOS idle-stop & cold-start proof (gain 0.0)"]
    fn macos_real_device_idle_stop_five_seconds_and_first_sound_after_idle() {
        let watch = MacosOutputWatch::start("au1c_idle_5s_first_sound");
        let audio = Audio::open(AudioConfig {
            frames: 128,
            idle_tail: Duration::from_millis(150),
            ..Default::default()
        })
        .expect("Audio::open macOS AUHAL");
        audio.set_gain(Source::App, 0.0);
        audio.set_gain(Source::Feel, 0.0);
        load_plat_bank(&audio);

        // `hold_warm(true)` on a stopped unit starts callbacks.
        assert_eq!(audio.run_state(), RunState::Stopped);
        audio.hold_warm(true);
        assert!(wait_state(
            &audio,
            RunState::Running,
            Duration::from_secs(1)
        ));
        std::thread::sleep(Duration::from_millis(60));
        let cb_warm = macos_timing_snapshot(&audio).callbacks;
        assert!(cb_warm > 0, "hold_warm(true) must start callbacks");

        // Release `hold_warm`, wait for idle stop, then observe 5 s idle.
        audio.hold_warm(false);
        assert!(wait_state(
            &audio,
            RunState::Stopped,
            Duration::from_secs(2)
        ));
        std::thread::sleep(Duration::from_millis(50));
        let cb_before_idle = macos_timing_snapshot(&audio).callbacks;
        let wakes_before_idle = audio.control_wakes();
        std::thread::sleep(Duration::from_secs(5));
        let cb_after_idle = macos_timing_snapshot(&audio).callbacks;
        let wakes_after_idle = audio.control_wakes();
        println!(
            "AU1C_IDLE_5S cb_delta={} wakes_delta={}",
            cb_after_idle - cb_before_idle,
            wakes_after_idle - wakes_before_idle
        );
        // A device change wakes the control thread: no idle result.
        if watch.report_change() {
            return;
        }
        assert_eq!(
            cb_after_idle, cb_before_idle,
            "expected 0 callbacks over 5 s idle"
        );
        assert_eq!(
            wakes_after_idle, wakes_before_idle,
            "expected 0 control-thread wakes over 5 s idle"
        );

        // Cold push after 5 s idle -> record `audio/first_sound_after_idle` & H.
        reset_macos_timing(&audio);
        enable_macos_timing(&audio, true);
        let tx = audio.tx();
        let push_ns = stamp_ns(Instant::now());
        assert_eq!(tx.play(PLAT_ALERT), Sent::Queued);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut snap = macos_timing_snapshot(&audio);
        while snap.first_drain_entry_ns == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
            snap = macos_timing_snapshot(&audio);
        }
        if watch.report_change() {
            return;
        }
        assert!(
            snap.first_drain_entry_ns > 0,
            "cold push after idle must drain in callback"
        );
        let first_sound_after_idle_ns = snap.first_drain_entry_ns.saturating_sub(push_ns);
        println!(
            "AU1C_FIRST_SOUND_AFTER_IDLE first_sound_after_idle_ns={} H_lead_ns={} cold_start_ns={} timing_counts={}",
            first_sound_after_idle_ns,
            snap.first_drain_lead_ns,
            audio.stats().last_start_ns,
            watch.counts_for_timing()
        );
    }

    /// AU-1c test 10: 300 real-device `AudioOutputUnitStop` cycles while a
    /// live-voice callback spins 2 ms, verifying `Stop` always returns strictly
    /// after the spinning callback's exit stamp (MT-D5 §8 assumption #1).
    #[test]
    #[ignore = "300-cycle real macOS AudioOutputUnitStop barrier proof (gain 0.0)"]
    fn macos_real_device_audio_output_unit_stop_barrier_300_cycles() {
        let watch = MacosOutputWatch::start("au1c_stop_barrier_300");
        let clip = PcmClip::mono(vec![0.25; 48_000]).expect("1s clip");
        let report = macos_probe_stop_barrier(300, 2_000_000, &PLAT_BANK, clip)
            .expect("macOS default output device available");
        println!(
            "AU1C_STOP_BARRIER cycles={} violations={} min_margin_ns={} max_stop_ns={} break_reason={:?} last_os_status={}",
            report.cycles_completed,
            report.violations,
            report.min_margin_ns,
            report.max_stop_ns,
            report.break_reason,
            report.last_os_status
        );
        if watch.report_change() {
            return;
        }
        assert_eq!(report.cycles_completed, 300);
        assert_eq!(
            report.violations, 0,
            "AudioOutputUnitStop returned before spinning callback exited!"
        );
        assert!(report.min_margin_ns >= 0);
    }
}
