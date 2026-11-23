//! The glyph scenes' acceptance checks: a steady glyph frame allocates
//! nothing in the renderer's region and takes no atlas lock, on either
//! path, and a frame that reassigns every slot allocates nothing either.
//! Needs the Metal adapter; never skipped.

use std::sync::{Arc, OnceLock};

use kui_records::FrameDelta;
use kui_render::regions::AllocRegion;
use kui_render::{DeviceOptions, DeviceShared, Outcome, RetainedTarget, WindowRenderer};
use kui_render_bench::acceptance::{Pacing, SceneRun, WARMUP};
use kui_render_bench::counters::{self, Counting, Snapshot};
use kui_render_bench::scenes::SceneGrid;
use kui_render_bench::scenes::glyphs::{
    GLYPHS, GlyphLabels, GlyphStyle, LABELS, MixedLabels, RASTERS, TICK_LABELS,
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
