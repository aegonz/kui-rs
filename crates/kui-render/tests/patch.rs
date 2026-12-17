//! Draw lists patched in place draw what the per-run reference draws. The
//! scene's frames change only how many records its runs hold: inner
//! records come and go inside each run's bounds, so no footprint, layer or
//! structure changes and only entries' first records and counts move. The
//! frames go back to back with the GPU kept busy now and then, so a patch's
//! slots go in place, staged into the region a running frame reads, or
//! (the lists are short) whole to another region. Every frame's pixels are
//! compared, from copies queued behind it. Quads and lines both draw
//! through the patched lists and their spare slots.
//!
//! Beside it: quads whose class flips (a flat fill to a gradient and back,
//! alone or inside a run of several records, at the default slim threshold
//! and at one low enough that markers cut the lists, and a gradient roaming
//! for 300 frames over a page cut in many sub-lists and over a page built
//! with none, whose one draw the patches cut around it, and a gradient held
//! while the cells around it grow, whose pieces' bounds follow the moved
//! entries, and a slim block turned full whose draw joins the full ones
//! beside it, an inset's among them), spare slots drawing
//! nothing through each kind's shader, a direct unit whose count ticks (its
//! frames build exactly, with no spare slot), and a frame with more changes
//! than the store notes. The reference draws every quad with the full
//! pipeline, so a slim draw is compared with the full one's pixels. Needs
//! the Metal adapter; never skipped.

mod common;

use std::sync::Arc;

use common::{Rng, busy_pass, differing, root_prop, root_row};
use kui_records::{
    DeltaFlags, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex,
    SegmentHeader, SegmentId,
};
use kui_render::{
    DIRECT_MIN, DeviceShared, EncodeMode, FrameReport, RetainedTarget, SLIM_MIN, WindowConfig,
    WindowRenderer,
};
use kui_types::Color;

const WIDTH: u32 = 256;
const HEIGHT: u32 = 192;
/// Grid cells: one segment each, inset so their footprints (padded a
/// pixel) do not meet: the grid's runs share the first layer, one long
/// list per kind.
const COLUMNS: usize = 16;
const ROWS: usize = 16;
/// Segments laid over the grid, a few cells wide: they stack short lists
/// in more layers.
const OVER: usize = 16;
/// A grid cell's inset.
const INSET: f32 = 2.0;
/// The busy pass's loop: long enough that the frames after it find their
/// region still read.
const BUSY_ITERATIONS: u32 = 20_000;
const SEGMENTS: usize = COLUMNS * ROWS + OVER;
const FRAMES: u32 = 600;
/// The frames whose many changes pass what a staged patch writes.
const MANY: usize = 120;
/// The grid's cells.
const CELLS: usize = COLUMNS * ROWS;
/// Frames of each kind's spare-slot run.
const SPARE_FRAMES: u32 = 40;
/// Frames of the ticking unit.
const TICKS: u32 = 20;

/// A segment: an outer quad and line, and how many inner copies of each
/// it draws inside them.
struct Segment {
    quad: QuadRec,
    line: LineRec,
    inner_quads: usize,
    inner_lines: usize,
}

impl Segment {
    /// Segment `index`: a grid cell's, or past the grid one laid over a
    /// few cells.
    fn new(rng: &mut Rng, index: usize) -> Self {
        let (cell_w, cell_h) = (WIDTH as f32 / COLUMNS as f32, HEIGHT as f32 / ROWS as f32);
        let [x0, y0, x1, y1] = if index < COLUMNS * ROWS {
            let (column, row) = (index % COLUMNS, index / COLUMNS);
            let (left, top) = (column as f32 * cell_w, row as f32 * cell_h);
            [
                left + INSET,
                top + INSET,
                left + cell_w - INSET,
                top + cell_h - INSET,
            ]
        } else {
            let left = rng.unit() * (WIDTH as f32 - 4.0 * cell_w);
            let top = rng.unit() * (HEIGHT as f32 - 4.0 * cell_h);
            [
                left,
                top,
                left + cell_w * (1.0 + rng.unit() * 3.0),
                top + cell_h * (1.0 + rng.unit() * 3.0),
            ]
        };
        let quad = QuadRec::new(
            [x0, y0, x1, y1],
            Paint::slot(rng.below(4) as u16),
            RowIndex::ZERO,
        );
        let start = [x0 + 2.0, y0 + 2.0];
        let end = match rng.below(3) {
            0 => [x1 - 2.0, start[1]],
            1 => [start[0], y1 - 2.0],
            _ => [x1 - 2.0, y1 - 2.0],
        };
        let line = LineRec::new(
            start,
            end,
            1.0 + rng.unit() * 2.0,
            Paint::slot(1),
            RowIndex::ZERO,
        )
        .with_cap(LineCap::Butt);
        let mut segment = Self {
            quad,
            line,
            inner_quads: 0,
            inner_lines: 0,
        };
        segment.recount(rng);
        segment
    }

    /// New counts of inner records: the runs' records change, their
    /// bounds do not.
    fn recount(&mut self, rng: &mut Rng) {
        self.inner_quads = rng.below(4) as usize;
        self.inner_lines = rng.below(3) as usize;
    }

    /// The outer quad, then inner ones inset step by step, each its own
    /// colour.
    fn quads(&self) -> Vec<QuadRec> {
        let [x0, y0, x1, y1] = self.quad.rect;
        let mut quads = vec![self.quad];
        for k in 1..=self.inner_quads {
            let inset = k as f32;
            let colour = Color::rgba(40 * k as u8, 200 - 50 * k as u8, 90, 200);
            quads.push(QuadRec::new(
                [x0 + inset, y0 + inset, x1 - inset, y1 - inset],
                Paint::Literal(colour),
                RowIndex::ZERO,
            ));
        }
        quads
    }

    /// The outer line, then pieces of it from its start, each its own
    /// colour and the same width.
    fn lines(&self) -> Vec<LineRec> {
        let [a, b] = [
            [self.line.ab[0], self.line.ab[1]],
            [self.line.ab[2], self.line.ab[3]],
        ];
        let mut lines = vec![self.line];
        for k in 1..=self.inner_lines {
            let t = 1.0 - k as f32 * 0.3;
            let end = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            let colour = Color::rgba(230, 60 * k as u8, 30, 255);
            lines.push(
                LineRec::new(
                    a,
                    end,
                    self.line.width,
                    Paint::Literal(colour),
                    RowIndex::ZERO,
                )
                .with_cap(LineCap::Butt),
            );
        }
        lines
    }
}

fn header(index: usize) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index as u32, 0).expect("small"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: index as u64,
        clip_group: 0,
    }
}

fn write(delta: &mut FrameDelta, segments: &[Segment], index: usize) {
    let mut segment = delta.begin_segment(header(index));
    segment.push(&segments[index].quads());
    segment.push(&segments[index].lines());
    segment.finish();
}

/// Segment `index` with its records of kind `kind` (0 quads, 1 lines) cut
/// to its outer one, translucent: one record of that kind a segment.
fn write_filling(delta: &mut FrameDelta, segments: &[Segment], index: usize, kind: usize) {
    let segment = &segments[index];
    let (mut quads, mut lines) = (segment.quads(), segment.lines());
    if kind == 0 {
        let paint = Paint::Literal(Color::rgba(30, 90, 200, 150));
        quads = vec![QuadRec::new(segment.quad.rect, paint, RowIndex::ZERO)];
    } else {
        let [x0, y0, x1, y1] = segment.line.ab;
        let paint = Paint::Literal(Color::rgba(250, 200, 10, 150));
        let line = LineRec::new(
            [x0, y0],
            [x1, y1],
            segment.line.width,
            paint,
            RowIndex::ZERO,
        );
        lines = vec![line.with_cap(LineCap::Butt)];
    }
    let mut writer = delta.begin_segment(header(index));
    writer.push(&quads);
    writer.push(&lines);
    writer.finish();
}

fn full(segments: &[Segment]) -> FrameDelta {
    full_by(segments.len(), |delta, index| write(delta, segments, index))
}

/// A FULL delta of `count` segments, each written by `write`, with the
/// root row and the palette.
fn full_by(count: usize, mut write: impl FnMut(&mut FrameDelta, usize)) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    for index in 0..count {
        write(&mut delta, index);
    }
    delta.write_row(root_prop(), root_row(1.0, 0.0, 0.0));
    let palette = [
        Color::rgb(20, 20, 30),
        Color::rgb(30, 90, 200),
        Color::rgba(250, 200, 10, 180),
        Color::rgba(200, 40, 160, 140),
    ]
    .map(PaletteEntry::from_color);
    delta.write_palette(0, &palette).expect("fits");
    delta
}

fn config() -> WindowConfig {
    WindowConfig {
        max_rows: 1,
        ..common::small_config()
    }
}

/// The reference window on `config`: run by run, every quad drawn with the
/// full pipeline.
fn reference(shared: &Arc<DeviceShared>, config: WindowConfig) -> WindowRenderer {
    let mut window = WindowRenderer::new(shared, config);
    window.set_encode_mode(EncodeMode::PerRun);
    window.set_quad_split(SLIM_MIN, false);
    window
}

/// A window drawing through its lists and the per-run reference beside
/// it, each into its own target. The reference draws every quad with the
/// full pipeline.
struct Pair {
    layered: WindowRenderer,
    reference: WindowRenderer,
    targets: [RetainedTarget; 2],
}

impl Pair {
    /// Both windows on `config`, drawing `first`.
    fn new(shared: &Arc<DeviceShared>, config: WindowConfig, first: &FrameDelta) -> Self {
        Self::split(shared, config, first, SLIM_MIN)
    }

    /// [`Self::new`], the lists cutting out slim blocks of `slim_min`
    /// records or more.
    fn split(
        shared: &Arc<DeviceShared>,
        config: WindowConfig,
        first: &FrameDelta,
        slim_min: u32,
    ) -> Self {
        let mut pair = Self {
            layered: WindowRenderer::new(shared, config),
            reference: reference(shared, config),
            targets: [0, 1].map(|_| RetainedTarget::new(shared, WIDTH, HEIGHT)),
        };
        pair.layered.set_quad_split(slim_min, true);
        pair.frame(shared, first, "the first frame");
        pair
    }

    /// Apply `delta` to both windows and draw: the layered window's
    /// report, once its pixels are found to match the reference's.
    fn frame(&mut self, shared: &Arc<DeviceShared>, delta: &FrameDelta, what: &str) -> FrameReport {
        self.layered.apply(delta);
        self.reference.apply(delta);
        let report = self.layered.render_full(&self.targets[0]);
        self.reference.render_full(&self.targets[1]);
        let [pixels, expected] = [0, 1].map(|at| self.targets[at].read_pixels(shared));
        assert!(pixels.chunks(4).any(|p| p != [0; 4]), "{what} draws");
        assert_eq!(
            differing(&pixels, &expected),
            0,
            "{what}: the lists and the reference differ; {report:?}"
        );
        report
    }
}

#[test]
fn patched_lists_draw_what_the_reference_draws() {
    common::busy_group();
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut segments: Vec<Segment> = (0..SEGMENTS)
        .map(|index| Segment::new(&mut rng, index))
        .collect();
    let mut layered = WindowRenderer::new(&shared, config());
    let mut reference = reference(&shared, config());
    let layered_target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    let reference_target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    let first = full(&segments);
    layered.apply(&first);
    reference.apply(&first);
    layered.render_full(&layered_target);
    reference.render_full(&reference_target);
    let mut delta = FrameDelta::new();
    let mut copies = Vec::new();
    let (mut patched, mut staged, mut slack) = (0u64, 0u64, false);
    // The bytes of the patches that wrote their slots, and of their lists.
    let (mut ranged_bytes, mut ranged_whole) = (0u64, 0u64);
    for frame in 1..=FRAMES {
        delta.reset();
        // Now and then many grid cells at once, else a few; once in ten
        // frames a few segments of any, the short lists laid over the grid
        // included (they often lack the room and build again).
        let (changes, among) = match frame % 10 {
            2 => (MANY, COLUMNS * ROWS),
            5 => (1 + rng.below(6) as usize, SEGMENTS),
            _ => (1 + rng.below(6) as usize, COLUMNS * ROWS),
        };
        for _ in 0..changes {
            let index = rng.below(among as u64) as usize;
            segments[index].recount(&mut rng);
            write(&mut delta, &segments, index);
        }
        if frame.is_multiple_of(10) {
            // The GPU catches up: the frame writes in place.
            while !layered.poll_completion() {
                std::thread::yield_now();
            }
        }
        layered.apply(&delta);
        reference.apply(&delta);
        let before = layered.counters().encode;
        // Back to back, with the GPU kept busy before the frames that
        // follow, so they find their region still read.
        let report = if frame % 10 == 1 || frame % 10 == 3 {
            layered.render_full_after(&layered_target, |encoder| {
                busy_pass(encoder, &busy, &layered_target);
            })
        } else {
            layered.render_full(&layered_target)
        };
        reference.render_full(&reference_target);
        // Copies queued behind the frames and read at the next check:
        // every frame's pixels are compared, and the GPU is left running.
        copies.push((
            frame,
            layered_target.copy_out(&shared),
            reference_target.copy_out(&shared),
        ));
        let after = layered.counters().encode;
        assert!(!report.lists_built || !report.lists_patched);
        assert_eq!(report.ordered_instances, report.instances, "all ordered");
        if report.lists_patched {
            patched += 1;
            if after.order_patch_fallbacks == before.order_patch_fallbacks {
                ranged_bytes += report.order_bytes;
                ranged_whole += 4 * u64::from(report.ordered_instances);
                staged += after.order_staged - before.order_staged;
            }
        }
        let records: usize = segments
            .iter()
            .map(|s| 2 + s.inner_quads + s.inner_lines)
            .sum();
        assert_eq!(
            (report.ordered_instances - report.spare_slots) as usize,
            records,
            "frame {frame}: every record is ordered once"
        );
        slack |= report.spare_slots > 0;
        if frame.is_multiple_of(10) {
            for (at, pixels, expected) in std::mem::take(&mut copies) {
                let (pixels, expected) = (pixels.read(&shared), expected.read(&shared));
                assert!(pixels.chunks(4).any(|p| p != [0; 4]), "frame {at} draws");
                assert_eq!(
                    differing(&pixels, &expected),
                    0,
                    "frame {at}: the patched lists and the reference differ; {:?}",
                    layered.counters().encode
                );
            }
        }
    }
    let encode = layered.counters().encode;
    eprintln!(
        "patch: {FRAMES} frames, {patched} patched ({staged} staged), {ranged_bytes} of \
         {ranged_whole} bytes whole, {encode:?}"
    );
    assert_eq!(encode.order_patches, patched);
    assert!(
        patched > u64::from(FRAMES) * 3 / 4,
        "most frames patch: {encode:?}"
    );
    assert!(encode.order_relayouts > 0, "{encode:?}");
    assert!(encode.order_patch_fallbacks > 0, "{encode:?}");
    assert!(staged > 0, "patches' ranges were staged: {encode:?}");
    assert!(slack, "the lists held spare slots");
    assert!(
        ranged_bytes * 4 < ranged_whole,
        "patches write a fraction of the lists: {ranged_bytes} of {ranged_whole}"
    );
    assert_eq!(encode.ring_grows, 0);
    // A new window, built exactly, draws the same.
    let (mut fresh, fresh_target) = (
        WindowRenderer::new(&shared, config()),
        RetainedTarget::new(&shared, WIDTH, HEIGHT),
    );
    fresh.apply(&full(&segments));
    fresh.render_full(&fresh_target);
    layered.render_full(&layered_target);
    assert_eq!(
        differing(
            &layered_target.read_pixels(&shared),
            &fresh_target.read_pixels(&shared)
        ),
        0
    );
}

/// A quad that turns from a flat fill to a gradient and back keeps its
/// box, its run and its count: only its run's class changes
/// (`Run::SLIM`). Its entry is read again; one that turns full cuts its
/// sub-list's slim draw around it, and one that turns slim joins the
/// pieces again, so every such frame patches (none builds the lists
/// again). At the default threshold and at 8 (markers cut the lists, and
/// the flips land in cut sub-lists), every frame draws what the all-full
/// reference draws, and a frame with a gradient draws full.
#[test]
fn a_quad_that_turns_full_or_slim_draws_right() {
    for slim_min in [SLIM_MIN, 8] {
        turns_full_or_slim(slim_min);
    }
}

fn turns_full_or_slim(slim_min: u32) {
    let shared = common::shared();
    let write = |delta: &mut FrameDelta, index: usize, gradient: bool| {
        let quad = QuadRec::new(cell(index), Paint::slot(1), RowIndex::ZERO).with_radii([2.0; 4]);
        let quad = if gradient {
            quad.with_gradient(Paint::slot(2), 90.0)
        } else {
            quad
        };
        let mut segment = delta.begin_segment(header(index));
        segment.push_one(&quad);
        segment.finish();
    };
    let mut gradients = vec![false; CELLS];
    let first = full_by(CELLS, |delta, index| write(delta, index, false));
    let mut pair = Pair::split(&shared, config(), &first, slim_min);
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut delta = FrameDelta::new();
    for frame in 1..=60 {
        delta.reset();
        for _ in 0..=rng.below(3) {
            let index = rng.below(CELLS as u64) as usize;
            gradients[index] = !gradients[index];
            write(&mut delta, index, gradients[index]);
        }
        let what = format!("threshold {slim_min}, frame {frame}");
        let report = pair.frame(&shared, &delta, &what);
        if gradients.iter().any(|&gradient| gradient) {
            assert!(report.full_draws > 0, "{what}: {report:?}");
        }
        if frame == 1 {
            // The first frame's lists were built exactly: built again with
            // spans.
            assert!(report.lists_built, "{what}: {report:?}");
        } else {
            assert!(
                report.lists_patched && !report.lists_built,
                "{what}: a class flip patches; {report:?}"
            );
        }
    }
}

/// A cell's record in [`a_stale_inset_flag_changes_no_pixel`] and
/// [`full_draws_joined_as_recorded_take_the_strip_if_one_holds_an_inset`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cell {
    Flat,
    Gradient,
    Inset,
}

/// Cell `index`'s segment: its one record, `cell`.
fn write_cell(delta: &mut FrameDelta, index: usize, cell: Cell) {
    let rect = self::cell(index);
    let quad = match cell {
        Cell::Flat => QuadRec::new(rect, Paint::slot(1), RowIndex::ZERO),
        Cell::Gradient => {
            QuadRec::new(rect, Paint::slot(1), RowIndex::ZERO).with_gradient(Paint::slot(2), 90.0)
        }
        Cell::Inset => {
            QuadRec::inset_shadow(rect, Paint::slot(2), [0.0, 1.0], 0.0, 0.0, RowIndex::ZERO)
        }
    }
    .with_radii([3.0; 4]);
    let mut segment = delta.begin_segment(header(index));
    segment.push_one(&quad);
    segment.finish();
}

/// A full quad that turns from a gradient to an inset shadow, or back,
/// keeps its box, run, count and slim class: its entry is read again, and no
/// patch counts its draw's inset flag again. A draw left taking the inset
/// strip with no inset in it (a stale set: the 4-vertex strip and six
/// vertices of no area a record) and insets left in a draw without it (a
/// stale clear: their 4-vertex strip) change no pixel. At the default
/// threshold and at 8, every frame draws what the reference (every full
/// draw taking the strip) and a window built fresh draw, the frames patch,
/// and the patched window's draws keep the flag its build counted: once
/// the last inset is gone it still takes the strip, and after a build with
/// none it takes it for none of the insets that come back.
#[test]
fn a_stale_inset_flag_changes_no_pixel() {
    for slim_min in [SLIM_MIN, 8] {
        stale_insets(slim_min);
    }
}

fn stale_insets(slim_min: u32) {
    let shared = common::shared();
    let write = write_cell;
    let mut cells: Vec<Cell> = (0..CELLS)
        .map(|index| match index % 16 {
            5 => Cell::Inset,
            11 => Cell::Gradient,
            _ => Cell::Flat,
        })
        .collect();
    let first = full_by(CELLS, |delta, index| write(delta, index, cells[index]));
    let mut pair = Pair::split(&shared, config(), &first, slim_min);
    let target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    // A frame on both windows, then one built fresh from every cell: the
    // same pixels. The patched window's report, and whether its frame and
    // the fresh one took the strip.
    let frame = |pair: &mut Pair, cells: &[Cell], delta: &FrameDelta, what: &str| {
        let before = pair.layered.counters().encode.hollow_draws;
        let report = pair.frame(&shared, delta, what);
        let taken = pair.layered.counters().encode.hollow_draws > before;
        let mut fresh = WindowRenderer::new(&shared, config());
        fresh.set_quad_split(slim_min, true);
        fresh.apply(&full_by(CELLS, |delta, index| {
            write(delta, index, cells[index])
        }));
        fresh.render_full(&target);
        let fresh_taken = fresh.counters().encode.hollow_draws > 0;
        let differ = differing(
            &pair.targets[0].read_pixels(&shared),
            &target.read_pixels(&shared),
        );
        assert_eq!(differ, 0, "{what}: the patched and the fresh frame differ");
        (report, taken, fresh_taken)
    };
    let mut delta = FrameDelta::new();
    // Built with spans, the insets counted: cell 0 turns full, a class flip
    // the exact lists have no room to patch (a record written again as it
    // was moves no address, and builds nothing).
    delta.reset();
    cells[0] = Cell::Gradient;
    write(&mut delta, 0, cells[0]);
    let what = format!("threshold {slim_min}, spans");
    let (report, taken, _) = frame(&mut pair, &cells, &delta, &what);
    assert!(report.lists_built, "{what}: builds; {report:?}");
    assert!(taken, "{what}: takes the strip; {report:?}");
    // Each inset turns to a gradient: a stale set once the last is gone.
    for index in (5..CELLS).step_by(16) {
        delta.reset();
        cells[index] = Cell::Gradient;
        write(&mut delta, index, cells[index]);
        let what = format!("threshold {slim_min}, cell {index} loses its inset");
        let (report, taken, fresh_taken) = frame(&mut pair, &cells, &delta, &what);
        assert!(
            report.lists_patched && !report.lists_built,
            "{what}: patches; {report:?}"
        );
        assert!(taken, "{what}: the build's flag kept");
        if index + 16 >= CELLS {
            assert!(!fresh_taken, "{what}: no inset left");
        }
    }
    // A FULL delta builds again, then a frame builds with spans: no inset
    // counted. Each gradient turns to an inset: a stale clear.
    let what = format!("threshold {slim_min}, built again");
    let rebuilt = full_by(CELLS, |delta, index| write(delta, index, cells[index]));
    let (_, taken, _) = frame(&mut pair, &cells, &rebuilt, &what);
    assert!(!taken, "{what}");
    // Cell 0 turns slim again: built with spans.
    delta.reset();
    cells[0] = Cell::Flat;
    write(&mut delta, 0, cells[0]);
    let what = format!("threshold {slim_min}, spans again");
    let (report, taken, _) = frame(&mut pair, &cells, &delta, &what);
    assert!(report.lists_built, "{what}: builds; {report:?}");
    assert!(!taken, "{what}: takes no strip; {report:?}");
    let gradients: Vec<usize> = (0..CELLS)
        .filter(|&index| cells[index] == Cell::Gradient)
        .collect();
    for index in gradients {
        delta.reset();
        cells[index] = Cell::Inset;
        write(&mut delta, index, cells[index]);
        let what = format!("threshold {slim_min}, cell {index} gains an inset");
        let (report, taken, fresh_taken) = frame(&mut pair, &cells, &delta, &what);
        assert!(
            report.lists_patched && !report.lists_built,
            "{what}: patches; {report:?}"
        );
        assert!(!taken && fresh_taken, "{what}: the build's flag kept");
    }
}

/// Draws of one class side by side join as they are recorded, and the
/// joined draw takes the inset strip when any of its parts holds an inset
/// its build counted. Ten cells at a threshold of 8: a flat block, then an
/// inset. Cell 0 turns to a gradient, a flip the exact lists cannot patch:
/// built with spans, three sub-lists (the gradient full, eight flat cells
/// cut out slim by markers, the inset full and counted). Cell 4 turns to a
/// gradient: the patch draws the block full in one piece (each slim
/// remainder is under the threshold), so three full draws lie side by side
/// and join in one, which holds the inset's sub-list and takes the strip,
/// as a window built fresh from the same cells does.
#[test]
fn full_draws_joined_as_recorded_take_the_strip_if_one_holds_an_inset() {
    const TEN: usize = 10;
    let shared = common::shared();
    let mut cells = [Cell::Flat; TEN];
    cells[TEN - 1] = Cell::Inset;
    let first = full_by(TEN, |delta, index| write_cell(delta, index, cells[index]));
    let mut pair = Pair::split(&shared, config(), &first, 8);
    let mut delta = FrameDelta::new();
    let mut flip = |pair: &mut Pair, cells: &mut [Cell; TEN], index: usize, what: &str| {
        delta.reset();
        cells[index] = Cell::Gradient;
        write_cell(&mut delta, index, cells[index]);
        let before = pair.layered.counters().encode.hollow_draws;
        let report = pair.frame(&shared, &delta, what);
        (report, pair.layered.counters().encode.hollow_draws - before)
    };
    let (report, taken) = flip(&mut pair, &mut cells, 0, "cell 0 turns full");
    assert!(report.lists_built, "builds with spans: {report:?}");
    assert_eq!(
        (report.draws, report.full_draws, taken),
        (3, 2, 1),
        "the gradient's and the inset's sub-lists full, the block slim between: {report:?}"
    );
    let (report, taken) = flip(&mut pair, &mut cells, 4, "cell 4 turns full");
    assert!(
        report.lists_patched && !report.lists_built,
        "patches: {report:?}"
    );
    assert_eq!(
        (report.draws, report.full_draws, taken),
        (1, 1, 1),
        "three full draws join in one, which takes the strip: {report:?}"
    );
    let mut fresh = WindowRenderer::new(&shared, config());
    fresh.set_quad_split(8, true);
    fresh.apply(&full_by(TEN, |delta, index| {
        write_cell(delta, index, cells[index])
    }));
    let target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    let report = fresh.render_full(&target);
    assert_eq!(
        (report.draws, fresh.counters().encode.hollow_draws),
        (1, 1),
        "built fresh: one draw, with the strip: {report:?}"
    );
}

/// A gradient roams over a page of one-quad cells, built at a threshold
/// of 8 with gradient pairs (cells 16k and 16k + 3): the build cuts out the
/// slim blocks between pairs, so the page draws in many sub-lists, each
/// pair's holding two full entries. Then half the pairs turn flat and the
/// others keep one gradient, and for 300 frames a gradient roams (the cell
/// before turns flat, another gets the gradient), now and then into a kept
/// pair's sub-list. Every frame patches, draws what the all-full reference
/// draws, and draws no more sub-lists full than there are gradients: a
/// sub-list the gradient leaves draws slim again, one that keeps a
/// gradient stays full.
#[test]
fn a_roaming_gradient_leaves_no_sub_list_full() {
    let shared = common::shared();
    let write = |delta: &mut FrameDelta, index: usize, gradient: bool| {
        let quad = QuadRec::new(cell(index), Paint::slot(1), RowIndex::ZERO).with_radii([2.0; 4]);
        let quad = if gradient {
            quad.with_gradient(Paint::slot(2), 90.0)
        } else {
            quad
        };
        let mut segment = delta.begin_segment(header(index));
        segment.push_one(&quad);
        segment.finish();
    };
    let mut gradients: Vec<bool> = (0..CELLS).map(|i| i % 16 == 0 || i % 16 == 3).collect();
    let first = full_by(CELLS, |delta, index| write(delta, index, gradients[index]));
    let mut pair = Pair::split(&shared, config(), &first, 8);
    let mut rng = Rng(0x3c6e_f372_fe94_f82b);
    let mut delta = FrameDelta::new();
    let mut roaming: Option<usize> = None;
    let mut most = 0u32;
    for frame in 1..=302u32 {
        delta.reset();
        let mut written = Vec::new();
        if frame == 2 {
            // Every pair's first cell turns flat, and every other pair's
            // second.
            for start in (0..CELLS).step_by(16) {
                written.push(start);
                if start % 32 == 0 {
                    written.push(start + 3);
                }
            }
            for &index in &written {
                gradients[index] = false;
            }
        } else {
            // The first frame (its lists built again with spans) starts the
            // roam.
            if let Some(index) = roaming.take() {
                gradients[index] = false;
                written.push(index);
            }
            let index = loop {
                let index = rng.below(CELLS as u64) as usize;
                if !gradients[index] && !written.contains(&index) {
                    break index;
                }
            };
            gradients[index] = true;
            written.push(index);
            roaming = Some(index);
        }
        for &index in &written {
            write(&mut delta, index, gradients[index]);
        }
        let what = format!("frame {frame}");
        let report = pair.frame(&shared, &delta, &what);
        let held = gradients.iter().filter(|&&gradient| gradient).count() as u32;
        assert!(
            report.full_draws <= held,
            "{what}: {} full draws for {held} gradients; {report:?}",
            report.full_draws
        );
        if frame == 1 {
            // Built with spans: each pair's sub-list full, the blocks
            // between them slim (the roam's first gradient may join two
            // pairs' sub-lists).
            assert!(
                report.lists_built && report.full_draws >= 15 && report.draws >= 30,
                "{what}: many sub-lists; {report:?}"
            );
        } else {
            assert!(
                report.lists_patched && !report.lists_built,
                "{what}: a class flip patches; {report:?}"
            );
        }
        if frame > 2 {
            most = most.max(report.full_draws);
        }
    }
    // Eight pairs keep a gradient, and the roam adds one sub-list at most.
    eprintln!("roam: at most {most} full draws");
    assert!(most <= 9, "{most}");
}

/// A gradient roams over a page built with none. Frame 1 gives a cell an
/// inner quad, flat: a count change, which builds the lists (built
/// exactly) again with spans and no full entry, so the page (256 cells of
/// one quad, one of two) is one sub-list in one slim draw. Then for 300 frames a gradient roams (the
/// cell before turns flat): at a threshold of 8 each frame cuts the draw
/// around the gradient's quad (slim, full, slim; a remainder under 10
/// slots, eight records' with a build's quarter of slack, joins the full
/// piece) and joins it again as the gradient leaves. Every frame patches,
/// draws what the all-full reference draws, and draws one piece full: in
/// three draws, or two when the gradient is within 10 cells of the page's
/// start or end. The page is one sub-list, so no two draws of one class
/// lie side by side for the record to merge.
#[test]
fn a_gradient_roaming_a_plain_page_cuts_its_draw_around_it() {
    let shared = common::shared();
    let write = |delta: &mut FrameDelta, index: usize, gradient: bool| {
        let quad = QuadRec::new(cell(index), Paint::slot(1), RowIndex::ZERO).with_radii([2.0; 4]);
        let quad = if gradient {
            quad.with_gradient(Paint::slot(2), 90.0)
        } else {
            quad
        };
        let mut segment = delta.begin_segment(header(index));
        segment.push_one(&quad);
        segment.finish();
    };
    let first = full_by(CELLS, |delta, index| write(delta, index, false));
    let mut pair = Pair::split(&shared, config(), &first, 8);
    let mut rng = Rng(0x1f83_d9ab_fb41_bd6b);
    let mut delta = FrameDelta::new();
    let mut roaming: Option<usize> = None;
    for frame in 1..=301u32 {
        delta.reset();
        if frame == 1 {
            // Cell 0 takes an inner quad, flat.
            let [x0, y0, x1, y1] = cell(0);
            let inner = [x0 + 2.0, y0 + 2.0, x1 - 2.0, y1 - 2.0];
            let mut segment = delta.begin_segment(header(0));
            segment.push_one(
                &QuadRec::new(cell(0), Paint::slot(1), RowIndex::ZERO).with_radii([2.0; 4]),
            );
            segment.push_one(&QuadRec::new(inner, Paint::slot(2), RowIndex::ZERO));
            segment.finish();
        } else {
            let before = roaming.take();
            if let Some(index) = before {
                write(&mut delta, index, false);
            }
            let index = loop {
                let index = rng.below(CELLS as u64) as usize;
                if Some(index) != before {
                    break index;
                }
            };
            write(&mut delta, index, true);
            roaming = Some(index);
        }
        let what = format!("frame {frame}");
        let report = pair.frame(&shared, &delta, &what);
        if frame == 1 {
            assert!(
                report.lists_built && report.draws == 1 && report.full_draws == 0,
                "{what}: one slim draw; {report:?}"
            );
        } else {
            assert!(
                report.lists_patched && !report.lists_built,
                "{what}: a class flip patches; {report:?}"
            );
            // Ten cells or more from both ends, the gradient's quad is cut
            // out alone (every cell's span holds a slot or more).
            let index = roaming.expect("a gradient roams");
            let inner = (10..CELLS - 10).contains(&index);
            assert!(
                report.full_draws == 1
                    && if inner {
                        report.draws == 3
                    } else {
                        (2..=3).contains(&report.draws)
                    },
                "{what}: cell {index}'s piece full; {report:?}"
            );
        }
    }
}

/// A gradient held on a page of cells while the cells around it change
/// (a hover held while prices tick). Each cell is one run: a flat outer
/// quad and 0 to 3 inner ones. Frame 1 gives cell 0 an inner quad (built
/// again with spans and no full entry: one slim draw); frame 2 gives cell
/// 128's outer quad a gradient, which cuts the draw around its run (slim,
/// full, slim, a threshold of 8). Then for 120 frames cells within 12 of
/// it take other inner counts: their grows move the entries that start the
/// full piece and the slim one after it, and the pieces' bounds follow
/// them. Every frame draws what the all-full reference draws in three
/// draws, one full; nearly all patch (a grow that finds no spare slot in
/// reach builds again with spans, which cuts the same three draws).
#[test]
fn a_held_gradient_keeps_its_piece_while_the_cells_around_it_grow() {
    const HELD: usize = 128;
    let shared = common::shared();
    let write = |delta: &mut FrameDelta, index: usize, inner: usize, gradient: bool| {
        let [x0, y0, x1, y1] = cell(index);
        let outer = QuadRec::new(cell(index), Paint::slot(1), RowIndex::ZERO).with_radii([2.0; 4]);
        let mut quads = vec![if gradient {
            outer.with_gradient(Paint::slot(2), 90.0)
        } else {
            outer
        }];
        for k in 0..inner {
            let inset = 2.0 + k as f32;
            let colour = Color::rgba(60 * k as u8, 220 - 60 * k as u8, 120, 210);
            quads.push(QuadRec::new(
                [x0 + inset, y0 + inset, x1 - inset, y1 - inset],
                Paint::Literal(colour),
                RowIndex::ZERO,
            ));
        }
        let mut segment = delta.begin_segment(header(index));
        segment.push(&quads);
        segment.finish();
    };
    let mut inner = vec![0usize; CELLS];
    let first = full_by(CELLS, |delta, index| write(delta, index, 0, false));
    let mut pair = Pair::split(&shared, config(), &first, 8);
    let mut rng = Rng(0x510e_527f_ade6_82d1);
    let mut delta = FrameDelta::new();
    let mut patched = 0u32;
    for frame in 1..=122u32 {
        delta.reset();
        let mut written = Vec::new();
        if frame == 1 {
            inner[0] = 1;
            written.push(0);
        } else if frame == 2 {
            written.push(HELD);
        } else {
            for _ in 0..=rng.below(4) {
                let index = HELD - 12 + rng.below(25) as usize;
                if !written.contains(&index) {
                    // Another count: each frame moves records.
                    inner[index] = (inner[index] + 1 + rng.below(3) as usize) % 4;
                    written.push(index);
                }
            }
        }
        for &index in &written {
            write(&mut delta, index, inner[index], frame > 1 && index == HELD);
        }
        let what = format!("frame {frame}");
        let report = pair.frame(&shared, &delta, &what);
        if frame == 1 {
            assert!(
                report.lists_built && report.draws == 1 && report.full_draws == 0,
                "{what}: one slim draw; {report:?}"
            );
            continue;
        }
        assert!(
            report.lists_patched != report.lists_built,
            "{what}: patched or built; {report:?}"
        );
        patched += u32::from(report.lists_patched);
        assert!(
            report.draws == 3 && report.full_draws == 1,
            "{what}: cell {HELD}'s piece full; {report:?}"
        );
    }
    eprintln!("held: {patched} of 121 frames patched");
    assert!(patched >= 100, "{patched} of 121 frames patched");
}

/// Grid cell `index`'s box.
fn cell(index: usize) -> [f32; 4] {
    let (x, y) = (
        (index % COLUMNS) as f32 * 16.0,
        (index / COLUMNS) as f32 * 12.0,
    );
    [x + INSET, y + INSET, x + 16.0 - INSET, y + 12.0 - INSET]
}

/// Cells of several quads in one run: a flat outer quad, a middle one that
/// turns to a gradient and back, and 0 to 3 inner ones that come and go
/// inside it. The middle record's flip turns its whole run full (the
/// recorder folds the class over the run) with the count kept; the inner
/// ones move the run's records and grow its span, and now and then so many
/// cells change that the frame builds exactly (and the next with spans).
/// At the default threshold and at 8, every frame draws what the all-full
/// reference draws, a frame that only flips classes patches, and from the
/// first frame on no frame grows the lists' scratch: a build on a frame
/// that changes only addresses and classes cuts its new blocks in room
/// made before.
#[test]
fn flips_inside_runs_of_several_quads_draw_right() {
    for slim_min in [SLIM_MIN, 8] {
        flips_inside_runs(slim_min);
    }
}

fn flips_inside_runs(slim_min: u32) {
    let shared = common::shared();
    let write = |delta: &mut FrameDelta, index: usize, (gradient, inner): (bool, usize)| {
        let [x0, y0, x1, y1] = cell(index);
        let mut quads = vec![
            QuadRec::new([x0, y0, x1, y1], Paint::slot(1), RowIndex::ZERO).with_radii([2.0; 4]),
        ];
        let middle = QuadRec::new(
            [x0 + 1.0, y0 + 1.0, x1 - 1.0, y1 - 1.0],
            Paint::slot(3),
            RowIndex::ZERO,
        );
        quads.push(if gradient {
            middle.with_gradient(Paint::slot(2), 45.0)
        } else {
            middle
        });
        for k in 0..inner {
            let inset = 2.0 + k as f32 * 0.5;
            let colour = Color::rgba(60 * k as u8, 220 - 60 * k as u8, 120, 210);
            quads.push(QuadRec::new(
                [x0 + inset, y0 + inset, x1 - inset, y1 - inset],
                Paint::Literal(colour),
                RowIndex::ZERO,
            ));
        }
        let mut segment = delta.begin_segment(header(index));
        segment.push(&quads);
        segment.finish();
    };
    let mut rng = Rng(0x6a09_e667_f3bc_c908);
    let mut cells: Vec<(bool, usize)> =
        (0..CELLS).map(|_| (false, rng.below(4) as usize)).collect();
    let first = full_by(CELLS, |delta, index| write(delta, index, cells[index]));
    let config = WindowConfig {
        max_runs: 1024,
        ..config()
    };
    let mut pair = Pair::split(&shared, config, &first, slim_min);
    let room = pair.layered.lists_capacity();
    let mut delta = FrameDelta::new();
    let (mut built, mut patched) = (0u32, 0u32);
    for frame in 1..=90u32 {
        delta.reset();
        // Two frames in three flip classes only; the third also moves
        // and grows a few cells' records. One in fifteen recounts more
        // cells than the store notes (built exactly), and the next builds
        // with spans.
        let many = frame.is_multiple_of(15);
        let recount = frame.is_multiple_of(3) || frame % 15 == 1;
        let mut written = Vec::new();
        for _ in 0..=rng.below(3) {
            let index = rng.below(CELLS as u64) as usize;
            if !written.contains(&index) {
                cells[index].0 = !cells[index].0;
                written.push(index);
            }
        }
        if many {
            // 100 cells' counts change: past the 64 changes the store
            // notes at this window's runs.
            let start = rng.below((CELLS - 100) as u64) as usize;
            for (index, cell) in cells.iter_mut().enumerate().skip(start).take(100) {
                cell.1 = (cell.1 + 1) % 4;
                if !written.contains(&index) {
                    written.push(index);
                }
            }
        } else if recount {
            for _ in 0..=rng.below(6) {
                let index = rng.below(CELLS as u64) as usize;
                cells[index].1 = rng.below(4) as usize;
                if !written.contains(&index) {
                    written.push(index);
                }
            }
        }
        for &index in &written {
            write(&mut delta, index, cells[index]);
        }
        let what = format!("threshold {slim_min}, frame {frame}");
        let report = pair.frame(&shared, &delta, &what);
        if frame > 1 && !recount {
            assert!(
                report.lists_patched && !report.lists_built,
                "{what}: a class flip patches; {report:?}"
            );
        }
        assert_eq!(
            pair.layered.lists_capacity(),
            room,
            "{what}: the lists' scratch grew; {report:?}"
        );
        built += u32::from(report.lists_built);
        patched += u32::from(report.lists_patched);
    }
    let encode = pair.layered.counters().encode;
    eprintln!("threshold {slim_min}: {built} built, {patched} patched; {encode:?}");
    assert!(patched > 60, "{built} built, {patched} patched");
    assert!(built > 8, "many recounts build again: {encode:?}");
}

#[test]
fn spare_slots_draw_nothing_in_either_kind() {
    // One kind's records fill its slab, one translucent record a grid
    // cell, so the slab's last slot holds a live record: a spare slot read
    // as a record (an index past the slab reads the last) draws it again
    // and changes pixels. The other kind's counts change, so the lists are
    // built with spans and patched, the full kind's list holding spare
    // slots too.
    let shared = common::shared();
    for kind in 0..2 {
        let config = WindowConfig {
            transient_records: 0,
            max_quads: if kind == 0 { CELLS as u32 } else { 8192 },
            max_lines: if kind == 1 { CELLS as u32 } else { 8192 },
            ..config()
        };
        let mut rng = Rng(0x2545_f491_4f6c_dd1d ^ kind as u64);
        let mut segments: Vec<Segment> = (0..CELLS)
            .map(|index| Segment::new(&mut rng, index))
            .collect();
        let first = full_by(CELLS, |delta, index| {
            write_filling(delta, &segments, index, kind);
        });
        let mut pair = Pair::new(&shared, config, &first);
        let (mut delta, mut spare) = (FrameDelta::new(), 0);
        for frame in 1..=SPARE_FRAMES {
            delta.reset();
            for _ in 0..=rng.below(4) {
                let index = rng.below(CELLS as u64) as usize;
                segments[index].recount(&mut rng);
                write_filling(&mut delta, &segments, index, kind);
            }
            let report = pair.frame(&shared, &delta, &format!("kind {kind}, frame {frame}"));
            spare += u32::from(report.spare_slots > 0);
        }
        let counters = pair.layered.counters();
        assert!(
            spare > SPARE_FRAMES / 2 && counters.encode.order_patches > 0,
            "kind {kind}: {spare} frames with spare slots; {:?}",
            counters.encode
        );
        let store = counters.store;
        assert_eq!(
            (store.slab_grows, store.over_budget, store.not_drawn),
            (0, 0, 0),
            "kind {kind}: its slab stays full; {store:?}"
        );
    }
}

/// The ticking unit's segment: [`DIRECT_MIN`] and a few small quads over
/// the target, then `extra` more over the first (the run's bounds keep).
fn unit(extra: usize) -> Vec<QuadRec> {
    let quads = DIRECT_MIN as usize + 4;
    (0..quads + extra)
        .map(|k| {
            let at = if k < quads { k } else { 0 };
            let (x, y) = ((at % 64) as f32 * 4.0, (at / 64) as f32 * 2.9);
            let colour = Color::rgba(40 + (k % 200) as u8, 90, 200, 200);
            QuadRec::new(
                [x, y, x + 3.0, y + 2.0],
                Paint::Literal(colour),
                RowIndex::ZERO,
            )
        })
        .collect()
}

#[test]
fn a_ticking_direct_unit_builds_exactly() {
    // A segment of a direct unit's records whose count ticks, and a small
    // one over it whose count changes too: only addresses change, but no
    // slack lets a patch take the unit, so every frame builds its lists
    // exactly, with no spare slot.
    let shared = common::shared();
    let config = WindowConfig {
        max_quads: 1 << 15,
        ..config()
    };
    let small = |delta: &mut FrameDelta, extra: usize| {
        let mut segment = delta.begin_segment(header(1));
        // Enough records that a build with spans would give them slack.
        let quads: Vec<QuadRec> = (0..16 + extra)
            .map(|k| {
                let inset = k as f32;
                let rect = [40.0 + inset, 30.0 + inset, 120.0 - inset, 90.0 - inset];
                let paint = Paint::Literal(Color::rgba(230, 60, 30, 160));
                QuadRec::new(rect, paint, RowIndex::ZERO)
            })
            .collect();
        segment.push(&quads);
        segment.finish();
    };
    let first = full_by(1, |delta, _| {
        let mut segment = delta.begin_segment(header(0));
        segment.push(&unit(0));
        segment.finish();
        small(delta, 0);
    });
    let mut pair = Pair::new(&shared, config, &first);
    let mut delta = FrameDelta::new();
    for frame in 1..=TICKS {
        delta.reset();
        let mut segment = delta.begin_segment(header(0));
        segment.push(&unit(frame as usize % 2));
        segment.finish();
        small(&mut delta, frame as usize % 3);
        let report = pair.frame(&shared, &delta, &format!("tick {frame}"));
        assert!(
            report.lists_built && report.spare_slots == 0,
            "tick {frame}: {report:?}"
        );
    }
    let encode = pair.layered.counters().encode;
    assert_eq!(
        (encode.order_relayouts, encode.order_patches),
        (u64::from(TICKS), 0),
        "{encode:?}"
    );
}

#[test]
fn more_changes_than_noted_build_exactly() {
    // The store notes a sixteenth of the runs' changes a frame (64 at the
    // fewest): past them a frame builds its lists exactly. The next frame
    // that changes few builds with spans, and the one after it patches.
    let shared = common::shared();
    let config = WindowConfig {
        max_runs: 1024,
        ..config()
    };
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut segments: Vec<Segment> = (0..CELLS)
        .map(|index| Segment::new(&mut rng, index))
        .collect();
    let mut pair = Pair::new(&shared, config, &full(&segments));
    let mut delta = FrameDelta::new();
    // A new count of quads in 100 cells: 100 changed entries.
    for index in 0..100 {
        segments[index].inner_quads = (segments[index].inner_quads + 1) % 4;
        write(&mut delta, &segments, index);
    }
    let report = pair.frame(&shared, &delta, "many changes");
    assert!(report.lists_built && report.spare_slots == 0, "{report:?}");
    // Two cells, then two cells shrunk (they fit their spans).
    delta.reset();
    for index in [200, 201] {
        segments[index].inner_quads = (segments[index].inner_quads + 1) % 4;
        write(&mut delta, &segments, index);
    }
    let report = pair.frame(&shared, &delta, "few changes");
    assert!(report.lists_built && report.spare_slots > 0, "{report:?}");
    delta.reset();
    let shrunk: Vec<usize> = (0..100)
        .filter(|&i| segments[i].inner_quads > 0)
        .take(2)
        .collect();
    for index in shrunk {
        segments[index].inner_quads = 0;
        write(&mut delta, &segments, index);
    }
    let report = pair.frame(&shared, &delta, "a few shrunk");
    assert!(report.lists_patched, "{report:?}");
    let encode = pair.layered.counters().encode;
    assert_eq!(
        (encode.order_relayouts, encode.order_patches),
        (2, 1),
        "{encode:?}"
    );
}
