//! The harness's pixels at the panel's size, judged by kui-oracle, a
//! click's frame, and a drawing window's allocation floor. Needs a Metal
//! adapter: no adapter is a failure.

use image::RgbaImage;
use kui_app::RESYNC_ASKS;
use kui_app::testing::{Env, Harness, Step};
use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::node::{
    LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec,
};
use kui_core::paint::{Dash, Stroke};
use kui_core::phase::{self, Body, BuildCx, EventCx, PaintCx, PropsCx, Rd, StateId, lane};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_host::event::{WindowEvent, WindowGeometry};
use kui_oracle::{Item, OracleTolerance, Scene};
use kui_records::{
    DashEntry, KindId, LineCap, LineRec, Paint, QuadRec, RowIndex, RowKind, RowLocal, RowResolved,
    flags,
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

/// Four flat tiles on the point grid, each a child node with a segment of
/// its own, under the window's root, whose origin row carries the scale.
/// The root's Build mounts them and hands each its colour (a clicked
/// tile's [`CLICKED`]); each paints its quad, so a frame writes the tiles
/// whose colour changed.
struct Tiles {
    colors: [Color; TILES],
    tiles: Vec<NodeId>,
    /// FULL frames written, as the root's Props sees them.
    fulls: u32,
    /// The click's cell: a down on a tile writes it, and Build colours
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
            tiles: Vec::new(),
            fulls: 0,
            clicked: None,
        }
    }

    /// Tile `index`'s rect in points.
    fn rect(index: usize) -> [f32; 4] {
        let left = 40.0 + 130.0 * index as f32;
        [left, 40.0, left + 100.0, 120.0]
    }

    /// The quad tile `index` paints: on the root's origin row, row 0.
    fn quad(&self, index: usize) -> QuadRec {
        QuadRec::new(
            Self::rect(index),
            Paint::Literal(self.colors[index]),
            RowIndex::ZERO,
        )
        .with_common_flags(flags::SNAP)
    }
}

/// One tile: its quad, in its colour.
struct Tile {
    index: usize,
    color: Color,
}

impl Body for Tile {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect(Tiles::rect(self.index), Paint::Literal(self.color));
    }
}

impl Body for Tiles {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if let Some(st) = self.clicked {
            let tile = *rd.local(&rd.state(st).tile) as usize;
            if tile < TILES {
                self.colors[tile] = CLICKED;
            }
        }
        let root = cx.node();
        if self.tiles.is_empty() {
            for index in 0..TILES {
                let spec = MountSpec {
                    reserve: RecordReserve::NONE.records(KindId::Quad, 1),
                    ..MountSpec::new(NodeKind::new(1))
                }
                .segment(SegmentSpec::default());
                let tile = Tile {
                    index,
                    color: self.colors[index],
                };
                let id = cx.mount(Some(root), At::End, spec, tile).expect("a tile");
                self.tiles.push(id);
            }
        }
        for (index, &id) in self.tiles.iter().enumerate() {
            let color = self.colors[index];
            let tile = cx.body_mut::<Tile>(id).expect("a tile");
            if tile.color != color {
                tile.color = color;
                cx.dirty(id, LaneBits::from_bits(1 << phase::PAINT));
            }
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if cx.full() {
            self.fulls += 1;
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

fn root_row(scale: f32) -> RowLocal {
    RowLocal::new(None, RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [0.0, 0.0]])
}

/// A line [`Strokes`] draws: its ends, its stroke and colour, and the
/// record bits the stroke stands for, written out here (not read from the
/// stroke) for the oracle's line.
struct Line {
    a: [f32; 2],
    b: [f32; 2],
    stroke: Stroke,
    color: Color,
    cap: LineCap,
    dash: u8,
    snap: bool,
}

/// The lines [`Strokes`] draws (1.13 D-line): each cap, each built-in
/// dash, snapped and not, a diagonal and a lone point. At 2x each
/// axis-aligned line but the diagonal is a whole number of pixels wide on
/// a centre half a pixel off where snapping puts it, and each but the last
/// starts 0.3 px off a pixel edge: snapping one that should not, or not
/// snapping one that should, moves it half a pixel across and its first
/// end by 0.3 px.
const STROKES: [Line; 6] = [
    Line {
        a: [20.15, 30.25],
        b: [220.0, 30.25],
        stroke: Stroke::new(3.0).cap(LineCap::Round).dash(Dash::DASHED),
        color: Color::rgb(220, 40, 40),
        cap: LineCap::Round,
        dash: 1,
        snap: true,
    },
    Line {
        a: [20.0, 50.0],
        b: [200.0, 110.0],
        stroke: Stroke::new(2.0).cap(LineCap::Square).unsnapped(),
        color: Color::rgb(40, 200, 80),
        cap: LineCap::Square,
        dash: 0,
        snap: false,
    },
    Line {
        a: [240.25, 40.15],
        b: [240.25, 140.0],
        stroke: Stroke::new(1.0).dash(Dash::DOTTED).unsnapped(),
        color: Color::rgb(40, 90, 230),
        cap: LineCap::Butt,
        dash: 2,
        snap: false,
    },
    Line {
        a: [20.15, 130.25],
        b: [220.0, 130.25],
        stroke: Stroke::new(2.0)
            .cap(LineCap::Round)
            .dash(Dash::DASH_DOT)
            .unsnapped(),
        color: Color::rgba(240, 200, 20, 200),
        cap: LineCap::Round,
        dash: 3,
        snap: false,
    },
    // Square caps on dashes four widths long and two apart: each dash
    // grows by a width, and the gaps stay a width wide.
    Line {
        a: [20.15, 150.25],
        b: [220.0, 150.25],
        stroke: Stroke::new(2.0).cap(LineCap::Square).dash(Dash::DASHED),
        color: Color::rgb(200, 60, 200),
        cap: LineCap::Square,
        dash: 1,
        snap: true,
    },
    Line {
        a: [270.0, 30.0],
        b: [270.0, 30.0],
        stroke: Stroke::new(6.0).cap(LineCap::Round),
        color: Color::rgb(250, 250, 250),
        cap: LineCap::Round,
        dash: 0,
        snap: true,
    },
];

/// The window's root: one child with a segment of its own that strokes
/// [`STROKES`] with `stroke_line`.
struct Strokes {
    child: Option<NodeId>,
}

/// The child that strokes.
struct Stroker;

impl Body for Stroker {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for line in &STROKES {
            cx.stroke_line(line.a, line.b, line.stroke, Paint::Literal(line.color));
        }
    }
}

impl Body for Strokes {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if self.child.is_none() {
            let spec = MountSpec {
                reserve: RecordReserve::NONE.records(KindId::Line, STROKES.len() as u32),
                ..MountSpec::new(NodeKind::new(1))
            }
            .segment(SegmentSpec::default());
            let root = cx.node();
            self.child = Some(
                cx.mount(Some(root), At::End, spec, Stroker)
                    .expect("a child"),
            );
        }
    }
}

/// 1.13 D-line, test 21: caps, unsnapped lines and the built-in dashes
/// drawn through `stroke_line` in a window's frame land where the oracle
/// strokes the lines they stand for (built here, not read back), at 2x.
#[test]
fn stroke_line_draws_its_caps_dashes_and_unsnapped_lines() {
    let harness = Harness::new(Env::PANEL.with_pixels(), Strokes { child: None });
    let viewport = harness.core().viewport();
    let root = root_row(viewport.scale);
    let rows = [RowResolved::new(
        root.affine,
        root.opacity,
        RowLocal::NO_CLIP,
        RowResolved::UNCLIPPED_BOX,
    )];
    let items: Vec<Item> = STROKES
        .iter()
        .map(|line| {
            let snap = if line.snap { flags::SNAP } else { 0 };
            let color = Paint::Literal(line.color);
            LineRec::new(line.a, line.b, line.stroke.width, color, RowIndex::ZERO)
                .with_cap(line.cap)
                .with_dash(line.dash)
                .with_common_flags(snap)
                .into()
        })
        .collect();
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
    let mut pixels = harness.pixels();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let actual =
        RgbaImage::from_raw(viewport.width, viewport.height, pixels).expect("the target's size");
    let inked = actual.pixels().filter(|pixel| pixel.0[3] > 0).count();
    assert!(inked > 2_000, "the lines drew: {inked} pixels");
    let report = oracle.compare(&actual, OracleTolerance::LINE_ENDS);
    println!("stroke_line against the oracle: {report}");
    assert!(report.passed, "{report}");
}

/// Change the tiles, and build them next frame.
fn edit(harness: &mut Harness, edit: impl FnOnce(&mut Tiles)) {
    let root = harness.root();
    harness.edit_body(root, LaneBits::from_bits(1 << phase::BUILD), edit);
}

fn tiles(harness: &Harness) -> &Tiles {
    harness.body::<Tiles>(harness.root()).expect("the tiles")
}

/// The oracle's frame of `tiles` against the harness's pixels, at the
/// window's size now.
fn assert_matches_the_oracle(harness: &Harness) {
    let viewport = harness.core().viewport();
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

/// F-170: a resize reaches the retained target in the frame that lays the
/// new size out, though nothing records anew, and that frame draws what
/// the oracle draws at the new size; so does a scale change.
#[test]
fn a_resize_reaches_the_target_in_the_same_frame() {
    let mut harness = Harness::new(Env::PANEL.with_pixels(), Tiles::new());
    let target = |harness: &Harness| harness.core().drawing().expect("it draws").target().size();
    harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(800, 500, 2.0),
    });
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_eq!(target(&harness), (1600, 1000));
    assert_matches_the_oracle(&harness);
    harness.send(WindowEvent::ScaleFactorChanged {
        geometry: WindowGeometry::from_logical_pixels(800, 500, 1.5),
    });
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_eq!(target(&harness), (1200, 750));
    assert_matches_the_oracle(&harness);
    assert_eq!(harness.steps(30).builds, 0, "then nothing");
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
    });
    harness.core_mut().plant_overflows(1);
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
    });
    harness.core_mut().plant_overflows(u32::MAX);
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
            lease.dirty(root, LaneBits::from_bits(1 << phase::BUILD));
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
