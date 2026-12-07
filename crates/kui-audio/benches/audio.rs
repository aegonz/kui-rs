//! Criterion + `kui-perfcheck` benchmarks for `kui-audio` AU-1a (MT-D5 §5
//! test 11):
//!
//! - `audio/send`: single-producer `SoundTx::play` while `Running` (includes
//!   bank scan, Vyukov ring CAS+store, `fence(SeqCst)` and state load).
//! - `audio/mix_32v_128f`: 32 active stereo voices mixed for 128 frames (NEON
//!   on `aarch64`, scalar elsewhere, plus hard clamp).
//! - `audio/callback_empty`: empty callback (`Running`, empty ring, 0 voices,
//!   128 frames).
//! - `audio/drain_64`: draining and placing 64 commands in one 128-frame
//!   callback.
//! - `audio/callback_allocs`: 32-voice callback allocation gate (0 allocs).

use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_audio::testing::{FakeOutput, FakeOutputConfig};
use kui_audio::{Audio, AudioConfig, Clip, MAX_VOICES, PcmClip, Sent, Sound, SoundBank, Source};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const FRAMES: usize = 128;
const WARMUP: u64 = 256;

static BENCH_BANK: SoundBank = SoundBank {
    name: "bench-audio",
    clips: &[
        Clip {
            name: "long_stereo",
            wav: &[],
        },
        Clip {
            name: "short_mono",
            wav: &[],
        },
    ],
};

const LONG_STEREO: Sound = Sound::new(&BENCH_BANK, 0);
const SHORT_MONO: Sound = Sound::new(&BENCH_BANK, 1);

struct BenchFixture {
    _audio: Audio,
    tx: kui_audio::SoundTx,
    fake: FakeOutput,
    left: Vec<f32>,
    right: Vec<f32>,
    ts: u64,
}

impl BenchFixture {
    fn new() -> Self {
        let cfg = AudioConfig {
            ring: 256,
            frames: FRAMES as u32,
            ..Default::default()
        };
        let (audio, fake) =
            FakeOutput::open_manual(cfg, FakeOutputConfig::default()).expect("manual open");
        let left_pcm: Vec<f32> = (0..16_384)
            .map(|i| ((i % 97) as f32 - 48.0) * 0.0005)
            .collect();
        let right_pcm: Vec<f32> = (0..16_384)
            .map(|i| ((i % 89) as f32 - 44.0) * 0.0005)
            .collect();
        audio
            .load_pcm(
                &BENCH_BANK,
                vec![
                    PcmClip::stereo(left_pcm, right_pcm).expect("long stereo clip"),
                    PcmClip::mono(vec![0.01; FRAMES]).expect("short mono clip"),
                ],
            )
            .expect("load bench bank");
        let tx = audio.tx();
        assert!(fake.manual_start());
        Self {
            _audio: audio,
            tx,
            fake,
            left: vec![0.0_f32; FRAMES],
            right: vec![0.0_f32; FRAMES],
            ts: 10_000_000,
        }
    }

    #[inline]
    fn step_cb(&mut self) -> kui_audio::RenderResult {
        let res =
            self.fake
                .drive_callback_into(self.ts, self.ts, true, &mut self.left, &mut self.right);
        std::hint::black_box(res);
        self.ts += 2_666_667;
        res
    }

    /// `audio/send`: times `iters` calls to `SoundTx::play` in batches of 256
    /// (full ring capacity so each timed span is well above timer granularity),
    /// draining the ring untimed between batches.
    fn run_send(&mut self, iters: u64) -> Duration {
        let mut elapsed = Duration::ZERO;
        let mut remaining = iters;
        while remaining > 0 {
            let batch = remaining.min(256);
            let t0 = Instant::now();
            for _ in 0..batch {
                let sent = self.tx.play(SHORT_MONO);
                assert_eq!(sent, Sent::Queued);
                std::hint::black_box(sent);
            }
            elapsed += t0.elapsed();
            for _ in 0..4 {
                self.step_cb();
            }
            remaining -= batch;
        }
        elapsed
    }

    /// `audio/mix_32v_128f`: keeps 32 stereo voices actively mixing (zero fade
    /// tails during the timed window) and times `iters` 128-frame callbacks.
    fn run_mix_32v(&mut self, iters: u64) -> Duration {
        let mut spent = Duration::ZERO;
        let mut remaining = iters;
        while remaining > 0 {
            // Re-arm 32 stereo voices untimed (16_384 frames = 128 buffers).
            for _ in 0..MAX_VOICES {
                assert_eq!(self.tx.play(LONG_STEREO), Sent::Queued);
            }
            // Two untimed callbacks: first drains & finishes any prior fade
            // tails, leaving 32 steady stereo voices with >= 126 buffers left.
            self.step_cb();
            let check = self.step_cb();
            assert_eq!(check.active_voices, MAX_VOICES as u32);
            let batch = remaining.min(100);
            let t0 = Instant::now();
            for _ in 0..batch {
                self.step_cb();
            }
            spent += t0.elapsed();
            remaining -= batch;
        }
        spent
    }

    /// `audio/callback_empty`: times `iters` empty 128-frame callbacks.
    fn run_callback_empty(&mut self, iters: u64) -> Duration {
        let t0 = Instant::now();
        for _ in 0..iters {
            let res = self.step_cb();
            debug_assert!(res.is_silence);
        }
        t0.elapsed()
    }

    /// `audio/drain_64`: pre-fills 64 commands untimed, then times the callback
    /// that drains and places all 64 commands.
    fn run_drain_64(&mut self, iters: u64) -> Duration {
        let mut elapsed = Duration::ZERO;
        for _ in 0..iters {
            for i in 0..64_u32 {
                let sent = if i % 4 == 0 {
                    self.tx.cue_at_ns(SHORT_MONO, 0, Source::Feel)
                } else {
                    self.tx.play(SHORT_MONO)
                };
                assert_eq!(sent, Sent::Queued);
            }
            let t0 = Instant::now();
            let res = self.step_cb();
            elapsed += t0.elapsed();
            assert_eq!(res.drained, 64);
        }
        elapsed
    }

    /// `audio/callback_allocs`: steady 32-voice callback stream (re-triggering
    /// alerts every 4 callbacks so all 32 voices stay continuously live, plus
    /// periodic feel cues) to exercise drain, steal, fade tails, tracing and
    /// mixing under the exact zero-allocation gate.
    fn run_callback_allocs(&mut self, iters: u64) -> Duration {
        for _ in 0..MAX_VOICES {
            assert_eq!(self.tx.play(LONG_STEREO), Sent::Queued);
        }
        self.step_cb();
        let t0 = Instant::now();
        for i in 0..iters {
            if i % 4 == 0 {
                let _ = self.tx.play(LONG_STEREO);
            }
            if i % 16 == 0 {
                let _ = self.tx.cue_at_ns(SHORT_MONO, 0, Source::Feel);
            }
            self.step_cb();
        }
        t0.elapsed()
    }

    fn sample_allocs(&mut self, run: fn(&mut Self, u64) -> Duration, sample: u64) -> AllocTotals {
        let _ = run(self, WARMUP);
        let start = Snapshot::now();
        let _ = run(self, sample);
        let counts = Snapshot::now().since(start).region(0);
        AllocTotals {
            iters: sample,
            allocs: counts.allocs,
            deallocs: counts.deallocs,
            alloc_bytes: counts.alloc_bytes,
            dealloc_bytes: counts.dealloc_bytes,
        }
    }
}

type BenchRun = fn(&mut BenchFixture, u64) -> Duration;

fn audio_benches(c: &mut Criterion) {
    let mut group = c.benchmark_group("audio");
    let rows: [(&str, BenchRun, u64); 5] = [
        ("send", BenchFixture::run_send, 4_096),
        ("mix_32v_128f", BenchFixture::run_mix_32v, 2_048),
        ("callback_empty", BenchFixture::run_callback_empty, 4_096),
        ("drain_64", BenchFixture::run_drain_64, 512),
        ("callback_allocs", BenchFixture::run_callback_allocs, 4_096),
    ];
    for (id, run, sample) in rows {
        let mut fixture: Option<BenchFixture> = None;
        group.bench_function(id, move |b| {
            let fx = fixture.get_or_insert_with(|| {
                let mut fx = BenchFixture::new();
                let totals = fx.sample_allocs(run, sample);
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&format!("audio/{id}"), &totals)
                );
                fx
            });
            b.iter_custom(|iters| run(fx, iters));
        });
    }
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = audio_benches
);
criterion_main!(benches);
