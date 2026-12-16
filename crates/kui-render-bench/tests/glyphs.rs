//! The glyph scenes' acceptance checks: a steady glyph frame allocates
//! nothing in the renderer's region and takes no atlas lock, on either
//! path; a frame that reassigns every slot allocates nothing either, nor
//! does one whose new keys wait for a raster worker; and the scene's
//! heap holds, and its labels draw, what a raster worker would put there.
//! Needs the Metal adapter; never skipped.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_records::{FrameDelta, GlyphKeyBits, SlotRef};
use kui_render::regions::AllocRegion;
use kui_render::{
    AtlasStats, DeviceOptions, DeviceShared, Outcome, Raster, RasterOut, RasterSource,
    RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_render_bench::acceptance::{Pacing, SceneRun, WARMUP};
use kui_render_bench::counters::{self, Counting, Snapshot};
use kui_render_bench::scenes::SceneGrid;
use kui_render_bench::scenes::glyphs::{
    EmojiLabels, GLYPHS, GlyphLabels, GlyphStyle, LABELS, MixedLabels, RASTERS, TICK_LABELS,
};
use kui_render_bench::scenes::quads::{Phase, TARGET};

#[global_allocator]
static ALLOC: Counting = counters::counting();

fn shared() -> Arc<DeviceShared> {
    static SHARED: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| {
        DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"))
    }))
}

#[test]
fn steady_glyph_frames_allocate_nothing_and_take_no_atlas_lock() {
    for style in [GlyphStyle::Glyphs, GlyphStyle::TurnedGlyphs] {
        let mut run = SceneRun::with_grid(&shared(), Box::new(GlyphLabels::new(style)), 0);
        let (written, uploaded) = run.setup_bytes;
        assert_eq!(
            uploaded, written,
            "{style:?}: the FULL frame, its slot table included"
        );
        let taken = run.window().counters().glyphs.lock.taken;
        assert_eq!(
            taken, 2,
            "{style:?}: joining the atlas, then the FULL frame's assignments"
        );
        for phase in [Phase::Static, Phase::Tick] {
            // Back to back: the staged route and its waits run too.
            let report = run.phase(phase, Pacing::BackToBack, 2_000);
            eprintln!("{}", report.line());
            assert_eq!(report.own_allocs, 0, "{}", report.line());
            assert_eq!(report.route, "mapped");
            assert_eq!(
                report.instances,
                (LABELS * GLYPHS) as u32,
                "{}",
                report.line()
            );
            if phase == Phase::Static {
                assert_eq!(
                    (report.ring_waits, report.upload_waits, report.written_bytes),
                    (0, 0, 0),
                    "{}",
                    report.line()
                );
            } else {
                // At most 200 labels of eight 32-byte records a frame (a
                // label picked twice is written once).
                let most = (TICK_LABELS * GLYPHS * 32) as u64 * 2_000;
                assert!(
                    report.written_bytes > most / 2 && report.written_bytes <= most,
                    "{}",
                    report.line()
                );
            }
        }
        let counters = run.window().counters();
        assert_eq!(
            counters.glyphs.lock.taken, taken,
            "{style:?}: no frame took the lock"
        );
        let glyphs = counters.glyphs;
        assert_eq!(
            (glyphs.resident, glyphs.pending, glyphs.unplaced),
            (64, 0, 0),
            "{style:?}: {glyphs:?}"
        );
    }
}

/// The emoji labels (`render/glyphs_emoji_tick`'s scene) draw on the
/// colour glyph pipeline: every frame's glyphs in [`EMOJI_COLOR_DRAWS`]
/// colour draws (no plain stretch between two emoji labels reaches the
/// split minimum), 16,000 instances, no allocation, and the 64 coverage
/// and 8 RGBA rasters resident. Should the scene's class or its emoji
/// move it off the colour pipeline, this fails before the row's timings
/// are read as an emoji row's.
#[test]
fn emoji_labels_draw_on_the_colour_pipeline() {
    const EMOJI_COLOR_DRAWS: u32 = 1;
    let mut run = SceneRun::with_grid(&shared(), Box::new(EmojiLabels::new()), 0);
    for phase in [Phase::Static, Phase::Tick] {
        let report = run.phase(phase, Pacing::BackToBack, 500);
        eprintln!("{}", report.line());
        assert_eq!(report.own_allocs, 0, "{}", report.line());
        assert_eq!(
            report.instances,
            (LABELS * GLYPHS) as u32,
            "{}",
            report.line()
        );
        assert_eq!(report.color_draws, EMOJI_COLOR_DRAWS, "{}", report.line());
    }
    let glyphs = run.window().counters().glyphs;
    assert_eq!(
        (glyphs.resident, glyphs.pending, glyphs.unplaced),
        (RASTERS as u64 + 8, 0, 0),
        "{glyphs:?}"
    );
}

/// The mixed labels: each glyph over a quad that also covers the glyph
/// before it, so every label is 16 layers, quad and glyph in turn, and a
/// whole frame draws them in 16 draws in one pass, which sets the slotted
/// group once and switches group sets once (its first glyph's: the quads
/// after it draw over both groups). A steady frame allocates nothing.
#[test]
fn mixed_labels_stack_the_two_kinds_in_turn() {
    let grid = Box::new(MixedLabels::new());
    let mut run = SceneRun::with_grid(&shared(), grid, 0);
    for phase in [Phase::Static, Phase::Tick] {
        let before = run.window().counters().encode;
        let report = run.phase(phase, Pacing::BackToBack, 200);
        eprintln!("{}", report.line());
        assert_eq!(report.own_allocs, 0, "{}", report.line());
        assert_eq!(report.draws, 16, "a draw a layer: {}", report.line());
        assert_eq!(
            report.instances,
            (2 * LABELS * GLYPHS) as u32,
            "{}",
            report.line()
        );
        let encode = run.window().counters().encode;
        assert_eq!(
            encode.slotted_sets - before.slotted_sets,
            u64::from(WARMUP + report.frames),
            "one set a frame, the warmup's included"
        );
        assert_eq!(
            encode.group_switches - before.group_switches,
            u64::from(WARMUP + report.frames),
            "one switch of group sets a frame, at its first glyph"
        );
    }
}

#[test]
fn a_frame_that_reassigns_every_slot_allocates_nothing() {
    let shared = shared();
    let grid = GlyphLabels::new(GlyphStyle::Glyphs);
    grid.prepare(&shared);
    let mut window = WindowRenderer::new(&shared, grid.config());
    let target = RetainedTarget::new(&shared, TARGET.0, TARGET.1);
    window.apply(&grid.full());
    window.render(&target);
    let mut delta = FrameDelta::new();
    let mut own = 0;
    for frame in 0..200 {
        // Every slot's entry changes each frame: 1, 2, 1, 2, ... places on.
        delta.reset();
        GlyphLabels::reassign(&mut delta, 1 + frame % 2);
        let before = Snapshot::now();
        let applied = window.apply(&delta);
        let report = window.render(&target);
        let allocs = Snapshot::now().since(before);
        assert_eq!(applied.slot_bytes, RASTERS as u64 * 16, "frame {frame}");
        assert_eq!(report.outcome, Outcome::Full, "a slot write redraws whole");
        // The first frames grow wgpu's and the renderer's pools.
        if frame >= 10 {
            own += allocs.region(AllocRegion::Own).allocs;
        }
    }
    assert_eq!(
        own, 0,
        "the renderer's region allocated on assigning frames"
    );
    let glyphs = window.counters().glyphs;
    assert_eq!(
        glyphs.lock.taken, 202,
        "once to join, then once a frame that assigns: {glyphs:?}"
    );
    assert_eq!((glyphs.pending, glyphs.unplaced), (0, 0), "{glyphs:?}");
}

/// Rasters every key as an 8 × 10 block.
struct Blocks;

impl RasterSource for Blocks {
    fn rasterize(&mut self, _key: GlyphKeyBits, out: &mut RasterOut) -> Raster {
        out.pixels.resize(80, 255);
        Raster::Coverage {
            size: [8, 10],
            bearing: [0, -10],
        }
    }
}

#[test]
fn first_use_frames_allocate_nothing_with_or_without_a_raster_worker() {
    // A device of its own: its worker serves no other test's windows.
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let grid = GlyphLabels::new(GlyphStyle::Glyphs);
    grid.prepare(&shared);
    let mut window = WindowRenderer::new(&shared, grid.config());
    let target = RetainedTarget::new(&shared, TARGET.0, TARGET.1);
    window.apply(&grid.full());
    window.render(&target);
    let mut delta = FrameDelta::new();
    let mut own = 0;
    // Resident reassignments, which grow wgpu's and the renderer's pools;
    // then first uses with no worker (the frames notify the worker's
    // condvar, which no one waits on yet); then first uses the worker
    // rasters, which the window waits for.
    const WARM: usize = 10;
    const BARE: usize = 20;
    const FRAMES: usize = 60;
    let mut worker = None;
    for frame in 0..FRAMES {
        if frame == BARE {
            let raster = shared.raster_worker().expect("the device's first worker");
            let stop = raster.stopper();
            let thread = std::thread::Builder::new()
                .name("kui-raster".into())
                .spawn(move || raster.run(Blocks))
                .expect("the worker's thread");
            worker = Some((stop, thread));
        }
        delta.reset();
        if frame < WARM {
            GlyphLabels::reassign(&mut delta, 1 + frame % 2);
        } else {
            // Every slot, at a generation of its own, to a key never seen.
            let generation = 2 + (frame % 2) as u8;
            for n in 0..RASTERS {
                let slot = SlotRef::new(n as u32, generation).expect("a small index");
                let key = GlyphKeyBits::from_words([0x6669_7273, frame as u32, n as u32, 0]);
                delta.assign_slot(slot, key).expect("a glyph slot");
            }
        }
        let before = Snapshot::now();
        window.apply(&delta);
        window.render(&target);
        let allocs = Snapshot::now().since(before);
        if frame >= WARM {
            own += allocs.region(AllocRegion::Own).allocs;
        }
    }
    let (stop, thread) = worker.expect("the worker ran");
    stop.stop();
    thread.join().expect("the worker returns");
    let glyphs = window.counters().glyphs;
    let first_uses = ((FRAMES - WARM) * RASTERS) as u64;
    assert_eq!(glyphs.requested, first_uses, "{glyphs:?}");
    // A frame whose rasters the worker finished before its collect does
    // not wait; the window's first wait is on a counted frame.
    assert!(
        glyphs.waited > 0 && glyphs.waited <= (FRAMES - BARE) as u64,
        "{glyphs:?}"
    );
    assert_eq!(
        own, 0,
        "the renderer's region allocated on first-use frames: {glyphs:?}"
    );
    assert_eq!(shared.glyph_atlas_stats().frame_grows, 0);
}

/// The labels drawn in `style` on `shared` in one FULL frame, every first
/// use waited for: the atlas's stats and the target's pixels.
fn drawn(shared: &Arc<DeviceShared>, style: GlyphStyle) -> (AtlasStats, Vec<u8>) {
    let grid = GlyphLabels::new(style);
    let mut window = WindowRenderer::new(
        shared,
        WindowConfig {
            first_use_wait: Duration::from_secs(5),
            ..grid.config()
        },
    );
    let target = RetainedTarget::new(shared, TARGET.0, TARGET.1);
    window.apply(&grid.full());
    // First uses past the apply's wait land at a later one: a minute of
    // this loop's own running, each gap between its polls counted up to
    // 100 ms, so a stop of the test run counts as one gap.
    let (mut last, mut ran) = (Instant::now(), Duration::ZERO);
    while window.counters().glyphs.pending > 0 {
        let now = Instant::now();
        ran += now
            .saturating_duration_since(last)
            .min(Duration::from_millis(100));
        last = now;
        assert!(ran < Duration::from_mins(1), "{style:?}: the rasters land");
        std::thread::sleep(Duration::from_millis(1));
        window.apply(&FrameDelta::new());
    }
    window.render(&target);
    (shared.glyph_atlas_stats(), target.read_pixels(shared))
}

#[test]
fn the_scene_draws_what_a_raster_worker_puts_in_the_heap() {
    // The bench's way: the test-only fill path.
    let fill_device = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    GlyphLabels::new(GlyphStyle::Glyphs).prepare(&fill_device);
    // The product's way: a raster worker on the scene's source, run on the
    // labels' first uses.
    let worker_device = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let raster = worker_device
        .raster_worker()
        .expect("the device's first worker");
    let stop = raster.stopper();
    let source = GlyphLabels::new(GlyphStyle::Glyphs).source();
    let thread = std::thread::Builder::new()
        .name("kui-raster".into())
        .spawn(move || raster.run(source))
        .expect("the worker's thread");
    for style in [GlyphStyle::Glyphs, GlyphStyle::TurnedGlyphs] {
        let (filled, filled_pixels) = drawn(&fill_device, style);
        let (rastered, rastered_pixels) = drawn(&worker_device, style);
        assert_eq!(
            (filled.rasters, filled.raster_bytes, filled.heap_used),
            (rastered.rasters, rastered.raster_bytes, rastered.heap_used),
            "{style:?}: the same rasters in the heap\nfilled {filled:?}\nrastered {rastered:?}"
        );
        assert_eq!(filled.rasters, RASTERS as u64, "{style:?}: {filled:?}");
        let differ = filled_pixels
            .iter()
            .zip(&rastered_pixels)
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(differ, 0, "{style:?}: bytes that differ from the worker's");
        assert!(
            filled_pixels.chunks_exact(4).filter(|p| p[3] > 0).count() > LABELS * GLYPHS,
            "{style:?}: the labels are drawn"
        );
    }
    stop.stop();
    thread.join().expect("the worker returns");
}

#[test]
fn padded_glyph_labels_keep_disjoint_footprints_and_match_fresh_when_damaged() {
    let shared = shared();
    for style in [GlyphStyle::Glyphs, GlyphStyle::TurnedGlyphs] {
        let mut grid = GlyphLabels::new(style);
        grid.prepare(&shared);
        let mut window = WindowRenderer::new(&shared, grid.config());
        let damaged = RetainedTarget::new(&shared, TARGET.0, TARGET.1);
        let fresh = RetainedTarget::new(&shared, TARGET.0, TARGET.1);
        window.apply(&grid.full());
        window.render_full(&damaged);
        let mut delta = FrameDelta::new();
        let mut footprints = 0u64;
        let mut layers = 0u64;
        for _ in 0..20 {
            grid.next(Phase::Tick, &mut delta);
            window.apply(&delta);
            let report = window.render(&damaged);
            assert_eq!(
                report.layer_writes, report.footprint_writes,
                "{style:?}: padded rasters' empty borders must not overlap neighbouring rows"
            );
            footprints += u64::from(report.footprint_writes);
            layers += u64::from(report.layer_writes);
        }
        assert!(footprints > 0, "{style:?}: ticks reshaped glyph labels");
        assert_eq!(layers, footprints, "{style:?}: no extra entries relayered");
        window.render_full(&fresh);
        let damaged_pixels = damaged.read_pixels(&shared);
        let fresh_pixels = fresh.read_pixels(&shared);
        let differ = damaged_pixels
            .iter()
            .zip(&fresh_pixels)
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            differ, 0,
            "{style:?}: ink bounds + AA_PAD_PX cover every non-zero pixel of the padded rasters"
        );
    }
}
