//! Exact allocation proofs for `kui-audio` (MT-D5 §5 AU-1a test 9):
//! - 0 allocations in `SoundTx::play` (and `play_at`, `cue_at_ns`, `warm`,
//!   `start_loop`/`stop_loop`, `WindowSlot::visible`/`hidden`, `hold_warm`).
//! - 0 allocations across 10,000 callbacks with 32 active voices.
//! - Positive control: a planted allocation inside the callback reads 1.

use std::time::Instant;

use kui_audio::testing::{FakeOutput, FakeOutputConfig};
use kui_audio::{AudioConfig, Clip, MAX_VOICES, PcmClip, Scope, Sent, Sound, SoundBank, Source};
use kui_counters::alloc::{Counting, Snapshot};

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
    slot.hidden();
    slot.visible(ts);
    audio.hold_warm(true);
    audio.hold_warm(false);
    tx.stop_loop(loop_id);
    tx.stop_loops(Scope::App);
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
    //    and mixing all execute inside the measured window).
    for _ in 0..MAX_VOICES {
        assert_eq!(tx.play(ALERT), Sent::Queued);
    }
    let before_cb = Snapshot::now();
    for i in 0..10_000_u64 {
        if i % 8 == 0 {
            for _ in 0..4 {
                let _ = tx.play(ALERT);
            }
            let _ = tx.cue_at_ns(FEEL, ts, Source::Feel);
        }
        let res = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
        std::hint::black_box(res);
        ts += 2_666_667;
    }
    let cb_delta = Snapshot::now().since(before_cb);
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
