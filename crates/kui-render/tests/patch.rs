//! Draw lists patched in place draw what the per-run reference draws. The
//! scene's frames change only how many records its runs hold: inner
//! records come and go inside each run's bounds, so no footprint, layer or
//! structure changes and only entries' first records and counts move. The
//! frames go back to back with the GPU kept busy now and then, so a patch's
//! slots go in place, staged into the region a running frame reads, or
//! (the lists are short) whole to another region. Every frame's pixels are
//! compared, from copies queued behind it. Quads and lines both draw
//! through the patched lists and their spare slots. Needs the Metal
//! adapter; never skipped.

mod common;

use common::{Rng, busy_pass, differing, root_prop, root_row};
use kui_records::{
    DeltaFlags, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex,
    SegmentHeader, SegmentId,
};
use kui_render::{EncodeMode, RetainedTarget, WindowConfig, WindowRenderer};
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

fn full(segments: &[Segment]) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    for index in 0..segments.len() {
        write(&mut delta, segments, index);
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

#[test]
fn patched_lists_draw_what_the_reference_draws() {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, BUSY_ITERATIONS);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut segments: Vec<Segment> = (0..SEGMENTS)
        .map(|index| Segment::new(&mut rng, index))
        .collect();
    let mut layered = WindowRenderer::new(&shared, config());
    let mut reference = WindowRenderer::new(&shared, config());
    reference.set_encode_mode(EncodeMode::PerRun);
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
