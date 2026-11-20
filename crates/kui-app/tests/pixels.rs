//! The harness's pixels at the panel's size, judged by kui-oracle, and a
//! drawing window's allocation floor. Needs a Metal adapter: no adapter is
//! a failure.

use image::RgbaImage;
use kui_app::testing::{Env, Harness};
use kui_app::{Build, Content, RESYNC_ASKS};
use kui_counters::alloc::Counting;
use kui_oracle::{Item, OracleTolerance, Scene};
use kui_records::{
    DashEntry, DeltaFlags, FrameDelta, Layer, Paint, PropId, QuadRec, RowIndex, RowKind, RowLocal,
    RowResolved, SegmentHeader, SegmentId,
};
use kui_render::regions::{AllocRegion, current_index};
use kui_types::Color;

#[global_allocator]
static ALLOC: Counting = Counting::tagged(current_index);

const TILES: usize = 4;

/// Four flat tiles on the point grid, one segment each, under a root row
/// that scales by the window's scale. A full frame writes everything; a
/// later one rewrites the tiles whose colour changed.
struct Tiles {
    colors: [Color; TILES],
    drawn: [Option<Color>; TILES],
    /// Frames whose delta is marked overflowed, as a fold past its budget
    /// marks it, from the next one on.
    overflows: u32,
    /// FULL frames written.
    fulls: u32,
}

impl Tiles {
    fn new() -> Self {
        Self {
            colors: [
                Color::rgb(220, 40, 40),
                Color::rgb(40, 200, 80),
                Color::rgb(40, 90, 230),
                Color::rgb(240, 200, 20),
            ],
            drawn: [None; TILES],
            overflows: 0,
            fulls: 0,
        }
    }

    /// Tile `index`'s rect in points.
    fn rect(index: usize) -> [f32; 4] {
        let left = 40.0 + 130.0 * index as f32;
        [left, 40.0, left + 100.0, 120.0]
    }

    fn quad(&self, index: usize) -> QuadRec {
        QuadRec::new(
            Self::rect(index),
            Paint::Literal(self.colors[index]),
            RowIndex::ZERO,
        )
    }

    fn write(&self, index: usize, delta: &mut FrameDelta) {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("a small segment"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: index as u64,
            clip_group: 0,
        });
        segment.push(&[self.quad(index)]);
        segment.finish();
    }
}

fn root_row(scale: f32) -> RowLocal {
    RowLocal::new(None, RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [0.0, 0.0]])
}

impl Content for Tiles {
    fn build(&mut self, frame: &mut Build<'_>) -> bool {
        let full = frame.full();
        let scale = frame.viewport().scale;
        let delta = frame.delta();
        if full {
            self.fulls += 1;
            delta.flags.insert(DeltaFlags::FULL);
            delta.write_row(PropId::new(0, 0).expect("row 0"), root_row(scale));
        }
        if self.overflows > 0 {
            self.overflows -= 1;
            delta.flags.insert(DeltaFlags::OVERFLOWED);
        }
        let mut wrote = false;
        for index in 0..TILES {
            if full || self.drawn[index] != Some(self.colors[index]) {
                self.write(index, delta);
                self.drawn[index] = Some(self.colors[index]);
                wrote = true;
            }
        }
        wrote
    }
}

/// The oracle's frame of `tiles` against the harness's pixels.
fn assert_matches_the_oracle(harness: &Harness<Tiles>) {
    let viewport = harness.env().viewport;
    let root = root_row(viewport.scale);
    let rows = [RowResolved::new(
        root.affine,
        root.opacity,
        RowLocal::NO_CLIP,
        RowResolved::UNCLIPPED_BOX,
    )];
    let tiles = harness.core().content();
    let items: Vec<Item> = (0..TILES).map(|index| tiles.quad(index).into()).collect();
    let oracle = kui_oracle::render(
        &Scene {
            width: viewport.width,
            height: viewport.height,
            clear: [0.0; 4],
            palette: &[],
            rows: &rows,
            dashes: &DashEntry::default_table(),
        },
        &items,
    );
    assert!(
        oracle.image().pixels().any(|pixel| pixel.0[3] > 0),
        "a blank oracle frame"
    );
    let mut pixels = harness.pixels();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let actual =
        RgbaImage::from_raw(viewport.width, viewport.height, pixels).expect("the target's size");
    let report = oracle.compare(&actual, OracleTolerance::EXACT);
    assert!(report.passed, "{report}");
}

#[test]
fn the_harness_draws_what_the_oracle_draws() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    assert_matches_the_oracle(&harness);
    // An incremental frame: one tile's segment rewritten.
    harness.edit(|core| core.content_mut().colors[2] = Color::rgb(250, 250, 250));
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_matches_the_oracle(&harness);
}

/// The renderer draws nothing of an overflowed delta and asks for a FULL
/// one: the window builds it in the next refresh, unasked, and draws what
/// the oracle draws.
#[test]
fn an_overflowed_delta_is_answered_by_a_full_frame() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    assert_eq!(harness.core().content().fulls, 1);
    harness.edit(|core| {
        let tiles = core.content_mut();
        tiles.colors[0] = Color::rgb(250, 250, 250);
        tiles.overflows = 1;
    });
    assert_eq!(harness.step().builds, 1);
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_eq!(harness.core().content().fulls, 2, "the answer is FULL");
    assert_matches_the_oracle(&harness);
    assert_eq!(harness.steps(30).builds, 0, "then nothing");
}

/// A renderer that asks for a FULL delta after every frame gets
/// [`RESYNC_ASKS`] frames in a row, then none until the window changes.
#[test]
fn a_resync_that_never_settles_stops_asking() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    harness.edit(|core| {
        let tiles = core.content_mut();
        tiles.colors[3] = Color::rgb(250, 250, 250);
        tiles.overflows = u32::MAX;
    });
    let step = harness.steps(30);
    assert_eq!(step.builds, 1 + u64::from(RESYNC_ASKS), "{step:?}");
    assert_eq!(harness.steps(30).builds, 0, "then nothing");
}

#[test]
fn a_drawing_window_allocates_nothing_of_its_own_per_frame() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    let mut flip = false;
    let counts = harness.assert_no_allocs(120, |harness| {
        flip = !flip;
        let color = if flip {
            Color::rgb(10, 10, 10)
        } else {
            Color::rgb(200, 200, 200)
        };
        harness.edit(|core| core.content_mut().colors[1] = color);
    });
    println!(
        "120 drawn frames: {} allocations inside wgpu (not held)",
        counts.region(AllocRegion::Wgpu as usize).allocs
    );
}
