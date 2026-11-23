//! The harness's pixels at the panel's size, judged by kui-oracle, a
//! click's frame, and a drawing window's allocation floor. Needs a Metal
//! adapter: no adapter is a failure.

use image::RgbaImage;
use kui_app::RESYNC_ASKS;
use kui_app::testing::{Env, Harness, Step};
use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::node::{LaneBits, NodeFlags};
use kui_core::phase::{self, Body, EventCx, PaintCx, Rd, StateId, lane};
use kui_counters::alloc::Counting;
use kui_host::event::WindowEvent;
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

kui_core::state! {
    /// The tile a click chose (`u32::MAX`: none).
    struct Clicked {
        tile: Local<u32>,
    }
}

/// A clicked tile's colour.
const CLICKED: Color = Color::rgb(250, 250, 250);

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
    /// The window's scale.
    scale: f32,
    /// The click's cell: a down on a tile writes it, and Paint colours
    /// that tile [`CLICKED`].
    clicked: Option<StateId<Clicked>>,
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
            scale: Env::PANEL.viewport.scale,
            clicked: None,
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

impl Body for Tiles {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if let Some(st) = self.clicked {
            let tile = *rd.local(&rd.state(st).tile) as usize;
            if tile < TILES {
                self.colors[tile] = CLICKED;
            }
        }
        let full = cx.full();
        let delta = cx.delta();
        if full {
            self.fulls += 1;
            delta.flags.insert(DeltaFlags::FULL);
            delta.write_row(PropId::new(0, 0).expect("row 0"), root_row(self.scale));
        }
        if self.overflows > 0 {
            self.overflows -= 1;
            delta.flags.insert(DeltaFlags::OVERFLOWED);
        }
        for index in 0..TILES {
            if full || self.drawn[index] != Some(self.colors[index]) {
                self.write(index, delta);
                self.drawn[index] = Some(self.colors[index]);
            }
        }
    }

    /// A down on a tile writes the click's cell.
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let (Event::Down { at, .. }, Some(st)) = (*event, self.clicked) else {
            return Handled::No;
        };
        let Some(tile) = (0..TILES).find(|&index| {
            let [left, top, right, bottom] = Self::rect(index);
            (left..right).contains(&at.x) && (top..bottom).contains(&at.y)
        }) else {
            return Handled::No;
        };
        cx.update(st, |clicked, marks| clicked.tile.set(marks, tile as u32));
        Handled::Yes
    }
}

/// Change the tiles, and paint them next frame.
fn edit(harness: &mut Harness, edit: impl FnOnce(&mut Tiles)) {
    let root = harness.root();
    harness.edit_body(root, LaneBits::from_bits(1 << phase::PAINT), edit);
}

fn tiles(harness: &Harness) -> &Tiles {
    harness.body::<Tiles>(harness.root()).expect("the tiles")
}

/// The oracle's frame of `tiles` against the harness's pixels.
fn assert_matches_the_oracle(harness: &Harness) {
    let viewport = harness.env().viewport;
    let root = root_row(viewport.scale);
    let rows = [RowResolved::new(
        root.affine,
        root.opacity,
        RowLocal::NO_CLIP,
        RowResolved::UNCLIPPED_BOX,
    )];
    let tiles = tiles(harness);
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
    edit(&mut harness, |tiles| {
        tiles.colors[2] = Color::rgb(250, 250, 250)
    });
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
    assert_eq!(tiles(&harness).fulls, 1);
    edit(&mut harness, |tiles| {
        tiles.colors[0] = Color::rgb(250, 250, 250);
        tiles.overflows = 1;
    });
    assert_eq!(harness.step().builds, 1);
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_eq!(tiles(&harness).fulls, 2, "the answer is FULL");
    assert_matches_the_oracle(&harness);
    assert_eq!(harness.steps(30).builds, 0, "then nothing");
}

/// A renderer that asks for a FULL delta after every frame gets
/// [`RESYNC_ASKS`] frames in a row, then none until the window changes.
#[test]
fn a_resync_that_never_settles_stops_asking() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    edit(&mut harness, |tiles| {
        tiles.colors[3] = Color::rgb(250, 250, 250);
        tiles.overflows = u32::MAX;
    });
    let step = harness.steps(30);
    assert_eq!(step.builds, 1 + u64::from(RESYNC_ASKS), "{step:?}");
    assert_eq!(harness.steps(30).builds, 0, "then nothing");
}

/// A click's handler writes a cell, and the click's own frame paints its
/// tile: that frame's records and pixels change, as the oracle draws them.
/// Control: a root without `POINTER` takes no click, and the frame shows
/// nothing.
#[test]
fn a_click_changes_the_frames_records_and_pixels() {
    for takes in [false, true] {
        let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
        let root = harness.root();
        harness.edit(|lease| {
            let st = lease.insert_state(|cx| Clicked {
                tile: cx.local(u32::MAX),
            });
            lease.body_mut::<Tiles>(root).expect("the tiles").clicked = Some(st);
            if takes {
                lease.set_flags(root, NodeFlags::POINTER).expect("the root");
            }
            lease.dirty(root, LaneBits::from_bits(1 << phase::PAINT));
        });
        harness.steps(4);
        let before = harness.pixels();
        let [left, top, right, bottom] = Tiles::rect(2);
        let (x, y) = ((left + right) / 2.0, (top + bottom) / 2.0);
        harness.pointer_button(true, x, y);
        let step = harness.step();
        assert_eq!(step.visits.dispatches(), 1, "{step:?}");
        let after = harness.pixels();
        let viewport = harness.env().viewport;
        let index = |x: f32, y: f32| {
            let scale = viewport.scale;
            ((y * scale) as usize * viewport.width as usize + (x * scale) as usize) * 4
        };
        let at = index(x, y);
        if takes {
            assert_eq!(step.frames, 1, "the click's own frame presents: {step:?}");
            assert_eq!(tiles(&harness).colors[2], CLICKED);
            assert_ne!(before[at..at + 4], after[at..at + 4]);
            let other = index(x - 130.0, y);
            assert_eq!(before[other..other + 4], after[other..other + 4]);
            assert_matches_the_oracle(&harness);
        } else {
            assert_eq!(step.frames, 0, "nothing to show: {step:?}");
            assert_eq!(before, after);
        }
    }
}

/// The window's renderer.
fn renderer(harness: &Harness) -> &kui_render::WindowRenderer {
    harness
        .core()
        .drawing()
        .expect("a drawing window")
        .renderer()
}

/// Its frames submitted and the newest submission its fence numbered.
fn submitted(harness: &Harness) -> (u64, u64) {
    let renderer = renderer(harness);
    (renderer.counters().frames, renderer.last_submission())
}

/// An idle window acquires nothing, and nor does a frame whose Paint ran
/// but changed nothing: the renderer's identical composite draws and
/// submits nothing, and the loop acquires no drawable. Control: a changed
/// tile is drawn and presented.
#[test]
fn idle_acquires_nothing() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    assert_eq!(harness.steps(30), Step::default(), "idle: nothing built");
    let before = submitted(&harness);
    edit(&mut harness, |_| {});
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "Paint ran, nothing changed: no acquire {step:?}"
    );
    assert_eq!(submitted(&harness), before, "no retained pass, no submit");
    edit(&mut harness, |tiles| tiles.colors[1] = Color::rgb(9, 9, 9));
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 0, 1),
        "{step:?}"
    );
    assert_eq!(submitted(&harness).0, before.0 + 1, "one retained pass");
    assert_matches_the_oracle(&harness);
}

/// An identical frame with a repaint owed (a redraw request) presents the
/// retained target as it is: an acquire and the composite, with no
/// retained pass, and the renderer's fence untouched.
#[test]
fn an_identical_frame_owing_a_repaint_presents_without_a_retained_pass() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    harness.steps(4);
    let before = submitted(&harness);
    let pixels = harness.pixels();
    edit(&mut harness, |_| {});
    harness.send(WindowEvent::RedrawRequested);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 1),
        "one present, nothing new drawn: {step:?}"
    );
    assert_eq!(submitted(&harness), before, "no retained pass, no submit");
    assert_eq!(harness.pixels(), pixels, "the target as it was");
    assert_eq!(harness.steps(30), Step::default(), "then nothing");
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
        edit(harness, |tiles| tiles.colors[1] = color);
    });
    println!(
        "120 drawn frames: {} allocations inside wgpu (not held)",
        counts.region(AllocRegion::Wgpu as usize).allocs
    );
}
