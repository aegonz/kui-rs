//! Draw order: the layered order lists draw exactly what the per-run
//! reference draws, frame after frame of random edits; ordered draws equal
//! direct ones; a scroll or a theme change computes no footprint and no
//! layer; a clip never splits a draw; an effect ends the pass. Needs the
//! Metal adapter; never skipped.

mod common;

use common::{Rng, differing};
use kui_records::{
    DeltaFlags, EffectRec, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, PropId,
    QuadRec, Record, RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::{EncodeMode, FrameReport, RetainedTarget, WindowConfig, WindowRenderer};
use kui_types::Color;

const WIDTH: u32 = 160;
const HEIGHT: u32 = 120;
const PALETTE: usize = 8;

/// A stretch of one segment's records of one kind, or an effect.
#[derive(Clone)]
enum Stretch {
    Quads(Vec<QuadRec>),
    Lines(Vec<LineRec>),
    Effect(EffectRec),
}

/// The app's side: every segment, row and palette entry as it stands.
struct Scene {
    segments: Vec<Vec<Stretch>>,
    keys: Vec<u64>,
    generations: Vec<u32>,
    live: Vec<bool>,
    rows: Vec<RowLocal>,
    palette: Vec<PaletteEntry>,
    /// The last segments, the list: [`Scene::relist`] lays them out as
    /// flush rows.
    list: usize,
}

/// Row `index` as a parent; the scenes' indices are all small.
fn row(index: u32) -> Option<RowIndex> {
    RowIndex::new(index).ok()
}

/// Row 0 a root; 1 a scroll under 0 with a viewport; 2 a transform inside
/// the scroll; 3 an opacity under 0 (no container of its own); 4 a turned
/// root; 5 a scroll under 4 with a viewport; 6 an opacity inside 1.
fn mixed_rows() -> Vec<RowLocal> {
    let mut scroll = RowLocal::new(row(0), RowKind::Scroll).with_translation(0.0, -6.0);
    scroll.params = [10.0, 12.0, 110.0, 92.0];
    let content = RowLocal::new(row(1), RowKind::Affine).with_translation(4.0, 2.0);
    let mut faded = RowLocal::new(row(0), RowKind::Opacity);
    faded.opacity = 0.75;
    let turned = common::turned_row(1.0, 1.0, 30.0, 70.0, 10.0);
    let mut inner = RowLocal::new(row(4), RowKind::Scroll);
    inner.params = [0.0, 0.0, 60.0, 50.0];
    let mut in_scroll = RowLocal::new(row(1), RowKind::Opacity);
    in_scroll.opacity = 0.5;
    vec![
        common::root_row(1.0, 0.0, 0.0),
        scroll,
        content,
        faded,
        turned,
        inner,
        in_scroll,
    ]
}

fn color(rng: &mut Rng) -> Color {
    let channel = |rng: &mut Rng| rng.below(256) as u8;
    let alpha = [255, 160, 160, 96][rng.below(4) as usize];
    Color::rgba(channel(rng), channel(rng), channel(rng), alpha)
}

fn paint(rng: &mut Rng) -> Paint {
    if rng.below(2) == 0 {
        Paint::Literal(color(rng))
    } else {
        Paint::slot(rng.below(PALETTE as u64) as u16)
    }
}

fn quad(rng: &mut Rng, rows: u32, keep: Option<u32>) -> QuadRec {
    let x = rng.unit() * WIDTH as f32 - 10.0;
    let y = rng.unit() * HEIGHT as f32 - 10.0;
    let rect = [
        x,
        y,
        x + 6.0 + rng.unit() * 44.0,
        y + 6.0 + rng.unit() * 34.0,
    ];
    let fill = paint(rng);
    let random = rng.below(u64::from(rows)) as u32;
    let record = QuadRec::new(
        rect,
        fill,
        RowIndex::new(keep.unwrap_or(random)).expect("small"),
    );
    if rng.below(2) == 0 {
        record.with_common_flags(flags::SNAP)
    } else {
        record
    }
}

fn line(rng: &mut Rng, rows: u32, keep: Option<u32>) -> LineRec {
    let point = |rng: &mut Rng| {
        [
            rng.unit() * (WIDTH as f32 + 16.0) - 8.0,
            rng.unit() * (HEIGHT as f32 + 16.0) - 8.0,
        ]
    };
    let a = point(rng);
    let b = match rng.below(3) {
        0 => [point(rng)[0], a[1]],
        1 => [a[0], point(rng)[1]],
        _ => point(rng),
    };
    let width = 1.0 + rng.unit() * 6.0;
    let color = paint(rng);
    let random = rng.below(u64::from(rows)) as u32;
    let cap = [LineCap::Butt, LineCap::Square, LineCap::Round][rng.below(3) as usize];
    LineRec::new(
        a,
        b,
        width,
        color,
        RowIndex::new(keep.unwrap_or(random)).expect("small"),
    )
    .with_cap(cap)
    .with_dash(rng.below(4) as u8)
}

impl Stretch {
    /// `count` new records of a random kind; now and then an effect.
    fn new(rng: &mut Rng, rows: u32, count: usize) -> Self {
        match rng.below(48) {
            0 => {
                let rect = [0.0, 0.0, 8.0, 8.0];
                let row = RowIndex::new(rng.below(u64::from(rows)) as u32).expect("small");
                Self::Effect(EffectRec::new(rect, 0, 0, row))
            }
            1..=16 => Self::Lines((0..count).map(|_| line(rng, rows, None)).collect()),
            _ => Self::Quads((0..count).map(|_| quad(rng, rows, None)).collect()),
        }
    }

    /// New records of the same kind, count and rows: the same runs.
    fn repainted(&self, rng: &mut Rng, rows: u32) -> Self {
        match self {
            Self::Quads(quads) => Self::Quads(
                quads
                    .iter()
                    .map(|old| quad(rng, rows, Some(old.row())))
                    .collect(),
            ),
            Self::Lines(lines) => Self::Lines(
                lines
                    .iter()
                    .map(|old| line(rng, rows, Some(old.row())))
                    .collect(),
            ),
            Self::Effect(effect) => Self::Effect(*effect),
        }
    }

    /// A one-record stretch as an effect on its row, or an effect as one
    /// quad on its row; `None` for a longer stretch.
    fn toggled(&self, rng: &mut Rng, rows: u32) -> Option<Self> {
        let row = match self {
            Self::Quads(quads) if quads.len() == 1 => quads[0].row(),
            Self::Lines(lines) if lines.len() == 1 => lines[0].row(),
            Self::Effect(effect) => {
                return Some(Self::Quads(vec![quad(rng, rows, Some(effect.row()))]));
            }
            _ => return None,
        };
        let row = RowIndex::new(row).expect("small");
        Some(Self::Effect(EffectRec::new(
            [0.0, 0.0, 8.0, 8.0],
            0,
            0,
            row,
        )))
    }
}

impl Scene {
    fn new(rows: Vec<RowLocal>, segments: usize, rng: &mut Rng) -> Self {
        Self {
            segments: vec![Vec::new(); segments],
            keys: (0..segments as u64).collect(),
            generations: vec![0; segments],
            live: vec![false; segments],
            rows,
            palette: (0..PALETTE)
                .map(|_| PaletteEntry::from_color(color(rng)))
                .collect(),
            list: 0,
        }
    }

    /// The list's segments laid out again as flush rows on one random row,
    /// each sharing its top edge's value with the row above: a snapped
    /// background, a line and a snapped bordered quad over it (now and
    /// then the background and the border as one run, or a rounded
    /// border), with heights from under a pixel to many. The list's keys
    /// follow one another from a random start. Every list segment is
    /// written, and live.
    fn relist(&mut self, rng: &mut Rng, delta: &mut FrameDelta) {
        const HEIGHTS: [f32; 10] = [0.3, 0.6, 0.95, 1.0, 1.02, 1.5, 2.0, 3.7, 8.25, 12.0];
        let rows = self.row_count();
        let row = RowIndex::new(rng.below(u64::from(rows)) as u32).expect("small");
        let x0 = rng.unit() * 40.0 - 10.0;
        let x1 = x0 + 6.0 + rng.unit() * 120.0;
        let mut y = rng.unit() * 60.0 - 10.0;
        let base = rng.below(1000);
        let first = self.segments.len() - self.list;
        for (at, index) in (first..self.segments.len()).enumerate() {
            let height = HEIGHTS[rng.below(HEIGHTS.len() as u64) as usize];
            let next = y + height;
            let rect = [x0, y, x1, next];
            let background = QuadRec::new(rect, paint(rng), row).with_common_flags(flags::SNAP);
            let mut border = QuadRec::new(rect, Paint::Literal(Color::rgba(0, 0, 0, 0)), row)
                .with_border(
                    Paint::Literal(color(rng)),
                    [0.5, 1.0, 2.0][rng.below(3) as usize],
                )
                .with_common_flags(flags::SNAP);
            if rng.below(8) == 0 {
                border = border.with_radii([1.0; 4]);
            }
            let mid = (y + next) * 0.5;
            let line = LineRec::new([x0 + 2.0, mid], [x1 - 2.0, mid], 0.75, paint(rng), row)
                .with_cap(LineCap::Butt);
            self.segments[index] = if rng.below(4) == 0 {
                vec![
                    Stretch::Quads(vec![background, border]),
                    Stretch::Lines(vec![line]),
                ]
            } else {
                vec![
                    Stretch::Quads(vec![background]),
                    Stretch::Lines(vec![line]),
                    Stretch::Quads(vec![border]),
                ]
            };
            self.live[index] = true;
            self.keys[index] = base + at as u64;
            self.write(delta, index);
            y = next;
        }
    }

    fn row_count(&self) -> u32 {
        self.rows.len() as u32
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

    /// One to three stretches of a random kind each.
    fn reshape(&mut self, rng: &mut Rng, index: usize) {
        let rows = self.row_count();
        let stretches = 1 + rng.below(3) as usize;
        self.segments[index] = (0..stretches)
            .map(|_| {
                let count = 1 + rng.below(5) as usize;
                Stretch::new(rng, rows, count)
            })
            .collect();
    }

    fn repaint(&mut self, rng: &mut Rng, index: usize) {
        let rows = self.row_count();
        self.segments[index] = self.segments[index]
            .iter()
            .map(|stretch| stretch.repainted(rng, rows))
            .collect();
    }

    /// Turn segment `index`'s first one-record stretch into an effect on
    /// the same row, or its first effect into a quad: often the same runs
    /// on the same rows, one of them now a barrier or no longer one. A
    /// repaint when it has neither.
    fn toggle_effect(&mut self, rng: &mut Rng, index: usize) {
        let rows = self.row_count();
        for at in 0..self.segments[index].len() {
            if let Some(toggled) = self.segments[index][at].toggled(rng, rows) {
                self.segments[index][at] = toggled;
                return;
            }
        }
        self.repaint(rng, index);
    }

    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let mut segment = delta.begin_segment(self.header(index));
        for stretch in &self.segments[index] {
            match stretch {
                Stretch::Quads(quads) => segment.push(quads),
                Stretch::Lines(lines) => segment.push(lines),
                Stretch::Effect(effect) => segment.push(std::slice::from_ref(effect)),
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
        for index in (0..self.segments.len()).filter(|&i| self.live[i]) {
            self.write(&mut delta, index);
        }
        for index in 0..self.rows.len() {
            self.write_row(&mut delta, index);
        }
        delta.write_palette(0, &self.palette).expect("palette fits");
        delta
    }

    /// Move row `index`: a scroll's offset, a container's pan or scale, a
    /// viewport, a plain row's opacity and offset.
    fn move_row(&mut self, rng: &mut Rng, index: usize) {
        let row = &mut self.rows[index];
        match row.row_kind() {
            Some(RowKind::Scroll) => {
                if rng.below(4) == 0 {
                    let [x0, y0, _, _] = row.params;
                    row.params = [
                        x0,
                        y0,
                        x0 + 30.0 + rng.unit() * 80.0,
                        y0 + 30.0 + rng.unit() * 60.0,
                    ];
                } else {
                    row.affine[2] = [rng.unit() * 20.0 - 10.0, rng.unit() * 40.0 - 30.0];
                }
            }
            Some(RowKind::Affine) => {
                let scale = [1.0, 1.0, 0.5, 2.0][rng.below(4) as usize];
                let [[xx, xy], [yx, yy], _] = row.affine;
                let norm = (xx * xx + xy * xy).sqrt().max(1.0e-6);
                let fit = scale / norm;
                row.affine = [
                    [xx * fit, xy * fit],
                    [yx * fit, yy * fit],
                    [rng.unit() * 60.0 - 10.0, rng.unit() * 40.0 - 10.0],
                ];
            }
            _ => {
                row.opacity = [1.0, 0.75, 0.5][rng.below(3) as usize];
                row.affine[2] = [rng.unit() * 40.0 - 20.0, rng.unit() * 30.0 - 15.0];
            }
        }
    }

    /// One frame of random edits, applied here and recorded in `delta`.
    fn edit(&mut self, rng: &mut Rng, delta: &mut FrameDelta) {
        let segments = self.segments.len() as u64;
        for _ in 0..=rng.below(3) {
            let index = rng.below(segments) as usize;
            match rng.below(8) {
                0 => self.refill(rng, index),
                1 | 2 if self.live[index] => self.reshape(rng, index),
                3 if self.live[index] => self.toggle_effect(rng, index),
                _ if self.live[index] => self.repaint(rng, index),
                _ => self.refill(rng, index),
            }
            self.write(delta, index);
        }
        let index = rng.below(segments) as usize;
        match rng.below(16) {
            0 | 1 if self.live[index] => {
                delta.remove_segment(self.id(index));
                self.live[index] = false;
                self.generations[index] += 1;
            }
            2 | 3 if self.live[index] => {
                self.keys[index] = rng.below(1000);
                delta.set_order_key(self.id(index), self.keys[index]);
            }
            4..=7 => {
                let row = rng.below(u64::from(self.row_count())) as usize;
                self.move_row(rng, row);
                self.write_row(delta, row);
            }
            8 => {
                let slot = rng.below(PALETTE as u64) as usize;
                self.palette[slot] = PaletteEntry::from_color(color(rng));
                delta
                    .write_palette(slot as u16, &self.palette[slot..=slot])
                    .expect("fits");
            }
            9 | 10 if self.list > 0 => self.relist(rng, delta),
            _ => {}
        }
    }
}

fn config() -> WindowConfig {
    common::small_config()
}

/// A window in `mode`, with `config`, and its target.
fn new_window(config: WindowConfig, mode: EncodeMode) -> (WindowRenderer, RetainedTarget) {
    let shared = common::shared();
    let mut window = WindowRenderer::new(&shared, config);
    window.set_encode_mode(mode);
    (window, RetainedTarget::new(&shared, WIDTH, HEIGHT))
}

/// The pixels `delta` draws on a new window in `mode` with `config`, and
/// the frame's report.
fn drawn(delta: &FrameDelta, config: WindowConfig, mode: EncodeMode) -> (Vec<u8>, FrameReport) {
    let (mut window, target) = new_window(config, mode);
    window.apply(delta);
    let report = window.render_full(&target);
    (target.read_pixels(&common::shared()), report)
}

/// Frames of random edits drawn by the layered lists equal, pixel for
/// pixel, the per-run reference fed the same deltas: overlapping
/// translucent quads and lines of both kinds in nested containers, scrolls
/// with viewports, a turned container, effects, key edits and removals,
/// and a list of flush rows (laid out again now and then on another row,
/// at fractional offsets and scales), whose exact runs layer apart.
#[test]
fn layered_equals_per_run() {
    for seed in [0x5851_f42d_4c95_7f2d, 1, 2] {
        layered_equals_per_run_from(seed);
    }
}

fn layered_equals_per_run_from(seed: u64) {
    const FRAMES: u32 = 1000;
    let shared = common::shared();
    const LIST: usize = 12;
    let mut rng = Rng(seed);
    let mut scene = Scene::new(mixed_rows(), 40 + LIST, &mut rng);
    scene.list = LIST;
    for index in 0..scene.segments.len() {
        scene.refill(&mut rng, index);
    }
    scene.relist(&mut rng, &mut FrameDelta::new());
    let (mut layered, layered_target) = new_window(config(), EncodeMode::Layered);
    let (mut reference, reference_target) = new_window(config(), EncodeMode::PerRun);
    let mut delta = scene.full();
    let (mut draws, mut reference_draws, mut ordered, mut barriers) = (0u64, 0u64, 0u64, 0u64);
    for frame in 0..=FRAMES {
        if frame > 0 {
            delta.reset();
            scene.edit(&mut rng, &mut delta);
        }
        layered.apply(&delta);
        reference.apply(&delta);
        let report = layered.render_full(&layered_target);
        let reference_report = reference.render_full(&reference_target);
        let pixels = layered_target.read_pixels(&shared);
        let expected = reference_target.read_pixels(&shared);
        let differ = differing(&pixels, &expected);
        if differ > 0 {
            // Whether a new window, layered from scratch, differs too: the
            // layering itself, else what it cached.
            let (fresh, _) = drawn(&scene.full(), config(), EncodeMode::Layered);
            let first = pixels
                .chunks(4)
                .zip(expected.chunks(4))
                .position(|(a, b)| a != b)
                .map(|at| (at as u32 % WIDTH, at as u32 / WIDTH));
            panic!(
                "seed {seed:#x} frame {frame}: the layered lists and the per-run reference \
                 differ in {differ} pixels, the first at {first:?}; a new layered window \
                 differs in {}; {report:?}",
                differing(&fresh, &expected)
            );
        }
        assert!(pixels.chunks(4).any(|p| p != [0; 4]), "frame {frame} draws");
        assert_eq!(
            reference_report.ordered_instances, 0,
            "the reference draws directly"
        );
        assert_eq!(report.effect_barriers, reference_report.effect_barriers);
        draws += u64::from(report.draws);
        reference_draws += u64::from(reference_report.draws);
        ordered += u64::from(report.ordered_instances);
        barriers += u64::from(report.effect_barriers);
    }
    let counters = layered.counters();
    eprintln!(
        "layered: {FRAMES} frames, {draws} draws (reference {reference_draws}), {ordered} \
         ordered instances, {barriers} barriers, {:?}",
        counters.encode
    );
    assert!(ordered > 0 && barriers > 0, "the lists and barriers ran");
    // The per-run reference draws side-by-side runs of one pipeline as one
    // draw too, so the layered lists draw under four fifths of its draws
    // (under a third before the record merged them).
    assert!(
        draws * 5 < reference_draws * 4,
        "the layered lists draw fewer: {draws} against {reference_draws}"
    );
    assert_eq!(counters.encode.order_overflows, 0);
    assert_eq!(counters.store.not_drawn, 0);
}

/// Shared edges that land on a half device pixel: (scale, top, edge,
/// bottom) of two rows, in local units, at a translation that puts the
/// edge within a few ulps of 100.5 device pixels. At each, centre plus or
/// minus the half extent (the snap before each corner snapped on its own)
/// rounds the edge to 101 for the upper row and to 100 for the lower one at
/// one of the translations below, so both drew pixel row 100. The values
/// are exact f32s from a search that emulates the shader's f32 steps: a
/// neighbour a few ulps away can round both rows alike.
const HALF_PIXEL_EDGES: [(f32, f32, f32, f32); 4] = [
    (1.1, 30.55, 40.274_998, 49.324_997),
    (1.1, 33.3, 43.149_998, 57.074_997),
    (1.25, 24.8, 33.399_998, 62.324_997),
    (2.0, 73.55, 80.15, 108.700_005),
];

/// The translations that put `edge` at `scale` within `ULPS` ulps of 100.5.
fn half_pixel_shifts(scale: f32, edge: f32) -> impl Iterator<Item = f32> {
    ulps_around(100.5 - scale * edge)
}

/// `centre` and the f32s within 4 ulps of it.
fn ulps_around(centre: f32) -> impl Iterator<Item = f32> {
    const ULPS: i32 = 4;
    (-ULPS..=ULPS).map(move |ulps| f32::from_bits((centre.to_bits() as i32 + ulps) as u32))
}

/// The snap before each corner snapped on its own (`quad.wgsl`'s centre
/// plus or minus the half extent, in its f32 steps) of `[y0, y1]` under
/// `scale` and `dy`.
fn old_snap(scale: f32, dy: f32, y0: f32, y1: f32) -> (f32, f32) {
    let device = |y: f32| 0.0 * 0.0 + scale * y + dy;
    let centre = device((y0 + y1) * 0.5);
    let half = (y1 - y0) * 0.5 * scale;
    ((centre - half + 0.5).floor(), (centre + half + 0.5).floor())
}

/// Two flush rows of the list's shape on row 0: each a snapped opaque
/// background, a line and a snapped translucent border, the second's top
/// the first's bottom.
fn flush_segments([top, edge, bottom]: [f32; 3]) -> Vec<Vec<Stretch>> {
    let fills = [Color::rgb(30, 90, 200), Color::rgb(250, 200, 10)];
    let borders = [Color::rgba(200, 40, 40, 150), Color::rgba(40, 200, 90, 150)];
    let row = RowIndex::ZERO;
    [[top, edge], [edge, bottom]]
        .into_iter()
        .enumerate()
        .map(|(index, [y0, y1])| {
            let rect = [10.3, y0, 140.7, y1];
            let background = QuadRec::new(rect, Paint::Literal(fills[index]), row)
                .with_common_flags(flags::SNAP);
            let mid = (y0 + y1) * 0.5;
            let line = LineRec::new(
                [16.0, mid],
                [130.0, mid],
                1.0,
                Paint::Literal(Color::rgb(20, 20, 20)),
                row,
            )
            .with_cap(LineCap::Butt);
            let border = QuadRec::new(rect, Paint::Literal(Color::rgba(0, 0, 0, 0)), row)
                .with_border(Paint::Literal(borders[index]), 2.0)
                .with_common_flags(flags::SNAP);
            vec![
                Stretch::Quads(vec![background]),
                Stretch::Lines(vec![line]),
                Stretch::Quads(vec![border]),
            ]
        })
        .collect()
}

/// [`flush_segments`] on `root`, live, in a scene of two segments.
fn flush_scene(root: RowLocal, edges: [f32; 3]) -> Scene {
    let mut scene = Scene::new(vec![root], 2, &mut Rng(17));
    scene.segments = flush_segments(edges);
    scene.live.fill(true);
    scene
}

/// [`flush_segments`] on a root row at `scale`, shifted by `dy`, as a FULL
/// delta.
fn flush_pair(scale: f32, dy: f32, edges: [f32; 3]) -> FrameDelta {
    flush_scene(common::root_row(scale, 0.37, dy), edges).full()
}

/// `delta` applied to `window` and drawn: its draws match a new window's
/// for `scene` (the layering computed from nothing), and its pixels the
/// per-run reference's. The frame's draws.
fn checked(
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    scene: &Scene,
    delta: &FrameDelta,
    what: &str,
) -> u32 {
    window.apply(delta);
    let draws = window.render_full(target).draws;
    let (_, fresh) = drawn(&scene.full(), config(), EncodeMode::Layered);
    assert_eq!(draws, fresh.draws, "{what}: a new window's draws");
    let (expected, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
    let pixels = target.read_pixels(&common::shared());
    assert_eq!(differing(&pixels, &expected), 0, "{what}");
    draws
}

/// Two flush rows on a root row that turns off the axes and back, then
/// shrinks under a pixel a row and grows back: their runs stop being exact
/// and are layered again, then are exact again, though the row's turn
/// moves no footprint in its own units.
#[test]
fn a_row_that_turns_off_the_axes_layers_its_runs_again() {
    let row = |degrees: f32, scale: f32| common::turned_row(scale, scale, degrees, 20.0, 10.3);
    let mut scene = flush_scene(row(0.0, 1.0), [30.0, 42.5, 55.0]);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    let mut draws = vec![checked(
        &mut window,
        &target,
        &scene,
        &scene.full(),
        "on the axes",
    )];
    // 12.5 units at 0.07 is 0.875 px a row.
    for (degrees, scale) in [(12.0, 1.0), (0.0, 1.0), (0.0, 0.07), (0.0, 1.0)] {
        scene.rows[0] = row(degrees, scale);
        let mut delta = FrameDelta::new();
        scene.write_row(&mut delta, 0);
        let what = format!("turned {degrees} degrees at scale {scale}");
        draws.push(checked(&mut window, &target, &scene, &delta, &what));
    }
    // The positive control: on the axes the rows share layers; turned, or
    // under a pixel, they chain.
    assert_eq!(draws[0], 3);
    assert!(draws[1] > draws[0], "{draws:?}");
    assert_eq!(draws[2], draws[0], "{draws:?}");
    assert!(draws[3] > draws[0], "{draws:?}");
    assert_eq!(draws[4], draws[0], "{draws:?}");
}

/// The same turn in frames that also add or remove a third segment, a
/// quad clear of the rows and last in painter's order: such a frame is
/// structural, so every group is walked rather than the moved rows'
/// runs, and the walk takes the rows' runs, whose footprints did not
/// move, as seeds too.
#[test]
fn a_row_that_turns_in_a_structural_frame_layers_its_runs_again() {
    let row = |degrees: f32| common::turned_row(1.0, 1.0, degrees, 20.0, 10.3);
    let mut scene = Scene::new(vec![row(0.0)], 3, &mut Rng(17));
    let mut segments = flush_segments([30.0, 42.5, 55.0]);
    let clear = QuadRec::new(
        [100.0, 75.0, 110.0, 85.0],
        Paint::Literal(Color::rgb(90, 90, 90)),
        RowIndex::ZERO,
    );
    segments.push(vec![Stretch::Quads(vec![clear])]);
    scene.segments = segments;
    scene.live = vec![true, true, false];
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    let mut draws = vec![checked(
        &mut window,
        &target,
        &scene,
        &scene.full(),
        "on the axes",
    )];
    for degrees in [12.0, 0.0, 12.0, 0.0] {
        scene.rows[0] = row(degrees);
        let mut delta = FrameDelta::new();
        scene.write_row(&mut delta, 0);
        if scene.live[2] {
            delta.remove_segment(scene.id(2));
            scene.live[2] = false;
            scene.generations[2] += 1;
        } else {
            scene.live[2] = true;
            scene.write(&mut delta, 2);
        }
        let what = format!(
            "turned {degrees} degrees, the third segment live: {}",
            scene.live[2]
        );
        draws.push(checked(&mut window, &target, &scene, &delta, &what));
    }
    // The positive control: on the axes the rows share layers; turned,
    // they chain.
    assert_eq!(draws, [3, 5, 3, 5, 3]);
}

/// A background split in two along its box keeps its run's bounds, row,
/// kind, pad and flags, and is no longer one record: a run of two that is
/// not wide is not exact. Here the second row's background, 1.5 units
/// tall, becomes a 0.3-unit hairline and the rest; the hairline keeps
/// pixel row 40, which the first row's border draws too.
#[test]
fn a_quad_split_in_two_is_layered_again() {
    let mut scene = flush_scene(common::root_row(1.0, 0.0, 0.0), [30.0, 40.6, 42.1]);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    checked(&mut window, &target, &scene, &scene.full(), "one quad");
    let Stretch::Quads(background) = &mut scene.segments[1][0] else {
        unreachable!("the background comes first");
    };
    let (mut hair, mut rest) = (background[0], background[0]);
    hair.rect = [10.3, 40.6, 140.7, 40.9];
    rest.rect = [10.3, 40.9, 140.7, 42.1];
    *background = vec![hair, rest];
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 1);
    checked(&mut window, &target, &scene, &delta, "two records");
    let pixels = target.read_pixels(&common::shared());
    // The positive control: the hairline's pixel is shared, so the order
    // of the two rows shows.
    scene.keys.swap(0, 1);
    let (swapped, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
    assert!(
        differing(&pixels, &swapped) > 0,
        "the hairline's pixel is shared"
    );
}

/// The other way: a thin background of two records, which is not exact,
/// joined into one record, which is. The second row's background is a
/// strip 1.5 units tall along the row's top, against the first row's
/// border: as two records it is ordered after that border, as one it is
/// apart from it, and the layering changes.
#[test]
fn a_quad_joined_from_two_is_exact_again() {
    let mut scene = flush_scene(common::root_row(1.0, 0.0, 0.0), [30.0, 42.5, 55.0]);
    let Stretch::Quads(background) = &mut scene.segments[1][0] else {
        unreachable!("the background comes first");
    };
    let mut strip = background[0];
    strip.rect = [10.3, 42.5, 140.7, 44.0];
    let (mut upper, mut lower) = (strip, strip);
    upper.rect[3] = 43.25;
    lower.rect[1] = 43.25;
    *background = vec![upper, lower];
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    let split = checked(&mut window, &target, &scene, &scene.full(), "two records");
    let Stretch::Quads(background) = &mut scene.segments[1][0] else {
        unreachable!("the background comes first");
    };
    *background = vec![strip];
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 1);
    let joined = checked(&mut window, &target, &scene, &delta, "one record");
    // The positive control: the two layerings differ. Two of the split
    // layering's four draws lie side by side in one pipeline and the
    // record draws them as one, so it draws three.
    assert_eq!([split, joined], [3, 5]);
}

/// Exact runs on two rows are never apart, however their bounds touch in
/// their own units: row 1 is row 0 moved up 5 px, so its quad covers the
/// lower half of row 0's. Row 0's quad lies over a line, a layer up; row
/// 1's touches nothing else, and still draws over row 0's.
#[test]
fn runs_on_two_rows_are_never_apart() {
    let mut rng = Rng(23);
    let rows = vec![
        common::root_row(1.0, 0.0, 0.0),
        RowLocal::new(row(0), RowKind::Opacity).with_translation(0.0, -5.0),
    ];
    let mut scene = Scene::new(rows, 2, &mut rng);
    let quad = |rect, color, on: u32| {
        QuadRec::new(
            rect,
            Paint::Literal(color),
            RowIndex::new(on).expect("small"),
        )
        .with_common_flags(flags::SNAP)
    };
    scene.segments[0] = vec![
        Stretch::Lines(vec![LineRec::new(
            [16.0, 31.0],
            [130.0, 31.0],
            1.0,
            Paint::Literal(Color::rgb(20, 20, 20)),
            RowIndex::ZERO,
        )]),
        Stretch::Quads(vec![quad(
            [10.3, 30.0, 140.7, 40.0],
            Color::rgb(30, 90, 200),
            0,
        )]),
    ];
    scene.segments[1] = vec![Stretch::Quads(vec![quad(
        [10.3, 40.0, 140.7, 50.0],
        Color::rgb(250, 200, 10),
        1,
    )])];
    scene.live.fill(true);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    let pixels = {
        checked(&mut window, &target, &scene, &scene.full(), "two rows");
        target.read_pixels(&common::shared())
    };
    // The positive control: the quads overlap, so their order shows.
    scene.keys.swap(0, 1);
    let (swapped, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
    assert!(differing(&pixels, &swapped) > 0, "the quads overlap");
}

/// A snapped background that gains rounded corners keeps its bounds, row,
/// kind and pad, and loses only its run flags: it is exact no longer, and
/// is layered again over the border of the row above.
#[test]
fn a_quad_that_gains_radii_is_layered_again() {
    let mut scene = flush_scene(common::root_row(1.0, 0.0, 10.3), [30.0, 42.5, 55.0]);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    let before = checked(&mut window, &target, &scene, &scene.full(), "plain");
    let Stretch::Quads(background) = &mut scene.segments[1][0] else {
        unreachable!("the background comes first");
    };
    background[0] = background[0].with_radii([3.0; 4]);
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 1);
    let after = checked(&mut window, &target, &scene, &delta, "rounded");
    // The positive control: the rounded background is layered over the
    // border above it.
    assert_eq!(before, 3);
    assert!(after > before, "{before} {after}");
}

/// A run of quads one of which is a hairline is not exact: the hairline
/// keeps the pixel its centre lies in, which lies past the run's bounds,
/// in the next row's pixels. Here the first row's border run ends
/// with a hairline along its bottom edge, at device y 40.2 to 40.3: it
/// draws pixel row 40, which the second row's background, snapped from
/// 40.3, draws too.
#[test]
fn a_run_with_a_hairline_is_not_exact() {
    let mut scene = flush_scene(common::root_row(1.0, 0.0, 0.0), [30.0, 40.3, 55.0]);
    let hair = QuadRec::new(
        [10.3, 40.2, 140.7, 40.3],
        Paint::Literal(Color::rgb(240, 240, 240)),
        RowIndex::ZERO,
    )
    .with_common_flags(flags::SNAP);
    let Stretch::Quads(border) = &mut scene.segments[0][2] else {
        unreachable!("the border comes last");
    };
    border.push(hair);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    let pixels = {
        checked(&mut window, &target, &scene, &scene.full(), "a hairline");
        target.read_pixels(&common::shared())
    };
    // The positive control: the order of the two rows shows.
    scene.keys.swap(0, 1);
    let (swapped, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
    assert!(
        differing(&pixels, &swapped) > 0,
        "the hairline's pixel is shared"
    );
}

/// Translucent snapped quads on `root`, as a FULL delta: a segment for
/// each of `segments`, its rects one run.
fn snapped_quads(root: RowLocal, segments: &[&[[f32; 4]]]) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(PropId::new(0, 0).expect("row 0"), root);
    for (index, rects) in segments.iter().enumerate() {
        let header = SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("small"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: index as u64,
            clip_group: 0,
        };
        let quads: Vec<QuadRec> = rects
            .iter()
            .map(|&rect| {
                QuadRec::new(
                    rect,
                    Paint::Literal(Color::rgba(40, 120, 220, 140)),
                    RowIndex::ZERO,
                )
                .with_common_flags(flags::SNAP)
            })
            .collect();
        let mut segment = delta.begin_segment(header);
        segment.push(&quads);
        segment.finish();
    }
    delta
}

/// A root row at a scale, and the translation that puts a local y at a
/// device coordinate: (name, the row at scale `s` and translation `t`,
/// the `t` that puts local y `y` on `at`).
type EdgeRow = (
    &'static str,
    fn(f32, f32) -> RowLocal,
    fn(f32, f32, f32) -> f32,
);

/// Two snapped quads that share an edge share no pixel, wherever the edge
/// lands: drawn alone, no pixel is touched by both, at every shift that
/// puts the shared edge within a few ulps of a half device pixel (each
/// corner snaps on its own, so both quads compute the edge alike). Drawn
/// together, each pixel is one quad's alone. Under a scale, a scale through
/// the origin (local y up the device) and a quarter turn (local y along the
/// device's x); with every run drawn directly, every run through the order
/// list, and the upper quad's run (two records) drawn directly beside the
/// lower one's ordered.
#[test]
fn quads_that_share_an_edge_share_no_pixel() {
    let device = common::shared();
    let rows: [EdgeRow; 3] = [
        (
            "scaled",
            |s, t| common::root_row(s, 0.37, t),
            |s, y, at| at - s * y,
        ),
        (
            "flipped",
            |s, t| {
                RowLocal::new(None, RowKind::Affine).with_affine([
                    [-s, 0.0],
                    [0.0, -s],
                    [150.0 * s, t],
                ])
            },
            |s, y, at| at + s * y,
        ),
        (
            "turned",
            |s, t| common::quarter_turn_row(1, s, t, 0.0),
            |s, y, at| at + s * y,
        ),
    ];
    for (scale, top, edge, bottom) in HALF_PIXEL_EDGES {
        let (upper, lower) = ([10.3, top, 140.7, edge], [10.3, edge, 140.7, bottom]);
        // Beside the lower quad in local x: apart from it under any map.
        let beside = [0.0, top, 2.0, top + 2.0];
        let (single, pair, low) = ([upper], [upper, beside], [lower]);
        for (name, row, shift) in rows {
            for (direct_min, mixed) in [(1, false), (u32::MAX, false), (2, true)] {
                let first: &[[f32; 4]] = if mixed { &pair } else { &single };
                for t in ulps_around(shift(scale, edge, 100.5)) {
                    let what = format!("{name} at {scale}, shift {t}, direct_min {direct_min}");
                    let draw = |segments: &[&[[f32; 4]]]| {
                        let (mut window, target) = new_window(config(), EncodeMode::Layered);
                        window.set_direct_min(direct_min);
                        window.apply(&snapped_quads(row(scale, t), segments));
                        let report = window.render_full(&target);
                        (target.read_pixels(&device), report)
                    };
                    let ((a, _), (b, _)) = (draw(&[first]), draw(&[&low]));
                    let (both, report) = draw(&[first, &low]);
                    if mixed {
                        assert_eq!(report.ordered_instances, 1, "{what}: the lower one ordered");
                    }
                    let shared = a
                        .chunks(4)
                        .zip(b.chunks(4))
                        .filter(|(a, b)| a[3] > 0 && b[3] > 0)
                        .count();
                    assert_eq!(shared, 0, "{what}: pixels drawn by both");
                    let one = a
                        .chunks(4)
                        .zip(b.chunks(4))
                        .zip(both.chunks(4))
                        .all(|((a, b), both)| both == if a[3] > 0 { a } else { b });
                    assert!(one, "{what}: a pixel is not one quad's");
                    assert!(a.chunks(4).any(|p| p[3] > 0) && b.chunks(4).any(|p| p[3] > 0));
                }
            }
        }
    }
}

/// Two flush rows whose shared edge lies within a few ulps of a half
/// device pixel: the layered lists put the second row's runs in the first
/// row's layers (three draws, against five when touching rows chain), and
/// still draw the per-run reference's picture, because each corner snaps
/// on its own and both rows snap the edge alike. The positive
/// control: the old snap split each of these edges at some translation.
#[test]
fn a_shared_edge_on_a_half_pixel_is_drawn_once() {
    let shared = common::shared();
    for (scale, top, edge, bottom) in HALF_PIXEL_EDGES {
        let mut split = 0;
        for dy in half_pixel_shifts(scale, edge) {
            let (_, upper) = old_snap(scale, dy, top, edge);
            let (lower, _) = old_snap(scale, dy, edge, bottom);
            split += u32::from(upper > lower);
            let delta = flush_pair(scale, dy, [top, edge, bottom]);
            let (mut layered, layered_target) = new_window(config(), EncodeMode::Layered);
            let (mut reference, reference_target) = new_window(config(), EncodeMode::PerRun);
            layered.apply(&delta);
            reference.apply(&delta);
            let report = layered.render_full(&layered_target);
            let reference_report = reference.render_full(&reference_target);
            let (pixels, expected) = (
                layered_target.read_pixels(&shared),
                reference_target.read_pixels(&shared),
            );
            // The per-run reference draws two of its six runs, side by
            // side in one pipeline, as one draw.
            assert_eq!(
                (report.draws, reference_report.draws),
                (3, 5),
                "scale {scale} shift {dy}: the second row shares the first's layers"
            );
            assert_eq!(
                differing(&pixels, &expected),
                0,
                "scale {scale} shift {dy}: the edge at {edge} drew differently"
            );
        }
        assert!(
            split > 0,
            "scale {scale}: the old snap split the edge at {edge} at no shift"
        );
    }
}

/// One scene drawn three ways: every run through the order list
/// (`direct_min` past any run), every contiguous run directly at its block
/// (`direct_min` 1), and by the per-run reference. All three are equal,
/// and the order ring takes exactly 4 bytes an ordered instance.
#[test]
fn ordered_equals_direct() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut scene = Scene::new(mixed_rows(), 40, &mut rng);
    for index in 0..scene.segments.len() {
        scene.refill(&mut rng, index);
    }
    let full = scene.full();
    let with_direct_min = |direct_min: u32| {
        let (mut window, target) = new_window(config(), EncodeMode::Layered);
        window.set_direct_min(direct_min);
        window.apply(&full);
        let report = window.render_full(&target);
        (target.read_pixels(&common::shared()), report)
    };
    let (ordered, ordered_report) = with_direct_min(u32::MAX);
    let (direct, direct_report) = with_direct_min(1);
    let (reference, reference_report) = drawn(&full, config(), EncodeMode::PerRun);
    assert!(ordered.chunks(4).any(|p| p != [0; 4]), "the scene draws");
    assert_eq!(
        differing(&ordered, &reference),
        0,
        "ordered draws equal direct ones"
    );
    assert_eq!(
        differing(&direct, &reference),
        0,
        "direct units equal the reference"
    );
    // Every instance went through the order list, or none did.
    assert!(ordered_report.ordered_instances > 4);
    assert_eq!(ordered_report.ordered_instances, ordered_report.instances);
    assert_eq!(direct_report.ordered_instances, 0);
    assert_eq!(direct_report.instances, ordered_report.instances);
    assert_eq!(reference_report.instances, ordered_report.instances);
    assert_eq!(
        ordered_report.order_bytes,
        4 * u64::from(ordered_report.ordered_instances),
        "4 bytes an ordered instance"
    );
    assert_eq!(direct_report.order_bytes, 0);
}

/// The instances of [`past_the_ring`]'s scene.
const PAST_THE_RING: u32 = 270_000;

/// 270 segments of 1,000 quads on the root row, all ordered (each run is
/// shorter than `DIRECT_MIN`): 270,000 instances, past the order ring's
/// first region (256 Ki), and the window's capacities for them.
fn past_the_ring() -> (Scene, WindowConfig) {
    const SEGMENTS: usize = 270;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut scene = Scene::new(vec![common::root_row(1.0, 0.0, 0.0)], SEGMENTS, &mut rng);
    for index in 0..SEGMENTS {
        let quads = (0..PAST_THE_RING as usize / SEGMENTS)
            .map(|_| quad(&mut rng, 1, Some(0)))
            .collect();
        scene.segments[index] = vec![Stretch::Quads(quads)];
        scene.live[index] = true;
    }
    let config = WindowConfig {
        max_quads: 1 << 19,
        max_segments: 512,
        ..config()
    };
    (scene, config)
}

/// Lists past the most a ring region may hold draw run by run, merging
/// runs whose records follow each other, and draw what the per-run
/// reference draws (counted `order_overflows`). Lists between the last
/// power of two under that most and the most itself grow the ring to the
/// most rather than overflow.
#[test]
fn lists_past_the_most_the_ring_holds_draw_run_by_run() {
    let (scene, config) = past_the_ring();
    let (expected, _) = drawn(&scene.full(), config, EncodeMode::PerRun);
    let shared = common::shared();
    // A region may hold no more than its first 256 Ki.
    let (mut window, target) = new_window(config, EncodeMode::Layered);
    window.set_order_ring_most(0);
    window.apply(&scene.full());
    let report = window.render_full(&target);
    let encode = window.counters().encode;
    assert_eq!(
        (encode.ring_grows, encode.order_overflows),
        (0, 1),
        "{encode:?}"
    );
    assert_eq!((report.ordered_instances, report.order_bytes), (0, 0));
    assert_eq!(report.instances, PAST_THE_RING);
    assert!(report.draws <= 270, "{report:?}");
    let pixels = target.read_pixels(&shared);
    assert!(pixels.chunks(4).any(|p| p != [0; 4]), "the scene draws");
    assert_eq!(differing(&pixels, &expected), 0);
    // A region may hold 300,000: the lists' 270,000 fit, though the next
    // power of two (524,288) does not.
    let (mut window, target) = new_window(config, EncodeMode::Layered);
    window.set_order_ring_most(300_000);
    window.apply(&scene.full());
    let report = window.render_full(&target);
    let encode = window.counters().encode;
    assert_eq!(
        (encode.ring_grows, encode.order_overflows),
        (1, 0),
        "{encode:?}"
    );
    assert_eq!(report.ordered_instances, PAST_THE_RING);
    assert_eq!(differing(&target.read_pixels(&shared), &expected), 0);
}

/// Lists past the order ring's first region (256 Ki instances) grow the ring
/// on that frame, a transition frame, rather than drawing run by run: the
/// frame draws through the order list, with 4 bytes an ordered instance,
/// what the per-run reference draws. The next frame (a theme) keeps it.
#[test]
fn lists_past_the_ring_grow_it() {
    let (scene, config) = past_the_ring();
    let (mut window, target) = new_window(config, EncodeMode::Layered);
    window.apply(&scene.full());
    let report = window.render_full(&target);
    let encode = window.counters().encode;
    let instances = PAST_THE_RING;
    assert_eq!(
        (encode.ring_grows, encode.order_overflows),
        (1, 0),
        "{encode:?}"
    );
    assert_eq!(
        (report.ordered_instances, report.order_bytes),
        (instances, 4 * u64::from(instances)),
        "{report:?}"
    );
    assert!(report.draws < 4, "{report:?}");
    let pixels = target.read_pixels(&common::shared());
    let (expected, _) = drawn(&scene.full(), config, EncodeMode::PerRun);
    assert!(pixels.chunks(4).any(|p| p != [0; 4]), "the scene draws");
    assert_eq!(differing(&pixels, &expected), 0);
    let mut theme = FrameDelta::new();
    theme
        .write_palette(0, &[PaletteEntry::from_color(Color::rgb(9, 99, 199))])
        .expect("fits");
    window.apply(&theme);
    let report = window.render_full(&target);
    assert_eq!(window.counters().encode.ring_grows, 1);
    assert_eq!(report.ordered_instances, instances);
}

/// A scene of content in a scrolled viewport over and under content
/// outside it. Scrolling, and a palette-only (theme) frame, compute no
/// footprint and no layer and build no list, and draw what a new window
/// draws; rewriting a run's bounds (the positive control) does compute.
#[test]
fn scroll_keeps_layers_and_footprints() {
    let shared = common::shared();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut scene = Scene::new(mixed_rows(), 24, &mut rng);
    for index in 0..scene.segments.len() {
        scene.refill(&mut rng, index);
        // No effects: one epoch.
        scene.segments[index].retain(|stretch| !matches!(stretch, Stretch::Effect(_)));
    }
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    window.apply(&scene.full());
    let first = window.render_full(&target);
    assert!(first.lists_built && first.footprint_writes > 0 && first.layer_writes > 0);
    let check = |window: &mut WindowRenderer, scene: &Scene, what: &str| {
        let report = window.render_full(&target);
        let (expected, _) = drawn(&scene.full(), config(), EncodeMode::Layered);
        assert_eq!(
            differing(&target.read_pixels(&shared), &expected),
            0,
            "{what}: the window draws what a new one does"
        );
        report
    };
    for (scroll, offset) in [(1, [0.0, -37.5]), (5, [3.0, -12.0]), (1, [0.0, 4.0])] {
        scene.rows[scroll].affine[2] = offset;
        let mut delta = FrameDelta::new();
        scene.write_row(&mut delta, scroll);
        window.apply(&delta);
        let report = check(&mut window, &scene, "scroll");
        assert_eq!(
            (report.footprint_writes, report.layer_writes),
            (0, 0),
            "a scroll of row {scroll} computes nothing"
        );
        assert!(!report.lists_built && report.order_bytes == 0);
    }
    scene.palette[1] = PaletteEntry::from_color(Color::rgba(10, 200, 30, 160));
    let mut delta = FrameDelta::new();
    delta.write_palette(1, &scene.palette[1..=1]).expect("fits");
    window.apply(&delta);
    let report = check(&mut window, &scene, "theme");
    assert_eq!((report.footprint_writes, report.layer_writes), (0, 0));
    assert!(!report.lists_built && report.order_bytes == 0);
    // The positive control: a run's new bounds are a footprint and a layer.
    let index = (0..scene.segments.len())
        .find(|&i| matches!(scene.segments[i].first(), Some(Stretch::Quads(_))))
        .expect("a quad segment");
    scene.repaint(&mut rng, index);
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, index);
    window.apply(&delta);
    let report = check(&mut window, &scene, "rewrite");
    assert!(
        report.footprint_writes > 0 && report.layer_writes > 0,
        "a rewrite computes: {report:?}"
    );
}

/// Quads in three scrolled viewports and outside them draw in one draw:
/// clips are per instance. The viewports' edges lie on pixel edges: every
/// pixel outside a viewport draws nothing of its content, and every pixel
/// inside draws as it does with no viewport.
#[test]
fn a_clip_never_splits_a_draw() {
    let views = [
        [8.0, 8.0, 56.0, 50.0],
        [66.0, 8.0, 150.0, 40.0],
        [20.0, 64.0, 120.0, 110.0],
    ];
    let mut rows = vec![common::root_row(1.0, 0.0, 0.0)];
    for view in views {
        let mut scroll = RowLocal::new(row(0), RowKind::Scroll).with_translation(-3.0, -5.0);
        scroll.params = view;
        rows.push(scroll);
    }
    let mut rng = Rng(7);
    let mut scene = Scene::new(rows, 3, &mut rng);
    for (index, view) in views.iter().enumerate() {
        // Opaque quads that reach past their viewport, not overlapping
        // another viewport's.
        let [x0, y0, x1, y1] = *view;
        let quads = (0..4)
            .map(|i| {
                let dx = i as f32 * 9.0;
                let rect = [x0 - 6.0 + dx, y0 - 4.0, x0 + 14.0 + dx, y1 + 8.0];
                let fill = Paint::Literal(Color::rgb(40 + 50 * i as u8, 90, 200));
                QuadRec::new(rect, fill, RowIndex::new(index as u32 + 1).expect("small"))
            })
            .collect();
        let _ = x1;
        scene.segments[index] = vec![Stretch::Quads(quads)];
        scene.live[index] = true;
    }
    let (clipped, report) = drawn(&scene.full(), config(), EncodeMode::Layered);
    assert_eq!(report.draws, 1, "three clips, one draw");
    for row in &mut scene.rows[1..] {
        row.params = [0.0; 4];
    }
    let (open, open_report) = drawn(&scene.full(), config(), EncodeMode::Layered);
    assert_eq!(open_report.draws, 1);
    let (mut inside, mut outside) = (0, 0);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let at = ((y * WIDTH + x) * 4) as usize;
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let within = views
                .iter()
                .any(|&[x0, y0, x1, y1]| px > x0 && px < x1 && py > y0 && py < y1);
            if within {
                assert_eq!(clipped[at..at + 4], open[at..at + 4], "inside at {x}, {y}");
                inside += 1;
            } else {
                assert_eq!(clipped[at..at + 4], [0; 4], "outside at {x}, {y}");
                outside += 1;
            }
        }
    }
    // The positive control: the open content draws outside the viewports.
    assert!(differing(&clipped, &open) > 0, "the viewports clip");
    assert!(inside > 0 && outside > 0);
}

/// A quad under a row that shears, crossing its viewport's right edge:
/// every pixel outside the viewport draws nothing of it, and every pixel
/// inside draws as it does with no viewport. The first's strip reaches
/// 1 / sine further along its unit columns than across, so a clip test
/// from the unit columns' box alone would call it inside and skip the
/// clip. The second's columns meet at under 3 degrees, so its strip is the
/// cut box (quad.wgsl's `boxed`), clamped to the clip.
#[test]
fn a_sheared_quad_crossing_its_viewport_is_clipped() {
    let view = [40.0, 30.0, 140.0, 90.0];
    let mut scroll = RowLocal::new(row(0), RowKind::Scroll);
    scroll.params = view;
    let (sin, cos) = 30.0f32.to_radians().sin_cos();
    let sheared = [
        // x + 3 y: the rect spans 95.3 to 145.3 across.
        (
            [[1.0, 0.0], [3.0, 1.0], [95.3, 55.6]],
            [0.0, 0.0, 20.0, 10.0],
        ),
        // Turned 30 degrees and squashed to 0.02 down: a sliver under half
        // a pixel tall from about 128 to 153 across.
        (
            [[cos, 0.02 * sin], [-sin, 0.02 * cos], [135.4, 59.6]],
            [0.0, 0.0, 20.0, 15.0],
        ),
    ];
    for (affine, rect) in sheared {
        let under = RowLocal::new(row(1), RowKind::Affine).with_affine(affine);
        let rows = vec![common::root_row(1.0, 0.0, 0.0), scroll, under];
        let mut rng = Rng(11);
        let mut scene = Scene::new(rows, 1, &mut rng);
        let fill = Paint::Literal(Color::rgb(40, 90, 200));
        let quads =
            vec![QuadRec::new(rect, fill, RowIndex::new(2).expect("small")).with_radii([2.0; 4])];
        scene.segments[0] = vec![Stretch::Quads(quads)];
        scene.live[0] = true;
        let (clipped, _) = drawn(&scene.full(), config(), EncodeMode::Layered);
        scene.rows[1].params = [0.0; 4];
        let (open, _) = drawn(&scene.full(), config(), EncodeMode::Layered);
        let [x0, y0, x1, y1] = view;
        let mut outside_open = 0;
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let at = ((y * WIDTH + x) * 4) as usize;
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                if px > x0 && px < x1 && py > y0 && py < y1 {
                    assert_eq!(
                        clipped[at..at + 4],
                        open[at..at + 4],
                        "{affine:?}: inside at {x}, {y}"
                    );
                } else {
                    assert_eq!(
                        clipped[at..at + 4],
                        [0; 4],
                        "{affine:?}: outside at {x}, {y}"
                    );
                    outside_open += usize::from(open[at + 3] > 0);
                }
            }
        }
        // The positive control: unclipped, it draws past the viewport.
        assert!(
            outside_open > 0,
            "{affine:?}: the quad crosses the viewport"
        );
    }
}

/// An effect between two overlapping quads ends the pass: the second pass
/// loads the first's pixels, and the frame draws what the per-run
/// reference does. Without the effect, the two quads are one draw.
#[test]
fn an_effect_ends_the_pass_and_loads_the_target() {
    let mut rng = Rng(3);
    let mut scene = Scene::new(vec![common::root_row(1.0, 0.0, 0.0)], 3, &mut rng);
    let quad = |rect, color| {
        Stretch::Quads(vec![QuadRec::new(
            rect,
            Paint::Literal(color),
            RowIndex::ZERO,
        )])
    };
    scene.segments[0] = vec![quad(
        [10.0, 10.0, 90.0, 80.0],
        Color::rgba(200, 30, 30, 160),
    )];
    scene.segments[1] = vec![Stretch::Effect(EffectRec::new(
        [0.0, 0.0, 4.0, 4.0],
        0,
        0,
        RowIndex::ZERO,
    ))];
    scene.segments[2] = vec![quad(
        [50.0, 40.0, 140.0, 110.0],
        Color::rgba(30, 30, 200, 160),
    )];
    scene.live.fill(true);
    let full = scene.full();
    let (pixels, report) = drawn(&full, config(), EncodeMode::Layered);
    let (expected, _) = drawn(&full, config(), EncodeMode::PerRun);
    assert_eq!((report.effect_barriers, report.draws), (1, 2));
    assert_eq!(
        differing(&pixels, &expected),
        0,
        "the second pass loads the first"
    );
    // The positive control: with no effect, one draw, the same picture.
    scene.live[1] = false;
    let (merged, merged_report) = drawn(&scene.full(), config(), EncodeMode::Layered);
    assert_eq!((merged_report.effect_barriers, merged_report.draws), (0, 1));
    assert_eq!(differing(&merged, &expected), 0);
}

/// Draw `scene` on `window` after `delta`; the pixels, checked against
/// the per-run reference on a new window.
fn redraw(
    window: &mut WindowRenderer,
    target: &RetainedTarget,
    scene: &Scene,
    delta: &FrameDelta,
    what: &str,
) -> Vec<u8> {
    window.apply(delta);
    window.render_full(target);
    let pixels = target.read_pixels(&common::shared());
    let (expected, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
    assert_eq!(differing(&pixels, &expected), 0, "{what}");
    pixels
}

/// A run moved to another row with its segment's run count kept is
/// layered in its new container's group, and a group's later runs never
/// take offsets computed in another group that one segment opened.
#[test]
fn a_run_that_changes_container_is_layered_again() {
    let mut rng = Rng(11);
    let red = Paint::Literal(Color::rgba(220, 40, 40, 160));
    let blue = Paint::Literal(Color::rgba(40, 40, 220, 160));
    let on = |index: u32| RowIndex::new(index).expect("small");
    // Rows 0 and 1 sibling roots (each its own container), 1 moved right by
    // 40; row 2 an opacity under 1, in row 1's container.
    let rows = vec![
        common::root_row(1.0, 0.0, 0.0),
        common::root_row(1.0, 40.0, 0.0),
        RowLocal::new(row(1), RowKind::Opacity),
    ];
    let mut scene = Scene::new(rows, 2, &mut rng);
    // Segment 0: a line x on row 1 (device x 50..130 at y 30), a quad y,
    // a quad z on row 1 over the line, and three runs on row 1 apart from
    // everything. One segment opens two groups of row 1's container, x's
    // and z's; once they are one group, its single seed (y) is few enough
    // that only the marked entries are layered again.
    let segment0 = |y_row: u32| {
        vec![
            Stretch::Lines(vec![LineRec::new(
                [10.0, 30.0],
                [90.0, 30.0],
                8.0,
                red,
                on(1),
            )]),
            Stretch::Quads(vec![QuadRec::new(
                [4.0, 80.0, 30.0, 110.0],
                blue,
                on(y_row),
            )]),
            Stretch::Quads(vec![QuadRec::new([30.0, 20.0, 70.0, 44.0], blue, on(1))]),
            Stretch::Lines(vec![LineRec::new(
                [100.0, 100.0],
                [110.0, 100.0],
                2.0,
                red,
                on(1),
            )]),
            Stretch::Quads(vec![QuadRec::new(
                [-30.0, 100.0, -20.0, 110.0],
                blue,
                on(1),
            )]),
            Stretch::Lines(vec![LineRec::new(
                [-35.0, 60.0],
                [-25.0, 60.0],
                2.0,
                red,
                on(1),
            )]),
        ]
    };
    scene.segments[0] = segment0(0);
    scene.segments[1] = vec![Stretch::Quads(vec![QuadRec::new(
        [120.0, 60.0, 150.0, 100.0],
        red,
        on(0),
    )])];
    scene.live.fill(true);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    redraw(
        &mut window,
        &target,
        &scene,
        &scene.full(),
        "the first frame",
    );
    // y moves to row 2: segment 0 keeps three runs and is one group of row
    // 1's container, which x opens; z's offset over x is computed again.
    scene.segments[0] = segment0(2);
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 0);
    let moved = redraw(&mut window, &target, &scene, &delta, "y moved container");
    // The positive control: z under the line differs.
    scene.segments[0].swap(0, 2);
    let (swapped, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
    assert!(differing(&moved, &swapped) > 0, "the order shows");
    // The second scenario: a line moves from a row moved right by 80 to the
    // root row, at the same device place, under a later quad.
    let rows = vec![
        common::root_row(1.0, 0.0, 0.0),
        common::root_row(1.0, 80.0, 0.0),
    ];
    let mut scene = Scene::new(rows, 2, &mut rng);
    let line_on = |row: u32, dx: f32| {
        vec![Stretch::Lines(vec![LineRec::new(
            [20.0 - dx, 40.0],
            [60.0 - dx, 40.0],
            10.0,
            red,
            on(row),
        )])]
    };
    scene.segments[0] = line_on(1, 80.0);
    scene.segments[1] = vec![Stretch::Quads(vec![QuadRec::new(
        [10.0, 20.0, 50.0, 60.0],
        blue,
        on(0),
    )])];
    scene.live.fill(true);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    redraw(
        &mut window,
        &target,
        &scene,
        &scene.full(),
        "the line on row 1",
    );
    scene.segments[0] = line_on(0, 0.0);
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 0);
    redraw(
        &mut window,
        &target,
        &scene,
        &delta,
        "the line moved container",
    );
}

/// A quad rewritten as an effect barrier on the same row, its segment's
/// run count kept, leaves its group: the frame draws what the per-run
/// reference draws, with the barrier between the quads around it.
#[test]
fn a_run_that_becomes_an_effect_leaves_its_group() {
    kind_switch(false);
}

/// An effect barrier rewritten as a quad on the same row, its segment's
/// run count kept, joins a group.
#[test]
fn an_effect_that_becomes_a_quad_joins_a_group() {
    kind_switch(true);
}

/// Segments 0 and 2 overlapping translucent quads on the root row, and
/// between them segment 1 one quad (or, `effect_first`, an effect), then
/// rewritten as the other on the same row.
fn kind_switch(effect_first: bool) {
    let mut rng = Rng(5);
    let mut scene = Scene::new(vec![common::root_row(1.0, 0.0, 0.0)], 3, &mut rng);
    let quad = |rect, color| {
        Stretch::Quads(vec![QuadRec::new(
            rect,
            Paint::Literal(color),
            RowIndex::ZERO,
        )])
    };
    let effect = Stretch::Effect(EffectRec::new([0.0, 0.0, 8.0, 8.0], 0, 0, RowIndex::ZERO));
    let middle = quad([20.0, 20.0, 100.0, 90.0], Color::rgba(40, 200, 40, 160));
    scene.segments[0] = vec![quad(
        [10.0, 10.0, 90.0, 80.0],
        Color::rgba(200, 30, 30, 160),
    )];
    scene.segments[2] = vec![quad(
        [50.0, 40.0, 140.0, 110.0],
        Color::rgba(30, 30, 200, 160),
    )];
    let (first, then) = if effect_first {
        (effect, middle)
    } else {
        (middle, effect)
    };
    scene.segments[1] = vec![first];
    scene.live.fill(true);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    let before = redraw(
        &mut window,
        &target,
        &scene,
        &scene.full(),
        "the first frame",
    );
    let barriers = window.counters().encode.effect_barriers;
    scene.segments[1] = vec![then];
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 1);
    let after = redraw(&mut window, &target, &scene, &delta, "rewritten");
    let barrier = window.counters().encode.effect_barriers - barriers;
    assert_eq!(
        barrier,
        u64::from(!effect_first),
        "the rewritten frame's barriers"
    );
    // The positive control: the middle quad shows.
    assert!(differing(&before, &after) > 0);
}

/// A row moved with no run rewritten layers its runs again in their new
/// place: a line on row 1, earlier in painter's order, moves under a quad
/// on row 0. Row 1 is a plain row (an opacity, in row 0's container),
/// then a transform container of its own with no viewport.
#[test]
fn a_moved_row_layers_its_runs_again() {
    let red = Paint::Literal(Color::rgba(220, 40, 40, 255));
    let blue = Paint::Literal(Color::rgba(40, 40, 220, 255));
    for kind in [RowKind::Opacity, RowKind::Affine] {
        let moved = |dx: f32| {
            let parent = (kind == RowKind::Opacity).then_some(RowIndex::ZERO);
            RowLocal::new(parent, kind).with_translation(dx, 0.0)
        };
        let mut rng = Rng(13);
        let rows = vec![common::root_row(1.0, 0.0, 0.0), moved(0.0)];
        let mut scene = Scene::new(rows, 2, &mut rng);
        scene.segments[0] = vec![Stretch::Lines(vec![LineRec::new(
            [10.0, 50.0],
            [50.0, 50.0],
            12.0,
            red,
            RowIndex::new(1).expect("small"),
        )])];
        scene.segments[1] = vec![Stretch::Quads(vec![QuadRec::new(
            [90.0, 30.0, 140.0, 70.0],
            blue,
            RowIndex::ZERO,
        )])];
        scene.live.fill(true);
        let (mut window, target) = new_window(config(), EncodeMode::Layered);
        let before = redraw(&mut window, &target, &scene, &scene.full(), "apart");
        scene.rows[1] = moved(70.0);
        let mut delta = FrameDelta::new();
        scene.write_row(&mut delta, 1);
        let after = redraw(&mut window, &target, &scene, &delta, "moved under");
        // The positive controls: the move shows, and so does the order
        // where the line and the quad meet.
        assert!(differing(&before, &after) > 0, "{kind:?}");
        scene.keys.swap(0, 1);
        let (swapped, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
        assert!(differing(&after, &swapped) > 0, "{kind:?}");
    }
}

/// Frames drawn by the per-run reference leave the layering's caches
/// behind: back on the layered lists, a row moved meanwhile has its runs
/// layered in their new place. The row is a plain root row (in no
/// container) moved to the identity, under a later quad: as a new
/// layering first sees it, it never moved.
#[test]
fn layered_lists_after_reference_frames_layer_moved_rows() {
    let red = Paint::Literal(Color::rgba(220, 40, 40, 255));
    let blue = Paint::Literal(Color::rgba(40, 40, 220, 255));
    let moved = |dx: f32| RowLocal::new(None, RowKind::Opacity).with_translation(dx, 0.0);
    let mut rng = Rng(19);
    let rows = vec![common::root_row(1.0, 0.0, 0.0), moved(-70.0)];
    let mut scene = Scene::new(rows, 2, &mut rng);
    scene.segments[0] = vec![Stretch::Lines(vec![LineRec::new(
        [80.0, 50.0],
        [120.0, 50.0],
        12.0,
        red,
        RowIndex::new(1).expect("small"),
    )])];
    scene.segments[1] = vec![Stretch::Quads(vec![QuadRec::new(
        [90.0, 30.0, 140.0, 70.0],
        blue,
        RowIndex::ZERO,
    )])];
    scene.live.fill(true);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    redraw(&mut window, &target, &scene, &scene.full(), "apart");
    window.set_encode_mode(EncodeMode::PerRun);
    scene.rows[1] = moved(0.0);
    let mut delta = FrameDelta::new();
    scene.write_row(&mut delta, 1);
    redraw(&mut window, &target, &scene, &delta, "the reference");
    window.set_encode_mode(EncodeMode::Layered);
    redraw(
        &mut window,
        &target,
        &scene,
        &FrameDelta::new(),
        "layered again",
    );
}

/// A child group whose runs stack higher on a frame that changes no
/// structure lifts what lies over it in its parent: a scroll's quad, line
/// and quad, apart, then stacked, under a later line on the root row
/// that crosses the second quad.
#[test]
fn a_child_group_that_stacks_higher_lifts_its_parent() {
    let red = Paint::Literal(Color::rgba(220, 40, 40, 255));
    let blue = Paint::Literal(Color::rgba(40, 40, 220, 255));
    let green = Paint::Literal(Color::rgba(40, 200, 40, 255));
    let on = |index: u32| RowIndex::new(index).expect("small");
    let mut scroll = RowLocal::new(row(0), RowKind::Scroll);
    scroll.params = [0.0, 0.0, 150.0, 110.0];
    let mut rng = Rng(17);
    let mut scene = Scene::new(vec![common::root_row(1.0, 0.0, 0.0), scroll], 16, &mut rng);
    let child = |stacked: bool| {
        let (first, line, second) = if stacked {
            (
                [10.0, 10.0, 90.0, 90.0],
                ([20.0, 50.0], [80.0, 50.0]),
                [40.0, 30.0, 120.0, 70.0],
            )
        } else {
            (
                [10.0, 10.0, 40.0, 40.0],
                ([60.0, 20.0], [100.0, 20.0]),
                [110.0, 80.0, 140.0, 100.0],
            )
        };
        vec![
            Stretch::Quads(vec![QuadRec::new(first, blue, on(1))]),
            Stretch::Lines(vec![LineRec::new(line.0, line.1, 6.0, green, on(1))]),
            Stretch::Quads(vec![QuadRec::new(second, blue, on(1))]),
        ]
    };
    scene.segments[0] = child(false);
    scene.segments[1] = vec![Stretch::Lines(vec![LineRec::new(
        [100.0, 50.0],
        [150.0, 50.0],
        10.0,
        red,
        on(0),
    )])];
    // Fourteen small quads on the root row, apart from the rest, so that
    // one seed in the root's group is few enough to be layered alone.
    for index in 2..16 {
        let x = 2.0 + (index - 2) as f32 * 10.0;
        scene.segments[index] = vec![Stretch::Quads(vec![QuadRec::new(
            [x, 112.0, x + 4.0, 116.0],
            green,
            on(0),
        )])];
    }
    scene.keys = vec![1, 2];
    scene.keys.resize(16, 0);
    scene.live.fill(true);
    let (mut window, target) = new_window(config(), EncodeMode::Layered);
    redraw(&mut window, &target, &scene, &scene.full(), "apart");
    scene.segments[0] = child(true);
    let mut delta = FrameDelta::new();
    scene.write(&mut delta, 0);
    let stacked = redraw(&mut window, &target, &scene, &delta, "stacked");
    // The positive control: the red line under the scroll differs.
    scene.keys[1] = 0;
    let (under, _) = drawn(&scene.full(), config(), EncodeMode::PerRun);
    assert!(differing(&stacked, &under) > 0);
}
