//! Deterministic unit and headless tests for `kui-audio` AU-1a (MT-D5 §5 tests
//! 2-headless, 3, 4, 5, 6, 7, 8-headless and 10).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use kui_audio::testing::{
    FakeOutput, FakeOutputConfig, clamp_scalar, mix_add_ramp_scalar, mix_add_scalar,
};
use kui_audio::{
    Audio, AudioConfig, AudioError, Clip, LoadError, MAX_FEEL_VOICES, MAX_TAILS, MAX_VOICES,
    PcmClip, RAMP_SAMPLES, RunState, Scope, Sent, Sound, SoundBank, Source, TRACE_CAPACITY,
    VoiceTrace,
};
use kui_frame::counted::{self, Counted, unspoiled, while_running};
use kui_frame::timings::stamp_ns;

static MAIN_BANK: SoundBank = SoundBank {
    name: "test-main",
    clips: &[
        Clip {
            name: "alert0",
            wav: &[],
        },
        Clip {
            name: "alert1",
            wav: &[],
        },
        Clip {
            name: "feel0",
            wav: &[],
        },
        Clip {
            name: "feel1",
            wav: &[],
        },
        Clip {
            name: "loop0",
            wav: &[],
        },
    ],
};

static UNLOADED_BANK: SoundBank = SoundBank {
    name: "test-unloaded",
    clips: &[Clip {
        name: "missing",
        wav: &[],
    }],
};

const ALERT_0: Sound = Sound::new(&MAIN_BANK, 0);
const ALERT_1: Sound = Sound::new(&MAIN_BANK, 1);
const FEEL_0: Sound = Sound::new(&MAIN_BANK, 2);
const FEEL_1: Sound = Sound::new(&MAIN_BANK, 3);
const LOOP_0: Sound = Sound::new(&MAIN_BANK, 4);
const UNLOADED: Sound = Sound::new(&UNLOADED_BANK, 0);

fn ramp_clip(len: usize, base: f32) -> PcmClip {
    let samples: Vec<f32> = (0..len).map(|i| base + (i as f32) * 0.0001).collect();
    PcmClip::mono(samples).expect("non-empty mono clip")
}

fn const_clip(len: usize, value: f32) -> PcmClip {
    PcmClip::mono(vec![value; len]).expect("non-empty mono clip")
}

fn load_standard_bank(audio: &Audio) {
    audio
        .load_pcm(
            &MAIN_BANK,
            vec![
                const_clip(512, 0.25),
                const_clip(512, 0.125),
                const_clip(512, 0.05),
                const_clip(512, 0.025),
                ramp_clip(1000, 0.1),
            ],
        )
        .expect("load main bank");
}

fn buf_step_ns(frames: usize, sample_rate: u32) -> u64 {
    ((frames as u128) * 1_000_000_000 / (sample_rate as u128)) as u64
}

fn first_nonzero_frame(buf: &[f32]) -> Option<usize> {
    buf.iter().position(|&s| s != 0.0)
}

// ---------------------------------------------------------------------------
// Config validation & stub open
// ---------------------------------------------------------------------------

#[test]
fn config_validation_rejects_bad_ring_and_frames() {
    assert_eq!(
        Audio::open(AudioConfig {
            ring: 0,
            ..Default::default()
        })
        .unwrap_err(),
        AudioError::InvalidRingCapacity(0)
    );
    assert_eq!(
        Audio::open(AudioConfig {
            ring: 1,
            ..Default::default()
        })
        .unwrap_err(),
        AudioError::InvalidRingCapacity(1)
    );
    assert_eq!(
        Audio::open(AudioConfig {
            ring: 100,
            ..Default::default()
        })
        .unwrap_err(),
        AudioError::InvalidRingCapacity(100)
    );
    assert_eq!(
        Audio::open(AudioConfig {
            frames: 0,
            ..Default::default()
        })
        .unwrap_err(),
        AudioError::InvalidFrameCount(0)
    );
}

#[test]
fn default_stub_open_answers_no_output_and_validates_pcm_clips() {
    #[cfg(any(not(target_os = "macos"), feature = "force-stub"))]
    let audio = Audio::open(AudioConfig::default()).expect("stub open");
    #[cfg(all(target_os = "macos", not(feature = "force-stub")))]
    let audio = Audio::open_stub(AudioConfig::default()).expect("stub open");
    load_standard_bank(&audio);
    let tx = audio.tx();
    assert_eq!(tx.play(ALERT_0), Sent::NoOutput);
    assert_eq!(tx.warm(), Sent::NoOutput);
    assert_eq!(tx.start_loop(LOOP_0, Scope::App), Err(Sent::NoOutput));
    assert!(audio.stats().no_output >= 3);

    assert_eq!(PcmClip::mono(vec![]).unwrap_err(), LoadError::EmptyClip);
    assert_eq!(
        PcmClip::stereo(vec![0.1, 0.2], vec![0.1]).unwrap_err(),
        LoadError::ChannelLengthMismatch { left: 2, right: 1 }
    );
    assert_eq!(
        PcmClip::mono(vec![0.0, f32::NAN]).unwrap_err(),
        LoadError::NonFiniteSample
    );
    assert_eq!(
        PcmClip::mono(vec![f32::INFINITY]).unwrap_err(),
        LoadError::NonFiniteSample
    );
    assert_eq!(
        PcmClip::mono(vec![f32::NEG_INFINITY]).unwrap_err(),
        LoadError::NonFiniteSample
    );
    assert_eq!(
        PcmClip::stereo(vec![0.0, 0.5], vec![0.0, f32::NAN]).unwrap_err(),
        LoadError::NonFiniteSample
    );
    assert_eq!(
        PcmClip::stereo(vec![f32::NEG_INFINITY], vec![0.0]).unwrap_err(),
        LoadError::NonFiniteSample
    );
    assert_eq!(
        audio.load_pcm(&UNLOADED_BANK, vec![]).unwrap_err(),
        LoadError::ClipCountMismatch {
            expected: 1,
            got: 0
        }
    );
}

// ---------------------------------------------------------------------------
// Test 2 (headless): wake on Quiesced abandons stop with stops == 0
// ---------------------------------------------------------------------------

#[test]
fn push_after_io_quiesced_abandons_stop_and_next_callback_places_it() {
    let (audio, mut fake) =
        FakeOutput::open_manual(AudioConfig::default(), FakeOutputConfig::default())
            .expect("manual open");
    load_standard_bank(&audio);
    let tx = audio.tx();

    assert!(fake.manual_start());
    assert_eq!(fake.run_state(), RunState::Running);

    // Control begins stop -> Stopping; IO callback sees empty ring and no
    // voices -> CASes Stopping -> Quiesced.
    assert!(fake.manual_begin_stop());
    assert_eq!(fake.run_state(), RunState::Stopping);
    let (_, _, res) = fake.drive_callback(10_000, 10_000, true);
    assert!(res.is_silence);
    assert_eq!(fake.run_state(), RunState::Quiesced);

    // Producer pushes alert AFTER IO moved to Quiesced and BEFORE control wakes.
    assert_eq!(tx.play(ALERT_0), Sent::Queued);

    // Control polls Quiesced: sees wanted == true -> abandons stop back to Running!
    let stopped = fake.manual_poll_stopping(false);
    assert!(
        !stopped,
        "stop must be abandoned when wanted is true on Quiesced"
    );
    assert_eq!(audio.stats().stops, 0);
    assert_eq!(fake.run_state(), RunState::Running);

    // Next callback drains and places the alert.
    let (left, _, res) = fake.drive_callback(20_000, 20_000, true);
    assert_eq!(res.drained, 1);
    assert!(!res.is_silence);
    assert_eq!(left[0], 0.25);
}

// ---------------------------------------------------------------------------
// Test 3: Full, Unknown, NoOutput / Closed
// ---------------------------------------------------------------------------

#[test]
fn full_unknown_and_no_output_return_without_waiting() {
    let cfg = AudioConfig {
        ring: 8,
        frames: 128,
        idle_tail: Duration::from_secs(2),
        ..Default::default()
    };
    let (audio, fake) =
        FakeOutput::open_manual(cfg, FakeOutputConfig::default()).expect("manual open");
    load_standard_bank(&audio);
    let tx = audio.tx();

    // Unloaded bank -> Unknown, counted.
    assert_eq!(tx.play(UNLOADED), Sent::Unknown);
    assert_eq!(audio.stats().unknown, 1);

    // Fill ring to capacity (8), then capacity + 1 -> Full, counted.
    assert!(fake.manual_start());
    for _ in 0..8 {
        assert_eq!(tx.play(ALERT_0), Sent::Queued);
    }
    assert_eq!(tx.play(ALERT_0), Sent::Full);
    assert_eq!(audio.stats().full, 1);
    assert_eq!(audio.stats().queued, 8);

    // NoOutput state -> NoOutput, nothing pushed.
    fake.manual_device_lost();
    assert_eq!(fake.run_state(), RunState::NoOutput);
    assert_eq!(tx.play(ALERT_0), Sent::NoOutput);
    assert_eq!(audio.stats().no_output, 1);

    // Closed state -> NoOutput, nothing pushed.
    drop(audio);
    assert_eq!(fake.run_state(), RunState::Closed);
    assert_eq!(tx.play(ALERT_0), Sent::NoOutput);
}

// ---------------------------------------------------------------------------
// Test 4: 300 feel pushes while stopped, then alert placed first + coalesced
// ---------------------------------------------------------------------------

#[test]
fn feel_sheds_while_stopped_alert_placed_first_and_newest_feel_per_sound_wins() {
    let (audio, mut fake) =
        FakeOutput::open_manual(AudioConfig::default(), FakeOutputConfig::default())
            .expect("manual open");
    load_standard_bank(&audio);
    let tx = audio.tx();
    assert_eq!(fake.run_state(), RunState::Stopped);

    // 300 feel pushes while stopped (alternating FEEL_0 and FEEL_1).
    let mut feel_queued = 0u64;
    let mut feel_shed = 0u64;
    for i in 0..300 {
        let sound = if i % 2 == 0 { FEEL_0 } else { FEEL_1 };
        match tx.cue_at_ns(sound, 0, Source::Feel) {
            Sent::Queued => feel_queued += 1,
            Sent::Full => feel_shed += 1,
            other => panic!("unexpected send outcome: {other:?}"),
        }
    }
    assert_eq!(
        feel_queued, 16,
        "only 16 feel cues enter ring while stopped"
    );
    assert_eq!(feel_shed, 284, "remaining 284 feel cues shed");
    assert_eq!(audio.stats().feel_shed, 284);
    assert_eq!(
        audio.stats().full,
        0,
        "shed feel counts feel_shed, not full"
    );

    // Alert pushed next still succeeds with 240 slots of headroom.
    assert_eq!(tx.play(ALERT_0), Sent::Queued);

    // Start output and run first callback.
    assert!(fake.manual_start());
    let (_, _, res) = fake.drive_callback(1_000_000, 1_000_000, true);
    assert_eq!(res.drained, 17);

    // Trace must place ALERT_0 FIRST, followed by FEEL_0 once and FEEL_1 once.
    let mut trace = [VoiceTrace::default(); TRACE_CAPACITY];
    let n = audio.trace(&mut trace);
    assert_eq!(n, 3, "alert + 1 newest FEEL_0 + 1 newest FEEL_1");
    assert_eq!(trace[0].sound, Some(ALERT_0));
    assert_eq!(trace[0].source, Source::App);
    assert_eq!(trace[1].source, Source::Feel);
    assert_eq!(trace[2].source, Source::Feel);
    assert_ne!(trace[1].sound, trace[2].sound);
    assert_eq!(
        audio.stats().stale,
        14,
        "14 older duplicate feel cues dropped as stale"
    );
}

// ---------------------------------------------------------------------------
// Test 5: Placement accuracy across 44.1 / 48 / 96 kHz, jitter, past & horizon
// ---------------------------------------------------------------------------

#[test]
fn placement_error_within_one_sample_at_three_sample_rates() {
    for &rate in &[44_100_u32, 48_000_u32, 96_000_u32] {
        let cfg = AudioConfig {
            frames: 128,
            ..Default::default()
        };
        let (audio, mut fake) = FakeOutput::open_manual(
            cfg,
            FakeOutputConfig {
                sample_rate: rate,
                out_latency_ns: 2_000_000, // 2 ms scripted latency
                ..Default::default()
            },
        )
        .expect("manual open");
        audio
            .load_pcm(
                &MAIN_BANK,
                vec![
                    const_clip(4, 1.0),
                    const_clip(4, 0.5),
                    const_clip(4, 0.25),
                    const_clip(4, 0.125),
                    const_clip(4, 0.1),
                ],
            )
            .expect("load");
        let tx = audio.tx();
        assert!(fake.manual_start());

        let base_hw = 100_000_000_u64;
        let latency = 2_000_000_u64;
        let base_audible = base_hw + latency;
        let buf_ns = buf_step_ns(128, rate);

        // Test inside buffer (0, fractional 1/4 sample, mid, edge frame 127
        // below and above exact boundary) and beyond buffer (in buffer 2).
        let target_frames: [f64; 6] = [0.0, 0.25, 37.3, 126.9, 127.0, 175.6];
        for (case_idx, &exact_frame) in target_frames.iter().enumerate() {
            let delta_ns = (exact_frame * 1_000_000_000.0 / f64::from(rate)).round() as u64;
            let at_ns = base_audible + delta_ns;
            assert_eq!(tx.cue_at_ns(ALERT_0, at_ns, Source::App), Sent::Queued);

            let (l0, _, _) = fake.drive_callback(base_hw, base_hw, true);
            let (l1, _, _) = fake.drive_callback(base_hw + buf_ns, base_hw + buf_ns, true);

            let placed = if let Some(f) = first_nonzero_frame(&l0) {
                f
            } else if let Some(f) = first_nonzero_frame(&l1) {
                128 + f
            } else {
                panic!("rate {rate} case {case_idx}: voice never sounded");
            };

            let exact_actual = (at_ns - base_audible) as f64 * f64::from(rate) / 1e9;
            let err = placed as f64 - exact_actual;
            assert!(
                (-1e-9..=1.0 + 1e-9).contains(&err),
                "rate {rate} case {case_idx}: ceil placement must be in [0, 1] samples, got placed={placed}, exact={exact_actual:.4}, err={err:.4}"
            );

            // Drain remainder of 4-sample clip before next case.
            let _ = fake.drive_callback(base_hw + 2 * buf_ns, base_hw + 2 * buf_ns, true);
        }
    }
}

#[test]
fn pending_voice_recomputes_offset_from_jittered_buffer_timestamp() {
    let rate = 48_000_u32;
    let (audio, mut fake) = FakeOutput::open_manual(
        AudioConfig {
            frames: 128,
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: rate,
            out_latency_ns: 0,
            ..Default::default()
        },
    )
    .expect("manual open");
    audio
        .load_pcm(
            &MAIN_BANK,
            vec![
                const_clip(4, 1.0),
                const_clip(4, 0.5),
                const_clip(4, 0.25),
                const_clip(4, 0.125),
                const_clip(4, 0.1),
            ],
        )
        .expect("load");
    let tx = audio.tx();
    assert!(fake.manual_start());

    let buf0_ns = 10_000_000_u64;
    // Target is 200 frames after buf0_ns (in buffer 1 at frame 72 normally).
    let target_ns = buf0_ns + buf_step_ns(200, rate);
    assert_eq!(tx.cue_at_ns(ALERT_0, target_ns, Source::App), Sent::Queued);

    // Buffer 0: voice stays pending (offset = 200 >= 128).
    let (l0, _, res0) = fake.drive_callback(buf0_ns, buf0_ns, true);
    assert!(res0.is_silence);
    assert_eq!(res0.active_voices, 1);
    assert!(first_nonzero_frame(&l0).is_none());

    // Buffer 1 arrives jittered +20 frames later than nominal (at 148 frames
    // after buf0_ns instead of 128). Recomputing from buffer 1's own timestamp
    // places the voice at frame 200 - 148 = 52 (whereas decrementing would put
    // it at frame 72!).
    let buf1_jittered_ns = buf0_ns + buf_step_ns(148, rate);
    let (l1, _, res1) = fake.drive_callback(buf1_jittered_ns, buf1_jittered_ns, true);
    assert!(!res1.is_silence);
    let placed = first_nonzero_frame(&l1).expect("placed in buffer 1");
    assert!(
        placed.abs_diff(52) <= 1,
        "expected recomputed frame ~52 under jitter, got {placed} (decrement bug would give 72)"
    );
}

#[test]
fn past_staged_vs_play_at_horizon_stale_and_no_catch_up() {
    let (audio, mut fake) = FakeOutput::open_manual(
        AudioConfig {
            frames: 128,
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 1_000_000,
            ..Default::default()
        },
    )
    .expect("manual open");
    // Distinct sample ramp so skipping in (catch-up) is immediately visible.
    let ramp: Vec<f32> = (1..=256).map(|i| (i as f32) / 1000.0).collect();
    audio
        .load_pcm(
            &MAIN_BANK,
            vec![
                PcmClip::mono(ramp.clone()).unwrap(),
                PcmClip::mono(ramp.clone()).unwrap(),
                PcmClip::mono(ramp.clone()).unwrap(),
                PcmClip::mono(ramp).unwrap(),
                const_clip(64, 0.5),
            ],
        )
        .expect("load");
    let tx = audio.tx();
    assert!(fake.manual_start());

    let hw = 500_000_000_u64;
    let audible = hw + 1_000_000;

    // 1. `play` vs `play_at(past)` place identically at sample 0 (no catch-up).
    assert_eq!(tx.play(ALERT_0), Sent::Queued);
    let (l_play, _, _) = fake.drive_callback(hw, hw, true);
    assert_eq!(l_play[0], 0.001, "must start at clip sample 0");
    assert_eq!(audio.stats().late_at, 0, "play never counts late");
    assert_eq!(audio.stats().late_frame, [0, 0]);

    // Drain rest of ALERT_0 (256 frames total).
    let _ = fake.drive_callback(hw + 3_000_000, hw + 3_000_000, true);

    let past_instant = Instant::now();
    let past_stamp = stamp_ns(past_instant);
    let hw_after = past_stamp + 200_000_000; // 200 ms after past_instant!
    assert_eq!(tx.play_at(ALERT_0, past_instant), Sent::Queued);
    let (l_past, _, _) = fake.drive_callback(hw_after, hw_after, true);
    assert_eq!(
        l_past, l_play,
        "play_at(past) and play must place identically with zero catch-up"
    );
    assert_eq!(audio.stats().late_at, 1, "past play_at counts late_at");
    assert!(audio.stats().late_at_ns_max >= 200_000_000);
    assert_eq!(audio.stats().late_frame, [0, 0]);
    let _ = fake.drive_callback(hw_after + 3_000_000, hw_after + 3_000_000, true);

    // 2. Past staged App cue counts late_frame[App] and NEVER late_at.
    assert_eq!(
        tx.cue_at_ns(ALERT_1, hw_after - 5_000_000, Source::App),
        Sent::Queued
    );
    let (l_staged_app, _, _) = fake.drive_callback(hw_after, hw_after, true);
    assert_eq!(
        l_staged_app[0], 0.001,
        "past staged App cue starts at sample 0"
    );
    assert_eq!(audio.stats().late_frame[Source::App as usize], 1);
    assert_eq!(audio.stats().late_frame[Source::Feel as usize], 0);
    assert_eq!(
        audio.stats().late_at,
        1,
        "staged App cue must not increment late_at"
    );
    let _ = fake.drive_callback(hw_after + 3_000_000, hw_after + 3_000_000, true);

    // 3. Stale feel (> 150 ms before buf_hw_ns) drops; stale alert (> 150 ms) plays!
    assert_eq!(
        tx.cue_at_ns(FEEL_0, hw_after - 200_000_000, Source::Feel),
        Sent::Queued
    );
    let (_, _, res_stale_feel) = fake.drive_callback(hw_after, hw_after, true);
    assert!(res_stale_feel.is_silence);
    assert_eq!(audio.stats().stale, 1);

    assert_eq!(
        tx.cue_at_ns(ALERT_1, hw_after - 200_000_000, Source::App),
        Sent::Queued
    );
    let (l_stale_alert, _, res_stale_alert) = fake.drive_callback(hw_after, hw_after, true);
    assert!(!res_stale_alert.is_silence);
    assert_eq!(
        l_stale_alert[0], 0.001,
        "stale alert still plays from sample 0"
    );
    let _ = fake.drive_callback(hw_after + 3_000_000, hw_after + 3_000_000, true);

    // 4. More than 1 s ahead drops and counts too_far.
    assert_eq!(
        tx.cue_at_ns(ALERT_0, audible + 1_500_000_000, Source::App),
        Sent::Queued
    );
    let (_, _, res_far) = fake.drive_callback(hw, hw, true);
    assert!(res_far.is_silence);
    assert_eq!(audio.stats().too_far, 1);

    // 5. Invalid host time plays at offset 0 and counts invalid_host_time.
    assert_eq!(
        tx.cue_at_ns(ALERT_0, hw + 500_000, Source::App),
        Sent::Queued
    );
    let (l_inv, _, _) = fake.drive_callback(hw, hw, false);
    assert_eq!(l_inv[0], 0.001);
    assert_eq!(audio.stats().invalid_host_time, 1);
}

// ---------------------------------------------------------------------------
// Test 6: Voices, caps, steal order, 64-sample fade tail, hard cuts
// ---------------------------------------------------------------------------

#[test]
fn voice_caps_steal_order_fade_tail_and_hard_cuts() {
    let (audio, mut fake) = FakeOutput::open_manual(
        AudioConfig {
            frames: 128,
            ..Default::default()
        },
        FakeOutputConfig::default(),
    )
    .expect("manual open");
    // Distinct amplitudes so we can observe which voice survived / faded.
    audio
        .load_pcm(
            &MAIN_BANK,
            vec![
                const_clip(1024, 0.01),  // ALERT_0
                const_clip(1024, 0.02),  // ALERT_1
                const_clip(1024, 0.005), // FEEL_0
                const_clip(1024, 0.008), // FEEL_1
                const_clip(1024, 0.004), // LOOP_0
            ],
        )
        .expect("load");
    let tx = audio.tx();
    assert!(fake.manual_start());
    // Clear first-after-start coalescing so steady-state voice caps apply.
    let _ = fake.drive_callback(500, 500, true);

    // 1. Feel cap = 8: 9th feel steals oldest feel (creates 1 fade tail).
    for _ in 0..MAX_FEEL_VOICES {
        assert_eq!(tx.cue_at_ns(FEEL_0, 0, Source::Feel), Sent::Queued);
    }
    let (_, _, res) = fake.drive_callback(1000, 1000, true);
    assert_eq!(res.active_voices, MAX_FEEL_VOICES as u32);
    assert_eq!(audio.stats().stolen, 0);

    assert_eq!(tx.cue_at_ns(FEEL_1, 0, Source::Feel), Sent::Queued);
    let (_, _, res) = fake.drive_callback(2000, 2000, true);
    assert_eq!(audio.stats().stolen, 1);
    assert_eq!(audio.stats().hard_cuts, 0);
    // 8 feel voices + 0 remaining tail (64-sample tail finishes inside 128-frame buffer!).
    assert_eq!(res.active_voices, MAX_FEEL_VOICES as u32);

    // 2. Fill remaining 24 voice slots with alerts (total = 32: 8 feel + 24 alert).
    for _ in 0..(MAX_VOICES - MAX_FEEL_VOICES) {
        assert_eq!(tx.play(ALERT_0), Sent::Queued);
    }
    let (_, _, res) = fake.drive_callback(3000, 3000, true);
    assert_eq!(res.active_voices, MAX_VOICES as u32);

    // 3. Push 5 more alerts in ONE callback: steals 5 of the 8 feel voices!
    // First 4 get the 4 tail slots; the 5th has no free tail -> 1 hard cut!
    for _ in 0..=MAX_TAILS {
        assert_eq!(tx.play(ALERT_1), Sent::Queued);
    }
    let _ = fake.drive_callback(4000, 4000, true);
    assert_eq!(audio.stats().stolen, 1 + (MAX_TAILS as u64 + 1));
    assert_eq!(audio.stats().hard_cuts, 1);

    // 4. Steal remaining 3 feel voices, then steal oldest alert when 0 feel remain.
    for _ in 0..4 {
        assert_eq!(tx.play(ALERT_1), Sent::Queued);
    }
    let _ = fake.drive_callback(5000, 5000, true);
    assert_eq!(audio.stats().stolen, 1 + 5 + 4);

    // 5. With all 32 voices now alerts (0 feel), a feel cue is refused (never steals alerts).
    assert_eq!(tx.cue_at_ns(FEEL_0, 0, Source::Feel), Sent::Queued);
    let _ = fake.drive_callback(6000, 6000, true);
    assert_eq!(audio.stats().refused_voice, 1);

    // 6. App-loop cap of 4: 4 live app loops succeed, 5th answers Busy.
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(tx.start_loop(LOOP_0, Scope::App).expect("loop slot"));
    }
    assert_eq!(tx.start_loop(LOOP_0, Scope::App), Err(Sent::Busy));
    for id in ids {
        tx.stop_loop(id);
    }
}

#[test]
fn fade_tail_ramps_linearly_over_64_samples() {
    let (audio, mut fake) = FakeOutput::open_manual(
        AudioConfig {
            frames: 128,
            ..Default::default()
        },
        FakeOutputConfig::default(),
    )
    .expect("manual open");
    // Constant 1.0 for LOOP_0 so fade envelope is directly visible in output.
    audio
        .load_pcm(
            &MAIN_BANK,
            vec![
                const_clip(256, 1.0),
                const_clip(256, 1.0),
                const_clip(256, 1.0),
                const_clip(256, 1.0),
                const_clip(256, 1.0),
            ],
        )
        .expect("load");
    let tx = audio.tx();
    let slot = tx.window_slot().expect("slot");
    slot.visible(0);
    assert!(fake.manual_start());

    let id = tx.start_loop(LOOP_0, Scope::App).expect("loop");
    let (l0, _, _) = fake.drive_callback(1000, 1000, true);
    assert_eq!(l0[0], 1.0);

    // Stop loop -> moves to 64-sample fade tail on next callback.
    tx.stop_loop(id);
    let (l1, _, _) = fake.drive_callback(2000, 2000, true);
    for (i, &sample) in l1.iter().enumerate().take(RAMP_SAMPLES) {
        let expected = ((RAMP_SAMPLES - 1 - i) as f32) / (RAMP_SAMPLES as f32);
        assert!(
            (sample - expected).abs() < 1e-6,
            "sample {i}: got {sample}, expected {expected}",
        );
    }
    for (i, &s) in l1.iter().enumerate().skip(RAMP_SAMPLES) {
        assert_eq!(s, 0.0, "sample {i} after 64-sample tail must be silent");
    }
}

// ---------------------------------------------------------------------------
// Test 7: Mixer NEON equals scalar to the exact bit over 10,000 random cases
// ---------------------------------------------------------------------------

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_f32(&mut self) -> f32 {
        let r = self.next_u64();
        // Mix regular values in [-2.0, 2.0] with edge cases (±0.0, ±1.0, tiny).
        match r & 0x3F {
            0 => 0.0,
            1 => -0.0,
            2 => 1.0,
            3 => -1.0,
            4 => 1.0e-30,
            5 => -1.0e-30,
            _ => {
                let u = ((r >> 8) as u32) as f32 / (u32::MAX as f32);
                (u * 4.0) - 2.0
            }
        }
    }
}

#[test]
fn mixer_neon_equals_scalar_to_the_bit_over_10000_random_cases() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);

    #[cfg(target_arch = "aarch64")]
    {
        use kui_audio::testing::{clamp_neon, mix_add_neon, mix_add_ramp_neon};

        for case in 0..10_000_usize {
            let len = match case % 7 {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 7,
                4 => 15,
                5 => 128,
                _ => 1 + (rng.next_u64() as usize % 135),
            };
            let mut dst_scalar: Vec<f32> = (0..len).map(|_| rng.next_f32()).collect();
            let mut dst_neon = dst_scalar.clone();
            let src: Vec<f32> = (0..len).map(|_| rng.next_f32()).collect();
            let gain = rng.next_f32();

            mix_add_scalar(&mut dst_scalar, &src, gain);
            mix_add_neon(&mut dst_neon, &src, gain);
            for i in 0..len {
                assert_eq!(
                    dst_neon[i].to_bits(),
                    dst_scalar[i].to_bits(),
                    "mix_add mismatch case={case} len={len} i={i}: neon={} scalar={}",
                    dst_neon[i],
                    dst_scalar[i]
                );
            }

            let start = rng.next_f32();
            let step = rng.next_f32() * 0.01;
            mix_add_ramp_scalar(&mut dst_scalar, &src, start, step);
            mix_add_ramp_neon(&mut dst_neon, &src, start, step);
            for i in 0..len {
                assert_eq!(
                    dst_neon[i].to_bits(),
                    dst_scalar[i].to_bits(),
                    "mix_add_ramp mismatch case={case} len={len} i={i}"
                );
            }

            clamp_scalar(&mut dst_scalar);
            clamp_neon(&mut dst_neon);
            for i in 0..len {
                assert_eq!(
                    dst_neon[i].to_bits(),
                    dst_scalar[i].to_bits(),
                    "clamp mismatch case={case} len={len} i={i}"
                );
            }
        }

        // Explicit edge-case clamp bit-exactness including `±Inf`, `±0.0`,
        // subnormals, and extreme finite magnitudes across SIMD + scalar tails.
        let clamp_edges: [f32; 12] = [
            f32::NEG_INFINITY,
            f32::MIN,
            -2.0,
            -1.0,
            -1.0e-30,
            -0.0,
            0.0,
            1.0e-30,
            1.0,
            2.0,
            f32::MAX,
            f32::INFINITY,
        ];
        for len in 1..=clamp_edges.len() {
            let mut s = clamp_edges[..len].to_vec();
            let mut n = s.clone();
            clamp_scalar(&mut s);
            clamp_neon(&mut n);
            for i in 0..len {
                assert_eq!(
                    n[i].to_bits(),
                    s[i].to_bits(),
                    "edge clamp mismatch len={len} i={i}: neon={} scalar={}",
                    n[i],
                    s[i]
                );
            }
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut buf = vec![-2.0, -0.0, 0.5, 2.0];
        let src = vec![0.5, 0.5, 0.5, 0.5];
        mix_add_scalar(&mut buf, &src, 0.5);
        mix_add_ramp_scalar(&mut buf, &src, 0.1, 0.01);
        clamp_scalar(&mut buf);
        assert_eq!(buf[0], -1.0);
        assert_eq!(buf[3], 1.0);
        let _ = rng.next_f32();
    }
}

// ---------------------------------------------------------------------------
// Test 8: Visibility and app-scoped loops
// ---------------------------------------------------------------------------

#[test]
fn hundred_hidden_visible_flips_with_no_loop_start_nothing_with_control() {
    let cfg = AudioConfig {
        frames: 128,
        idle_tail: Duration::from_millis(10),
        ..Default::default()
    };
    let (audio, mut fake) = FakeOutput::open(cfg, FakeOutputConfig::default()).expect("open");
    load_standard_bank(&audio);
    let tx = audio.tx();
    let slot = tx.window_slot().expect("window slot");

    // 100 hidden/visible flips with no loop -> starts == 0.
    for i in 0..100_u64 {
        slot.visible(i * 1_000_000);
        slot.hidden();
    }
    thread::sleep(Duration::from_millis(15));
    assert_eq!(
        audio.stats().starts,
        0,
        "flips with no loop must start nothing"
    );
    assert_eq!(fake.run_state(), RunState::Stopped);

    // Positive control: with an app loop set and each hidden spell longer than
    // idle_tail, each exposure starts the output once!
    let loop_id = tx.start_loop(LOOP_0, Scope::App).expect("start loop");
    let mut ts = 10_000_000_u64;
    for exposure in 1..=3_u64 {
        slot.visible(ts);
        assert!(
            reaches(|now| fake.wait_until_state(RunState::Running, now)),
            "exposure {exposure} must start output"
        );
        // Run one callback so loop plays, then hide and let output idle-stop.
        let (_, _, res) = fake.drive_callback(ts, ts, true);
        assert!(!res.is_silence, "loop must play while visible");
        ts += 3_000_000;

        slot.hidden();
        // Drive callbacks until IO acknowledges Quiesced and control stops.
        let mut stop_counted = Counted::start();
        while fake.run_state() != RunState::Stopped && stop_counted.read() < MUST_COME {
            let _ = fake.drive_callback(ts, ts, true);
            ts += 3_000_000;
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            fake.run_state(),
            RunState::Stopped,
            "hidden spell {exposure} must stop output"
        );
        assert_eq!(audio.stats().starts, exposure);
    }
    tx.stop_loop(loop_id);
}

#[test]
fn loop_visibility_edge_cases_and_closed_form_resume_phase() {
    let cfg = AudioConfig {
        ring: 4,
        frames: 128,
        idle_tail: Duration::from_millis(15),
        ..Default::default()
    };
    let (audio, mut fake) = FakeOutput::open_manual(
        cfg,
        FakeOutputConfig {
            sample_rate: 48_000,
            out_latency_ns: 0,
            ..Default::default()
        },
    )
    .expect("manual open");
    // Distinct clip values: sample k has value (k + 1) / 2000.0 so phase is
    // uniquely identifiable to the exact sample.
    let loop_len = 1000usize;
    let loop_samples: Vec<f32> = (0..loop_len).map(|k| ((k + 1) as f32) / 2000.0).collect();
    audio
        .load_pcm(
            &MAIN_BANK,
            vec![
                const_clip(64, 0.2),
                const_clip(64, 0.2),
                const_clip(64, 0.2),
                const_clip(64, 0.2),
                PcmClip::mono(loop_samples.clone()).unwrap(),
            ],
        )
        .expect("load");
    let tx = audio.tx();
    let slot = tx.window_slot().expect("slot");
    slot.visible(0);
    assert!(fake.manual_start());

    let origin_ns = 10_000_000_u64;
    let loop_id = tx.start_loop(LOOP_0, Scope::App).expect("loop");
    let (l0, _, res0) = fake.drive_callback(origin_ns, origin_ns, true);
    assert!(!res0.is_silence);
    assert_eq!(l0[0], loop_samples[0]);

    // 1. Fill the ring completely, then call hidden() -> STILL parks the loop!
    for _ in 0..4 {
        assert_eq!(tx.play(ALERT_0), Sent::Queued);
    }
    assert_eq!(tx.play(ALERT_0), Sent::Full);
    slot.hidden();
    // Drain the 4 alerts (64 samples each, finish inside 128-frame buffer) + verify loop is parked!
    let _ = fake.drive_callback(origin_ns + 3_000_000, origin_ns + 3_000_000, true);
    let (l_parked, _, res_parked) =
        fake.drive_callback(origin_ns + 6_000_000, origin_ns + 6_000_000, true);
    assert!(res_parked.is_silence, "parked loop must mix 0 samples");
    assert!(l_parked.iter().all(|&s| s == 0.0));

    // 2. Resume after 10 ms (480 frames at 48 kHz) -> closed-form phase = 480 % 1000 = 480,
    //    NOT parked position 128! Plus 64-sample fade-in.
    let resume_ns = origin_ns + 10_000_000;
    slot.visible(resume_ns);
    let (l_resumed, _, res_resumed) = fake.drive_callback(resume_ns, resume_ns, true);
    assert!(!res_resumed.is_silence);
    // Sample 0 has fade-in gain 1/64 applied to loop_samples[480].
    let expected_0 = loop_samples[480] * (1.0 / 64.0);
    assert!(
        (l_resumed[0] - expected_0).abs() < 1e-6,
        "resume sample 0: got {}, expected {expected_0} (phase 480)",
        l_resumed[0]
    );
    // Sample 64 (after 64-sample fade-in completes) has full gain 1.0 at phase 480 + 64 = 544!
    let expected_64 = loop_samples[544];
    assert!(
        (l_resumed[64] - expected_64).abs() < 1e-6,
        "resume sample 64: got {}, expected {expected_64} (phase 544)",
        l_resumed[64]
    );

    // 3. visible() after IO moved Stopping -> Quiesced abandons stop (stops == 0)
    //    and resumes loop in phase!
    slot.hidden();
    assert!(fake.manual_begin_stop());
    let (_, _, res_q) = fake.drive_callback(origin_ns + 20_000_000, origin_ns + 20_000_000, true);
    assert!(res_q.is_silence);
    assert_eq!(fake.run_state(), RunState::Quiesced);

    let second_resume_ns = origin_ns + 25_000_000; // 1200 frames -> phase 1200 % 1000 = 200
    slot.visible(second_resume_ns);
    let stopped = fake.manual_poll_stopping(false);
    assert!(!stopped, "visible() on Quiesced must abandon stop");
    assert_eq!(audio.stats().stops, 0);
    assert_eq!(fake.run_state(), RunState::Running);

    let (l_resumed2, _, _) = fake.drive_callback(second_resume_ns, second_resume_ns, true);
    let expected_after_fade = loop_samples[200 + 64];
    assert!(
        (l_resumed2[64] - expected_after_fade).abs() < 1e-6,
        "resume after Quiesced: got {}, expected {expected_after_fade} (phase 264)",
        l_resumed2[64]
    );

    // 4. Hidden during NoOutput, then device returns -> loop stays parked and
    //    output stays Stopped!
    fake.manual_device_lost();
    assert_eq!(fake.run_state(), RunState::NoOutput);
    slot.hidden();
    let restarted = fake.manual_device_returned();
    assert!(
        !restarted,
        "returning device with loop hidden must not start"
    );
    assert_eq!(fake.run_state(), RunState::Stopped);

    // 5. Dropping the last visible WindowSlot parks the loop.
    assert!(fake.manual_start());
    slot.visible(origin_ns + 30_000_000);
    let (_, _, res_vis) = fake.drive_callback(origin_ns + 30_000_000, origin_ns + 30_000_000, true);
    assert!(!res_vis.is_silence);
    drop(slot);
    let (_, _, res_drop) =
        fake.drive_callback(origin_ns + 33_000_000, origin_ns + 33_000_000, true);
    assert!(res_drop.is_silence, "dropping last visible slot parks loop");

    // 6. Stale LoopId stops nothing.
    tx.stop_loop(loop_id);
    let slot2 = tx.window_slot().expect("slot reused after drop");
    slot2.visible(origin_ns + 40_000_000);
    let new_id = tx.start_loop(LOOP_0, Scope::App).expect("reused loop slot");
    assert_ne!(new_id, loop_id);
    let _ = fake.drive_callback(origin_ns + 40_000_000, origin_ns + 40_000_000, true);
    // Old stale id must NOT stop new_id!
    tx.stop_loop(loop_id);
    let (_, _, res_still_on) =
        fake.drive_callback(origin_ns + 43_000_000, origin_ns + 43_000_000, true);
    assert!(
        !res_still_on.is_silence,
        "stale LoopId must not stop active loop"
    );
    tx.stop_loop(new_id);
}

#[test]
fn dropped_unknown_at_io_loop_with_visible_window_keeps_output_running_over_three_idle_tails() {
    let idle_tail = Duration::from_millis(15);
    let cfg = AudioConfig {
        frames: 128,
        idle_tail,
        ..Default::default()
    };
    let (audio, mut fake) = FakeOutput::open(cfg, FakeOutputConfig::default()).expect("open");
    load_standard_bank(&audio);
    let tx = audio.tx();
    let slot = tx.window_slot().expect("slot");
    slot.visible(0);

    // Start loop, then unload its bank BEFORE IO drains it -> IO drops with
    // `unknown_at_io`, leaving the app loop slot live while window is visible.
    let id = tx.start_loop(LOOP_0, Scope::App).expect("loop");
    audio.unload(&MAIN_BANK);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    let (_, _, res) = fake.drive_callback(1_000_000, 1_000_000, true);
    assert_eq!(res.drained, 1);
    assert_eq!(audio.stats().unknown_at_io, 1);
    assert_eq!(audio.stats().starts, 1);

    // Wait over 3 * idle_tail of counted time while driving callbacks:
    // `loops_live` keeps `wanted` true so output never idle-stops and
    // `starts` stays 1. A stop of the test run (a timing check's freeze)
    // stops the callbacks too, and on the resume the control thread may see
    // a stall and restart the unit (one stop and one start, both counted in
    // `stall_restarts`): that is the stall path's work, not an idle stop.
    let mut watched = Counted::start();
    let mut ts = 4_000_000_u64;
    while watched.read() < idle_tail * 4 {
        let _ = fake.drive_callback(ts, ts, true);
        ts += 3_000_000;
        thread::sleep(Duration::from_millis(2));
    }
    let stats = audio.stats();
    assert_eq!(stats.starts, 1 + stats.stall_restarts, "{stats:?}");
    assert_eq!(stats.stops, stats.stall_restarts, "{stats:?}");

    // Once stopped, output stops after idle_tail.
    tx.stop_loop(id);
    let mut stop_counted = Counted::start();
    while fake.run_state() != RunState::Stopped && stop_counted.read() < MUST_COME {
        let _ = fake.drive_callback(ts, ts, true);
        ts += 3_000_000;
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(fake.run_state(), RunState::Stopped);
}

// ---------------------------------------------------------------------------
// Test 10: Audio::drop with live loop + queued command, and racing start barrier
// ---------------------------------------------------------------------------

#[test]
fn drop_with_live_loop_and_queued_command_joins_promptly_and_counts_leftover() {
    unspoiled(drop_with_live_loop_once);
}

/// The drop's 500 ms bound, judged on counted time.
const DROP_WITHIN: Duration = Duration::from_millis(500);

/// One try of
/// [`drop_with_live_loop_and_queued_command_joins_promptly_and_counts_leftover`]:
/// `None` when a stop of the test run spoiled the drop's bound (its wall
/// time reached [`DROP_WITHIN`] while its counted time did not).
fn drop_with_live_loop_once() -> Option<()> {
    let cfg = AudioConfig {
        idle_tail: Duration::from_secs(10),
        ..Default::default()
    };
    let (audio, fake) = FakeOutput::open(cfg, FakeOutputConfig::default()).expect("open");
    load_standard_bank(&audio);
    let tx = audio.tx();
    let slot = tx.window_slot().expect("slot");
    slot.visible(0);

    let _loop_id = tx.start_loop(LOOP_0, Scope::App).expect("loop");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    // Push an extra command that is never drained before drop.
    assert_eq!(tx.play(ALERT_0), Sent::Queued);

    let ((), took) = while_running(|| drop(audio));
    if took.spoiled(DROP_WITHIN) {
        return None;
    }
    assert!(
        took.counted < DROP_WITHIN,
        "drop must join promptly, took {took:?}"
    );
    assert_eq!(fake.run_state(), RunState::Closed);
    assert!(!fake.is_started(), "drop path must stop started unit");
    assert!(fake.is_disposed(), "drop path must dispose unit");
    assert_eq!(tx.play(ALERT_0), Sent::NoOutput);
    Some(())
}

#[test]
fn drop_while_start_is_blocked_on_barrier_joins_and_ends_closed() {
    let entered_start = Arc::new(Barrier::new(2));
    let release_start = Arc::new(Barrier::new(2));
    let b_enter = Arc::clone(&entered_start);
    let b_release = Arc::clone(&release_start);

    let (audio, fake) = FakeOutput::open(
        AudioConfig::default(),
        FakeOutputConfig {
            on_start: Some(Box::new(move || {
                b_enter.wait();
                b_release.wait();
            })),
            ..Default::default()
        },
    )
    .expect("open");
    load_standard_bank(&audio);
    let tx = audio.tx();

    // Trigger cold start -> control thread enters `on_start` and blocks at
    // `release_start`.
    assert_eq!(tx.play(ALERT_0), Sent::Queued);
    entered_start.wait();
    assert_eq!(fake.run_state(), RunState::Starting);

    // Drop `Audio` on another thread (it stores Closed and blocks in join).
    let drop_thread = thread::spawn(move || {
        drop(audio);
    });
    assert!(
        reaches(|now| fake.wait_until_state(RunState::Closed, now)),
        "drop must store Closed before start finishes"
    );

    // Release the start barrier; control sees CAS(Starting -> Running) fail on
    // Closed, takes the drop path, stops & disposes the unit, and exits.
    release_start.wait();
    drop_thread.join().expect("drop join must return");

    assert_eq!(fake.run_state(), RunState::Closed);
    assert!(
        !fake.is_started(),
        "just-started unit must be stopped on drop"
    );
    assert!(fake.is_disposed());
    assert_eq!(tx.play(ALERT_0), Sent::NoOutput);
}

#[test]
fn gain_mute_ui_sound_flag_stereo_and_window_slot_cap() {
    let (audio, mut fake) = FakeOutput::open_manual(
        AudioConfig {
            frames: 64,
            ..Default::default()
        },
        FakeOutputConfig::default(),
    )
    .expect("manual open");
    audio
        .load_pcm(
            &MAIN_BANK,
            vec![
                PcmClip::stereo(vec![0.5; 64], vec![-0.25; 64]).expect("stereo"),
                const_clip(64, 0.4),
                const_clip(64, 0.8),
                const_clip(64, 0.2),
                const_clip(64, 0.1),
            ],
        )
        .expect("load");
    let tx = audio.tx();
    assert!(fake.manual_start());
    let _ = fake.drive_callback(1000, 1000, true);

    // Stereo channel separation and per-source gain.
    audio.set_gain(Source::App, 0.5);
    assert_eq!(tx.play(ALERT_0), Sent::Queued);
    let (l, r, res) = fake.drive_callback(2000, 2000, true);
    assert!(!res.is_silence);
    assert!((l[0] - 0.25).abs() < 1e-6);
    assert!((r[0] - (-0.125)).abs() < 1e-6);

    // UI-sound flag off silences Feel but never App.
    audio.set_gain(Source::App, 1.0);
    fake.set_ui_sound_enabled(false);
    assert_eq!(tx.cue_at_ns(FEEL_0, 0, Source::Feel), Sent::Queued);
    let (l_feel_off, _, res_feel_off) = fake.drive_callback(3000, 3000, true);
    assert!(res_feel_off.is_silence);
    assert_eq!(l_feel_off[0], 0.0);

    assert_eq!(tx.play(ALERT_1), Sent::Queued);
    let (l_app_on, _, res_app_on) = fake.drive_callback(4000, 4000, true);
    assert!(!res_app_on.is_silence);
    assert!((l_app_on[0] - 0.4).abs() < 1e-6);

    // Mute silences App when set, and restores on unmute.
    audio.set_muted(Source::App, true);
    assert_eq!(tx.play(ALERT_1), Sent::Queued);
    let (_, _, res_muted) = fake.drive_callback(5000, 5000, true);
    assert!(res_muted.is_silence);
    audio.set_muted(Source::App, false);

    // 64 window slots succeed; 65th returns None; dropping one frees a slot.
    let mut slots = Vec::new();
    for _ in 0..64 {
        slots.push(tx.window_slot().expect("64 slots available"));
    }
    assert_eq!(slots.len(), 64);
    assert!(tx.window_slot().is_none(), "65th slot must return None");
    drop(slots.pop());
    assert!(tx.window_slot().is_some(), "dropped slot must be reusable");
}

#[test]
fn four_concurrent_producers_never_lose_commands() {
    let cfg = AudioConfig {
        ring: 256,
        frames: 128,
        ..Default::default()
    };
    let (audio, mut fake) =
        FakeOutput::open_manual(cfg, FakeOutputConfig::default()).expect("manual open");
    load_standard_bank(&audio);
    assert!(fake.manual_start());
    let _ = fake.drive_callback(1000, 1000, true);

    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let tx = audio.tx();
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            let mut queued = 0usize;
            for _ in 0..50 {
                if tx.play(ALERT_0) == Sent::Queued {
                    queued += 1;
                }
            }
            queued
        }));
    }
    let total_queued: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(total_queued, 200, "200 pushes fit in 256-slot ring");

    let mut total_drained = 0usize;
    let mut ts = 5_000_000_u64;
    for _ in 0..8 {
        let (_, _, res) = fake.drive_callback(ts, ts, true);
        total_drained += res.drained;
        ts += 3_000_000;
    }
    assert_eq!(total_drained, 200);
}

#[test]
fn concurrent_drive_callback_and_audio_drop_never_races() {
    use std::sync::atomic::AtomicBool;

    // Exercise both live control-thread drop (`FakeOutput::open`) and direct
    // manual-mode drop (`FakeOutput::open_manual`) against concurrent
    // `drive_callback_into` and producer pushes.
    for manual in [false, true] {
        for _ in 0..20 {
            let cfg = AudioConfig {
                ring: 64,
                frames: 128,
                idle_tail: Duration::from_secs(5),
                ..Default::default()
            };
            let (audio, mut fake) = if manual {
                FakeOutput::open_manual(cfg, FakeOutputConfig::default()).expect("manual")
            } else {
                FakeOutput::open(cfg, FakeOutputConfig::default()).expect("live")
            };
            load_standard_bank(&audio);
            let tx = audio.tx();
            if manual {
                assert!(fake.manual_start());
            } else {
                assert_eq!(tx.play(ALERT_0), Sent::Queued);
                assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
            }

            let done = Arc::new(AtomicBool::new(false));
            let barrier = Arc::new(Barrier::new(3));

            let d_io = Arc::clone(&done);
            let b_io = Arc::clone(&barrier);
            let io_thread = thread::spawn(move || {
                let mut left = [0.0_f32; 128];
                let mut right = [0.0_f32; 128];
                let mut ts = 1_000_000_u64;
                b_io.wait();
                while !d_io.load(Ordering::Acquire) {
                    let _ = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
                    ts += 2_666_667;
                }
                // After `Audio` has dropped, callbacks must return silence with
                // zero drains and never touch `Ring::pop`.
                let after = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
                assert!(after.is_silence);
                assert_eq!(after.drained, 0);
                assert!(fake.is_disposed());
            });

            let d_prod = Arc::clone(&done);
            let b_prod = Arc::clone(&barrier);
            let prod_tx = tx.clone();
            let prod_thread = thread::spawn(move || {
                b_prod.wait();
                while !d_prod.load(Ordering::Acquire) {
                    let r = prod_tx.play(ALERT_1);
                    assert!(matches!(r, Sent::Queued | Sent::Full | Sent::NoOutput));
                }
            });

            barrier.wait();
            thread::sleep(Duration::from_micros(200));
            drop(audio);
            assert_eq!(tx.play(ALERT_0), Sent::NoOutput);
            done.store(true, Ordering::Release);

            io_thread.join().expect("io thread");
            prod_thread.join().expect("prod thread");
        }
    }
}

/// How long, of a test's own running, it waits for what must come: counted
/// time (kui-frame's `counted`), each poll gap counted up to 100 ms, so a
/// stop of the whole process (child and parent stopped together) can
/// neither run a wait out nor end it early (F-996).
const MUST_COME: Duration = Duration::from_mins(1);

/// Whether this is the timing check's strict run (`KUI_TIMING_STRICT=1`, in
/// its quiet window): wall-clock bounds that are a test's purpose hold only
/// there (the tests on its strict list).
fn strict() -> bool {
    std::env::var_os("KUI_TIMING_STRICT").is_some_and(|v| v == "1")
}

/// Wait, for up to [`MUST_COME`] of this test's own running, until `done`.
fn until(done: impl FnMut() -> bool) -> bool {
    counted::until(MUST_COME, done)
}

/// Waits up to [`MUST_COME`] of counted time for a fake's `wait_until_*`
/// check to hold, asking it with a zero timeout (one look) each poll.
fn reaches(look: impl Fn(Duration) -> bool) -> bool {
    until(|| look(Duration::ZERO))
}

/// How many tries
/// [`idle_stop_fires_one_idle_tail_after_the_last_sound_on_the_scripted_clock`]
/// makes before a try that says nothing fails it.
const STOP_TRIES: u32 = 4;

/// The widest gap between two of a try's callbacks that still proves no stop
/// was given up for want of one: a stop waits for a callback for two buffer
/// periods plus 1 ms of the wall clock (2 x 128 frames at 48 kHz: about
/// 6.3 ms), then goes back to running and starts its idle tail again.
const CALLBACK_GAP_MOST: Duration = Duration::from_millis(5);

/// The output stops one idle tail after its last sound, not two, on a
/// scripted clock the control thread reads: the test steps it 10 ms at a
/// time and lets the control thread check at each step, so the stop's step is
/// exact (F-793, F-996). The stop itself waits a few milliseconds of the wall
/// clock for a callback to take it; a try in which the test's callbacks came
/// further apart than that (a stop of the machine, a long wait for a core)
/// says nothing, and the test makes it again.
#[test]
fn idle_stop_fires_one_idle_tail_after_the_last_sound_on_the_scripted_clock() {
    for tried in 1..=STOP_TRIES {
        let (stopped_at, widest) = idle_stop_on_the_scripted_clock_once();
        if stopped_at == Some(8) {
            return;
        }
        assert!(
            widest >= CALLBACK_GAP_MOST,
            "the output stops at the tick one idle tail (80ms, 8 ticks) after its last sound: \
             it stopped at {stopped_at:?}, its callbacks never more than {widest:?} apart"
        );
        eprintln!(
            "callbacks {widest:?} apart could have given the stop up (try {tried} of {STOP_TRIES})"
        );
    }
    panic!("in all {STOP_TRIES} tries the callbacks came too far apart to take a stop");
}

/// One try of
/// [`idle_stop_fires_one_idle_tail_after_the_last_sound_on_the_scripted_clock`]:
/// the tick the output stopped at (`None`: not in 30), and the widest gap
/// between two of its callbacks after the last sound.
fn idle_stop_on_the_scripted_clock_once() -> (Option<u32>, Duration) {
    let idle_tail = Duration::from_millis(80);
    let tick_ns = 10_000_000;
    let clock = Arc::new(AtomicU64::new(1_000_000_000));
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            ring: 64,
            frames: 128,
            idle_tail,
            ..Default::default()
        },
        FakeOutputConfig {
            scripted_clock: Some(Arc::clone(&clock)),
            ..Default::default()
        },
    )
    .expect("open");
    load_standard_bank(&audio);
    let tx = audio.tx();

    // `ALERT_0` is 512 frames: four callbacks of 128, the fourth its last
    // sound, all at the clock's start.
    assert_eq!(tx.play(ALERT_0), Sent::Queued);
    assert!(
        until(|| fake.run_state() == RunState::Running),
        "the output starts"
    );
    let start = clock.load(Ordering::Acquire);
    for n in 1..=4 {
        let (_, _, r) = fake.drive_callback(start, start, true);
        assert_eq!(r.active_voices, u32::from(n < 4), "callback {n}");
    }

    // Each tick: the clock moves 10 ms, and silent callbacks come (about one
    // a millisecond, as a device's would, to take a stop) while the control
    // thread checks (two wakes: the second begins after the first's check,
    // and a stop's, ended).
    let mut last = Instant::now();
    let mut widest = Duration::ZERO;
    let mut callback = |fake: &mut FakeOutput, now: u64| {
        let at = Instant::now();
        widest = widest.max(at.saturating_duration_since(last));
        last = at;
        let _ = fake.drive_callback(now, now, true);
    };
    for step in 1..=30_u32 {
        let now = clock.fetch_add(tick_ns, Ordering::AcqRel) + tick_ns;
        callback(&mut fake, now);
        let wakes = audio.control_wakes();
        let mut running = Counted::start();
        while audio.control_wakes() < wakes + 2 {
            assert!(running.read() < MUST_COME, "the control thread wakes");
            fake.wake_control();
            thread::sleep(Duration::from_millis(1));
            callback(&mut fake, now);
        }
        if fake.run_state() != RunState::Running {
            return (Some(step), widest);
        }
    }
    (None, widest)
}

/// [`idle_stop_fires_one_idle_tail_after_the_last_sound_on_the_scripted_clock`]
/// on the wall clock, the control thread parked for an idle tail as it is in
/// use. It always checks the output stops; the stop's time (one idle tail,
/// not two) only on the timing check's strict run.
#[test]
fn idle_stop_fires_at_one_idle_tail_not_two() {
    let idle_tail = Duration::from_millis(80);
    let cfg = AudioConfig {
        ring: 64,
        frames: 128,
        idle_tail,
        ..Default::default()
    };
    let (audio, mut fake) = FakeOutput::open(cfg, FakeOutputConfig::default()).expect("open");
    load_standard_bank(&audio);
    let tx = audio.tx();

    // `ALERT_0` is 512 frames (4 callbacks at 128 frames), so callbacks 1..=3
    // leave `io_active == true` and cause the control thread to park for
    // `idle_tail`.
    assert_eq!(tx.play(ALERT_0), Sent::Queued);
    assert!(
        until(|| fake.run_state() == RunState::Running),
        "the output starts"
    );

    for _ in 0..3 {
        let t_ns = stamp_ns(Instant::now());
        let (_, _, r) = fake.drive_callback(t_ns, t_ns, true);
        assert_eq!(r.active_voices, 1);
    }

    // Let the control thread observe `io_active == true` and enter its
    // `park_timeout(idle_tail)` sleep, then finish the voice on callback 4.
    thread::sleep(Duration::from_millis(12));
    let done_instant = Instant::now();
    let t_done_ns = stamp_ns(done_instant);
    let (_, _, r_done) = fake.drive_callback(t_done_ns, t_done_ns, true);
    assert_eq!(r_done.active_voices, 0, "ALERT_0 must finish on callback 4");

    // Drive silent callbacks using real `stamp_ns` until `RunState::Stopped`.
    let mut running = Counted::start();
    let mut stopped_at = None;
    while running.read() < MUST_COME {
        if fake.run_state() == RunState::Stopped {
            stopped_at = Some(Instant::now());
            break;
        }
        let now_ns = stamp_ns(Instant::now());
        let _ = fake.drive_callback(now_ns, now_ns, true);
        thread::sleep(Duration::from_millis(2));
    }

    let elapsed = stopped_at
        .expect("output must stop after idle_tail")
        .saturating_duration_since(done_instant);
    if strict() {
        assert!(
            elapsed >= Duration::from_millis(60),
            "stopped too early ({elapsed:?} < 60ms for idle_tail={idle_tail:?})"
        );
        assert!(
            elapsed < Duration::from_millis(135),
            "idle stop stretched near 2x idle_tail ({elapsed:?} >= 135ms for idle_tail={idle_tail:?})"
        );
    }
}
