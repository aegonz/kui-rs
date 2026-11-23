//! The glyph scenes' acceptance checks: a steady glyph frame allocates
//! nothing in the renderer's region and takes no atlas lock, on either
//! path. Needs the Metal adapter; never skipped.

use std::sync::{Arc, OnceLock};

use kui_render::{DeviceOptions, DeviceShared};
use kui_render_bench::acceptance::{Pacing, SceneRun};
use kui_render_bench::counters::{self, Counting};
use kui_render_bench::scenes::glyphs::{GLYPHS, GlyphLabels, GlyphStyle, LABELS, TICK_LABELS};
use kui_render_bench::scenes::quads::Phase;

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
        let taken = run.window().counters().glyphs.lock.taken;
        assert_eq!(
            taken, 1,
            "{style:?}: the FULL frame's assignments take it once"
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
