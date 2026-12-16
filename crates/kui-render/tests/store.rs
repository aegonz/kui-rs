//! The retained store on the GPU: fence-retired frees, size-class moves,
//! the budget, RESYNC, two windows on one device and staged texture
//! writes. Needs the Metal adapter; never skipped.

mod common;

use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Mirror, Rng, busy_pass, differing, root_row};
use kui_records::{FrameDelta, Paint, PaletteEntry, QuadRec, RowIndex, SegmentId};
use kui_render::{
    DeviceOptions, DeviceShared, RetainedTarget, TextureWrite, UploadRoute, WindowConfig,
    WindowRenderer,
};
use kui_types::Color;

const SIZE: u32 = 256;
/// Enough spinning that frame n is still running when frame n+1 starts.
const BUSY_ITERATIONS: u32 = 20_000;

fn quad(rect: [f32; 4], color: Color) -> QuadRec {
    QuadRec::new(rect, Paint::Literal(color), RowIndex::ZERO)
}

fn whole(color: Color) -> QuadRec {
    quad([0.0, 0.0, SIZE as f32, SIZE as f32], color)
}

fn mirror(segments: Vec<Vec<QuadRec>>) -> Mirror {
    Mirror {
        keys: (0..segments.len() as u64).collect(),
        segments,
        palette: Vec::new(),
        root: root_row(1.0, 0.0, 0.0),
    }
}

/// Whether every pixel is `color`; the target's bytes are B, G, R, A.
fn all_pixels(pixels: &[u8], color: Color) -> bool {
    pixels
        .chunks(4)
        .all(|p| p == [color.b, color.g, color.r, color.a])
}

/// A frame the GPU is still running when this returns: a busy pass in a
/// submission of its own ([`common::lead_busy`]), the window's frame behind
/// it, and a copy of what it drew queued behind that. The lead's index
/// tells a check whether the frame was still running ([`common::running`]).
fn busy_frame(
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    busy: &wgpu::RenderPipeline,
    shared: &DeviceShared,
) -> (kui_render::Readback, wgpu::SubmissionIndex) {
    let lead = common::lead_busy(shared, busy, target);
    window.render_full(target);
    (target.copy_out(shared), lead)
}

/// The retry: a try that found its busy pass ended is made again, so a
/// test whose first two passes ended first passes on its third.
#[test]
fn until_busy_tries_again_after_a_pass_that_ended_first() {
    let mut tries = 0;
    let done = common::until_busy(|| {
        tries += 1;
        (tries == 3).then_some(tries)
    });
    assert_eq!(done, 3);
}

/// A test whose every pass ended first fails: the pass keeps nothing busy.
#[test]
#[should_panic(expected = "the busy pass ended before the check in all")]
fn until_busy_fails_when_every_pass_ended_first() {
    common::until_busy(|| None::<()>);
}

/// The probe: a busy pass is running when asked right after its submit
/// (tried again if not, as the tests do), and once waited for it is not.
#[test]
fn running_tells_a_busy_pass_from_a_finished_one() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let target = RetainedTarget::new(&shared, SIZE, SIZE);
    let lead = common::until_busy(|| {
        let lead = common::lead_busy(&shared, &busy, &target);
        common::running(&shared, &lead).then_some(lead)
    });
    shared
        .wait(&lead, Duration::from_secs(10))
        .expect("the busy pass completes");
    assert!(!common::running(&shared, &lead), "a finished pass runs");
}

/// The GPU-delayed readback: a block freed while a running frame reads it
/// is not handed to another segment until that frame is done. A store that
/// freed it at once would write the new segment's record into the block
/// the running frame draws from.
#[test]
fn a_freed_block_waits_for_the_frame_that_reads_it() {
    common::busy_group();
    common::until_busy(a_freed_block_waits_once);
}

/// One try of [`a_freed_block_waits_for_the_frame_that_reads_it`]: `None` when
/// the busy pass had ended by its check.
fn a_freed_block_waits_once() -> Option<()> {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let old = Color::rgb(220, 20, 60);
    let new = Color::rgb(10, 200, 120);
    // Segment 0 draws; segment 1 exists so the freed block is not the only
    // one-record block in the space.
    let scene = mirror(vec![vec![whole(old)], Vec::new()]);
    window.apply(&scene.full());
    window.render_full(&target);
    assert!(all_pixels(&target.read_pixels(&shared), old));

    assert!(window.begin_frame(), "the GPU is idle");
    let (frame_n, lead) = busy_frame(&mut window, &target, &busy, &shared);
    // Frame n+1: segment 0 goes, a new segment of one record takes its
    // place in painter's order.
    let mut delta = FrameDelta::new();
    delta.remove_segment(SegmentId::new(0, 0).expect("id"));
    let next = mirror(vec![Vec::new(), vec![whole(new)]]);
    next.write_segment(&mut delta, 1);
    let report = window.apply(&delta);
    if !common::running(&shared, &lead) {
        return None;
    }
    assert!(!report.in_place, "frame n was still running");
    window.render_full(&target);
    assert!(
        all_pixels(&frame_n.read(&shared), old),
        "frame n drew the new segment: its block was reused while read"
    );
    assert!(all_pixels(&target.read_pixels(&shared), new));
    assert_eq!(window.counters().store.retiring_bytes, 48, "still retiring");
    // The next apply finds frame n+1 done and retires the block.
    window.apply(&FrameDelta::new());
    let store = window.counters().store;
    assert_eq!(store.frees, 1);
    assert_eq!(store.retiring_bytes, 0, "retired once the GPU caught up");
    Some(())
}

fn random_quads(rng: &mut Rng, count: usize) -> Vec<QuadRec> {
    (0..count)
        .map(|_| {
            let x = rng.unit() * SIZE as f32 - 8.0;
            let y = rng.unit() * SIZE as f32 - 8.0;
            let rect = [
                x,
                y,
                x + 2.0 + rng.unit() * 24.0,
                y + 2.0 + rng.unit() * 24.0,
            ];
            let channel = |rng: &mut Rng| rng.below(256) as u8;
            let alpha = [255, 255, 128][rng.below(3) as usize];
            quad(
                rect,
                Color::rgba(channel(rng), channel(rng), channel(rng), alpha),
            )
        })
        .collect()
}

/// 10^5 grow and shrink rewrites across size classes, in five tests of
/// [`SIZE_CLASS_OPS`] on seeds of their own ([`size_class_moves`]): one
/// test of 10^5 held the machine's GPU section about 9 s, and a test holds
/// it from its first busy pass to its end.
#[test]
fn size_class_moves_are_correct_1() {
    size_class_moves(0x2545_f491_4f6c_dd1d);
}

#[test]
fn size_class_moves_are_correct_2() {
    size_class_moves(0x9e37_79b9_7f4a_7c15);
}

#[test]
fn size_class_moves_are_correct_3() {
    size_class_moves(0xbf58_476d_1ce4_e5b9);
}

#[test]
fn size_class_moves_are_correct_4() {
    size_class_moves(0x94d0_49bb_1331_11eb);
}

#[test]
fn size_class_moves_are_correct_5() {
    size_class_moves(0xd6e8_feb8_6659_fd93);
}

/// Grow and shrink rewrites per [`size_class_moves`] test.
const SIZE_CLASS_OPS: u32 = 20_000;

/// [`SIZE_CLASS_OPS`] grow and shrink rewrites across size classes from
/// `seed`, drawn back to back with the GPU kept busy now and then (so
/// frames stage, and fresh blocks go in place beside staged ones), equal a
/// fresh window fed the scene whole at every check.
fn size_class_moves(seed: u64) {
    common::busy_group();
    const SEGMENTS: usize = 64;
    const OPS: u32 = SIZE_CLASS_OPS;
    // About 150 KB of records a frame, inside one 256 KB staging region.
    const PER_FRAME: u32 = 50;
    const CHECK_EVERY: u32 = 100;
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let config = WindowConfig {
        max_quads: 1 << 15,
        ..common::small_config()
    };
    let mut rng = Rng(seed);
    let mut scene = mirror(
        (0..SEGMENTS)
            .map(|_| {
                let count = 1 + rng.below(100) as usize;
                random_quads(&mut rng, count)
            })
            .collect(),
    );
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, SIZE, SIZE);
    window.apply(&scene.full());
    window.render_full(&target);
    let mut delta = FrameDelta::new();
    let mut frame = 0u32;
    for op in 0..OPS {
        if op % PER_FRAME == 0 {
            delta.reset();
        }
        let index = rng.below(SEGMENTS as u64) as usize;
        let count = if rng.below(4) == 0 {
            1 + rng.below(4) as usize
        } else {
            1 + rng.below(130) as usize
        };
        scene.segments[index] = random_quads(&mut rng, count);
        scene.write_segment(&mut delta, index);
        if op % PER_FRAME != PER_FRAME - 1 {
            continue;
        }
        frame += 1;
        window.apply(&delta);
        if frame.is_multiple_of(3) {
            window.render_full_after(&target, |encoder| busy_pass(encoder, &busy, &target));
        } else {
            window.render_full(&target);
        }
        if frame.is_multiple_of(CHECK_EVERY) {
            let mut fresh = WindowRenderer::new(&shared, config);
            let fresh_target = RetainedTarget::new(&shared, SIZE, SIZE);
            fresh.apply(&scene.full());
            fresh.render_full(&fresh_target);
            let expected = fresh_target.read_pixels(&shared);
            assert_eq!(
                differing(&target.read_pixels(&shared), &expected),
                0,
                "frame {frame}: moved and fresh differ"
            );
        }
    }
    let counters = window.counters();
    let store = counters.store;
    assert!(store.moves > 2_000, "{store:?}");
    assert!(store.rewrites_in_place > 200, "{store:?}");
    assert_eq!((store.over_budget, store.not_drawn), (0, 0), "{store:?}");
    assert!(
        counters.upload.frames_staged > 0 && counters.upload.bytes_fresh > 0,
        "the staged and fresh routes ran: {:?}",
        counters.upload
    );
    eprintln!(
        "size classes: {} moves, {} in place, live {} B, high water {} B",
        store.moves, store.rewrites_in_place, store.live_bytes, store.high_water_bytes
    );
}

/// With the budget at exactly `cap` one-record blocks, scenes of cap − 1,
/// cap and cap + 1 segments all draw; only the last counts one segment
/// over budget, drawn from the transient region.
#[test]
fn budget_overflow_is_counted() {
    const CAP: usize = 64;
    let shared = common::shared();
    let mut rng = Rng(7);
    for (count, over) in [(CAP - 1, 0), (CAP, 0), (CAP + 1, 1)] {
        let scene = mirror(
            (0..count)
                .map(|i| {
                    let (x, y) = ((i % 16) as f32 * 16.0, (i / 16) as f32 * 16.0);
                    let color = Color::rgb(rng.below(256) as u8, 40, 200);
                    vec![quad([x, y, x + 12.0, y + 12.0], color)]
                })
                .collect(),
        );
        let draw = |budget_bytes| {
            let mut window = WindowRenderer::new(
                &shared,
                WindowConfig {
                    budget_bytes,
                    ..common::small_config()
                },
            );
            let target = RetainedTarget::new(&shared, SIZE, SIZE);
            window.apply(&scene.full());
            let frame = window.render_full(&target);
            (window.counters().store, frame, target.read_pixels(&shared))
        };
        let (store, frame, pixels) = draw(CAP as u64 * 48);
        let (_, _, unlimited) = draw(u64::MAX);
        assert_eq!(store.over_budget, over, "{count} segments: {store:?}");
        assert_eq!(store.not_drawn, 0);
        assert_eq!(frame.instances as usize, count, "every segment is drawn");
        assert_eq!(differing(&pixels, &unlimited), 0, "{count} segments");
        assert_eq!(store.transient_bytes, over * 48);
    }
}

/// After the slabs' contents are lost, the window asks for a resync, keeps
/// its last picture, ignores deltas that are not FULL, and one FULL delta
/// reproduces the frame exactly in one counted transition.
#[test]
fn resync_rebuilds_exactly() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let mut rng = Rng(11);
    let mut scene = mirror(
        (0..12)
            .map(|_| {
                let count = 1 + rng.below(20) as usize;
                let mut quads = random_quads(&mut rng, count);
                quads.push(QuadRec::new(
                    [8.0, 8.0, 40.0, 40.0],
                    Paint::slot(1),
                    RowIndex::ZERO,
                ));
                quads
            })
            .collect(),
    );
    scene.palette = (0..4)
        .map(|i| PaletteEntry::from_color(Color::rgba(40 * i, 200, 90, 200)))
        .collect();
    scene.root = root_row(2.0, 3.0, -5.0);
    window.apply(&scene.full());
    window.render_full(&target);
    let picture = target.read_pixels(&shared);
    assert!(picture.chunks(4).any(|p| p != [0; 4]), "the scene draws");

    window.simulate_content_loss();
    let mut delta = FrameDelta::new();
    scene.write_segment(&mut delta, 0);
    let report = window.apply(&delta);
    assert!(report.resync_requested, "a lost window asks for FULL");
    assert_eq!(report.record_bytes, 0, "and applies nothing else");
    let frame = window.render_full(&target);
    assert!(frame.awaiting_resync, "nothing new is drawn");
    assert_eq!(
        differing(&target.read_pixels(&shared), &picture),
        0,
        "the last picture is kept"
    );

    let report = window.apply(&scene.full());
    assert!(!report.resync_requested);
    let frame = window.render_full(&target);
    assert_eq!(
        differing(&target.read_pixels(&shared), &picture),
        0,
        "the FULL delta reproduces the frame"
    );
    assert!(!frame.awaiting_resync && frame.globals_bytes > 0);
    let counters = window.counters();
    assert_eq!((counters.store.fulls, counters.store.recoveries), (2, 1));
    assert_eq!(
        counters.resync_requests, 2,
        "the loss and the ignored delta"
    );
}

/// Two windows on one device, each on its own thread, each submitting and
/// polling under the device's maintain lock: neither panics nor loses the
/// device, and each reports its own waits for the lock.
#[test]
fn two_windows_submit_and_poll_under_the_lock() {
    const FRAMES: u32 = 2_000;
    let shared = common::shared();
    let run = |seed: u64| {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            let (mut window, target) = common::window(&shared, 64, 64);
            let mut rng = Rng(seed);
            let mut scene = mirror(
                (0..32)
                    .map(|_| {
                        let count = 1 + rng.below(8) as usize;
                        random_quads(&mut rng, count)
                    })
                    .collect(),
            );
            window.apply(&scene.full());
            let mut delta = FrameDelta::new();
            for _ in 0..FRAMES {
                delta.reset();
                for _ in 0..4 {
                    let index = rng.below(32) as usize;
                    let count = 1 + rng.below(8) as usize;
                    scene.segments[index] = random_quads(&mut rng, count);
                    scene.write_segment(&mut delta, index);
                }
                window.begin_frame();
                window.apply(&delta);
                window.render_full(&target);
                window.poll_completion();
            }
            window.counters()
        })
    };
    let (a, b) = (run(1), run(2));
    let a = a.join().expect("window A never panics");
    let b = b.join().expect("window B never panics");
    assert!(!shared.is_lost());
    for (name, counters) in [("A", a), ("B", b)] {
        let lock = counters.lock;
        eprintln!(
            "window {name}: lock taken {} waited {} wait {} us (max {} us, p99 under {} us)",
            lock.taken,
            lock.waited,
            lock.wait_ns / 1000,
            lock.max_ns / 1000,
            lock.p99_upper_us()
        );
        assert_eq!(counters.frames, u64::from(FRAMES), "{name}");
        assert!(
            lock.taken >= u64::from(FRAMES),
            "{name}: every submit takes the lock"
        );
        assert_eq!(lock.buckets.iter().sum::<u64>(), lock.waited, "{name}");
        assert_eq!(counters.upload.poll_errors, 0, "{name}");
    }
}

/// The index rule: each window polls its own last submission, so window
/// B's heavy frame never makes window A stage once A's own frame is done.
/// B's busy pass doubles until B's frame is still running when A checks
/// (a loaded machine can stall the test thread past a short one), up to
/// [`LADDER_CAP`]; [`Ladder::next`] decides each rung.
#[test]
fn another_windows_heavy_frame_never_makes_a_window_stage() {
    common::busy_group();
    let shared = common::shared();
    let (mut a, a_target) = common::window(&shared, 64, 64);
    let (mut b, b_target) = common::window(&shared, SIZE, SIZE);
    let scene = mirror(vec![vec![whole(Color::rgb(1, 2, 3))]]);
    a.apply(&scene.full());
    b.apply(&scene.full());
    let mut ladder = Ladder::new(BUSY_ITERATIONS);
    loop {
        let busy = common::busy_pipeline(&shared, ladder.iterations);
        let staged = a.counters().upload.frames_staged;
        let (_, index) = a.render_full_timed(&a_target, None, || {});
        let start = Instant::now();
        b.render_full_after(&b_target, |encoder| busy_pass(encoder, &busy, &b_target));
        shared
            .wait(&index.expect("submitted"), Duration::from_secs(10))
            .expect("A's frame completes");
        let mut delta = FrameDelta::new();
        scene.write_segment(&mut delta, 0);
        let report = a.apply(&delta);
        let b_running = !b.poll_completion();
        assert!(
            report.in_place,
            "A's frame is done, yet B's running frame made A stage"
        );
        assert_eq!(a.counters().upload.frames_staged, staged);
        a.render_full(&a_target);
        while !b.poll_completion() {
            std::thread::yield_now();
        }
        let b_frame = start.elapsed();
        match ladder.next(b_running, b_frame) {
            Rung::Done => {
                eprintln!(
                    "B's frame ran {b_frame:?} at {} iterations",
                    ladder.iterations
                );
                return;
            }
            Rung::Again => {}
            Rung::Capped(why) => {
                let line = format!(
                    "kui-render store another_windows_heavy_frame_never_makes_a_window_stage: {why}"
                );
                let strict = std::env::var(CONTROLS_ENV).is_ok_and(|value| value == "strict");
                assert!(!strict, "{line} ({CONTROLS_ENV}=strict)");
                // Past the capture: libtest captures `eprintln!`, not the
                // handle. The floor counts the line (`INCONCLUSIVE: `).
                let _ = writeln!(std::io::stderr().lock(), "INCONCLUSIVE: {line}");
                return;
            }
            Rung::Fail(why) => panic!("{why}"),
        }
    }
}

/// Set to `strict`, a test that would pass as inconclusive fails instead;
/// the same variable kui-host's GPU tests read.
const CONTROLS_ENV: &str = "KUI_GPU_CONTROLS";

/// The longest busy pass the index rule's ladder asks of the GPU, about
/// 200 ms: a longer fragment pass holds every other process's GPU work
/// behind it, other apps' included, long enough for the system to blame
/// and restart the GPU. A ladder that reaches it passes as inconclusive.
const LADDER_CAP: Duration = Duration::from_millis(200);

/// The most doublings of a pass that never reaches [`LADDER_CAP`]: past
/// them, the pass is not keeping the GPU busy.
const LADDER_DOUBLINGS: u32 = 16;

/// The index rule's busy-pass ladder, between rungs.
#[derive(Debug)]
struct Ladder {
    /// The pass's iterations at the next rung.
    iterations: u32,
    doublings: u32,
    stalls: u32,
}

/// What [`Ladder::next`] decides after a rung.
#[derive(Debug, PartialEq, Eq)]
enum Rung {
    /// B's frame outlasted A's check: the rule is proven.
    Done,
    /// Run another rung at [`Ladder::iterations`].
    Again,
    /// The next rung would run past [`LADDER_CAP`]: inconclusive, why.
    Capped(String),
    /// The test fails, why.
    Fail(String),
}

impl Ladder {
    const fn new(iterations: u32) -> Self {
        Self {
            iterations,
            doublings: 0,
            stalls: 0,
        }
    }

    /// After a rung whose B frame ran `b_frame`, `b_running` at A's check.
    /// A frame that ran 1 s or more and still ended first says the test
    /// thread was stopped or waited meanwhile (a timing check's freeze
    /// stops it): that rung runs again at the same length, at most
    /// [`common::BUSY_TRIES`] times. A shorter frame doubles the pass,
    /// unless the doubled pass would run past [`LADDER_CAP`]
    /// (inconclusive) or the pass has doubled [`LADDER_DOUBLINGS`] times
    /// (it is not keeping the GPU busy).
    fn next(&mut self, b_running: bool, b_frame: Duration) -> Rung {
        if b_running {
            return Rung::Done;
        }
        let iterations = self.iterations;
        if b_frame >= Duration::from_secs(1) {
            self.stalls += 1;
            return if self.stalls < common::BUSY_TRIES {
                Rung::Again
            } else {
                Rung::Fail(format!(
                    "B's frame ended before A's check in {} tries of 1 s or more, the last \
                     {b_frame:?} at {iterations} iterations",
                    self.stalls
                ))
            };
        }
        if b_frame.saturating_mul(2) > LADDER_CAP {
            return Rung::Capped(format!(
                "B's frame never outlasted A's check below the {LADDER_CAP:?} cap: the last \
                 ran {b_frame:?} at {iterations} iterations"
            ));
        }
        if self.doublings >= LADDER_DOUBLINGS {
            return Rung::Fail(format!(
                "B's frame never outlasted A's check, though it ran {b_frame:?} at \
                 {iterations} iterations"
            ));
        }
        self.iterations = iterations.saturating_mul(2);
        self.doublings += 1;
        Rung::Again
    }
}

/// The ladder never asks a pass past [`LADDER_CAP`] of the GPU: a fake GPU
/// whose pass runs 1 ms per 2,000 iterations and never outlasts A's check
/// gets rungs to 160 ms, then the ladder stops as inconclusive. No GPU.
#[test]
fn the_ladder_stops_at_its_cap() {
    let per_iteration = Duration::from_micros(1) / 2;
    let mut ladder = Ladder::new(BUSY_ITERATIONS);
    let mut rungs = Vec::new();
    let verdict = loop {
        let frame = per_iteration * ladder.iterations;
        rungs.push(frame);
        match ladder.next(false, frame) {
            Rung::Again => {}
            other => break other,
        }
    };
    assert!(
        rungs.iter().all(|frame| *frame <= LADDER_CAP),
        "a rung ran past the cap: {rungs:?}"
    );
    assert!(
        matches!(&verdict, Rung::Capped(why) if why.contains("160ms at 320000 iterations")),
        "{verdict:?} after {rungs:?}"
    );
    // A frame still running ends the ladder at any rung; a stalled one
    // runs again at the same length, then fails.
    assert_eq!(
        Ladder::new(5).next(true, Duration::from_secs(5)),
        Rung::Done
    );
    let mut stalled = Ladder::new(5);
    for _ in 1..common::BUSY_TRIES {
        assert_eq!(stalled.next(false, Duration::from_secs(1)), Rung::Again);
        assert_eq!(stalled.iterations, 5);
    }
    assert!(matches!(
        stalled.next(false, Duration::from_secs(1)),
        Rung::Fail(_)
    ));
    // A pass that never takes time fails once it has doubled 16 times.
    let mut idle = Ladder::new(1);
    let doubled =
        std::iter::from_fn(|| (idle.next(false, Duration::ZERO) == Rung::Again).then_some(()))
            .count();
    assert_eq!(doubled, LADDER_DOUBLINGS as usize);
}

fn read_texture(shared: &DeviceShared, texture: &wgpu::Texture) -> Vec<u8> {
    let (width, height) = (texture.width(), texture.height());
    let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("texture readback"),
        size: u64::from(pitch * height),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    let index = shared
        .submit(encoder.finish())
        .expect("a live device submits");
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    shared
        .wait(&index, Duration::from_secs(10))
        .expect("the readback completes");
    let data = slice.get_mapped_range().expect("mapped");
    data.chunks(pitch as usize)
        .take(height as usize)
        .flat_map(|row| row[..(width * 4) as usize].to_vec())
        .collect()
}

fn texture(shared: &DeviceShared) -> wgpu::Texture {
    shared.device().create_texture(&texture_descriptor())
}

fn texels(rng: &mut Rng, width: u32, height: u32) -> Vec<u8> {
    (0..width * height * 4)
        .map(|_| rng.below(256) as u8)
        .collect()
}

/// Texture writes take the staging ring on an in-place frame and on a
/// staged one alike (rows padded to the copy pitch, the copy ahead of the
/// frame's draws), counted as staged copies; a write larger than a region
/// is refused and counted. On the degraded route they are queue writes.
#[test]
fn texture_writes_take_the_staging_ring() {
    common::busy_group();
    common::until_busy(texture_writes_once);
}

/// One try of [`texture_writes_take_the_staging_ring`]: `None` when the busy
/// pass had ended by its check.
fn texture_writes_once() -> Option<()> {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    window.apply(&mirror(vec![vec![whole(Color::rgb(5, 6, 7))]]).full());
    window.render_full(&target);
    let texture = texture(&shared);
    let mut rng = Rng(3);
    let mut expected = texels(&mut rng, 61, 37);

    while !window.poll_completion() {
        std::thread::yield_now();
    }
    assert!(window.begin_frame(), "an in-place frame");
    let copies = window.counters().upload.staged_copies;
    assert!(window.write_texture(&TextureWrite {
        texture: &texture,
        mip_level: 0,
        origin: wgpu::Origin3d::ZERO,
        size: texture.size(),
        data: &expected,
    }));
    window.render_full(&target);
    assert_eq!(read_texture(&shared, &texture), expected);
    let upload = window.counters().upload;
    assert_eq!(upload.staged_copies, copies + 1, "one texture copy");
    assert_eq!(upload.frames_staged, 0, "texture copies stage no frame");

    // A staged frame: a 9 × 5 patch at (50, 30).
    let (_, lead) = busy_frame(&mut window, &target, &busy, &shared);
    let begun = window.begin_frame();
    if !common::running(&shared, &lead) {
        return None;
    }
    assert!(!begun, "the busy frame is still running");
    let patch = texels(&mut rng, 9, 5);
    assert!(window.write_texture(&TextureWrite {
        texture: &texture,
        mip_level: 0,
        origin: wgpu::Origin3d { x: 50, y: 30, z: 0 },
        size: wgpu::Extent3d {
            width: 9,
            height: 5,
            depth_or_array_layers: 1,
        },
        data: &patch,
    }));
    window.render_full(&target);
    for row in 0..5 {
        let at = ((30 + row) * 61 + 50) * 4;
        expected[at..at + 36].copy_from_slice(&patch[row * 36..row * 36 + 36]);
    }
    assert_eq!(read_texture(&shared, &texture), expected);
    let upload = window.counters().upload;
    assert_eq!(upload.texture_writes, 2);
    assert_eq!(upload.texture_bytes as usize, 61 * 37 * 4 + 9 * 5 * 4);

    // Larger than a staging region (256 KB in the small window): refused.
    let big = wgpu::Extent3d {
        width: 512,
        height: 256,
        depth_or_array_layers: 1,
    };
    let large = shared.device().create_texture(&wgpu::TextureDescriptor {
        size: big,
        ..texture_descriptor()
    });
    let refused = upload.writes_refused;
    assert!(!window.write_texture(&TextureWrite {
        texture: &large,
        mip_level: 0,
        origin: wgpu::Origin3d::ZERO,
        size: big,
        data: &vec![0; 512 * 256 * 4],
    }));
    assert_eq!(window.counters().upload.writes_refused, refused + 1);
    window.render_full(&target);

    // The degraded route.
    let forced = common::device(&DeviceOptions {
        upload: Some(UploadRoute::QueueWrite),
        ..DeviceOptions::default()
    });
    let (mut queued, queued_target) = common::window(&forced, 16, 16);
    let texture = forced.device().create_texture(&texture_descriptor());
    let data = texels(&mut rng, 61, 37);
    assert!(queued.write_texture(&TextureWrite {
        texture: &texture,
        mip_level: 0,
        origin: wgpu::Origin3d::ZERO,
        size: texture.size(),
        data: &data,
    }));
    queued.render_full(&queued_target);
    assert_eq!(read_texture(&forced, &texture), data);
    assert_eq!(queued.counters().upload.staged_copies, 0);
    Some(())
}

fn texture_descriptor() -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("staged texture"),
        size: wgpu::Extent3d {
            width: 61,
            height: 37,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    }
}

/// What a fresh window with `config` draws for `scene` fed whole.
fn fresh_picture(shared: &Arc<DeviceShared>, scene: &Mirror, config: WindowConfig) -> Vec<u8> {
    let mut fresh = WindowRenderer::new(shared, config);
    let target = RetainedTarget::new(shared, SIZE, SIZE);
    fresh.apply(&scene.full());
    fresh.render_full(&target);
    target.read_pixels(shared)
}

fn idle(window: &mut WindowRenderer) {
    while !window.poll_completion() {
        std::thread::yield_now();
    }
}

/// A staged frame that outgrows its staging: a 257th texture copy sends
/// the full copy list on its own, and a second apply whose stale rewrite
/// opens a staged batch that does not fit what a large texture left of
/// the region sends the region's copies and takes the next one. Neither
/// waits for the running frame, which still draws what it had; nothing is
/// refused.
#[test]
fn a_staged_frame_flushes_rather_than_waits() {
    common::busy_group();
    common::until_busy(a_staged_frame_flushes_once);
}

/// One try of [`a_staged_frame_flushes_rather_than_waits`]: `None` when the
/// busy pass had ended by its check.
fn a_staged_frame_flushes_once() -> Option<()> {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let mut rng = Rng(5);
    let mut scene = mirror(vec![
        vec![whole(Color::rgb(220, 20, 60))],
        random_quads(&mut rng, 8),
        Vec::new(),
    ]);
    window.apply(&scene.full());
    window.render_full(&target);
    let picture = target.read_pixels(&shared);
    idle(&mut window);
    let (frame_n, lead) = busy_frame(&mut window, &target, &busy, &shared);
    let before = window.counters().upload;

    scene.segments[0] = vec![whole(Color::rgb(1, 2, 250))];
    let mut delta = FrameDelta::new();
    scene.write_segment(&mut delta, 0);
    let first = window.apply(&delta);
    if !common::running(&shared, &lead) {
        return None;
    }
    assert!(!first.in_place, "frame n is running");
    let small = texture(&shared);
    let mut expected = vec![0; 61 * 37 * 4];
    let texel = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    for at in 0..257u32 {
        let data = texels(&mut rng, 1, 1);
        let origin = wgpu::Origin3d {
            x: at % 61,
            y: at / 61,
            z: 0,
        };
        let write = TextureWrite {
            texture: &small,
            mip_level: 0,
            origin,
            size: texel,
            data: &data,
        };
        assert!(window.write_texture(&write), "write {at}");
        expected[at as usize * 4..at as usize * 4 + 4].copy_from_slice(&data);
    }
    // 200 rows at a 1 KB pitch: what is left of the region is too little
    // for the second apply's 125 KB.
    let size = wgpu::Extent3d {
        width: 200,
        height: 200,
        depth_or_array_layers: 1,
    };
    let large = shared.device().create_texture(&wgpu::TextureDescriptor {
        size,
        ..texture_descriptor()
    });
    let large_data = texels(&mut rng, 200, 200);
    assert!(window.write_texture(&TextureWrite {
        texture: &large,
        mip_level: 0,
        origin: wgpu::Origin3d::ZERO,
        size,
        data: &large_data,
    }));
    // Segments 1 and 2 take fresh blocks; segment 0's rewrite keeps its
    // block, so it is staged and takes the room.
    scene.segments[0] = vec![whole(Color::rgb(3, 2, 250))];
    scene.segments[1] = random_quads(&mut rng, 2_600);
    scene.segments[2] = vec![quad([10.0, 10.0, 60.0, 60.0], Color::rgb(0, 255, 0))];
    delta.reset();
    for index in 0..3 {
        scene.write_segment(&mut delta, index);
    }
    let copies = window.counters().upload.staged_copies;
    let second = window.apply(&delta);
    if !common::running(&shared, &lead) {
        return None;
    }
    assert!(!second.in_place, "still staged: no wait");
    let flushed = window.counters().upload.staged_copies;
    window.render_full(&target);

    let upload = window.counters().upload;
    assert!(flushed > copies, "the apply sent the region's copies");
    assert_eq!(
        (upload.ring_waits, upload.upload_waits),
        (before.ring_waits, before.upload_waits),
        "{upload:?}"
    );
    assert_eq!(upload.writes_refused, before.writes_refused, "{upload:?}");
    assert_eq!(
        differing(&frame_n.read(&shared), &picture),
        0,
        "frame n saw a later write"
    );
    let config = common::small_config();
    assert_eq!(
        differing(
            &target.read_pixels(&shared),
            &fresh_picture(&shared, &scene, config)
        ),
        0
    );
    assert_eq!(read_texture(&shared, &small), expected);
    assert_eq!(read_texture(&shared, &large), large_data);
    Some(())
}

/// A staged write that outgrows every region of the ring waits for the GPU
/// once, counted as an upload wait (not a ring wait), and goes in place
/// after it: the running frame keeps its picture, nothing is refused, and
/// the next picture is right.
#[test]
fn a_staged_write_larger_than_a_region_waits_for_the_gpu() {
    common::busy_group();
    common::until_busy(a_staged_write_larger_once);
}

/// One try of [`a_staged_write_larger_than_a_region_waits_for_the_gpu`]: `None`
/// when the busy pass had ended by its check.
fn a_staged_write_larger_once() -> Option<()> {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let mut rng = Rng(11);
    // 6,000 quads, 288 KB: more than a 256 KB region.
    let mut scene = mirror(vec![random_quads(&mut rng, 6_000)]);
    window.apply(&scene.full());
    window.render_full(&target);
    let picture = target.read_pixels(&shared);
    idle(&mut window);
    let (frame_n, lead) = busy_frame(&mut window, &target, &busy, &shared);
    let before = window.counters().upload;
    // The same count, new quads: a stale rewrite of the whole block.
    scene.segments[0] = random_quads(&mut rng, 6_000);
    let mut delta = FrameDelta::new();
    scene.write_segment(&mut delta, 0);
    // Asked just before the apply, which itself waits for frame n.
    if !common::running(&shared, &lead) {
        return None;
    }
    assert!(!window.apply(&delta).in_place, "frame n is running");
    window.render_full(&target);
    let upload = window.counters().upload;
    assert_eq!(
        (upload.ring_waits, upload.upload_waits),
        (before.ring_waits, before.upload_waits + 1),
        "{upload:?}"
    );
    assert_eq!(upload.writes_refused, before.writes_refused, "{upload:?}");
    assert_eq!(upload.bytes_staged, before.bytes_staged, "{upload:?}");
    assert_eq!(
        differing(&frame_n.read(&shared), &picture),
        0,
        "frame n saw a later write"
    );
    let config = common::small_config();
    assert_eq!(
        differing(
            &target.read_pixels(&shared),
            &fresh_picture(&shared, &scene, config)
        ),
        0
    );
    Some(())
}

/// A staged frame whose writes all land in fresh blocks takes no
/// staging-ring region, so it never waits, even with the GPU three frames
/// behind. A stale rewrite in the same state still waits for its region:
/// back-pressure, counted as a ring wait, apart from the upload waits.
#[test]
fn a_fresh_only_frame_never_waits() {
    common::busy_group();
    common::until_busy(a_fresh_only_frame_once);
}

/// One try of [`a_fresh_only_frame_never_waits`]: `None` when a busy pass had
/// ended by its check.
fn a_fresh_only_frame_once() -> Option<()> {
    let shared = common::shared();
    // Each busy frame outlasts the CPU's next few frames.
    let busy = common::busy_pipeline(&shared, 4 * BUSY_ITERATIONS);
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let corner = |x: f32| quad([x, 8.0, x + 32.0, 40.0], Color::rgb(0, 128, 255));
    let mut scene = mirror(vec![
        vec![whole(Color::rgb(220, 20, 60))],
        vec![corner(8.0)],
    ]);
    window.apply(&scene.full());
    window.render_full(&target);
    idle(&mut window);
    let start = window.counters().upload;
    // Frame A runs in place; B, C and D each stage a same-class rewrite of
    // segment 0 while the frame before runs, so each takes one of the
    // three ring regions. All four keep the GPU busy.
    assert!(window.begin_frame(), "the GPU is idle");
    // The busy passes ahead of frames A to D.
    let mut leads = vec![busy_frame(&mut window, &target, &busy, &shared).1];
    let mut delta = FrameDelta::new();
    for blue in [250, 251, 252] {
        scene.segments[0] = vec![whole(Color::rgb(1, 2, blue))];
        delta.reset();
        scene.write_segment(&mut delta, 0);
        let report = window.apply(&delta);
        if !common::running(&shared, leads.last().expect("the frame before")) {
            return None;
        }
        assert!(!report.in_place, "the frame before runs");
        leads.push(busy_frame(&mut window, &target, &busy, &shared).1);
    }
    let before = window.counters().upload;
    assert_eq!(before.frames_staged - start.frames_staged, 3, "{before:?}");
    assert_eq!(
        before.ring_waits, start.ring_waits,
        "no region was busy yet"
    );

    // Frame E: segment 1 grows from one quad to two, so it moves to a fresh
    // block; the root row is written again unchanged, which resolves to no
    // row write. That is all it writes.
    scene.segments[1].push(corner(48.0));
    delta.reset();
    scene.write_segment(&mut delta, 1);
    delta.write_row(common::root_prop(), scene.root);
    let report = window.apply(&delta);
    if !common::running(&shared, &leads[3]) {
        return None;
    }
    window.render_full(&target);
    let after = window.counters().upload;
    assert!(!report.in_place, "frame D runs: E is staged");
    assert_eq!(report.row_bytes, 0, "the row resolves as it was");
    assert!(after.bytes_fresh > before.bytes_fresh, "{after:?}");
    assert_eq!(after.bytes_staged, before.bytes_staged, "nothing staged");
    assert_eq!(
        (after.ring_waits, after.upload_waits),
        (before.ring_waits, before.upload_waits),
        "a fresh-only frame waited for the GPU: {after:?}"
    );

    // Frame F stages a stale rewrite in the same state: its region's last
    // frame (C) still runs, so it waits, counted as a ring wait.
    scene.segments[0] = vec![whole(Color::rgb(1, 2, 253))];
    delta.reset();
    scene.write_segment(&mut delta, 0);
    // Asked just before the apply, which itself waits for C.
    if !common::running(&shared, &leads[2]) {
        return None;
    }
    assert!(!window.apply(&delta).in_place, "frame E runs behind D");
    window.render_full(&target);
    let control = window.counters().upload;
    assert_eq!(control.ring_waits, before.ring_waits + 1, "{control:?}");
    assert_eq!(control.upload_waits, before.upload_waits, "{control:?}");
    let config = common::small_config();
    assert_eq!(
        differing(
            &target.read_pixels(&shared),
            &fresh_picture(&shared, &scene, config)
        ),
        0
    );
    Some(())
}

/// Two applies on one staged frame: a staged rewrite of a segment, then
/// its removal and a new segment. The running frame keeps its picture and
/// the next one shows only the new segment.
#[test]
fn two_applies_on_one_staged_frame() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let (old, new) = (Color::rgb(220, 20, 60), Color::rgb(0, 255, 0));
    for round in 0..20 {
        common::until_busy(|| {
            let (mut window, target) = common::window(&shared, SIZE, SIZE);
            let mut scene = mirror(vec![vec![whole(old)], Vec::new()]);
            window.apply(&scene.full());
            window.render_full(&target);
            idle(&mut window);
            let (frame_n, lead) = busy_frame(&mut window, &target, &busy, &shared);
            scene.segments[0] = vec![whole(Color::rgb(1, 2, 250))];
            let mut delta = FrameDelta::new();
            scene.write_segment(&mut delta, 0);
            let report = window.apply(&delta);
            if !common::running(&shared, &lead) {
                return None;
            }
            assert!(!report.in_place, "round {round}");
            delta.reset();
            delta.remove_segment(SegmentId::new(0, 0).expect("id"));
            scene.segments[1] = vec![whole(new)];
            scene.write_segment(&mut delta, 1);
            window.apply(&delta);
            window.render_full(&target);
            assert!(all_pixels(&frame_n.read(&shared), old), "round {round}");
            assert!(
                all_pixels(&target.read_pixels(&shared), new),
                "round {round}"
            );
            Some(())
        });
    }
}

/// A staged frame whose delta could free more blocks than the free queue
/// holds waits for the GPU first, counted on its own, and draws right.
#[test]
fn a_full_free_queue_waits_and_is_counted() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let mut rng = Rng(9);
    for (pending, waits) in [(2, 1), (64, 0)] {
        common::until_busy(|| {
            let config = WindowConfig {
                max_pending_frees: pending,
                ..common::small_config()
            };
            let mut window = WindowRenderer::new(&shared, config);
            let target = RetainedTarget::new(&shared, SIZE, SIZE);
            let mut scene = mirror((0..8).map(|_| random_quads(&mut rng, 1)).collect());
            window.apply(&scene.full());
            window.render_full(&target);
            idle(&mut window);
            let (_, lead) = busy_frame(&mut window, &target, &busy, &shared);
            let begun = window.begin_frame();
            if !common::running(&shared, &lead) {
                return None;
            }
            assert!(!begun, "frame n is running");
            // Six segments grow from one record to two: six frees.
            let mut delta = FrameDelta::new();
            for index in 0..6 {
                scene.segments[index] = random_quads(&mut rng, 2);
                scene.write_segment(&mut delta, index);
            }
            // Asked just before the apply, which itself waits for frame n
            // when the queue is short.
            if !common::running(&shared, &lead) {
                return None;
            }
            window.apply(&delta);
            window.render_full(&target);
            let store = window.counters().store;
            assert_eq!(store.free_queue_waits, waits, "a queue of {pending}");
            assert_eq!(
                differing(
                    &target.read_pixels(&shared),
                    &fresh_picture(&shared, &scene, config)
                ),
                0,
                "a queue of {pending}"
            );
            Some(())
        });
    }
}

/// Past a tiny budget, segments draw from a 24-record transient region
/// (room for every segment, not for every rewrite appended) that packs as
/// they are rewritten, some frames staged; the picture always equals a
/// fresh window's with no budget.
#[test]
fn transient_regions_pack_on_the_gpu() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let config = WindowConfig {
        budget_bytes: 4 * 48,
        transient_records: 24,
        ..common::small_config()
    };
    let unlimited = WindowConfig {
        budget_bytes: u64::MAX,
        ..config
    };
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, SIZE, SIZE);
    let mut rng = Rng(21);
    let mut scene = mirror((0..10).map(|_| random_quads(&mut rng, 1)).collect());
    window.apply(&scene.full());
    window.render_full(&target);
    let mut delta = FrameDelta::new();
    for frame in 0..400u32 {
        delta.reset();
        for _ in 0..=rng.below(3) {
            let index = rng.below(10) as usize;
            let count = 1 + rng.below(2) as usize;
            scene.segments[index] = random_quads(&mut rng, count);
            scene.write_segment(&mut delta, index);
        }
        window.apply(&delta);
        if frame.is_multiple_of(3) {
            busy_frame(&mut window, &target, &busy, &shared);
        } else {
            window.render_full(&target);
        }
        if frame % 20 == 19 {
            assert_eq!(
                differing(
                    &target.read_pixels(&shared),
                    &fresh_picture(&shared, &scene, unlimited)
                ),
                0,
                "frame {frame}: {:?}",
                window.counters().store
            );
        }
    }
    let counters = window.counters();
    assert!(counters.store.packs > 0, "{:?}", counters.store);
    assert_eq!(counters.store.not_drawn, 0, "{:?}", counters.store);
    assert!(counters.upload.frames_staged > 0, "{:?}", counters.upload);
    assert_eq!(counters.upload.writes_refused, 0);
}

/// Dedicated blocks past the largest class: written, rewritten in their
/// size, shrunk and grown, up to more than half the slab while a small
/// block sits in its lower half (no aligned block of that size is free,
/// so the block is a run of adjacent free blocks).
#[test]
fn dedicated_blocks_past_half_the_slab() {
    let shared = common::shared();
    let config = WindowConfig {
        max_quads: 1 << 18,
        max_runs: 1024,
        ..common::small_config()
    };
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, SIZE, SIZE);
    let mut rng = Rng(77);
    let mut scene = mirror(vec![
        random_quads(&mut rng, 70_000),
        random_quads(&mut rng, 5),
    ]);
    window.apply(&scene.full());
    window.render_full(&target);
    for count in [70_500, 100, 100_000, 66_000, 120_000, 140_000, 1] {
        scene.segments[0] = random_quads(&mut rng, count);
        let mut delta = FrameDelta::new();
        scene.write_segment(&mut delta, 0);
        window.apply(&delta);
        let frame = window.render_full(&target);
        let store = window.counters().store;
        assert_eq!(
            (frame.instances - frame.spare_slots) as usize,
            count + 5,
            "{count}: {store:?}"
        );
        assert_eq!(store.not_drawn, 0, "{count}");
        assert_eq!(
            differing(
                &target.read_pixels(&shared),
                &fresh_picture(&shared, &scene, config)
            ),
            0,
            "{count}"
        );
    }
}

/// A texture write made while the window awaits its FULL delta goes out
/// with the next frame, which draws nothing, rather than waiting for the
/// recovery; one made after it arrives with the recovery, which still
/// reproduces the picture.
#[test]
fn a_frame_that_draws_nothing_sends_its_texture_copies() {
    let shared = common::shared();
    let (mut window, target) = common::window(&shared, SIZE, SIZE);
    let mut rng = Rng(3);
    let scene = mirror(vec![
        vec![whole(Color::rgb(220, 20, 60))],
        random_quads(&mut rng, 8),
    ]);
    window.apply(&scene.full());
    window.render_full(&target);
    window.simulate_content_loss();
    let small = texture(&shared);
    let texel = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    let mut write = |window: &mut WindowRenderer, x| {
        let data = texels(&mut rng, 1, 1);
        let origin = wgpu::Origin3d { x, y: 0, z: 0 };
        assert!(window.write_texture(&TextureWrite {
            texture: &small,
            mip_level: 0,
            origin,
            size: texel,
            data: &data,
        }));
        data
    };
    let first = write(&mut window, 0);
    let copies = window.counters().upload.staged_copies;
    assert!(window.render_full(&target).awaiting_resync);
    assert_eq!(window.counters().upload.staged_copies, copies + 1);
    assert_eq!(&read_texture(&shared, &small)[..4], &first[..]);

    let second = write(&mut window, 1);
    window.apply(&scene.full());
    assert!(!window.render_full(&target).awaiting_resync);
    assert_eq!(
        differing(
            &target.read_pixels(&shared),
            &fresh_picture(&shared, &scene, common::small_config())
        ),
        0
    );
    assert_eq!(&read_texture(&shared, &small)[4..8], &second[..]);
    assert_eq!(window.counters().upload.writes_refused, 0);
}
