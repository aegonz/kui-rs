//! A read, not a check: first-use landings in a fast scroll through text
//! the atlas has never seen, with the raster worker gated to a fixed
//! number of rasters a frame. Run it with
//! `cargo test -p kui-render-bench --test glyph_scroll -- --ignored --nocapture`.
//!
//! The scroll: rows of [`ROW`] new glyphs, [`SHOWN`] rows on screen, each
//! row's slots reused by the row [`SHOWN`] rows below it. A fling scrolls
//! [`FLING_ROWS`] rows a frame for [`FLING`] frames, more first uses than
//! the worker's [`BUDGET`] a frame, so rows leave the screen before their
//! rasters land; then a slow scroll brings one row every [`SLOW_EVERY`]
//! frames for [`SLOW`] frames, well within the budget; then the scroll
//! rests for [`REST`] frames; then a flood replaces every shown row each
//! frame for [`FLOOD`] frames, so the worker finds more first uses no slot
//! wants than it looks at under one take of the atlas lock. A second read
//! flings, then turns back up through rows that left the screen before
//! their rasters landed ([`BACK`] frames of [`FLING_ROWS`] rows), then
//! rests. Frames are paced at 120 Hz; each one's first-use wait is the
//! window's default.
//! Each phase prints its window counters, the worker's rasters, the first
//! uses it put behind prewarm (no slot wanted them any more), and the
//! frame thread's waits for the atlas lock: how many, the longest so far,
//! and the bound of the phase's longest (its histogram bucket).

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kui_records::{FrameDelta, GlyphKeyBits, SlotRef};
use kui_render::{
    AtlasStats, DeviceOptions, DeviceShared, GlyphStats, Raster, RasterOut, RasterSource,
    RetainedTarget, WindowRenderer,
};
use kui_render_bench::scenes::SceneGrid;
use kui_render_bench::scenes::glyphs::{GlyphLabels, GlyphStyle, RASTERS};
use kui_render_bench::scenes::quads::TARGET;

/// New glyphs a row brings.
const ROW: u32 = 16;
/// Rows on screen.
const SHOWN: u32 = 40;
/// Rasters the worker may make a frame.
const BUDGET: u64 = 24;
/// The fling: frames, and rows a frame.
const FLING: u32 = 60;
const FLING_ROWS: u32 = 4;
/// The slow scroll: frames, and frames a row.
const SLOW: u32 = 120;
const SLOW_EVERY: u32 = 4;
/// Frames at rest.
const REST: u32 = 60;
/// Frames the second read scrolls back up, [`FLING_ROWS`] rows a frame.
const BACK: u32 = 10;
/// The flood: frames, each replacing every shown row.
const FLOOD: u32 = 30;
/// Runs of the whole scroll, each on a device of its own.
const RUNS: usize = 5;
/// The first slot the scroll uses: the scene's own rasters hold those below.
const FIRST_SLOT: u32 = RASTERS as u32;
/// A frame at 120 Hz.
const FRAME: Duration = Duration::from_nanos(8_333_333);

/// The worker's raster budget: a frame sets it, each raster takes one.
#[derive(Default)]
struct Budget {
    left: Mutex<u64>,
    more: Condvar,
}

impl Budget {
    fn set(&self, rasters: u64) {
        *self.left.lock().unwrap_or_else(PoisonError::into_inner) = rasters;
        self.more.notify_all();
    }
}

/// Rasters every key as an 8 × 10 block, one per unit of budget.
struct Gated(Arc<Budget>);

impl RasterSource for Gated {
    fn rasterize(&mut self, _key: GlyphKeyBits, out: &mut RasterOut) -> Raster {
        let mut left = self.0.left.lock().unwrap_or_else(PoisonError::into_inner);
        while *left == 0 {
            left = self
                .0
                .more
                .wait(left)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *left -= 1;
        drop(left);
        out.coverage.resize(80, 255);
        Raster::Coverage {
            size: [8, 10],
            bearing: [0, -10],
        }
    }
}

/// Assign row `row`'s slots to its glyphs, keys never seen before.
fn scroll_in(delta: &mut FrameDelta, row: u32) {
    let generation = 1 + ((row / SHOWN) % 255) as u8;
    for k in 0..ROW {
        let index = FIRST_SLOT + (row % SHOWN) * ROW + k;
        let slot = SlotRef::new(index, generation).expect("a glyph slot");
        let key = GlyphKeyBits::from_words([0x7363_726c, row, k, 0]);
        delta.assign_slot(slot, key).expect("a glyph slot, once");
    }
}

/// What one phase did: the window's counters and the atlas's.
fn line(
    phase: &str,
    before: (&GlyphStats, &AtlasStats),
    after: (&GlyphStats, &AtlasStats),
) -> String {
    let (before, atlas) = before;
    let (after, now) = after;
    let late: Vec<u64> = (0..6)
        .map(|n| after.late_frames[n] - before.late_frames[n])
        .collect();
    format!(
        "{phase:<5} requested {:>4} waited {:>3} timed_out {:>3} overflow {:>4} landed {:>4} \
         late(1,2,3-4,5-8,9-16,17+) {late:?} pending_at_end {:>4} rastered {:>4} abandoned {:>4} \
         lock_waits {:>3} lock_max_us {:>6.1} phase_max_below_us {:>5}",
        after.requested - before.requested,
        after.waited - before.waited,
        after.timed_out - before.timed_out,
        after.overflow - before.overflow,
        after.landed - before.landed,
        after.pending,
        now.rastered - atlas.rastered,
        now.abandoned - atlas.abandoned,
        after.lock.waited - before.lock.waited,
        after.lock.max_ns as f64 / 1_000.0,
        (0..after.lock.buckets.len())
            .rev()
            .find(|&b| after.lock.buckets[b] > before.lock.buckets[b])
            .map_or(0, |b| 1_u64 << b),
    )
}

fn run_once(phases: &[(&str, u32)]) -> Vec<String> {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU reads need a Metal adapter"));
    let grid = GlyphLabels::new(GlyphStyle::Glyphs);
    grid.prepare(&shared);
    let mut window = WindowRenderer::new(&shared, grid.config());
    let target = RetainedTarget::new(&shared, TARGET.0, TARGET.1);
    window.apply(&grid.full());
    window.render(&target);
    let budget = Arc::new(Budget::default());
    let raster = shared.raster_worker().expect("the device's first worker");
    let stop = raster.stopper();
    let source = Gated(Arc::clone(&budget));
    let thread = std::thread::Builder::new()
        .name("kui-raster".into())
        .spawn(move || raster.run(source))
        .expect("the worker's thread");
    let mut delta = FrameDelta::new();
    let mut lines = Vec::new();
    let mut row = 0;
    let mut next = Instant::now();
    for &(phase, frames) in phases {
        let before = (window.counters().glyphs, shared.glyph_atlas_stats());
        for frame in 0..frames {
            budget.set(BUDGET);
            delta.reset();
            let rows = match phase {
                "fling" => FLING_ROWS,
                "slow" => u32::from(frame % SLOW_EVERY == 0),
                "flood" => SHOWN,
                _ => 0,
            };
            for _ in 0..rows {
                scroll_in(&mut delta, row);
                row += 1;
            }
            if phase == "back" {
                // The row above the top comes back in, in the slots of the
                // row leaving at the bottom.
                for _ in 0..FLING_ROWS {
                    row -= 1;
                    scroll_in(&mut delta, row - SHOWN);
                }
            }
            window.apply(&delta);
            window.render(&target);
            next += FRAME;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        let after = (window.counters().glyphs, shared.glyph_atlas_stats());
        lines.push(line(phase, (&before.0, &before.1), (&after.0, &after.1)));
    }
    budget.set(u64::MAX);
    stop.stop();
    thread.join().expect("the worker returns");
    lines
}

#[test]
#[ignore = "a read: run with --ignored --nocapture"]
fn fast_scroll_through_new_text() {
    eprintln!(
        "rows of {ROW} new glyphs, {SHOWN} rows shown; budget {BUDGET} rasters a frame; \
         fling {FLING} frames x {FLING_ROWS} rows, slow {SLOW} frames (a row every {SLOW_EVERY}), \
         rest {REST} frames, flood {FLOOD} frames x {SHOWN} rows"
    );
    let phases = [
        ("fling", FLING),
        ("slow", SLOW),
        ("rest", REST),
        ("flood", FLOOD),
    ];
    for run in 0..RUNS {
        for line in run_once(&phases) {
            eprintln!("run {run} {line}");
        }
    }
}

#[test]
#[ignore = "a read: run with --ignored --nocapture"]
fn fast_scroll_that_turns_back() {
    eprintln!(
        "rows of {ROW} new glyphs, {SHOWN} rows shown; budget {BUDGET} rasters a frame; \
         fling {FLING} frames x {FLING_ROWS} rows, back {BACK} frames x {FLING_ROWS} rows, \
         rest {REST} frames"
    );
    let phases = [("fling", FLING), ("back", BACK), ("rest", REST)];
    for run in 0..RUNS {
        for line in run_once(&phases) {
            eprintln!("run {run} {line}");
        }
    }
}
