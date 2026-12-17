//! Exact allocation proofs for `kui-audio` (MT-D5 §5 AU-1a test 9, AU-1b
//! tests 3 and 4):
//! - 0 allocations in `SoundTx::play` (and `play_at`, `cue_at_ns`, `warm`,
//!   `start_loop`/`stop_loop`, `WindowSlot::visible`/`hidden`, `hold_warm`).
//! - 0 allocations across 10,000 callbacks with 32 active voices and a
//!   `Scope::Always` loop that is stopped, restarted and stopped inside them.
//! - Positive control: a planted allocation inside the callback reads 1.
//! - Unloading a bank while stopped returns live allocations to baseline.
//! - Rate-change resample worker leaves IO callbacks at 0 allocations.

use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use kui_frame::counted::until;

use kui_audio::testing::{FakeOutput, FakeOutputConfig};
use kui_audio::{
    AudioConfig, Clip, MAX_VOICES, PcmClip, RunState, Scope, Sent, Sound, SoundBank, Source,
};
use kui_counters::alloc::{Counting, Snapshot};

/// How long a wait for something that must come may run, in counted time
/// (kui-frame's `counted`): a stop of the test run, as a timing check's
/// freeze stops it whole, counts at most one poll gap.
const MUST_COME: Duration = Duration::from_mins(1);

/// Waits up to [`MUST_COME`] of counted time for a fake's `wait_until_*`
/// check to hold, asking it with a zero timeout (one look) each poll.
fn reaches(look: impl Fn(Duration) -> bool) -> bool {
    until(MUST_COME, || look(Duration::ZERO))
}

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

static BANK: SoundBank = SoundBank {
    name: "alloc-bank",
    clips: &[
        Clip {
            name: "alert",
            wav: &[],
        },
        Clip {
            name: "feel",
            wav: &[],
        },
        Clip {
            name: "loop",
            wav: &[],
        },
    ],
};

const ALERT: Sound = Sound::new(&BANK, 0);
const FEEL: Sound = Sound::new(&BANK, 1);
const LOOP_SND: Sound = Sound::new(&BANK, 2);

#[test]
fn zero_allocations_in_play_and_10000_callbacks_with_positive_control() {
    let cfg = AudioConfig {
        ring: 256,
        frames: 128,
        ..Default::default()
    };
    let (audio, mut fake) =
        FakeOutput::open_manual(cfg, FakeOutputConfig::default()).expect("manual open");
    audio
        .load_pcm(
            &BANK,
            vec![
                PcmClip::mono(vec![0.02; 2048]).expect("alert clip"),
                PcmClip::mono(vec![0.01; 2048]).expect("feel clip"),
                PcmClip::stereo(vec![0.015; 1024], vec![-0.015; 1024]).expect("loop clip"),
            ],
        )
        .expect("load");

    let tx = audio.tx();
    let slot = tx.window_slot().expect("window slot");
    slot.visible(0);
    assert!(fake.manual_start());

    let mut left = vec![0.0_f32; 128];
    let mut right = vec![0.0_f32; 128];

    // Warm up once before measuring.
    let _ = tx.play(ALERT);
    let _ = fake.drive_callback_into(1_000_000, 1_000_000, true, &mut left, &mut right);

    // 1. Zero allocations in `play` (plus control-path send methods) on caller thread.
    let before_send = Snapshot::now();
    let mut ts = 2_000_000_u64;
    for i in 0..10_000_u64 {
        assert_eq!(tx.play(ALERT), Sent::Queued);
        if i % 64 == 63 {
            let _ = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
            ts += 2_666_667;
        }
    }
    let _ = tx.play_at(ALERT, Instant::now());
    let _ = tx.cue_at_ns(FEEL, ts, Source::Feel);
    let _ = tx.warm();
    let loop_id = tx.start_loop(LOOP_SND, Scope::App).expect("loop");
    let always_id = tx.start_loop(LOOP_SND, Scope::Always).expect("always loop");
    slot.hidden();
    slot.visible(ts);
    audio.hold_warm(true);
    audio.hold_warm(false);
    tx.stop_loop(loop_id);
    tx.stop_loops(Scope::App);
    tx.stop_loop(always_id);
    let _ = tx
        .start_loop(LOOP_SND, Scope::Always)
        .expect("always loop 2");
    tx.stop_loops(Scope::Always);
    let send_delta = Snapshot::now().since(before_send);
    assert_eq!(
        send_delta.allocs(),
        0,
        "SoundTx send/control operations allocated: {send_delta:?}"
    );

    // Drain any queued leftovers before the 32-voice callback measurement.
    for _ in 0..4 {
        let _ = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
        ts += 2_666_667;
    }

    // 2. Zero allocations across 10,000 callbacks with 32 voices active
    //    (re-triggering voices continuously so stealing, fade tails, tracing
    //    and mixing all execute inside the measured window). A `Scope::Always`
    //    loop mixes in its reserved voice for most of the window: it is stopped
    //    and restarted inside it (its fade tail and a fresh placement), then
    //    stopped by scope.
    for _ in 0..MAX_VOICES {
        assert_eq!(tx.play(ALERT), Sent::Queued);
    }
    let mut always_live = Some(
        tx.start_loop(LOOP_SND, Scope::Always)
            .expect("always loop in the window"),
    );
    let mut max_active_with_always = 0_u32;
    let before_cb = Snapshot::now();
    for i in 0..10_000_u64 {
        if i % 8 == 0 {
            for _ in 0..4 {
                let _ = tx.play(ALERT);
            }
            let _ = tx.cue_at_ns(FEEL, ts, Source::Feel);
        }
        match i {
            4_000 => tx.stop_loop(always_live.take().expect("live Always loop")),
            5_000 => {
                tx.start_loop(LOOP_SND, Scope::Always)
                    .expect("Always restart in the window");
            }
            9_000 => tx.stop_loops(Scope::Always),
            _ => {}
        }
        let res = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
        if (1..4_000).contains(&i) {
            max_active_with_always = max_active_with_always.max(res.active_voices);
        }
        std::hint::black_box(res);
        ts += 2_666_667;
    }
    let cb_delta = Snapshot::now().since(before_cb);
    assert!(
        max_active_with_always > MAX_VOICES as u32,
        "the Always voice must mix beside the 32 shared voices in the window \
         (max active {max_active_with_always})"
    );
    assert_eq!(
        cb_delta.allocs(),
        0,
        "10,000 callbacks with 32 voices allocated: {cb_delta:?}"
    );
    assert_eq!(
        cb_delta.deallocs(),
        0,
        "10,000 callbacks with 32 voices deallocated: {cb_delta:?}"
    );

    // 3. Positive control: a planted allocation inside the callback reads 1.
    fake.set_plant_alloc(true);
    let before_ctrl = Snapshot::now();
    let _ = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
    let ctrl_delta = Snapshot::now().since(before_ctrl);
    fake.set_plant_alloc(false);
    assert_eq!(
        ctrl_delta.allocs(),
        1,
        "positive control must observe the planted allocation: {ctrl_delta:?}"
    );
}

const fn const_pcm16_wav<const N: usize, const TOTAL: usize>(
    sample_rate: u32,
    val: i16,
) -> [u8; TOTAL] {
    assert!(TOTAL == 44 + N * 2);
    let mut out = [0u8; TOTAL];
    let data_bytes = (N * 2) as u32;
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;
    out[0] = b'R';
    out[1] = b'I';
    out[2] = b'F';
    out[3] = b'F';
    let rs = riff_size.to_le_bytes();
    out[4] = rs[0];
    out[5] = rs[1];
    out[6] = rs[2];
    out[7] = rs[3];
    out[8] = b'W';
    out[9] = b'A';
    out[10] = b'V';
    out[11] = b'E';
    out[12] = b'f';
    out[13] = b'm';
    out[14] = b't';
    out[15] = b' ';
    out[16] = 16;
    out[20] = 1;
    out[22] = 1;
    let sr = sample_rate.to_le_bytes();
    out[24] = sr[0];
    out[25] = sr[1];
    out[26] = sr[2];
    out[27] = sr[3];
    let br = byte_rate.to_le_bytes();
    out[28] = br[0];
    out[29] = br[1];
    out[30] = br[2];
    out[31] = br[3];
    out[32] = 2;
    out[34] = 16;
    out[36] = b'd';
    out[37] = b'a';
    out[38] = b't';
    out[39] = b'a';
    let ds = data_bytes.to_le_bytes();
    out[40] = ds[0];
    out[41] = ds[1];
    out[42] = ds[2];
    out[43] = ds[3];
    let b = val.to_le_bytes();
    let mut i = 0;
    while i < N {
        out[44 + i * 2] = b[0];
        out[44 + i * 2 + 1] = b[1];
        i += 1;
    }
    out
}

static WAV_44K_BYTES: [u8; 44 + 2_048 * 2] =
    const_pcm16_wav::<2_048, { 44 + 2_048 * 2 }>(44_100, 8_192);
static WAV_44K_BANK: SoundBank = SoundBank {
    name: "alloc-wav-44k",
    clips: &[Clip {
        name: "tone",
        wav: &WAV_44K_BYTES,
    }],
};
const WAV_44K_SOUND: Sound = Sound::new(&WAV_44K_BANK, 0);

#[test]
fn unload_while_stopped_returns_allocations_to_baseline() {
    let (audio, fake) =
        FakeOutput::open_manual(AudioConfig::default(), FakeOutputConfig::default())
            .expect("manual open");

    let base = Snapshot::now();
    audio.load(&WAV_44K_BANK).expect("load wav bank");
    let loaded = Snapshot::now().since(base).region(0);
    let live_allocs_loaded = loaded.allocs.saturating_sub(loaded.deallocs);
    let live_bytes_loaded = loaded.alloc_bytes.saturating_sub(loaded.dealloc_bytes);
    assert!(
        live_allocs_loaded > 0 && live_bytes_loaded > 8_000,
        "positive control: loaded bank must retain PCM allocations (allocs={live_allocs_loaded}, bytes={live_bytes_loaded})"
    );

    audio.unload(&WAV_44K_BANK);
    assert_eq!(fake.retired_table_count(), 0);
    let after = Snapshot::now().since(base).region(0);
    assert_eq!(
        after.allocs, after.deallocs,
        "unload while stopped must return net live allocations to baseline: {after:?}"
    );
    assert_eq!(
        after.alloc_bytes, after.dealloc_bytes,
        "unload while stopped must return net live bytes to baseline: {after:?}"
    );
}

#[test]
fn rate_change_resample_worker_zero_allocations_on_io_thread() {
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let b_enter = Arc::clone(&entered);
    let b_release = Arc::clone(&release);

    let fake_cfg = FakeOutputConfig {
        sample_rate: 44_100,
        out_latency_ns: 0,
        initial_no_output: false,
        on_start: None,
        on_resample: Some(Arc::new(move |_| {
            b_enter.wait();
            b_release.wait();
        })),
        scripted_clock: None,
    };
    let cfg = AudioConfig {
        ring: 64,
        frames: 128,
        idle_tail: Duration::from_secs(5),
        ..Default::default()
    };
    let (audio, mut fake) = FakeOutput::open(cfg, fake_cfg).expect("open");
    audio.load(&WAV_44K_BANK).expect("load wav");
    let tx = audio.tx();
    let slot = tx.window_slot().expect("slot");
    slot.visible(0);
    let _loop_id = tx.start_loop(WAV_44K_SOUND, Scope::App).expect("loop");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    let mut left = vec![0.0_f32; 128];
    let mut right = vec![0.0_f32; 128];
    let mut ts = 1_000_000_u64;
    let _ = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
    ts += 3_000_000;

    fake.request_rate_change(48_000);
    entered.wait();

    // Measure IO callbacks on THIS thread while the background worker resamples.
    let before = Snapshot::now();
    for _ in 0..64 {
        let _ = tx.play(WAV_44K_SOUND);
        let res = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
        std::hint::black_box(res);
        ts += 3_000_000;
    }
    let during = Snapshot::now().since(before);
    assert_eq!(
        during.allocs(),
        0,
        "IO thread allocated while resample worker ran: {during:?}"
    );
    assert_eq!(
        during.deallocs(),
        0,
        "IO thread deallocated while resample worker ran: {during:?}"
    );

    release.wait();
    assert!(reaches(|now| fake.wait_until_sample_rate(48_000, now)));
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // Measure IO callbacks across the post-swap rebind & voice scaling.
    let before_swap = Snapshot::now();
    for _ in 0..64 {
        let _ = tx.play(WAV_44K_SOUND);
        let res = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
        std::hint::black_box(res);
        ts += 3_000_000;
    }
    let after_swap = Snapshot::now().since(before_swap);
    assert_eq!(
        after_swap.allocs(),
        0,
        "IO thread allocated across rate swap: {after_swap:?}"
    );
    assert_eq!(
        after_swap.deallocs(),
        0,
        "IO thread deallocated across rate swap: {after_swap:?}"
    );
}
