//! Damage: a window drawn with `render` (only what changed since its last
//! picture is drawn again) holds, pixel for pixel, what a window redrawing
//! everything with `render_full` holds, after frame upon frame of random
//! edits; a frame that changes nothing submits nothing. Needs the Metal
//! adapter; never skipped.

mod common;

use common::{Rng, differing};
use kui_records::{
    DeltaFlags, EffectRec, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, PropId,
    QuadRec, RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::{EncodeMode, FrameReport, Outcome, RetainedTarget, WindowConfig, WindowRenderer};
use kui_types::Color;

/// Wide enough that a moved viewport (100 × 80) is under a fifth of it:
/// most frames' damage stays under half the target.
const WIDTH: u32 = 240;
const HEIGHT: u32 = 180;
const PALETTE: usize = 8;
/// Segments on random rows, then the grid's cells (row 7).
const SEGMENTS: usize = 40;
const GRID: usize = 24;
/// A direct unit's fewest records in these windows: a segment's run of
/// this many draws directly.
const DIRECT_MIN: u32 = 8;
/// The row that changes its parent and kind.
const ROVER: usize = 8;
/// The grid's container row.
const GRID_ROW: u32 = 7;

/// The clear colour: translucent, premultiplied, and no sRGB8 value, so a
/// fill that rounds it otherwise than the clear does shows.
const CLEAR: wgpu::Color = wgpu::Color {
    r: 0.0123,
    g: 0.2071,
    b: 0.0457,
    a: 0.6131,
};

/// A stretch of one segment's records of one kind, or an effect.
#[derive(Clone)]
enum Stretch {
    Quads(Vec<QuadRec>),
    Lines(Vec<LineRec>),
    Effect(EffectRec),
}

fn row(index: u32) -> Option<RowIndex> {
    RowIndex::new(index).ok()
}

fn row_index(index: u32) -> RowIndex {
    RowIndex::new(index).expect("small")
}

/// Row 0 a root; 1 a scroll under 0 with a viewport; 2 a transform inside
/// the scroll; 3 an opacity under 0; 4 a turned root; 5 a scroll under 4
/// with a viewport; 6 an opacity inside 1; 7 the grid's container under 0;
/// 8 the rover, a plain row inside 2 that changes its parent and kind.
fn rows() -> Vec<RowLocal> {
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
    let grid = RowLocal::new(row(0), RowKind::Affine).with_translation(96.0, 64.0);
    let rover = RowLocal::new(row(2), RowKind::Opacity).with_translation(3.0, 1.0);
    vec![
        common::root_row(1.0, 0.0, 0.0),
        scroll,
        content,
        faded,
        turned,
        inner,
        in_scroll,
        grid,
        rover,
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

/// Where a stretch's records lie: near a point, as a widget's do, or now
/// and then anywhere on (or just off) the target.
#[derive(Clone, Copy)]
struct Place {
    at: [f32; 2],
    spread: [f32; 2],
}

impl Place {
    fn new(rng: &mut Rng) -> Self {
        if rng.below(4) == 0 {
            Self {
                at: [-10.0, -10.0],
                spread: [WIDTH as f32 + 10.0, HEIGHT as f32 + 10.0],
            }
        } else {
            Self {
                at: [
                    rng.unit() * WIDTH as f32 - 20.0,
                    rng.unit() * HEIGHT as f32 - 20.0,
                ],
                spread: [40.0, 30.0],
            }
        }
    }

    fn point(&self, rng: &mut Rng) -> [f32; 2] {
        [
            self.at[0] + rng.unit() * self.spread[0],
            self.at[1] + rng.unit() * self.spread[1],
        ]
    }
}

/// A small quad at `place`.
fn quad(rng: &mut Rng, row: u32, place: Place) -> QuadRec {
    let [x, y] = place.point(rng);
    let rect = [
        x,
        y,
        x + 2.0 + rng.unit() * 18.0,
        y + 2.0 + rng.unit() * 14.0,
    ];
    let mut record = QuadRec::new(rect, paint(rng), row_index(row));
    if rng.below(4) == 0 {
        record = record.with_radii([2.0; 4]);
    }
    if rng.below(2) == 0 {
        record.with_common_flags(flags::SNAP)
    } else {
        record
    }
}

/// A short line from `place`.
fn line(rng: &mut Rng, row: u32, place: Place) -> LineRec {
    let a = place.point(rng);
    let b = [
        a[0] + rng.unit() * 30.0 - 15.0,
        a[1] + rng.unit() * 30.0 - 15.0,
    ];
    let cap = [LineCap::Butt, LineCap::Square, LineCap::Round][rng.below(3) as usize];
    LineRec::new(a, b, 0.5 + rng.unit() * 4.0, paint(rng), row_index(row))
        .with_cap(cap)
        .with_dash(rng.below(4) as u8)
}

/// A random row for a stretch: any but the grid's.
fn any_row(rng: &mut Rng) -> u32 {
    [0, 1, 2, 3, 4, 5, 6, 8][rng.below(8) as usize]
}

impl Stretch {
    /// Records of a random kind on one random row: now and then an effect,
    /// now and then a run long enough to draw directly.
    fn new(rng: &mut Rng) -> Self {
        let row = any_row(rng);
        let place = Place::new(rng);
        let count = if rng.below(8) == 0 {
            DIRECT_MIN as usize + rng.below(6) as usize
        } else {
            1 + rng.below(4) as usize
        };
        match rng.below(40) {
            0 => Self::Effect(EffectRec::new([0.0, 0.0, 8.0, 8.0], 0, 0, row_index(row))),
            1..=14 => Self::Lines((0..count).map(|_| line(rng, row, place)).collect()),
            _ => Self::Quads((0..count).map(|_| quad(rng, row, place)).collect()),
        }
    }

    /// The same kind, count and rows with new paint: the same shape.
    fn repainted(&self, rng: &mut Rng) -> Self {
        match self {
            Self::Quads(quads) => {
                Self::Quads(quads.iter().map(|q| q.with_fill(paint(rng))).collect())
            }
            Self::Lines(lines) => {
                Self::Lines(lines.iter().map(|l| l.with_color(paint(rng))).collect())
            }
            Self::Effect(effect) => Self::Effect(*effect),
        }
    }
}

/// The app's side: every segment, row and palette entry as it stands.
struct Scene {
    segments: Vec<Vec<Stretch>>,
    keys: Vec<u64>,
    generations: Vec<u32>,
    live: Vec<bool>,
    rows: Vec<RowLocal>,
    palette: Vec<PaletteEntry>,
}

impl Scene {
    fn new(rng: &mut Rng) -> Self {
        let count = SEGMENTS + GRID;
        let mut scene = Self {
            segments: vec![Vec::new(); count],
            keys: (0..count as u64).collect(),
            generations: vec![0; count],
            live: vec![true; count],
            rows: rows(),
            palette: (0..PALETTE)
                .map(|_| PaletteEntry::from_color(color(rng)))
                .collect(),
        };
        for index in 0..SEGMENTS {
            scene.refill(rng, index);
        }
        for cell in 0..GRID {
            scene.segments[SEGMENTS + cell] = Self::cell(rng, cell);
            scene.keys[SEGMENTS + cell] = 2000 + cell as u64;
        }
        scene
    }

    /// Grid cell `cell`: a 7-unit quad on a 6 × 4 grid of 8-unit cells, in
    /// the grid container, crossed by a line 4 device pixels wide (its
    /// half-width is in its pad, which a zoom of the container resizes).
    fn cell(rng: &mut Rng, cell: usize) -> Vec<Stretch> {
        let (x, y) = ((cell % 6) as f32 * 8.0, (cell / 6) as f32 * 8.0);
        let quad = QuadRec::new([x, y, x + 7.0, y + 7.0], paint(rng), row_index(GRID_ROW));
        let line = LineRec::new(
            [x, y + 3.5],
            [x + 7.0, y + 3.5],
            4.0,
            paint(rng),
            row_index(GRID_ROW),
        )
        .with_cap(LineCap::Butt)
        .with_common_flags(flags::PIXEL_FIXED);
        vec![Stretch::Quads(vec![quad]), Stretch::Lines(vec![line])]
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

    fn refill(&mut self, rng: &mut Rng, index: usize) {
        self.segments[index] = (0..=rng.below(3)).map(|_| Stretch::new(rng)).collect();
        self.keys[index] = rng.below(1000);
        self.live[index] = true;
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

    /// Move row `index`: a scroll's offset or viewport, a container's pan,
    /// an opacity row's opacity and offset.
    fn move_row(&mut self, rng: &mut Rng, index: usize) {
        let row = &mut self.rows[index];
        match row.row_kind() {
            Some(RowKind::Scroll) if rng.below(3) == 0 => {
                let [x0, y0, _, _] = row.params;
                row.params = [
                    x0,
                    y0,
                    x0 + 20.0 + rng.unit() * 80.0,
                    y0 + 20.0 + rng.unit() * 60.0,
                ];
            }
            Some(RowKind::Scroll) => {
                row.affine[2] = [rng.unit() * 6.0 - 3.0, rng.unit() * 16.0 - 12.0];
            }
            Some(RowKind::Affine) => {
                let [x, y] = row.affine[2];
                row.affine[2] = [x + rng.unit() * 4.0 - 2.0, y + rng.unit() * 4.0 - 2.0];
            }
            _ => {
                row.opacity = [1.0, 0.75, 0.5][rng.below(3) as usize];
                row.affine[2] = [rng.unit() * 6.0 - 3.0, rng.unit() * 6.0 - 3.0];
            }
        }
    }

    /// Zoom the grid's container to a scale of 0.5 to 2 about a random
    /// point of the target (often outside the grid), its offset kept on
    /// the target.
    fn zoom_grid(&mut self, rng: &mut Rng) {
        let grid = &mut self.rows[GRID_ROW as usize];
        let [[scale, _], _, [x, y]] = grid.affine;
        let to = 0.5 + rng.unit() * 1.5;
        let by = to / scale;
        let [ax, ay] = [rng.unit() * WIDTH as f32, rng.unit() * HEIGHT as f32];
        let [x, y] = [
            (ax + by * (x - ax)).clamp(-20.0, WIDTH as f32 - 20.0),
            (ay + by * (y - ay)).clamp(-20.0, HEIGHT as f32 - 20.0),
        ];
        grid.affine = [[to, 0.0], [0.0, to], [x, y]];
    }

    /// One frame's random edits into `delta`; what it was, for the tally.
    fn edit(&mut self, rng: &mut Rng, delta: &mut FrameDelta) -> Op {
        let index = rng.below(SEGMENTS as u64) as usize;
        let op = match rng.below(1000) {
            0..=1 => Op::Full,
            2..=5 => Op::Palette,
            6..=99 => Op::Idle,
            100..=349 => Op::Repaint,
            350..=449 => Op::Reshape,
            450..=519 => Op::Refill,
            520..=579 => Op::Remove,
            580..=649 => Op::Reorder,
            650..=769 => Op::MoveRow,
            770..=799 => Op::Rover,
            800..=899 => Op::Cell,
            900..=924 => Op::MoveGrid,
            925..=949 => Op::ZoomGrid,
            _ => Op::MoveAndReshape,
        };
        match op {
            Op::Full => {
                *delta = self.full();
            }
            Op::Palette => {
                let slot = rng.below(PALETTE as u64) as usize;
                self.palette[slot] = PaletteEntry::from_color(color(rng));
                delta
                    .write_palette(slot as u16, &self.palette[slot..=slot])
                    .expect("fits");
            }
            Op::Idle => {}
            Op::Repaint if self.live[index] => {
                self.segments[index] = self.segments[index]
                    .iter()
                    .map(|stretch| stretch.repainted(rng))
                    .collect();
                self.write(delta, index);
            }
            Op::Reshape | Op::Refill | Op::Repaint => {
                let key = self.keys[index];
                self.refill(rng, index);
                if op != Op::Refill {
                    self.keys[index] = key;
                }
                self.write(delta, index);
            }
            Op::Remove if self.live[index] => {
                delta.remove_segment(self.id(index));
                self.live[index] = false;
                self.generations[index] += 1;
            }
            Op::Reorder if self.live[index] => {
                self.keys[index] = rng.below(1000);
                delta.set_order_key(self.id(index), self.keys[index]);
            }
            Op::Remove | Op::Reorder => {}
            Op::MoveRow => {
                let at = [1, 2, 3, 5, 6][rng.below(5) as usize];
                self.move_row(rng, at);
                self.write_row(delta, at);
            }
            Op::Rover => {
                let rover = &mut self.rows[ROVER];
                let parent = [0, 2, GRID_ROW][rng.below(3) as usize];
                let kind = [RowKind::Opacity, RowKind::Affine][rng.below(2) as usize];
                let mut moved = RowLocal::new(row(parent), kind).with_affine(rover.affine);
                moved.opacity = rover.opacity;
                *rover = moved;
                self.write_row(delta, ROVER);
            }
            Op::Cell => {
                let cell = rng.below(GRID as u64) as usize;
                self.segments[SEGMENTS + cell] = Self::cell(rng, cell);
                self.write(delta, SEGMENTS + cell);
            }
            Op::MoveGrid => {
                self.move_row(rng, GRID_ROW as usize);
                self.write_row(delta, GRID_ROW as usize);
            }
            Op::ZoomGrid => {
                self.zoom_grid(rng);
                self.write_row(delta, GRID_ROW as usize);
            }
            Op::MoveAndReshape => {
                let at = [2, 5, ROVER][rng.below(3) as usize];
                self.move_row(rng, at);
                self.write_row(delta, at);
                let key = self.keys[index];
                self.refill(rng, index);
                self.keys[index] = key;
                self.write(delta, index);
            }
        }
        op
    }
}

/// What a frame's edit was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Full,
    Palette,
    Idle,
    Repaint,
    Reshape,
    Refill,
    Remove,
    Reorder,
    MoveRow,
    Rover,
    Cell,
    MoveGrid,
    ZoomGrid,
    MoveAndReshape,
}

fn config(clear: wgpu::Color) -> WindowConfig {
    WindowConfig {
        clear,
        ..common::small_config()
    }
}

fn window(clear: wgpu::Color) -> WindowRenderer {
    let mut window = WindowRenderer::new(&common::shared(), config(clear));
    window.set_direct_min(DIRECT_MIN);
    window
}

fn target() -> RetainedTarget {
    RetainedTarget::new(&common::shared(), WIDTH, HEIGHT)
}

/// The frames `damage_equals_full_redraw` runs: 10,000, or
/// `KUI_DAMAGE_FRAMES` (the release run's evidence takes 100,000).
fn frames() -> u32 {
    std::env::var("KUI_DAMAGE_FRAMES")
        .ok()
        .and_then(|frames| frames.parse().ok())
        .unwrap_or(10_000)
}

/// Frames of random edits: window A draws each with `render`, window B
/// applies the same deltas and redraws everything with `render_full` every
/// 1 to 8 frames, when the two targets must hold the same bytes. The ops:
/// segments repainted (same shape), reshaped, refilled, removed and
/// reordered; scrolls, viewport boxes, pans and opacities; a row that
/// changes its parent and kind; a container of 24 cells (each a quad and a
/// line of a device width) ticked, moved (its hull) and zoomed about a
/// point (zoomed in, its runs: the hull's pads would fall short); moves
/// and reshapes in one frame; effect barriers with
/// translucent runs after them; runs that draw directly; two applies per
/// render now and then; idle frames (nothing submitted); now and then a
/// second target (redrawn whole); frames staged behind a busy GPU; and,
/// rarely, a palette write or a FULL delta (full damage).
#[test]
fn damage_equals_full_redraw() {
    for seed in [0x9e37_79b9_7f4a_7c15, 3] {
        damage_equals_full_redraw_from(seed, frames() / 2);
    }
}

fn damage_equals_full_redraw_from(seed: u64, frames: u32) {
    let shared = common::shared();
    let mut rng = Rng(seed);
    let mut scene = Scene::new(&mut rng);
    let (mut damaged, mut reference) = (window(CLEAR), window(CLEAR));
    let (target_a, target_b, second) = (target(), target(), target());
    let busy = common::busy_pipeline(&shared, 1000);
    let busy_target = target();
    let full = scene.full();
    damaged.apply(&full);
    reference.apply(&full);
    assert_eq!(
        damaged.render(&target_a).outcome,
        Outcome::Full,
        "the first frame"
    );
    let mut next_check = 1 + rng.below(8);
    let mut tally = std::collections::BTreeMap::<String, u64>::new();
    let mut delta = FrameDelta::new();
    let mut second_delta = FrameDelta::new();
    let (mut checks, mut idle_identical, mut idle_frames) = (0u64, 0u64, 0u64);
    // Checked every frame with `KUI_DAMAGE_EVERY` set (to find a failure's
    // first frame); the frames' edits stay the same.
    let every = std::env::var_os("KUI_DAMAGE_EVERY").is_some();
    let mut history = Vec::new();
    for frame in 1..=frames {
        delta.reset();
        let op = scene.edit(&mut rng, &mut delta);
        damaged.apply(&delta);
        reference.apply(&delta);
        let mut ops = vec![op];
        if rng.below(8) == 0 {
            // Two applies before the render.
            second_delta.reset();
            ops.push(scene.edit(&mut rng, &mut second_delta));
            damaged.apply(&second_delta);
            reference.apply(&second_delta);
        }
        if rng.below(16) == 0 {
            // Keep the GPU busy behind this frame: the next one stages.
            let mut encoder = shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            common::busy_pass(&mut encoder, &busy, &busy_target);
            shared.submit(encoder.finish());
        }
        if rng.below(200) == 0 {
            // A frame into another target: redrawn whole, and so is the next
            // into the first.
            assert_eq!(damaged.render(&second).outcome, Outcome::Full);
            assert_eq!(damaged.render(&target_a).outcome, Outcome::Full);
        } else {
            let report = damaged.render(&target_a);
            if every {
                history.push(format!(
                    "{frame} {ops:?} {:?} {:?}",
                    report.outcome,
                    damaged.damage_rects()
                ));
            }
            let name = match report.outcome {
                Outcome::Full => "full",
                Outcome::Damaged(_) => "damaged",
                Outcome::IdenticalComposite => "identical",
            };
            *tally.entry(name.to_owned()).or_default() += 1;
            if ops == [Op::Idle] {
                idle_frames += 1;
                idle_identical += u64::from(report.outcome == Outcome::IdenticalComposite);
            }
            if matches!(op, Op::Full | Op::Palette) {
                assert_eq!(report.outcome, Outcome::Full, "{op:?} damages everything");
            }
        }
        let due = u64::from(frame) == next_check;
        if due {
            next_check += 1 + rng.below(8);
        }
        if due || every {
            checks += 1;
            reference.render_full(&target_b);
            let pixels = target_a.read_pixels(&shared);
            let expected = target_b.read_pixels(&shared);
            let differ = differing(&pixels, &expected);
            if differ > 0 {
                let first = pixels
                    .chunks(4)
                    .zip(expected.chunks(4))
                    .position(|(a, b)| a != b)
                    .map(|at| (at as u32 % WIDTH, at as u32 / WIDTH));
                let at = history.len().saturating_sub(4);
                panic!(
                    "seed {seed:#x} frame {frame} ({ops:?}): the damaged window differs from the \
                     full redraw in {differ} pixels, the first at {first:?}; last rects {:?}; \
                     the last frames {:#?}",
                    damaged.damage_rects(),
                    &history[at..]
                );
            }
        }
    }
    let counters = damaged.counters();
    let stats = counters.damage;
    eprintln!(
        "damage seed {seed:#x}: {frames} frames, {checks} checks, {tally:?}, {stats:?}, \
         {} effect barriers, {} frames staged",
        counters.encode.effect_barriers, counters.upload.frames_staged
    );
    assert_eq!(idle_identical, idle_frames, "an idle frame submits nothing");
    // The scene keeps the test on the damage path: at least 3 frames in 5
    // drawn in rects, fewer than 1 in 5 redrawn whole (2026-11-21: about
    // 64 % and 12 %).
    assert!(
        stats.partial_frames * 5 >= u64::from(frames) * 3,
        "most frames draw damaged rects only: {stats:?}"
    );
    assert!(
        stats.full_frames * 5 < u64::from(frames),
        "few frames are redrawn whole: {stats:?}"
    );
    assert!(stats.identical_frames > 0 && counters.encode.effect_barriers > 0);
    // Read back every frame, the GPU never runs behind.
    assert!(
        every || counters.upload.frames_staged > 0,
        "some frames staged"
    );
}

/// The comparison sees the clear colour: a window clearing to a colour a
/// shade off (an sRGB8 step) differs from the reference, so a fill that
/// rounds the clear colour otherwise than the clear does could not pass.
#[test]
fn a_shade_off_clear_differs() {
    let shared = common::shared();
    let shade = wgpu::Color {
        g: CLEAR.g + 1.5 / 255.0,
        ..CLEAR
    };
    let [exact, off] = [CLEAR, shade].map(|clear| {
        let mut window = window(clear);
        let target = target();
        window.apply(&one_quad(0, [20.0, 20.0, 60.0, 50.0]));
        window.render(&target);
        target.read_pixels(&shared)
    });
    assert!(differing(&exact, &off) > 0);
}

/// The root row and segment `index` as one opaque quad at `rect`, key
/// `index`.
fn one_quad(index: u32, rect: [f32; 4]) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    write_quad(&mut delta, index, rect, Color::rgba(200, 40, 90, 255));
    delta
}

/// Segment `index` (generation 0) as one quad at `rect` in `color`.
fn write_quad(delta: &mut FrameDelta, index: u32, rect: [f32; 4], color: Color) {
    write_quads(
        delta,
        index,
        &[QuadRec::new(rect, Paint::Literal(color), RowIndex::ZERO)],
    );
}

/// Segment `index` (generation 0, key `index`) holding `quads`.
fn write_quads(delta: &mut FrameDelta, index: u32, quads: &[QuadRec]) {
    let mut segment = delta.begin_segment(header(index));
    segment.push(quads);
    segment.finish();
}

/// Segment `index` (generation 0, key `index`) holding `lines`.
fn write_lines(delta: &mut FrameDelta, index: u32, lines: &[LineRec]) {
    let mut segment = delta.begin_segment(header(index));
    segment.push(lines);
    segment.finish();
}

fn header(index: u32) -> SegmentHeader {
    SegmentHeader {
        id: segment_id(index),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    }
}

fn segment_id(index: u32) -> SegmentId {
    SegmentId::new(index, 0).expect("small")
}

/// Rows `0..rows.len()`.
fn write_rows(delta: &mut FrameDelta, rows: &[RowLocal]) {
    for (index, local) in rows.iter().enumerate() {
        delta.write_row(PropId::new(index as u32, 0).expect("small"), *local);
    }
}

/// A rect's fill writes what the clear writes: a quad removed leaves its
/// rect as bare as a full redraw's clear leaves it.
#[test]
fn a_fill_writes_the_clear_colour() {
    let shared = common::shared();
    let (mut damaged, mut reference) = (window(CLEAR), window(CLEAR));
    let (a, b) = (target(), target());
    damaged.apply(&one_quad(0, [20.0, 20.0, 60.0, 50.0]));
    damaged.render(&a);
    let mut delta = FrameDelta::new();
    delta.remove_segment(SegmentId::new(0, 0).expect("small"));
    damaged.apply(&delta);
    let report = damaged.render(&a);
    assert_eq!(report.outcome, Outcome::Damaged(1), "{report:?}");
    assert_eq!(report.draws, 1, "the fill alone");
    let mut empty = FrameDelta::new();
    empty.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    reference.apply(&empty);
    reference.render_full(&b);
    assert_eq!(
        differing(&a.read_pixels(&shared), &b.read_pixels(&shared)),
        0
    );
}

/// An idle frame acquires nothing: after a drawn frame, a frame with no
/// change, and one whose only change is off the target, submit nothing and
/// take no frame number; no staged copy goes out.
#[test]
fn idle_acquires_nothing() {
    let shared = common::shared();
    let mut window = window(CLEAR);
    let (target, reference_target) = (target(), target());
    let mut delta = one_quad(0, [20.0, 20.0, 60.0, 50.0]);
    write_quad(
        &mut delta,
        1,
        [40.0, 30.0, 90.0, 70.0],
        Color::rgba(20, 90, 200, 160),
    );
    window.apply(&delta);
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let settle = |window: &mut WindowRenderer| {
        while !window.poll_completion() {
            std::thread::yield_now();
        }
    };
    settle(&mut window);
    let first = window.counters();
    let report = window.render(&target);
    assert_eq!(report.outcome, Outcome::IdenticalComposite);
    assert_eq!((report.frame, report.draws), (0, 0));
    // Moved far off the target: its old box is damaged.
    let off = [500.0, 500.0, 510.0, 510.0];
    delta.reset();
    write_quad(&mut delta, 0, off, Color::rgba(1, 2, 3, 255));
    window.apply(&delta);
    assert_eq!(window.render(&target).outcome, Outcome::Damaged(1));
    settle(&mut window);
    let drawn = window.counters();
    // Repainted off the target: nothing to damage.
    delta.reset();
    write_quad(&mut delta, 0, off, Color::rgba(9, 9, 9, 255));
    window.apply(&delta);
    let idle = window.render(&target);
    assert_eq!(idle.outcome, Outcome::IdenticalComposite, "{idle:?}");
    let after = window.counters();
    assert_eq!(first.frames + 1, drawn.frames);
    assert_eq!(after.frames, drawn.frames, "no frame submitted");
    assert_eq!(after.upload.staged_copies, drawn.upload.staged_copies);
    assert_eq!(after.damage.identical_frames, 2);
    assert_eq!(after.damage.copies_alone, 0);
    // And the picture is the full redraw's.
    let mut reference = self::window(CLEAR);
    let mut whole = one_quad(0, off);
    write_quad(
        &mut whole,
        1,
        [40.0, 30.0, 90.0, 70.0],
        Color::rgba(20, 90, 200, 160),
    );
    reference.apply(&whole);
    reference.render_full(&reference_target);
    let pixels = target.read_pixels(&shared);
    assert_eq!(
        differing(&pixels, &reference_target.read_pixels(&shared)),
        0
    );
}

/// Full damage where the picture cannot be damaged from: another target,
/// a frame of `render_full` in between, a palette write.
#[test]
fn a_picture_it_did_not_leave_is_redrawn_whole() {
    let mut rng = Rng(5);
    let scene = Scene::new(&mut rng);
    let mut window = window(CLEAR);
    let (a, b) = (target(), target());
    window.apply(&scene.full());
    assert_eq!(window.render(&a).outcome, Outcome::Full);
    assert_eq!(window.render(&a).outcome, Outcome::IdenticalComposite);
    assert_eq!(window.render(&b).outcome, Outcome::Full, "another target");
    assert_eq!(
        window.render(&a).outcome,
        Outcome::Full,
        "back to the first"
    );
    window.render_full(&a);
    assert_eq!(
        window.render(&a).outcome,
        Outcome::Full,
        "after render_full"
    );
    let mut delta = FrameDelta::new();
    delta.write_palette(0, &scene.palette[..1]).expect("fits");
    window.apply(&delta);
    assert_eq!(window.render(&a).outcome, Outcome::Full, "a palette write");
    assert_eq!(window.counters().damage.full_frames, 5);
}

/// A frame whose damage lists pass their area is redrawn whole, counted.
#[test]
fn a_damage_area_overflow_redraws_whole() {
    let shared = common::shared();
    let mut rng = Rng(13);
    let mut scene = Scene::new(&mut rng);
    let (mut damaged, mut reference) = (window(CLEAR), window(CLEAR));
    damaged.set_damage_room(8);
    let (a, b) = (target(), target());
    let full = scene.full();
    damaged.apply(&full);
    reference.apply(&full);
    damaged.render(&a);
    let mut overflowed = 0;
    let mut delta = FrameDelta::new();
    for _ in 0..200 {
        delta.reset();
        scene.edit(&mut rng, &mut delta);
        damaged.apply(&delta);
        reference.apply(&delta);
        damaged.render(&a);
        overflowed = damaged.counters().damage.overflows;
    }
    reference.render_full(&b);
    assert_eq!(
        differing(&a.read_pixels(&shared), &b.read_pixels(&shared)),
        0
    );
    assert!(overflowed > 0, "the small area overflowed");
}

/// Two windows fed the same deltas: one drawn with `render`, the reference
/// redrawn whole with `render_full` when the two are compared.
struct Pair {
    damaged: WindowRenderer,
    reference: WindowRenderer,
    a: RetainedTarget,
    b: RetainedTarget,
}

impl Pair {
    fn new(config: WindowConfig) -> Self {
        let shared = common::shared();
        Self {
            damaged: WindowRenderer::new(&shared, config),
            reference: WindowRenderer::new(&shared, config),
            a: target(),
            b: target(),
        }
    }

    fn apply(&mut self, delta: &FrameDelta) {
        self.damaged.apply(delta);
        self.reference.apply(delta);
    }

    fn render(&mut self) -> FrameReport {
        self.damaged.render(&self.a)
    }

    /// The pixels in which the damaged picture differs from a full redraw.
    fn differing(&mut self) -> usize {
        let shared = common::shared();
        self.reference.render_full(&self.b);
        differing(&self.a.read_pixels(&shared), &self.b.read_pixels(&shared))
    }

    /// Apply `delta` and render: drawn in rects, holding every pixel of
    /// `held` (a box that must be drawn again), and equal to a full redraw.
    fn damaged_holding(&mut self, delta: &FrameDelta, held: [u32; 4], what: &str) {
        self.apply(delta);
        let report = self.render();
        assert!(
            matches!(report.outcome, Outcome::Damaged(_)),
            "{what}: {report:?}"
        );
        let rects = self.damaged.damage_rects();
        assert!(
            holds_every_pixel(rects, held),
            "{what}: the rects {rects:?} miss part of {held:?}"
        );
        assert_eq!(self.differing(), 0, "{what}");
    }
}

/// Whether the disjoint `rects` hold every pixel of `b`.
fn holds_every_pixel(rects: &[[u32; 4]], b: [u32; 4]) -> bool {
    let inside: u64 = rects
        .iter()
        .map(|r| {
            let w = r[2].min(b[2]).saturating_sub(r[0].max(b[0]));
            let h = r[3].min(b[3]).saturating_sub(r[1].max(b[1]));
            u64::from(w) * u64::from(h)
        })
        .sum();
    inside == u64::from(b[2] - b[0]) * u64::from(b[3] - b[1])
}

const RED: Color = Color::rgba(200, 40, 90, 255);
const BLUE: Color = Color::rgba(20, 90, 200, 160);

/// Row 0 the root; 1 a scroll under it whose viewport is (10, 10) to
/// (110, 90); 2 a plain row under the root.
fn viewport_rows() -> [RowLocal; 3] {
    let mut scroll = RowLocal::new(row(0), RowKind::Scroll);
    scroll.params = [10.0, 10.0, 110.0, 90.0];
    [
        common::root_row(1.0, 0.0, 0.0),
        scroll,
        RowLocal::new(row(0), RowKind::Opacity),
    ]
}

fn literal(rect: [f32; 4], color: Color, row: u32) -> QuadRec {
    QuadRec::new(rect, Paint::Literal(color), row_index(row))
}

/// A segment removed in the frame its row moves 50 px is cleared where it
/// was drawn: its old box is taken under the row's old map.
#[test]
fn a_segment_removed_as_its_row_moves_is_cleared_where_it_was() {
    let mut pair = Pair::new(config(CLEAR));
    let plain = |dx| RowLocal::new(row(0), RowKind::Opacity).with_translation(dx, 20.0);
    let mut delta = FrameDelta::new();
    write_rows(&mut delta, &[common::root_row(1.0, 0.0, 0.0), plain(20.0)]);
    write_quads(&mut delta, 0, &[literal([0.0, 0.0, 30.0, 20.0], RED, 1)]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), plain(70.0));
    delta.remove_segment(segment_id(0));
    pair.damaged_holding(&delta, [20, 20, 50, 40], "moved and removed");
}

/// A segment removed as its clip changes is cleared where it was drawn:
/// its old box is cut to the row's old clip, not its new one. Its row
/// moved under a viewport that does not hold it; then a viewport shrunk
/// off a segment removed in the same frame.
#[test]
fn a_segment_removed_as_its_clip_changes_is_cleared_where_it_was() {
    let rows = viewport_rows();
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = FrameDelta::new();
    write_rows(&mut delta, &rows);
    write_quads(
        &mut delta,
        0,
        &[literal([150.0, 100.0, 180.0, 130.0], RED, 2)],
    );
    write_quads(&mut delta, 1, &[literal([20.0, 20.0, 60.0, 50.0], BLUE, 1)]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    delta.write_row(
        PropId::new(2, 0).expect("small"),
        RowLocal::new(row(1), RowKind::Opacity),
    );
    delta.remove_segment(segment_id(0));
    pair.damaged_holding(&delta, [150, 100, 180, 130], "reparented and removed");

    let mut pair = Pair::new(config(CLEAR));
    delta.reset();
    write_rows(&mut delta, &rows[..2]);
    write_quads(&mut delta, 0, &[literal([80.0, 20.0, 100.0, 40.0], RED, 1)]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    let mut shrunk = rows[1];
    shrunk.params = [10.0, 10.0, 50.0, 90.0];
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), shrunk);
    delta.remove_segment(segment_id(0));
    pair.damaged_holding(&delta, [80, 20, 100, 40], "shrunk off and removed");
}

/// A row moved under a viewport that scrolls in the same frame is cleared
/// where it was drawn, outside the viewport: the viewport's boxes hold its
/// new clip, not its old one, so they do not hold the row.
#[test]
fn a_row_moved_into_a_scrolling_viewport_is_cleared_where_it_was() {
    let rows = viewport_rows();
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = FrameDelta::new();
    write_rows(&mut delta, &rows);
    write_quads(
        &mut delta,
        0,
        &[literal([150.0, 100.0, 180.0, 130.0], RED, 2)],
    );
    write_quads(&mut delta, 1, &[literal([20.0, 20.0, 60.0, 50.0], BLUE, 1)]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    delta.write_row(
        PropId::new(1, 0).expect("small"),
        rows[1].with_translation(0.0, -6.0),
    );
    delta.write_row(
        PropId::new(2, 0).expect("small"),
        RowLocal::new(row(1), RowKind::Opacity),
    );
    pair.damaged_holding(&delta, [150, 100, 180, 130], "moved into a scroll");
}

/// A container of more than 16 entries zoomed in 2x about a point outside
/// them is cleared to the edge of its old picture. Its lines are 8 device
/// pixels wide: their half-width is in their pads, which, sized at the
/// container's new pixel, would fall short of the old picture under the
/// old map, so its groups' hulls cannot stand for its runs. Zoomed out
/// again (the hulls), the picture is a full redraw's too.
#[test]
fn a_container_zoomed_in_is_cleared_to_its_old_pads() {
    let mut pair = Pair::new(config(CLEAR));
    let container = |scale: f32, [x, y]: [f32; 2]| {
        RowLocal::new(row(0), RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [x, y]])
    };
    let (at, anchor) = ([100.0, 60.0], [40.0f32, 30.0f32]);
    let mut delta = FrameDelta::new();
    write_rows(
        &mut delta,
        &[common::root_row(1.0, 0.0, 0.0), container(1.0, at)],
    );
    for index in 0..20 {
        let y = 2.0 * index as f32;
        let line = LineRec::new([0.0, y], [30.0, y], 8.0, Paint::Literal(BLUE), row_index(1))
            .with_cap(LineCap::Butt)
            .with_common_flags(flags::PIXEL_FIXED);
        write_lines(&mut delta, index, &[line]);
    }
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    let zoomed = [0, 1].map(|axis| anchor[axis] + 2.0 * (at[axis] - anchor[axis]));
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), container(2.0, zoomed));
    // The old picture: the lines' ends, 4 px of half-width and 1 of
    // anti-aliasing past them across, 1 along.
    pair.damaged_holding(&delta, [99, 55, 131, 103], "zoomed in");
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), container(1.0, at));
    pair.damaged_holding(&delta, [99, 55, 131, 103], "zoomed out");
}

/// A frame opens no pass past the last epoch it draws in: a quad repainted
/// before an effect barrier is drawn in one pass, with no barrier; one
/// after it takes the second pass.
#[test]
fn a_damaged_frame_stops_at_its_last_drawn_epoch() {
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = one_quad(0, [20.0, 20.0, 60.0, 50.0]);
    let mut effect = delta.begin_segment(header(1));
    effect.push(&[EffectRec::new([0.0, 0.0, 8.0, 8.0], 0, 0, RowIndex::ZERO)]);
    effect.finish();
    write_quad(&mut delta, 2, [150.0, 100.0, 190.0, 130.0], BLUE);
    pair.apply(&delta);
    assert!(pair.render().effect_barriers > 0);
    for (index, rect, barriers) in [
        (0, [20.0, 20.0, 60.0, 50.0], 0),
        (2, [150.0, 100.0, 190.0, 130.0], 1),
    ] {
        delta.reset();
        write_quad(&mut delta, index, rect, Color::rgba(90, 200, 40, 200));
        pair.apply(&delta);
        let report = pair.render();
        assert!(matches!(report.outcome, Outcome::Damaged(_)), "{report:?}");
        assert_eq!(report.effect_barriers, barriers, "segment {index}");
        assert_eq!(pair.differing(), 0);
    }
}

/// The linear value of sRGB-encoded `s`.
fn linear(s: f64) -> f64 {
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// The linear value whose sRGB encoding lies halfway between the 8-bit
/// steps `k` and `k + 1` (`k` below 255), by the formula: where a clear
/// and a fill that start from different values could round apart.
fn srgb_boundary(k: u32) -> f64 {
    linear((f64::from(k % 255) + 0.5) / 255.0)
}

/// A rect's fill writes what the clear writes, for every clear colour:
/// each channel at its 255 sRGB8 midpoints (as f64, which no f32 holds),
/// alpha at its own, and random colours. Each window clears its target,
/// then fills the part a removed quad held; every pixel must hold the same
/// bytes. (On Metal it holds with the clear colour unrounded too: the
/// rounding to f32 at window creation is a guard, not a fix this GPU
/// needs.)
#[test]
fn a_fill_matches_the_clear_at_the_rounding_midpoints() {
    let shared = common::shared();
    let mut rng = Rng(29);
    let mut clears: Vec<wgpu::Color> = (0..255)
        .map(|k| wgpu::Color {
            r: srgb_boundary(k),
            g: srgb_boundary(k + 85),
            b: srgb_boundary(k + 170),
            a: (f64::from(k) + 0.5) / 255.0,
        })
        .collect();
    let mut channel = || f64::from(rng.unit());
    clears.extend((0..64).map(|_| wgpu::Color {
        r: channel(),
        g: channel(),
        b: channel(),
        a: channel(),
    }));
    let mut apart = Vec::new();
    for clear in clears {
        let mut window = WindowRenderer::new(&shared, config(clear));
        let target = RetainedTarget::new(&shared, 32, 8);
        window.apply(&one_quad(0, [0.0, 0.0, 12.0, 8.0]));
        assert_eq!(window.render(&target).outcome, Outcome::Full);
        let mut delta = FrameDelta::new();
        delta.remove_segment(segment_id(0));
        window.apply(&delta);
        let report = window.render(&target);
        assert!(matches!(report.outcome, Outcome::Damaged(_)), "{report:?}");
        let pixels = target.read_pixels(&shared);
        let cleared = &pixels[pixels.len() - 4..];
        if pixels.chunks(4).any(|pixel| pixel != cleared) {
            apart.push(clear);
        }
    }
    assert!(
        apart.is_empty(),
        "{} clear colours fill otherwise than they clear, such as {:?}",
        apart.len(),
        &apart[..apart.len().min(4)]
    );
    // The control: the sweep's values lie at the GPU's own rounding
    // boundaries, so a clear a 20th of a step below one stores another
    // byte than one above it. Measured 2026-11-21 on the M4 Pro: 202 of the
    // 255 steps; below about step 78 the GPU's conversion strays from the
    // formula by more than that (within its tolerance), so not all do.
    let mut flipped = 0;
    for k in 0..255u32 {
        let [below, above] = [-0.05, 0.05].map(|by| {
            let clear = wgpu::Color {
                g: linear((f64::from(k) + 0.5 + by) / 255.0),
                ..wgpu::Color::BLACK
            };
            let mut window = WindowRenderer::new(&shared, config(clear));
            let target = RetainedTarget::new(&shared, 4, 4);
            window.render(&target);
            target.read_pixels(&shared)[..4].to_vec()
        });
        flipped += u32::from(below != above);
    }
    assert!(
        flipped >= 190,
        "{flipped} of 255 steps flip at the sweep's values"
    );
}

/// A window with room for the reservations' tests: 2048 segments, 64 rows.
fn roomy() -> WindowConfig {
    WindowConfig {
        max_segments: 2048,
        max_rows: 64,
        ..config(CLEAR)
    }
}

/// `count` segments from `first`, each a 1 × 1 quad on a 20-wide grid of
/// pixels from `at`, in `color`.
fn dots(delta: &mut FrameDelta, first: u32, count: u32, at: [f32; 2], color: Color) {
    for index in 0..count {
        let [x, y] = [at[0] + (index % 20) as f32, at[1] + (index / 20) as f32];
        write_quad(delta, first + index, [x, y, x + 1.0, y + 1.0], color);
    }
}

/// Apply `delta` and render: redrawn whole and equal to a full redraw,
/// counted an overflow (`overflow`) or not.
fn expect_full(pair: &mut Pair, delta: &FrameDelta, overflow: bool, what: &str) {
    let before = pair.damaged.counters().damage;
    pair.apply(delta);
    let report = pair.render();
    let after = pair.damaged.counters().damage;
    assert_eq!(report.outcome, Outcome::Full, "{what}: {report:?}");
    assert_eq!(after.full_frames, before.full_frames + 1, "{what}");
    assert_eq!(
        after.overflows,
        before.overflows + u64::from(overflow),
        "{what}"
    );
    assert_eq!(after.large, before.large, "{what}: not for its area");
    assert_eq!(pair.differing(), 0, "{what}");
}

/// More segments written in a frame than the store's notes hold (1024) is
/// a full redraw, counted; 1000 are not. The segments are off the target,
/// so the frame just inside draws nothing.
#[test]
fn notes_past_their_reservation_redraw_whole() {
    let mut pair = Pair::new(roomy());
    let mut delta = one_quad(2000, [20.0, 20.0, 60.0, 50.0]);
    dots(&mut delta, 0, 1100, [400.0, 300.0], RED);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    dots(&mut delta, 0, 1000, [400.0, 300.0], BLUE);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::IdenticalComposite);
    delta.reset();
    dots(&mut delta, 0, 1100, [400.0, 300.0], RED);
    expect_full(&mut pair, &delta, true, "1100 notes");
}

/// More boxes in a frame than 256 is a full redraw, counted; 250 are
/// drawn in rects.
#[test]
fn boxes_past_their_reservation_redraw_whole() {
    let mut pair = Pair::new(roomy());
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    dots(&mut delta, 0, 300, [20.0, 20.0], RED);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    dots(&mut delta, 0, 250, [20.0, 20.0], BLUE);
    pair.damaged_holding(&delta, [20, 20, 40, 32], "250 boxes");
    delta.reset();
    dots(&mut delta, 0, 300, [20.0, 20.0], RED);
    expect_full(&mut pair, &delta, true, "300 boxes");
}

/// More runs met by a frame's rects than 16 384, over all its rects, is a
/// full redraw, found before any list is built: 1100 quads over the whole
/// target meet each of 16 dots' rects (17 616 hits); 8 dots' (8808) are
/// drawn in rects.
#[test]
fn hits_past_the_frame_budget_redraw_whole() {
    let mut pair = Pair::new(roomy());
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let whole = [0.0, 0.0, WIDTH as f32, HEIGHT as f32];
    for index in 0..1100 {
        write_quad(&mut delta, index, whole, Color::rgba(4, 3, 2, 2));
    }
    let spot = |index: u32| {
        let [x, y] = [
            10.0 + 60.0 * (index % 4) as f32,
            10.0 + 45.0 * (index / 4) as f32,
        ];
        [x, y, x + 4.0, y + 4.0]
    };
    for index in 0..16 {
        write_quad(&mut delta, 1100 + index, spot(index), RED);
    }
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    for (count, full) in [(8, false), (16, true)] {
        delta.reset();
        for index in 0..count {
            write_quad(
                &mut delta,
                1100 + index,
                spot(index),
                Color::rgba(9, 9, 200, 255),
            );
        }
        if full {
            expect_full(&mut pair, &delta, true, "16 rects' hits");
        } else {
            pair.damaged_holding(&delta, [10, 10, 14, 14], "8 rects' hits");
        }
    }
}

/// More viewport boxes in a frame than 64 is a full redraw, counted: 40
/// scrolled viewports take 80; 30 take 60 and are drawn in rects.
#[test]
fn views_past_their_reservation_redraw_whole() {
    let mut pair = Pair::new(roomy());
    let scroll = |index: u32, dy: f32| {
        let [x, y] = [
            4.0 + 12.0 * (index % 8) as f32,
            4.0 + 12.0 * (index / 8) as f32,
        ];
        let mut scroll = RowLocal::new(row(0), RowKind::Scroll).with_translation(0.0, dy);
        scroll.params = [x, y, x + 6.0, y + 6.0];
        scroll
    };
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    for index in 0..40 {
        delta.write_row(
            PropId::new(index + 1, 0).expect("small"),
            scroll(index, 0.0),
        );
        let [x, y] = [
            4.0 + 12.0 * (index % 8) as f32,
            4.0 + 12.0 * (index / 8) as f32,
        ];
        write_quads(
            &mut delta,
            index,
            &[literal([x, y, x + 6.0, y + 6.0], RED, index + 1)],
        );
    }
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    for (count, dy) in [(30, -2.0), (40, -3.0)] {
        delta.reset();
        for index in 0..count {
            delta.write_row(PropId::new(index + 1, 0).expect("small"), scroll(index, dy));
        }
        if count == 40 {
            expect_full(&mut pair, &delta, true, "80 views");
        } else {
            pair.damaged_holding(&delta, [4, 4, 10, 10], "60 views");
        }
    }
}

/// A box that is not finite is a full redraw, not counted an overflow.
#[test]
fn a_box_not_finite_redraws_whole() {
    let mut pair = Pair::new(config(CLEAR));
    pair.apply(&one_quad(0, [20.0, 20.0, 60.0, 50.0]));
    assert_eq!(pair.render().outcome, Outcome::Full);
    let mut delta = FrameDelta::new();
    write_quad(&mut delta, 1, [30.0, 30.0, f32::INFINITY, 40.0], BLUE);
    expect_full(&mut pair, &delta, false, "an infinite quad");
}

/// A picture that cannot be damaged from is redrawn whole, and is a full
/// redraw's: after content loss (and the FULL resync it awaits), after an
/// overflowed delta and its resync, and across an encode-mode switch each
/// way; a frame that awaits a resync draws nothing and says so.
#[test]
fn a_lost_picture_is_redrawn_whole() {
    let mut rng = Rng(17);
    let mut scene = Scene::new(&mut rng);
    let mut pair = Pair::new(config(CLEAR));
    pair.apply(&scene.full());
    assert_eq!(pair.render().outcome, Outcome::Full);
    let mut delta = FrameDelta::new();
    let mut edit = |pair: &mut Pair, scene: &mut Scene, rng: &mut Rng| {
        delta.reset();
        let op = scene.edit(rng, &mut delta);
        pair.apply(&delta);
        op
    };
    edit(&mut pair, &mut scene, &mut rng);
    pair.render();
    // Content loss: nothing is drawn until the resync.
    pair.damaged.simulate_content_loss();
    let waiting = pair.render();
    assert!(waiting.awaiting_resync && waiting.draws == 0, "{waiting:?}");
    pair.apply(&scene.full());
    assert_eq!(pair.render().outcome, Outcome::Full, "after content loss");
    assert_eq!(pair.differing(), 0, "after content loss");
    // An overflowed delta is dropped, the next frame drawn whole, and so is
    // the FULL resync's.
    let mut overflowed = FrameDelta::new();
    overflowed.flags.insert(DeltaFlags::OVERFLOWED);
    pair.apply(&overflowed);
    assert_eq!(pair.render().outcome, Outcome::Full, "after an overflow");
    assert_eq!(pair.differing(), 0, "after an overflow");
    pair.apply(&scene.full());
    assert_eq!(pair.render().outcome, Outcome::Full, "the resync");
    assert_eq!(pair.differing(), 0, "the resync");
    // The reference renderer's frames, then the layered lists again.
    pair.damaged.set_encode_mode(EncodeMode::PerRun);
    for _ in 0..3 {
        edit(&mut pair, &mut scene, &mut rng);
        assert_eq!(pair.render().outcome, Outcome::Full, "drawn run by run");
    }
    pair.damaged.set_encode_mode(EncodeMode::Layered);
    assert_eq!(pair.render().outcome, Outcome::Full, "layered again");
    assert_eq!(pair.differing(), 0, "after the switches");
}

/// A damage area that a running submission may still read is not written
/// in place: with the GPU busy, damaged frames in a row (whose full lists
/// write nothing) stage their lists once every area is taken, and the
/// picture is a full redraw's.
#[test]
fn a_damage_area_still_read_is_staged() {
    let shared = common::shared();
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = one_quad(0, [20.0, 20.0, 60.0, 50.0]);
    write_quad(&mut delta, 1, [100.0, 60.0, 140.0, 90.0], BLUE);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    while !pair.damaged.poll_completion() {
        std::thread::yield_now();
    }
    let busy = common::busy_pipeline(&shared, 20_000);
    let busy_target = target();
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    common::busy_pass(&mut encoder, &busy, &busy_target);
    shared.submit(encoder.finish());
    let before = pair.damaged.counters().encode.order_staged;
    for frame in 0..6u8 {
        delta.reset();
        let color = Color::rgba(40 * frame, 200, 90, 255);
        write_quad(&mut delta, 0, [20.0, 20.0, 60.0, 50.0], color);
        pair.apply(&delta);
        let report = pair.render();
        assert!(matches!(report.outcome, Outcome::Damaged(_)), "{report:?}");
        assert_eq!(report.order_bytes, 0, "the full lists write nothing");
        assert!(report.damage_bytes > 0);
    }
    let staged = pair.damaged.counters().encode.order_staged - before;
    assert!(staged > 0, "no damage list was staged behind the busy GPU");
    assert_eq!(pair.differing(), 0);
}

/// A row that becomes a viewport, and back, leaves a full redraw's
/// picture: its runs outside the new viewport are cleared, and drawn again
/// when it is plain once more.
#[test]
fn a_row_that_becomes_a_viewport_and_back_is_redrawn_right() {
    let mut pair = Pair::new(config(CLEAR));
    let plain = RowLocal::new(row(0), RowKind::Opacity);
    let mut scroll = RowLocal::new(row(0), RowKind::Scroll);
    scroll.params = [10.0, 10.0, 110.0, 90.0];
    let mut delta = FrameDelta::new();
    write_rows(&mut delta, &[common::root_row(1.0, 0.0, 0.0), plain]);
    write_quads(
        &mut delta,
        0,
        &[
            literal([20.0, 20.0, 60.0, 50.0], RED, 1),
            literal([150.0, 100.0, 180.0, 130.0], BLUE, 1),
        ],
    );
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    for (local, what) in [(scroll, "a viewport"), (plain, "plain again")] {
        delta.reset();
        delta.write_row(PropId::new(1, 0).expect("small"), local);
        pair.apply(&delta);
        let report = pair.render();
        assert_ne!(report.outcome, Outcome::IdenticalComposite, "{what}");
        assert_eq!(pair.differing(), 0, "{what}");
    }
}
