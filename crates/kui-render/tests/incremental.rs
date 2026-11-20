//! Ten thousand frames of random edits drawn incrementally equal a fresh
//! window fed the same scene whole: segments of quads, of lines and of
//! both interleaved, whose mix, counts, keys and rows change. Needs the
//! Metal adapter; never skipped.

mod common;

use common::{Rng, busy_pass, differing};
use kui_records::{
    DeltaFlags, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, PropId, QuadRec, Record,
    RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::WindowConfig;
use kui_types::Color;

const WIDTH: u32 = 128;
const HEIGHT: u32 = 96;
const SEGMENTS: usize = 48;
const ROWS: usize = 4;
const PALETTE: usize = 8;
const FRAMES: u32 = 10_000;
const CHECK_EVERY: u32 = 100;

/// A stretch of one segment's records of one kind.
#[derive(Clone)]
enum Records {
    Quads(Vec<QuadRec>),
    Lines(Vec<LineRec>),
}

impl Records {
    /// `count` new records of a random kind.
    fn new(rng: &mut Rng, count: usize) -> Self {
        if rng.below(3) == 0 {
            Self::Lines((0..count).map(|_| line(rng)).collect())
        } else {
            Self::Quads((0..count).map(|_| quad(rng)).collect())
        }
    }

    /// New records of the same kind, count and rows: the segment splits
    /// into the same runs.
    fn repainted(&self, rng: &mut Rng) -> Self {
        match self {
            Self::Quads(quads) => Self::Quads(
                quads
                    .iter()
                    .map(|old| quad_on(rng, Some(old.row())))
                    .collect(),
            ),
            Self::Lines(lines) => Self::Lines(
                lines
                    .iter()
                    .map(|old| line_on(rng, Some(old.row())))
                    .collect(),
            ),
        }
    }
}

/// The app's side: every segment, row and palette entry as it stands.
struct Scene {
    records: Vec<Vec<Records>>,
    keys: Vec<u64>,
    generations: Vec<u32>,
    live: Vec<bool>,
    rows: Vec<RowLocal>,
    palette: Vec<PaletteEntry>,
}

impl Scene {
    fn new(rng: &mut Rng) -> Self {
        let mut scene = Self {
            records: vec![Vec::new(); SEGMENTS],
            keys: vec![0; SEGMENTS],
            generations: vec![0; SEGMENTS],
            live: vec![false; SEGMENTS],
            // Row 0 a root, 1 under 0, 2 under 1, 3 a second root.
            rows: (0..ROWS)
                .map(|i| {
                    let parent =
                        (i == 1 || i == 2).then(|| RowIndex::new(i as u32 - 1).expect("small"));
                    RowLocal::new(parent, RowKind::Affine)
                })
                .collect(),
            palette: (0..PALETTE)
                .map(|_| PaletteEntry::from_color(color(rng)))
                .collect(),
        };
        for index in 0..SEGMENTS {
            scene.refill(rng, index);
        }
        for index in 0..ROWS {
            scene.move_row(rng, index);
        }
        scene
    }

    fn id(&self, index: usize) -> SegmentId {
        SegmentId::new(index as u32, self.generations[index]).expect("small index")
    }

    fn header(&self, index: usize) -> SegmentHeader {
        SegmentHeader {
            id: self.id(index),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: self.keys[index],
            clip_group: 0,
        }
    }

    /// New records and key for segment `index`, which becomes live.
    fn refill(&mut self, rng: &mut Rng, index: usize) {
        self.reshape(rng, index);
        self.keys[index] = rng.below(1000);
        self.live[index] = true;
    }

    /// New records for segment `index`, same key: one to three stretches
    /// of a random kind each, so the mix of kinds, their order and their
    /// counts change, and a kind's block shrinks, grows or goes.
    fn reshape(&mut self, rng: &mut Rng, index: usize) {
        let stretches = 1 + rng.below(3) as usize;
        self.records[index] = (0..stretches)
            .map(|_| {
                let count = 1 + rng.below(4) as usize;
                Records::new(rng, count)
            })
            .collect();
    }

    /// New records for live segment `index`, of the same kinds and counts,
    /// same key: a steady rewrite that changes no structure.
    fn repaint(&mut self, rng: &mut Rng, index: usize) {
        self.records[index] = self.records[index]
            .iter()
            .map(|records| records.repainted(rng))
            .collect();
    }

    fn move_row(&mut self, rng: &mut Rng, index: usize) {
        let row = &mut self.rows[index];
        let scale = if index == 0 {
            1.0 + rng.below(2) as f32
        } else {
            1.0
        };
        row.affine = [
            [scale, 0.0],
            [0.0, scale],
            [rng.unit() * 16.0 - 8.0, rng.unit() * 16.0 - 8.0],
        ];
        row.opacity = [1.0, 0.75, 0.5][rng.below(3) as usize];
    }

    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let mut segment = delta.begin_segment(self.header(index));
        for records in &self.records[index] {
            match records {
                Records::Quads(quads) => segment.push(quads),
                Records::Lines(lines) => segment.push(lines),
            }
        }
        segment.finish();
    }

    fn write_row(&self, delta: &mut FrameDelta, index: usize) {
        delta.write_row(
            PropId::new(index as u32, 0).expect("small"),
            self.rows[index],
        );
    }

    /// Everything, as a FULL delta.
    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in (0..SEGMENTS).filter(|&i| self.live[i]) {
            self.write(&mut delta, index);
        }
        for index in 0..ROWS {
            self.write_row(&mut delta, index);
        }
        delta.write_palette(0, &self.palette).expect("palette fits");
        delta
    }

    /// One frame of random edits, applied here and recorded in `delta`.
    fn edit(&mut self, rng: &mut Rng, delta: &mut FrameDelta) {
        for _ in 0..=rng.below(3) {
            let index = rng.below(SEGMENTS as u64) as usize;
            match rng.below(8) {
                0 => self.refill(rng, index),
                1 | 2 if self.live[index] => self.reshape(rng, index),
                _ if self.live[index] => self.repaint(rng, index),
                _ => self.refill(rng, index),
            }
            self.write(delta, index);
        }
        let index = rng.below(SEGMENTS as u64) as usize;
        match rng.below(20) {
            0 | 1 if self.live[index] => {
                delta.remove_segment(self.id(index));
                self.live[index] = false;
                self.generations[index] += 1;
            }
            2 | 3 if self.live[index] => {
                self.keys[index] = rng.below(1000);
                delta.set_order_key(self.id(index), self.keys[index]);
            }
            4 | 5 => {
                let row = rng.below(ROWS as u64) as usize;
                self.move_row(rng, row);
                self.write_row(delta, row);
            }
            6 => {
                let slot = rng.below(PALETTE as u64) as usize;
                self.palette[slot] = PaletteEntry::from_color(color(rng));
                delta
                    .write_palette(slot as u16, &self.palette[slot..=slot])
                    .expect("fits");
            }
            _ => {}
        }
    }
}

fn color(rng: &mut Rng) -> Color {
    let channel = |rng: &mut Rng| rng.below(256) as u8;
    let alpha = [255, 255, 160][rng.below(3) as usize];
    Color::rgba(channel(rng), channel(rng), channel(rng), alpha)
}

fn quad(rng: &mut Rng) -> QuadRec {
    quad_on(rng, None)
}

/// A random quad, on `keep`'s row when given.
fn quad_on(rng: &mut Rng, keep: Option<u32>) -> QuadRec {
    let x = rng.unit() * WIDTH as f32 - 16.0;
    let y = rng.unit() * HEIGHT as f32 - 16.0;
    let rect = [
        x,
        y,
        x + 4.0 + rng.unit() * 40.0,
        y + 4.0 + rng.unit() * 30.0,
    ];
    let fill = if rng.below(2) == 0 {
        Paint::Literal(color(rng))
    } else {
        Paint::slot(rng.below(PALETTE as u64) as u16)
    };
    let row = rng.below(ROWS as u64) as u32;
    let row = RowIndex::new(keep.unwrap_or(row)).expect("small");
    let record = QuadRec::new(rect, fill, row);
    if rng.below(2) == 0 {
        record.with_common_flags(flags::SNAP)
    } else {
        record
    }
}

fn line(rng: &mut Rng) -> LineRec {
    line_on(rng, None)
}

/// A random line, on `keep`'s row when given.
fn line_on(rng: &mut Rng, keep: Option<u32>) -> LineRec {
    let point = |rng: &mut Rng| {
        [
            rng.unit() * (WIDTH as f32 + 16.0) - 8.0,
            rng.unit() * (HEIGHT as f32 + 16.0) - 8.0,
        ]
    };
    let a = point(rng);
    // A third horizontal or vertical, which snapping draws on pixels.
    let b = match rng.below(3) {
        0 => [point(rng)[0], a[1]],
        1 => [a[0], point(rng)[1]],
        _ => point(rng),
    };
    let width = 0.5 + rng.unit() * 6.0;
    let color = if rng.below(2) == 0 {
        Paint::Literal(color(rng))
    } else {
        Paint::slot(rng.below(PALETTE as u64) as u16)
    };
    let row = rng.below(ROWS as u64) as u32;
    let row = RowIndex::new(keep.unwrap_or(row)).expect("small");
    let cap = [LineCap::Butt, LineCap::Square, LineCap::Round][rng.below(3) as usize];
    let common = [0, flags::SNAP, flags::PIXEL_FIXED][rng.below(3) as usize];
    LineRec::new(a, b, width, color, row)
        .with_cap(cap)
        .with_dash(rng.below(4) as u8)
        .with_common_flags(common)
}

fn config() -> WindowConfig {
    WindowConfig {
        max_rows: ROWS as u32,
        ..common::small_config()
    }
}

#[test]
fn incremental_equals_fresh() {
    let shared = common::shared();
    let busy = common::busy_pipeline(&shared, 200);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut scene = Scene::new(&mut rng);
    let mut window = kui_render::WindowRenderer::new(&shared, config());
    let target = kui_render::RetainedTarget::new(&shared, WIDTH, HEIGHT);
    window.apply(&scene.full());
    window.render_full(&target);
    let mut delta = FrameDelta::new();
    let (mut staged_frames, mut checks) = (0u32, 0u32);
    for frame in 1..=FRAMES {
        delta.reset();
        if frame == FRAMES / 2 {
            // A FULL delta mid-run: the store starts over in place.
            delta = scene.full();
        } else {
            scene.edit(&mut rng, &mut delta);
        }
        if frame.is_multiple_of(10) {
            // Paced now and then: the GPU catches up and the frame writes in
            // place.
            while !window.poll_completion() {
                std::thread::yield_now();
            }
        }
        staged_frames += u32::from(!window.apply(&delta).in_place);
        // Back to back, with the GPU kept busy now and then, so that some
        // frames find the last one still running and stage their writes.
        if frame.is_multiple_of(3) {
            window.render_full_after(&target, |encoder| busy_pass(encoder, &busy, &target));
        } else {
            window.render_full(&target);
        }
        if frame.is_multiple_of(CHECK_EVERY) {
            let mut fresh = kui_render::WindowRenderer::new(&shared, config());
            let fresh_target = kui_render::RetainedTarget::new(&shared, WIDTH, HEIGHT);
            fresh.apply(&scene.full());
            fresh.render_full(&fresh_target);
            let expected = fresh_target.read_pixels(&shared);
            let pixels = target.read_pixels(&shared);
            assert_eq!(
                differing(&pixels, &expected),
                0,
                "frame {frame}: incremental and fresh differ"
            );
            assert!(pixels.chunks(4).any(|p| p != [0; 4]), "frame {frame} draws");
            checks += 1;
        }
    }
    let counters = window.counters();
    assert_eq!(checks, FRAMES / CHECK_EVERY);
    assert_eq!(counters.store.over_budget, 0, "the scene fits its slab");
    assert_eq!(counters.store.not_drawn, 0);
    assert_eq!(counters.row_errors, 0);
    assert!(
        counters.store.moves > 0 && counters.store.rewrites_in_place > 0,
        "rewrites both changed size class and kept their block: {:?}",
        counters.store
    );
    assert!(
        counters.store.rebuilds < u64::from(FRAMES) * 7 / 10,
        "many frames are steady"
    );
    // A frame that fails its check stages what it writes into blocks a
    // running frame may read, and writes fresh blocks in place; a removal
    // can drop its only write.
    let upload = counters.upload;
    assert!(
        upload.frames_staged > 1000,
        "the staged route ran: {upload:?}"
    );
    assert!(
        upload.frames_staged <= u64::from(staged_frames),
        "{upload:?}"
    );
    assert!(
        staged_frames <= FRAMES - FRAMES / 10 + 1,
        "the in-place route ran ({staged_frames} staged)"
    );
    assert!(upload.bytes_in_place > 0 && upload.bytes_staged > 0);
    assert!(
        upload.bytes_fresh > 0,
        "fresh blocks went in place: {upload:?}"
    );
    eprintln!(
        "incremental: {FRAMES} frames, {staged_frames} staged, {} waits, {} moves, {} rebuilds",
        upload.upload_waits, counters.store.moves, counters.store.rebuilds
    );
}

/// A segment of 2 quads and 6 lines on a window whose line slab retains 4
/// lines at first: the slab grows (counted) and every record draws, as on
/// a window whose slab held them from the start; nothing goes undrawn,
/// whether the transient region has room for the lines or not.
#[test]
fn a_kind_that_outgrows_its_slab_grows_it() {
    let shared = common::shared();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let quads: Vec<QuadRec> = (0..2).map(|_| quad(&mut rng)).collect();
    let lines: Vec<LineRec> = (0..6)
        .map(|i| {
            let y = 10.0 + i as f32 * 12.0;
            LineRec::new([4.0, y], [120.0, y], 4.0, Paint::slot(1), RowIndex::ZERO)
        })
        .collect();
    let frame = |max_lines, transient_records, with_lines: bool| {
        let mut scene = Scene::new(&mut Rng(1));
        scene.live.fill(false);
        scene.records[0] = vec![Records::Quads(quads.clone())];
        if with_lines {
            scene.records[0].push(Records::Lines(lines.clone()));
        }
        scene.live[0] = true;
        let config = WindowConfig {
            max_lines,
            transient_records,
            ..config()
        };
        let mut window = kui_render::WindowRenderer::new(&shared, config);
        let target = kui_render::RetainedTarget::new(&shared, WIDTH, HEIGHT);
        window.apply(&scene.full());
        window.render_full(&target);
        (target.read_pixels(&shared), window.counters().store)
    };
    let (grown, grown_store) = frame(4, 4, true);
    let (roomy, roomy_store) = frame(4, 64, true);
    let (alone, _) = frame(4, 4, false);
    let (fits, fits_store) = frame(64, 64, true);
    for (store, name) in [(grown_store, "grown"), (roomy_store, "roomy")] {
        assert_eq!(store.slab_grows, 1, "{name}: the line slab grew once");
        assert_eq!((store.not_drawn, store.over_budget), (0, 0), "{name}");
    }
    assert_eq!(
        (fits_store.slab_grows, fits_store.not_drawn),
        (0, 0),
        "the slab held the lines from the start"
    );
    assert_eq!(
        differing(&grown, &fits),
        0,
        "the grown slab draws every line"
    );
    assert_eq!(
        differing(&roomy, &fits),
        0,
        "and so it does with a big region"
    );
    // The positive control: the lines draw.
    assert!(differing(&fits, &alone) > 0, "the lines draw");
    assert!(alone.chunks(4).any(|p| p != [0; 4]), "the quads draw");
}

/// Records written before a slab grows are kept by its copy: a segment of
/// lines drawn on a slab that then grows for a second one draws as on a
/// window that held both from the start.
#[test]
fn a_grown_slab_keeps_the_records_it_held() {
    let shared = common::shared();
    let lines = |y0: f32| -> Vec<LineRec> {
        (0..6)
            .map(|i| {
                let y = y0 + i as f32 * 6.0;
                LineRec::new([4.0, y], [120.0, y], 3.0, Paint::slot(1), RowIndex::ZERO)
            })
            .collect()
    };
    let mut scene = Scene::new(&mut Rng(1));
    scene.live.fill(false);
    // Row 0 untransformed and opaque: both segments are on screen.
    scene.rows[0].affine = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];
    scene.rows[0].opacity = 1.0;
    scene.records[0] = vec![Records::Lines(lines(6.0))];
    scene.records[1] = vec![Records::Lines(lines(50.0))];
    scene.live[0] = true;
    let config = WindowConfig {
        max_lines: 8,
        transient_records: 4,
        ..config()
    };
    let mut window = kui_render::WindowRenderer::new(&shared, config);
    let target = kui_render::RetainedTarget::new(&shared, WIDTH, HEIGHT);
    window.apply(&scene.full());
    window.render_full(&target);
    assert_eq!(
        window.counters().store.slab_grows,
        0,
        "the first segment fits"
    );
    // The second segment finds no block: the slab grows on this frame.
    scene.live[1] = true;
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 1);
    window.apply(&delta);
    window.render_full(&target);
    let store = window.counters().store;
    assert_eq!((store.slab_grows, store.not_drawn), (1, 0));
    let mut fresh = kui_render::WindowRenderer::new(
        &shared,
        WindowConfig {
            max_lines: 64,
            ..config
        },
    );
    let fresh_target = kui_render::RetainedTarget::new(&shared, WIDTH, HEIGHT);
    fresh.apply(&scene.full());
    fresh.render_full(&fresh_target);
    assert_eq!(fresh.counters().store.slab_grows, 0);
    let expected = fresh_target.read_pixels(&shared);
    assert_eq!(
        differing(&target.read_pixels(&shared), &expected),
        0,
        "the first segment's lines survive the growth"
    );
    // The positive control: the second segment changes the picture.
    scene.live[1] = false;
    let mut first_only = kui_render::WindowRenderer::new(&shared, config);
    let first_target = kui_render::RetainedTarget::new(&shared, WIDTH, HEIGHT);
    first_only.apply(&scene.full());
    first_only.render_full(&first_target);
    assert!(differing(&first_target.read_pixels(&shared), &expected) > 0);
}
