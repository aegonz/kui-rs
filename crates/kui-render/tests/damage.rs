//! Damage: a window drawn with `render` (only what changed since its last
//! picture is drawn again) holds, pixel for pixel, what a window redrawing
//! everything with `render_full` holds, after frame upon frame of random
//! edits; a frame that changes nothing submits nothing. Needs the Metal
//! adapter; never skipped.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use common::{Rng, differing};
use kui_records::{
    DeltaFlags, EffectRec, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, PropId,
    QuadRec, RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::{
    DeviceOptions, DeviceShared, EncodeMode, FrameReport, Outcome, RetainedTarget, SLIM_MIN,
    TextureWrite, WindowConfig, WindowRenderer,
};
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
/// 8 the rover, a plain row inside 2 that changes its parent and kind,
/// scaled 4 times more down than across: a container nested in the
/// grid's, its smallest scale can grow as the grid's zooms on one axis
/// only, and its slanted lines are sheared on the device and its wide
/// snapped horizontal lines' caps clamped to their footprints. Each change
/// of its parent also turns it 25 degrees or back, where moves left it
/// (F-231): turned, under the grid's one-axis zoom it turns and then
/// stretches, so its quads shear.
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
    let rover = RowLocal::new(row(2), RowKind::Opacity).with_affine(rover_affine(false));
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

/// A small quad at `place`: one in ten a shadow, half of those pixel-fixed
/// (under the turned rows their spread reaches further on the device's
/// axes than on the row's).
fn quad(rng: &mut Rng, row: u32, place: Place) -> QuadRec {
    let [x, y] = place.point(rng);
    let rect = [
        x,
        y,
        x + 2.0 + rng.unit() * 18.0,
        y + 2.0 + rng.unit() * 14.0,
    ];
    if rng.below(10) == 0 {
        let (sigma, spread) = (rng.unit() * 4.0, rng.unit() * 8.0 - 1.0);
        let shadow = QuadRec::shadow(rect, paint(rng), sigma, spread, row_index(row));
        let shadow = if rng.below(3) == 0 {
            shadow.with_radii([3.0; 4])
        } else {
            shadow
        };
        return if rng.below(2) == 0 {
            shadow.with_common_flags(flags::PIXEL_FIXED)
        } else {
            shadow
        };
    }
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

/// The rover's transform: scaled 4 times more down than across, then,
/// when `turned`, turned 25 degrees.
fn rover_affine(turned: bool) -> [[f32; 2]; 3] {
    if !turned {
        return [[0.5, 0.0], [0.0, 2.0], [3.0, 1.0]];
    }
    let (sin, cos) = 25.0f32.to_radians().sin_cos();
    [[0.5 * cos, 0.5 * sin], [-2.0 * sin, 2.0 * cos], [3.0, 1.0]]
}

/// Snapped square- or round-capped lines made on the rover's row, by every
/// test of this binary: under its stretch, while it is not turned, a wide
/// one's caps are clamped to its footprint.
static SNAPPED_CAPS_ON_ROVER: AtomicU64 = AtomicU64::new(0);

/// A short line from `place`: one in three horizontal and one in three
/// vertical, those snapped.
fn line(rng: &mut Rng, row: u32, place: Place) -> LineRec {
    let a = place.point(rng);
    let axis = rng.below(3);
    let mut b = [
        a[0] + rng.unit() * 30.0 - 15.0,
        a[1] + rng.unit() * 30.0 - 15.0,
    ];
    if axis < 2 {
        b[1 - axis as usize] = a[1 - axis as usize];
    }
    let cap = [LineCap::Butt, LineCap::Square, LineCap::Round][rng.below(3) as usize];
    let line = LineRec::new(a, b, 0.5 + rng.unit() * 4.0, paint(rng), row_index(row))
        .with_cap(cap)
        .with_dash(rng.below(4) as u8);
    if axis == 2 {
        return line;
    }
    if row == ROVER as u32 && cap != LineCap::Butt {
        SNAPPED_CAPS_ON_ROVER.fetch_add(1, Ordering::Relaxed);
    }
    line.with_common_flags(flags::SNAP)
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
    /// point of the target (often outside the grid), on both axes or, one
    /// time in three each, across or down only (a chart's zoom), its
    /// offset kept on the target.
    fn zoom_grid(&mut self, rng: &mut Rng) {
        let grid = &mut self.rows[GRID_ROW as usize];
        let [[across, _], [_, down], [x, y]] = grid.affine;
        let to = 0.5 + rng.unit() * 1.5;
        let (to_across, to_down) = match rng.below(3) {
            0 => (to, down),
            1 => (across, to),
            _ => (to, to),
        };
        let [bx, by] = [to_across / across, to_down / down];
        let [ax, ay] = [rng.unit() * WIDTH as f32, rng.unit() * HEIGHT as f32];
        let [x, y] = [
            (ax + bx * (x - ax)).clamp(-20.0, WIDTH as f32 - 20.0),
            (ay + by * (y - ay)).clamp(-20.0, HEIGHT as f32 - 20.0),
        ];
        grid.affine = [[to_across, 0.0], [0.0, to_down], [x, y]];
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
                // Turned or back, where the moves left it.
                let turned = rover.affine[..2] == rover_affine(false)[..2];
                let mut affine = rover_affine(turned);
                affine[2] = rover.affine[2];
                let mut moved = RowLocal::new(row(parent), kind).with_affine(affine);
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
         {} effect barriers, {} frames staged, {} snapped capped lines made on the rover so far",
        counters.encode.effect_barriers,
        counters.upload.frames_staged,
        SNAPPED_CAPS_ON_ROVER.load(Ordering::Relaxed)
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
    // A GPU stalled past the upload path's bound reuses a staging region it
    // may still read, and asks for a FULL delta this test never sends: the
    // count says whether a mismatch is that stall.
    assert_eq!(
        differing(&a.read_pixels(&shared), &b.read_pixels(&shared)),
        0,
        "upload wait timeouts: {} in the damaged window, {} in the reference",
        damaged.counters().upload.upload_wait_timeouts,
        reference.counters().upload.upload_wait_timeouts
    );
    assert!(overflowed > 0, "the small area overflowed");
}

/// Two windows fed the same deltas: one drawn with `render`, the reference
/// redrawn whole with `render_full` when the two are compared; the damage
/// scratch the first reserved at its creation.
struct Pair {
    damaged: WindowRenderer,
    reference: WindowRenderer,
    a: RetainedTarget,
    b: RetainedTarget,
    capacity: usize,
}

impl Pair {
    fn new(config: WindowConfig) -> Self {
        let shared = common::shared();
        let damaged = WindowRenderer::new(&shared, config);
        let capacity = damaged.damage_capacity();
        Self {
            damaged,
            reference: WindowRenderer::new(&shared, config),
            a: target(),
            b: target(),
            capacity,
        }
    }

    /// The damage scratch has not grown since the window's creation.
    fn assert_reserved(&self, what: &str) {
        assert_eq!(
            self.damaged.damage_capacity(),
            self.capacity,
            "{what}: the damage scratch grew"
        );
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
        self.assert_reserved(what);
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

/// A container nested in a hulled one is cleared to its old pads when the
/// outer one zooms in on one axis only. The outer container (20 lines)
/// goes from a scale of 1 to 2 across and 1 down, so its smallest scale
/// does not grow and its hulls are taken; the nested one, at a quarter
/// across, goes from a smallest scale of 0.25 to 0.5. The outer hulls hold
/// the nested one's footprints through its entry box, their pads sized at
/// its new pixel, half its old one, so they fall short of its old line's
/// edge: its runs are damaged one by one.
#[test]
fn a_container_nested_in_a_hull_zoomed_in_is_cleared_to_its_old_pads() {
    let mut pair = Pair::new(config(CLEAR));
    let outer = |across: f32, x: f32| {
        RowLocal::new(row(0), RowKind::Affine).with_affine([[across, 0.0], [0.0, 1.0], [x, 60.0]])
    };
    let nested =
        RowLocal::new(row(1), RowKind::Affine).with_affine([[0.25, 0.0], [0.0, 1.0], [0.0, 0.0]]);
    let pixel_fixed = |a: [f32; 2], b: [f32; 2], row: u32| {
        LineRec::new(a, b, 8.0, Paint::Literal(BLUE), row_index(row))
            .with_cap(LineCap::Butt)
            .with_common_flags(flags::PIXEL_FIXED)
    };
    let mut delta = FrameDelta::new();
    write_rows(
        &mut delta,
        &[common::root_row(1.0, 0.0, 0.0), outer(1.0, 100.0), nested],
    );
    for index in 0..20 {
        let y = 2.0 * index as f32;
        write_lines(&mut delta, index, &[pixel_fixed([0.0, y], [30.0, y], 1)]);
    }
    // Left of the outer lines' pads: at 10 units left of the outer
    // container's origin, device x 90.
    write_lines(
        &mut delta,
        20,
        &[pixel_fixed([-40.0, 0.0], [-40.0, 40.0], 2)],
    );
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    // Zoomed about x 0: the new picture is right of x 170.
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), outer(2.0, 200.0));
    // The nested line's old picture: 4 px of half-width and 1 of
    // anti-aliasing either side of x 90, 1 past its ends.
    pair.damaged_holding(&delta, [85, 59, 95, 101], "zoomed in across");
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), outer(1.0, 100.0));
    pair.damaged_holding(&delta, [85, 59, 95, 101], "zoomed out across");
}

/// A row moved inside a hulled container in the frame the container moves
/// is cleared where it was. The container's 20 quads and the row's quad
/// make its hull; the row moves from 100 units across to 20, inside the
/// quads, so the hull at its new place no longer holds the row's old
/// picture, and its runs are damaged one by one.
#[test]
fn a_row_moved_inside_a_hulled_container_is_cleared_where_it_was() {
    let mut pair = Pair::new(config(CLEAR));
    let container = |x: f32| {
        RowLocal::new(row(0), RowKind::Affine).with_affine([[1.0, 0.0], [0.0, 1.0], [x, 60.0]])
    };
    let inner = |x: f32| {
        RowLocal::new(row(1), RowKind::Opacity).with_affine([[1.0, 0.0], [0.0, 1.0], [x, 0.0]])
    };
    let mut delta = FrameDelta::new();
    write_rows(
        &mut delta,
        &[
            common::root_row(1.0, 0.0, 0.0),
            container(100.0),
            inner(100.0),
        ],
    );
    for index in 0..20 {
        let y = 2.0 * index as f32;
        write_quads(
            &mut delta,
            index,
            &[literal([0.0, y, 30.0, y + 1.0], BLUE, 1)],
        );
    }
    write_quads(&mut delta, 20, &[literal([0.0, 0.0, 10.0, 10.0], RED, 2)]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), container(110.0));
    delta.write_row(PropId::new(2, 0).expect("small"), inner(20.0));
    // The row's old quad: device x 200 to 210, y 60 to 70.
    pair.damaged_holding(&delta, [200, 60, 210, 70], "moved inside");
}

/// A scroll that moves its content less than half a device pixel draws
/// nothing: its offset is drawn at the same whole pixel, so no resolved
/// row changes and the frame is the one on the target. One that crosses
/// the half is drawn in damaged rects, equal to a full redraw.
#[test]
fn a_scroll_that_moves_no_whole_pixel_draws_nothing() {
    let mut pair = Pair::new(config(CLEAR));
    let scroll = |y: f32| {
        let mut scroll = RowLocal::new(row(0), RowKind::Scroll).with_translation(0.0, y);
        scroll.params = [10.0, 10.0, 110.0, 90.0];
        scroll
    };
    let mut delta = FrameDelta::new();
    write_rows(
        &mut delta,
        &[common::root_row(1.0, 0.0, 0.0), scroll(-10.25)],
    );
    write_quads(&mut delta, 0, &[literal([20.0, 30.0, 60.0, 70.5], RED, 1)]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), scroll(-10.4));
    pair.apply(&delta);
    let report = pair.render();
    assert_eq!(
        report.outcome,
        Outcome::IdenticalComposite,
        "-10.25 and -10.4 both draw at -10: {report:?}"
    );
    assert_eq!(pair.differing(), 0, "-10.4");
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), scroll(-10.6));
    // The quad at -10 and at -11: y 19 to 60.5.
    pair.damaged_holding(&delta, [20, 19, 60, 61], "-10.6 draws at -11");
}

/// Content under nested scrolls inside a hulled container is cleared
/// where it was when the container zooms out a little and no row between
/// is written. Each scroll's offset, half a point, is drawn as a whole
/// pixel at a scale of 1 and as none at 0.999 (scroll offsets are rounded
/// to whole device pixels under a scale), so the content moved 2 pixels
/// inside the container. It lies below the container's own quads, so the
/// hull's lower edge is its new place, which does not hold its old
/// picture.
#[test]
fn content_under_scrolls_a_zoomed_out_hull_rounds_anew_is_cleared_where_it_was() {
    let mut pair = Pair::new(config(CLEAR));
    let container = |scale: f32| {
        RowLocal::new(row(0), RowKind::Affine).with_affine([
            [scale, 0.0],
            [0.0, scale],
            [100.0, 60.0],
        ])
    };
    let scroll =
        |parent: u32| RowLocal::new(row(parent), RowKind::Scroll).with_translation(0.0, 0.5);
    let mut delta = FrameDelta::new();
    write_rows(
        &mut delta,
        &[
            common::root_row(1.0, 0.0, 0.0),
            container(1.0),
            scroll(1),
            scroll(2),
        ],
    );
    for index in 0..17 {
        let y = 2.0 * index as f32;
        write_quads(
            &mut delta,
            index,
            &[literal([0.0, y, 30.0, y + 1.0], BLUE, 1)],
        );
    }
    write_quads(&mut delta, 17, &[literal([40.0, 40.0, 50.0, 50.9], RED, 3)]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), container(0.999));
    // The red quad's old picture, both offsets drawn as a pixel: device x
    // 140 to 150, y 102 to 112.9.
    pair.damaged_holding(&delta, [140, 102, 150, 113], "zoomed out");
    // On the hull path: the gap between the blue column and the red quad
    // is damaged too (row by row, the column and the quad would be two
    // rects with the gap between them).
    assert!(
        holds_every_pixel(pair.damaged.damage_rects(), [132, 70, 138, 80]),
        "zoomed out: not drawn through the hull: {:?}",
        pair.damaged.damage_rects()
    );
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), container(1.0));
    // At 0.999 with no offset: y 99.96 to 110.85.
    pair.damaged_holding(&delta, [140, 99, 150, 111], "zoomed back");
}

/// Row 0 the root; 1 an Affine row a quarter across and 4 down; 2 one 4
/// across and a quarter down: rows stretched more on one axis than the
/// other, so a line's frame on the device is sheared or squashed.
fn stretched_rows() -> [RowLocal; 3] {
    let stretched = |[sx, sy]: [f32; 2], [x, y]: [f32; 2]| {
        RowLocal::new(row(0), RowKind::Affine).with_affine([[sx, 0.0], [0.0, sy], [x, y]])
    };
    [
        common::root_row(1.0, 0.0, 0.0),
        stretched([0.25, 4.0], [20.0, 10.0]),
        stretched([4.0, 0.25], [100.0, 20.0]),
    ]
}

/// Draws `lines`, one segment each, in one frame, then removes them in the
/// next; each frame must be drawn in rects and equal a full redraw.
fn draw_then_clear(pair: &mut Pair, lines: &[LineRec], what: &str) {
    let mut delta = FrameDelta::new();
    for (index, line) in lines.iter().enumerate() {
        write_lines(&mut delta, 1 + index as u32, &[*line]);
    }
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        matches!(report.outcome, Outcome::Damaged(_)),
        "{what}: {report:?}"
    );
    assert_eq!(pair.differing(), 0, "{what}: drawn");
    delta.reset();
    for index in 0..lines.len() {
        delta.remove_segment(segment_id(1 + index as u32));
    }
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        matches!(report.outcome, Outcome::Damaged(_)),
        "{what}: {report:?}"
    );
    assert_eq!(pair.differing(), 0, "{what}: cleared");
}

/// A slanted line under a row stretched more on one axis than the other
/// draws nothing past its footprint. On the device its frame is sheared,
/// and the shares the shader takes apart along and across reach pixels
/// past its corners that the stroke misses; such a pixel must stay bare,
/// or a frame that draws the line, or clears it, in its damage rects
/// leaves it otherwise than a full redraw. Under each of the two stretched
/// rows, each cap is drawn at each of four angles (one cap a frame), and
/// the round cap also dashed. The random test reaches this case rarely
/// (its rover is stretched only under a one-axis zoom of the grid): this
/// test is its guard.
#[test]
fn a_slanted_line_under_a_stretched_row_draws_inside_its_footprint() {
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = FrameDelta::new();
    write_rows(&mut delta, &stretched_rows());
    write_quad(&mut delta, 0, [200.0, 150.0, 230.0, 170.0], RED);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    for cap in [LineCap::Butt, LineCap::Square, LineCap::Round] {
        let mut lines = Vec::new();
        for (k, degrees) in [20.0f32, 45.0, 70.0, 110.0].into_iter().enumerate() {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let line = |row: u32, a: [f32; 2], length: f32| {
                let b = [a[0] + cos * length, a[1] + sin * length];
                LineRec::new(a, b, 2.0, Paint::Literal(BLUE), row_index(row)).with_cap(cap)
            };
            lines.push(line(1, [40.0 * k as f32 + 15.0, 5.0], 25.0));
            lines.push(line(2, [6.5 * k as f32 + 2.0, 100.0], 6.0));
            if cap == LineCap::Round && k == 1 {
                lines.push(line(1, [180.0, 5.0], 25.0).with_dash(1));
                lines.push(line(2, [6.0, 120.0], 6.0).with_dash(1));
            }
        }
        draw_then_clear(&mut pair, &lines, &format!("{cap:?}"));
    }
}

/// A snapped line with a square or round cap, horizontal or vertical on
/// the device, under a row stretched more along it than across, draws
/// nothing past its footprint: its cap reaches the local half width as the
/// row stretches it along the line (what the footprint holds), not the
/// snapped width across it.
#[test]
fn a_snapped_capped_line_under_a_stretched_row_draws_inside_its_footprint() {
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = FrameDelta::new();
    write_rows(&mut delta, &stretched_rows());
    write_quad(&mut delta, 0, [200.0, 150.0, 230.0, 170.0], RED);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    for cap in [LineCap::Butt, LineCap::Square, LineCap::Round] {
        let line = |row: u32, a: [f32; 2], b: [f32; 2]| {
            LineRec::new(a, b, 2.0, Paint::Literal(BLUE), row_index(row))
                .with_cap(cap)
                .with_common_flags(flags::SNAP)
        };
        let lines = [
            // Row 1: horizontal lines are stretched a quarter along, vertical
            // ones 4 times.
            line(1, [20.0, 3.0], [100.0, 3.0]),
            line(1, [180.0, 2.0], [180.0, 20.0]),
            line(1, [300.0, 2.5], [300.0, 22.5]),
            // Row 2: the other way.
            line(2, [2.0, 100.0], [12.0, 100.0]),
            line(2, [20.0, 40.0], [20.0, 300.0]),
            line(2, [26.5, 60.0], [26.5, 420.0]),
            // Dashed, 8 px across.
            line(1, [0.0, 30.0], [400.0, 30.0]).with_dash(1),
        ];
        draw_then_clear(&mut pair, &lines, &format!("{cap:?}"));
    }
}

/// A pixel-fixed shadow under a turned row draws nothing past its
/// footprint. Its spread and blur grow its box along the row's turned
/// axes, so on the device a corner reaches up to the square root of 2
/// times as far as on an axis: a damaged frame that draws or clears it
/// must still cover every pixel it touches. One shadow is all spread (a
/// hard, opaque box), one is blurred.
#[test]
fn a_pixel_fixed_shadow_under_a_turned_row_draws_inside_its_footprint() {
    let mut pair = Pair::new(config(CLEAR));
    let (sin, cos) = 45.0f32.to_radians().sin_cos();
    let turned =
        RowLocal::new(row(0), RowKind::Affine).with_affine([[cos, sin], [-sin, cos], [0.0, 0.0]]);
    let mut delta = FrameDelta::new();
    write_rows(&mut delta, &[common::root_row(1.0, 0.0, 0.0), turned]);
    write_quad(&mut delta, 0, [200.0, 150.0, 230.0, 170.0], RED);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    let shadow = |centre: [f32; 2], sigma: f32, spread: f32| {
        // The rect's centre at `centre` on the device, under the turn.
        let x = cos * centre[0] + sin * centre[1];
        let y = -sin * centre[0] + cos * centre[1];
        QuadRec::shadow(
            [x - 5.0, y - 5.0, x + 5.0, y + 5.0],
            Paint::Literal(BLUE),
            sigma,
            spread,
            row_index(1),
        )
        .with_common_flags(flags::PIXEL_FIXED)
    };
    let shadows = [
        shadow([60.0, 60.0], 0.0, 20.0),
        shadow([160.0, 80.0], 4.0, 6.0),
    ];
    delta.reset();
    for (index, quad) in shadows.iter().enumerate() {
        write_quads(&mut delta, 1 + index as u32, &[*quad]);
    }
    pair.apply(&delta);
    let report = pair.render();
    assert!(matches!(report.outcome, Outcome::Damaged(_)), "{report:?}");
    assert_eq!(pair.differing(), 0, "drawn");
    delta.reset();
    for index in 0..shadows.len() {
        delta.remove_segment(segment_id(1 + index as u32));
    }
    pair.apply(&delta);
    let report = pair.render();
    assert!(matches!(report.outcome, Outcome::Damaged(_)), "{report:?}");
    assert_eq!(pair.differing(), 0, "cleared");
}

/// Quads under rows that shear draw nothing past their footprints (F-231).
/// The spans across the two pairs of sides are both positive past an
/// acute corner, and a shadow's bands reach along its slanted sides: such
/// a pixel must stay bare, or a frame that draws the quad, or clears it,
/// in its damage rects leaves it otherwise than a full redraw. Under two
/// rows that turn and then stretch one axis (columns at about 32 and 63
/// degrees), a pure shear (x on the device's x) and a hard one (columns
/// at about 18 degrees), each kind is drawn alone and then cleared at five
/// sub-pixel offsets: plain, rounded and bordered rects, a snapped one,
/// and shadows blurred, spread and pixel-fixed.
#[test]
fn a_quad_under_a_shearing_row_draws_inside_its_footprint() {
    let mut pair = Pair::new(config(CLEAR));
    let sheared = |sx: f32, sy: f32, degrees: f32, at: [f32; 2]| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        RowLocal::new(row(0), RowKind::Affine).with_affine([
            [cos * sx, sin * sy],
            [-sin * sx, cos * sy],
            at,
        ])
    };
    let shear = |slant: f32, at: [f32; 2]| {
        RowLocal::new(row(0), RowKind::Affine).with_affine([[1.0, 0.0], [slant, 1.0], at])
    };
    let mut delta = FrameDelta::new();
    write_rows(
        &mut delta,
        &[
            common::root_row(1.0, 0.0, 0.0),
            sheared(2.0, 0.5, 30.0, [100.0, 20.0]),
            sheared(0.6, 1.8, -25.0, [60.0, 40.0]),
            shear(0.5, [120.0, 100.0]),
            shear(3.0, [40.0, 120.0]),
        ],
    );
    write_quad(&mut delta, 0, [200.0, 150.0, 230.0, 170.0], RED);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    for row_at in 1..=4 {
        for step in 0..5 {
            // The rect's corner at a fifth of a pixel and more, on each axis.
            let (x, y) = (0.1 + 0.2 * step as f32, 0.9 - 0.2 * step as f32);
            let rect = [x, y, x + 20.0, y + 15.0];
            let small = [x + 5.0, y + 5.0, x + 15.0, y + 10.0];
            let under =
                |rect: [f32; 4]| QuadRec::new(rect, Paint::Literal(BLUE), row_index(row_at));
            let shadow = |sigma: f32, spread: f32| {
                QuadRec::shadow(
                    small,
                    Paint::Literal(BLUE),
                    sigma,
                    spread,
                    row_index(row_at),
                )
            };
            let quads = [
                under(rect),
                under(rect).with_radii([5.0, 1.0, 3.0, 0.0]),
                under(rect)
                    .with_radii([4.0; 4])
                    .with_border(Paint::Literal(RED), 1.5),
                under(rect).with_common_flags(flags::SNAP),
                shadow(3.0, 0.0),
                shadow(0.0, 4.0),
                shadow(2.0, 2.0)
                    .with_radii([3.0; 4])
                    .with_common_flags(flags::PIXEL_FIXED),
                shadow(0.0, 6.0).with_common_flags(flags::PIXEL_FIXED),
            ];
            for (kind, quad) in quads.iter().enumerate() {
                let what = format!("row {row_at}, step {step}, kind {kind}");
                delta.reset();
                write_quads(&mut delta, 1, &[*quad]);
                pair.apply(&delta);
                let report = pair.render();
                assert!(
                    matches!(report.outcome, Outcome::Damaged(_)),
                    "{what}: {report:?}"
                );
                assert_eq!(pair.differing(), 0, "{what}: drawn");
                delta.reset();
                delta.remove_segment(segment_id(1));
                pair.apply(&delta);
                let report = pair.render();
                assert!(
                    matches!(report.outcome, Outcome::Damaged(_)),
                    "{what}: {report:?}"
                );
                assert_eq!(pair.differing(), 0, "{what}: cleared");
            }
        }
    }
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

/// Slots of the clear sweep, probed at once: slot `i` probes red's step
/// `i`, green's `i + 85`, blue's `i + 170` and alpha's `3 i`.
const SLOTS: u32 = 85;

/// The 8-bit step (between codes `step` and `step + 1`) slot `slot`
/// probes in channel `c` (red, green, blue, alpha).
fn sweep_step(slot: u32, c: usize) -> u32 {
    [slot, slot + 85, slot + 170, 3 * slot][c]
}

/// Channel `c`'s byte in a pixel of the target's order (B, G, R, A).
fn channel_byte(pixel: [u8; 4], c: usize) -> u32 {
    u32::from(pixel[[2, 1, 0, 3][c]])
}

/// The pixel a 1 × 1 target cleared to each of `clears` holds: the
/// clear a full frame starts with (a load-op clear of the target).
fn cleared(targets: &[RetainedTarget], clears: &[wgpu::Color]) -> Vec<[u8; 4]> {
    let shared = common::shared();
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    for (target, &clear) in targets.iter().zip(clears) {
        let view = target
            .texture()
            .create_view(&wgpu::TextureViewDescriptor::default());
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clear sweep"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    shared.submit(encoder.finish());
    let copies: Vec<_> = targets.iter().map(|t| t.copy_out(&shared)).collect();
    copies
        .into_iter()
        .map(|copy| {
            let pixel = copy.read(&shared);
            [pixel[0], pixel[1], pixel[2], pixel[3]]
        })
        .collect()
}

/// The colour of slot `slot` with each channel's value `values[c]`.
fn slot_colour(values: [f64; 4]) -> wgpu::Color {
    wgpu::Color {
        r: values[0],
        g: values[1],
        b: values[2],
        a: values[3],
    }
}

/// The GPU's own rounding boundaries of the clear: per slot and channel,
/// the adjacent f32 pair (as bits) of which the lower clears to the step's
/// code and the upper to the next, found by bisection from the codes'
/// values by the formula (sRGB for the colour, linear for alpha).
fn clear_boundaries() -> Vec<[(u32, u32); 4]> {
    let shared = common::shared();
    let targets: Vec<_> = (0..SLOTS)
        .map(|_| RetainedTarget::new(&shared, 1, 1))
        .collect();
    let value = |code: u32, c: usize| {
        let s = f64::from(code) / 255.0;
        (if c == 3 { s } else { linear(s) }) as f32
    };
    let mut pairs: Vec<[(u32, u32); 4]> = (0..SLOTS)
        .map(|slot| {
            [0, 1, 2, 3].map(|c| {
                let step = sweep_step(slot, c);
                (value(step, c).to_bits(), value(step + 1, c).to_bits())
            })
        })
        .collect();
    let colours = |pairs: &[[(u32, u32); 4]], pick: fn((u32, u32)) -> u32| -> Vec<wgpu::Color> {
        pairs
            .iter()
            .map(|slot| slot_colour(slot.map(|pair| f64::from(f32::from_bits(pick(pair))))))
            .collect()
    };
    // The codes' own values clear to the codes.
    for side in 0..2 {
        let pick: fn((u32, u32)) -> u32 = if side == 0 {
            |(lo, _)| lo
        } else {
            |(_, hi)| hi
        };
        for (slot, pixel) in cleared(&targets, &colours(&pairs, pick)).iter().enumerate() {
            for c in 0..4 {
                let step = sweep_step(slot as u32, c);
                assert_eq!(
                    channel_byte(*pixel, c),
                    step + side,
                    "slot {slot} channel {c}"
                );
            }
        }
    }
    // Positive f32s order as their bits: halve each pair's gap until it is
    // one apart.
    for _ in 0..40 {
        if pairs.iter().flatten().all(|&(lo, hi)| hi == lo + 1) {
            break;
        }
        let mids = colours(&pairs, |(lo, hi)| lo + (hi - lo) / 2);
        let pixels = cleared(&targets, &mids);
        for (slot, (pair, pixel)) in pairs.iter_mut().zip(&pixels).enumerate() {
            for (c, (lo, hi)) in pair.iter_mut().enumerate() {
                let mid = *lo + (*hi - *lo) / 2;
                let step = sweep_step(slot as u32, c);
                match channel_byte(*pixel, c) {
                    _ if mid == *lo => {}
                    byte if byte == step => *lo = mid,
                    byte if byte == step + 1 => *hi = mid,
                    byte => panic!("slot {slot} channel {c}: {byte} between {step} and its next"),
                }
            }
        }
    }
    assert!(
        pairs.iter().flatten().all(|&(lo, hi)| hi == lo + 1),
        "the bisection ends one f32 apart"
    );
    pairs
}

/// A rect's fill writes what the clear writes, at the clear's own rounding
/// boundaries: per sweep slot, each channel's step bisected to the
/// adjacent f32 pair that clear to its two codes (every colour step, alpha
/// every third), then filled at the pair's lower value, at its upper, and
/// at the f64 halfway between (which no f32 holds); and at random colours.
/// Each window clears its target, then fills the part a removed quad
/// held; every pixel must hold the same bytes, and at the pair's values
/// the bytes the bisection found. A fill whose boundary differs from the
/// clear's by an f32 fails at one of the pair. (The halfway values pass
/// on Metal with the clear colour unrounded too: the rounding to f32 at
/// window creation is a guard, not a fix this GPU needs.)
#[test]
fn a_fill_matches_the_clear_at_its_rounding_boundaries() {
    let shared = common::shared();
    let pairs = clear_boundaries();
    let side = |pick: usize, (lo, hi): (u32, u32)| match pick {
        0 => f64::from(f32::from_bits(lo)),
        1 => f64::from(f32::from_bits(hi)),
        _ => (f64::from(f32::from_bits(lo)) + f64::from(f32::from_bits(hi))) / 2.0,
    };
    let mut clears: Vec<(wgpu::Color, Option<[u32; 4]>)> = Vec::new();
    for (slot, pair) in pairs.iter().enumerate() {
        for pick in 0..3 {
            let expect =
                (pick < 2).then(|| [0, 1, 2, 3].map(|c| sweep_step(slot as u32, c) + pick as u32));
            clears.push((slot_colour(pair.map(|p| side(pick, p))), expect));
        }
    }
    let mut rng = Rng(29);
    let mut channel = || f64::from(rng.unit());
    clears.extend((0..64).map(|_| {
        let colour = wgpu::Color {
            r: channel(),
            g: channel(),
            b: channel(),
            a: channel(),
        };
        (colour, None)
    }));
    let mut apart = Vec::new();
    for (clear, expect) in clears {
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
        let cleared = [0, 1, 2, 3].map(|at| pixels[pixels.len() - 4 + at]);
        if let Some(expect) = expect {
            let held = [0, 1, 2, 3].map(|c| channel_byte(cleared, c));
            assert_eq!(held, expect, "the window's clear at {clear:?}");
        }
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
    pair.assert_reserved(what);
    assert_eq!(pair.differing(), 0, "{what}");
}

/// `count` segments from `first`, each one effect barrier.
fn effects(delta: &mut FrameDelta, first: u32, count: u32) {
    for index in first..first + count {
        let mut segment = delta.begin_segment(header(index));
        segment.push(&[EffectRec::new([0.0, 0.0, 8.0, 8.0], 0, 0, RowIndex::ZERO)]);
        segment.finish();
    }
}

/// More epochs than 256 (256 effect barriers) in a frame with damage is a
/// full redraw, counted; 256 epochs are drawn in rects, the damaged quad
/// in the last.
#[test]
fn epochs_past_their_reservation_redraw_whole() {
    let mut pair = Pair::new(roomy());
    let mut delta = one_quad(0, [20.0, 20.0, 60.0, 50.0]);
    effects(&mut delta, 1, 255);
    let quad = [150.0, 100.0, 190.0, 130.0];
    write_quad(&mut delta, 1000, quad, BLUE);
    pair.apply(&delta);
    assert_eq!(pair.render().effect_barriers, 255);
    delta.reset();
    write_quad(&mut delta, 1000, quad, RED);
    pair.damaged_holding(&delta, [150, 100, 190, 130], "256 epochs");
    delta.reset();
    effects(&mut delta, 256, 1);
    write_quad(&mut delta, 1000, quad, BLUE);
    expect_full(&mut pair, &delta, true, "257 epochs");
}

/// `runs` runs from segment `first` on, 50 a segment, alternating a
/// translucent quad and a line over one 10-pixel square: each a kind
/// other than the one before it, so each takes its own layer.
fn layered(delta: &mut FrameDelta, first: u32, runs: u32, color: Color) {
    for at in 0..runs.div_ceil(50) {
        let mut segment = delta.begin_segment(header(first + at));
        for run in 0..(runs - 50 * at).min(50) {
            if run % 2 == 0 {
                segment.push(&[QuadRec::new(
                    [20.0, 20.0, 30.0, 30.0],
                    Paint::Literal(color),
                    RowIndex::ZERO,
                )]);
            } else {
                segment.push(&[LineRec::new(
                    [20.0, 25.0],
                    [30.0, 25.0],
                    2.0,
                    Paint::Literal(color),
                    RowIndex::ZERO,
                )]);
            }
        }
        segment.finish();
    }
}

/// More buckets than 6144 (an epoch's dense layers times the three kinds:
/// 2048 layers) in one rect is a full redraw, counted: 2098 runs over one
/// square, each on its own layer, take 6294; 2048 take 6144 and are drawn
/// in rects.
#[test]
fn buckets_past_their_reservation_redraw_whole() {
    let mut pair = Pair::new(roomy());
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let faint = Color::rgba(40, 20, 10, 8);
    layered(&mut delta, 0, 2048, faint);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    let layers = pair.damaged.layers();
    let distinct: std::collections::BTreeSet<_> = layers.iter().collect();
    assert_eq!(distinct.len(), 2048, "a layer a run");
    delta.reset();
    layered(&mut delta, 0, 50, Color::rgba(10, 40, 20, 8));
    pair.damaged_holding(&delta, [20, 20, 30, 30], "6144 buckets");
    delta.reset();
    layered(&mut delta, 41, 50, faint);
    layered(&mut delta, 0, 50, faint);
    expect_full(&mut pair, &delta, true, "6294 buckets");
}

/// More draws than 16 384 in a frame's rects is a full redraw, counted:
/// 64 rects, each a quad and a line in the last of 256 epochs, take 257
/// draws each (16 448) with the barriers; 32 rects take 8224 and are drawn
/// in rects.
#[test]
fn draws_past_their_reservation_redraw_whole() {
    let mut pair = Pair::new(roomy());
    pair.damaged.set_damage_rects(64);
    let spot = |index: u32| {
        let [x, y] = [
            4.0 + 14.0 * (index % 16) as f32,
            4.0 + 14.0 * (index / 16) as f32,
        ];
        [x, y, x + 4.0, y + 4.0]
    };
    let marks = |delta: &mut FrameDelta, count: u32, color: Color| {
        for index in 0..count {
            let [x0, y0, x1, y1] = spot(index);
            let mut segment = delta.begin_segment(header(1000 + index));
            segment.push(&[QuadRec::new(
                [x0, y0, x1, y1],
                Paint::Literal(color),
                RowIndex::ZERO,
            )]);
            segment.push(&[LineRec::new(
                [x0, y0 + 2.0],
                [x1, y0 + 2.0],
                1.0,
                Paint::Literal(color),
                RowIndex::ZERO,
            )]);
            segment.finish();
        }
    };
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    effects(&mut delta, 0, 255);
    marks(&mut delta, 64, RED);
    pair.apply(&delta);
    assert_eq!(pair.render().effect_barriers, 255);
    delta.reset();
    marks(&mut delta, 32, BLUE);
    pair.damaged_holding(&delta, [4, 4, 8, 8], "8224 draws");
    delta.reset();
    marks(&mut delta, 64, RED);
    expect_full(&mut pair, &delta, true, "16 448 draws");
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

/// The GPU group (F-480): while a test that draws busy passes runs alone, no
/// other test takes the shared device, so none of their readbacks waits
/// behind its passes in the device's one queue.
#[test]
fn a_test_on_the_shared_device_waits_for_a_busy_test_to_end() {
    let (taken, alone) = std::sync::mpsc::channel();
    let ended = Arc::new(AtomicBool::new(false));
    let busy = {
        let ended = Arc::clone(&ended);
        std::thread::spawn(move || {
            common::busy_group();
            taken.send(()).expect("the test waits");
            std::thread::sleep(Duration::from_millis(300));
            ended.store(true, Ordering::Release);
        })
    };
    alone.recv().expect("the busy test took the group");
    let other = {
        let ended = Arc::clone(&ended);
        std::thread::spawn(move || {
            drop(common::shared());
            ended.load(Ordering::Acquire)
        })
    };
    busy.join().expect("the busy test");
    assert!(
        other.join().expect("the other test"),
        "a test took the shared device while a busy test ran"
    );
}

/// The GPU group (F-480): a test that draws busy passes waits until the tests
/// already on the shared device end.
#[test]
fn a_busy_test_waits_for_the_tests_on_the_shared_device() {
    let (taken, shared) = std::sync::mpsc::channel();
    let ended = Arc::new(AtomicBool::new(false));
    let other = {
        let ended = Arc::clone(&ended);
        std::thread::spawn(move || {
            drop(common::shared());
            taken.send(()).expect("the test waits");
            std::thread::sleep(Duration::from_millis(300));
            ended.store(true, Ordering::Release);
        })
    };
    shared
        .recv()
        .expect("the other test took the shared device");
    let busy = {
        let ended = Arc::clone(&ended);
        std::thread::spawn(move || {
            common::busy_group();
            ended.load(Ordering::Acquire)
        })
    };
    other.join().expect("the other test");
    assert!(
        busy.join().expect("the busy test"),
        "a busy test ran beside a test on the shared device"
    );
}

/// A test cannot take the GPU group alone once it holds the shared device:
/// it would wait for itself.
#[test]
#[should_panic(expected = "call common::busy_group() first in the test")]
fn a_busy_group_taken_after_the_shared_device_panics() {
    drop(common::shared());
    common::busy_group();
}

/// A long busy pass outside the GPU group panics.
#[test]
#[should_panic(expected = "outside the GPU group")]
fn a_long_busy_pass_outside_the_gpu_group_panics() {
    let shared = common::shared();
    drop(common::busy_pipeline(&shared, common::BUSY_ALONE_FROM));
}

/// A lighter busy pass needs no GPU group: its pipeline is built outside it.
#[test]
fn a_light_busy_pass_needs_no_gpu_group() {
    let shared = common::shared();
    drop(common::busy_pipeline(&shared, common::BUSY_ALONE_FROM - 1));
}

/// Keeps the GPU busy: a pass long enough to outlast the next few frames,
/// so the window's next submission waits behind it. Its index, for
/// [`common::running`].
fn keep_busy(shared: &DeviceShared) -> wgpu::SubmissionIndex {
    let busy = common::busy_pipeline(shared, 200_000);
    let busy_target = target();
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    common::busy_pass(&mut encoder, &busy, &busy_target);
    shared
        .submit(encoder.finish())
        .expect("a live device submits")
}

fn wait_done(window: &mut WindowRenderer) {
    while !window.poll_completion() {
        std::thread::yield_now();
    }
}

/// A block freed on a staged frame that then submits nothing (an identical
/// frame: the segment removed was off the target) is retired once the
/// submissions before it are done, not held until some later frame
/// submits.
#[test]
fn a_block_freed_by_an_identical_frame_is_retired_without_a_later_submit() {
    common::busy_group();
    common::until_busy(a_block_freed_once);
}

/// One try of
/// [`a_block_freed_by_an_identical_frame_is_retired_without_a_later_submit`]:
/// `None` when the busy pass had ended by its check.
fn a_block_freed_once() -> Option<()> {
    let shared = common::shared();
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = one_quad(0, [20.0, 20.0, 60.0, 50.0]);
    write_quad(&mut delta, 1, [400.0, 60.0, 440.0, 90.0], BLUE);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    wait_done(&mut pair.damaged);
    let busy = keep_busy(&shared);
    // A frame submitted behind the busy pass.
    delta.reset();
    write_quad(&mut delta, 0, [20.0, 20.0, 60.0, 50.0], BLUE);
    pair.apply(&delta);
    assert!(matches!(pair.render().outcome, Outcome::Damaged(_)));
    delta.reset();
    delta.remove_segment(segment_id(1));
    let applied = pair.damaged.apply(&delta);
    if !common::running(&shared, &busy) {
        return None;
    }
    assert!(!applied.in_place, "the GPU was busy: the frame is staged");
    let alone = pair.damaged.counters().damage.copies_alone;
    let report = pair.damaged.render(&pair.a);
    assert_eq!(report.outcome, Outcome::IdenticalComposite, "{report:?}");
    assert_eq!(
        pair.damaged.counters().damage.copies_alone,
        alone,
        "nothing submitted"
    );
    let retiring = pair.damaged.counters().store.retiring_bytes;
    if !common::running(&shared, &busy) {
        return None;
    }
    assert!(retiring > 0, "the freed block waits");
    wait_done(&mut pair.damaged);
    delta.reset();
    pair.damaged.apply(&delta);
    assert_eq!(pair.damaged.counters().store.retiring_bytes, 0);
    Some(())
}

/// A 4 by 4 texture no kind samples, and a write of all of it.
fn unsampled_texture(shared: &DeviceShared) -> wgpu::Texture {
    shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("a texture no kind samples"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn whole_write(texture: &wgpu::Texture) -> TextureWrite<'_> {
    TextureWrite {
        texture,
        mip_level: 0,
        origin: wgpu::Origin3d::ZERO,
        size: texture.size(),
        data: &[7; 64],
    }
}

/// A frame that awaits a resync ends the frame it began: the FULL delta's
/// apply after it runs its own completion check. The mode the earlier
/// frames saw is in place (losing the contents waited for the GPU); by the
/// FULL delta the window's last submission is a texture copy sent alone
/// behind a busy pass, so a fresh check finds it running and stages.
#[test]
fn a_frame_awaiting_a_resync_ends_its_frame() {
    common::busy_group();
    common::until_busy(a_frame_awaiting_a_resync_once);
}

/// One try of [`a_frame_awaiting_a_resync_ends_its_frame`]: `None` when the
/// busy pass had ended by its check.
fn a_frame_awaiting_a_resync_once() -> Option<()> {
    let shared = common::shared();
    let mut pair = Pair::new(config(CLEAR));
    pair.apply(&one_quad(0, [20.0, 20.0, 60.0, 50.0]));
    assert_eq!(pair.render().outcome, Outcome::Full);
    wait_done(&mut pair.damaged);
    pair.damaged.simulate_content_loss();
    let waiting = pair.render();
    assert!(waiting.awaiting_resync, "{waiting:?}");
    let busy = keep_busy(&shared);
    let texture = unsampled_texture(&shared);
    assert!(pair.damaged.write_texture(&whole_write(&texture)));
    let waiting = pair.render();
    assert!(waiting.awaiting_resync, "{waiting:?}");
    let mut full = one_quad(0, [20.0, 20.0, 60.0, 50.0]);
    write_quad(&mut full, 0, [20.0, 20.0, 60.0, 50.0], BLUE);
    full.flags.insert(DeltaFlags::FULL);
    let applied = pair.damaged.apply(&full);
    if !common::running(&shared, &busy) {
        return None;
    }
    assert!(
        !applied.in_place,
        "a fresh completion check saw the texture copy still running"
    );
    wait_done(&mut pair.damaged);
    pair.reference.apply(&full);
    assert_eq!(pair.render().outcome, Outcome::Full);
    assert_eq!(pair.differing(), 0);
    Some(())
}

/// A frame that awaits a resync ends the frame it began, so the next frame
/// reads the device's state again: a device lost while the window awaits a
/// resync is reported lost, not still awaiting.
#[test]
fn a_device_lost_while_awaiting_a_resync_is_reported() {
    // Its own device: destroying the shared one would end the other tests.
    let shared = common::device(&DeviceOptions::default());
    let mut window = WindowRenderer::new(&shared, config(CLEAR));
    let target = RetainedTarget::new(&shared, WIDTH, HEIGHT);
    window.apply(&one_quad(0, [20.0, 20.0, 60.0, 50.0]));
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    window.simulate_content_loss();
    let waiting = window.render(&target);
    assert!(
        waiting.awaiting_resync && !waiting.device_lost,
        "{waiting:?}"
    );
    shared.device().destroy();
    let _ = shared.poll(wgpu::PollType::wait_indefinitely());
    assert!(shared.is_lost(), "destroying the device reports its loss");
    let report = window.render(&target);
    assert!(
        report.device_lost,
        "the next frame reads the loss: {report:?}"
    );
}

/// A frame during which an upload wait timed out (a buffer or region may
/// have been reused while the GPU read it) leaves no picture to trust: the
/// next frame is drawn whole, whether the frame drew or had nothing to
/// draw.
#[test]
fn a_frame_whose_upload_wait_timed_out_leaves_no_picture() {
    let mut pair = Pair::new(config(CLEAR));
    let mut delta = one_quad(0, [20.0, 20.0, 60.0, 50.0]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    // Drawn in rects.
    delta.reset();
    write_quad(&mut delta, 0, [20.0, 20.0, 60.0, 50.0], BLUE);
    pair.apply(&delta);
    pair.damaged.time_out_an_upload_wait();
    assert!(matches!(pair.render().outcome, Outcome::Damaged(_)));
    assert!(!pair.damaged.damage_rects().is_empty());
    assert_eq!(pair.render().outcome, Outcome::Full, "after a drawn frame");
    assert!(
        pair.damaged.damage_rects().is_empty(),
        "a frame drawn whole for want of a picture gathered no rects"
    );
    // Nothing to draw.
    delta.reset();
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full, "the resync's apply");
    assert_eq!(pair.render().outcome, Outcome::IdenticalComposite);
    pair.damaged.time_out_an_upload_wait();
    assert_eq!(pair.render().outcome, Outcome::IdenticalComposite);
    assert_eq!(
        pair.render().outcome,
        Outcome::Full,
        "after an identical frame"
    );
    assert_eq!(pair.differing(), 0);
}

/// A texture write while no drawn kind samples textures damages nothing:
/// the frame after it has nothing to draw, and the write's copy goes out
/// on its own.
#[test]
fn a_texture_write_no_kind_samples_damages_nothing() {
    let shared = common::shared();
    let mut pair = Pair::new(config(CLEAR));
    pair.apply(&one_quad(0, [20.0, 20.0, 60.0, 50.0]));
    assert_eq!(pair.render().outcome, Outcome::Full);
    let texture = unsampled_texture(&shared);
    let alone = pair.damaged.counters().damage.copies_alone;
    assert!(pair.damaged.write_texture(&whole_write(&texture)));
    assert_eq!(pair.render().outcome, Outcome::IdenticalComposite);
    assert_eq!(pair.damaged.counters().damage.copies_alone, alone + 1);
    assert_eq!(pair.differing(), 0);
}

/// A damage area that a running submission may still read is not written
/// in place: with the GPU busy, damaged frames in a row (whose full lists
/// write nothing) stage their lists once every area is taken, and the
/// picture is a full redraw's.
#[test]
fn a_damage_area_still_read_is_staged() {
    common::busy_group();
    common::until_busy(a_damage_area_still_read_once);
}

/// One try of [`a_damage_area_still_read_is_staged`]: `None` when the busy pass
/// had ended by its check.
fn a_damage_area_still_read_once() -> Option<()> {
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
    let lead = shared
        .submit(encoder.finish())
        .expect("a live device submits");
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
    if staged == 0 && !common::running(&shared, &lead) {
        return None;
    }
    assert!(staged > 0, "no damage list was staged behind the busy GPU");
    assert_eq!(pair.differing(), 0);
    Some(())
}

/// A frame that does not read the full lists (drawn in rects, or not
/// drawn) but whose patch of them goes to their ring region by a staged
/// copy (a running frame reads the region, and every other region too)
/// tags that region with the submission that carries the copy. Otherwise a
/// later frame that learns the region's old reader is done, while the copy
/// is still held back, writes the region in place, and the copy, landing
/// later, undoes the write: the next full frame draws stale lists. (Such a
/// frame builds no lists: the next frame drawn whole does, F-771.)
///
/// The frames: A, B and C drawn whole while a busy pass holds the GPU, so
/// each ring region is read by one of them (B also stages a record write;
/// C lengthens two runs, so it lays the lists out again with room); a
/// marker after C, then a second busy pass; D shortens one of those runs,
/// a patch staged into C's region, which must then be tagged with the
/// submission carrying the copy. Once the marker is done, E stages a
/// record write into the staging region B used, whose check learns that B
/// is done, and patches the lists; the full redraw that follows must draw
/// them. Whether E's patch would have gone in under D's copy depends on
/// when the GPU runs the copy, so the tag is what is checked. The busy
/// passes only make the writes staged: a run where the GPU got ahead of
/// them (a loaded machine) is tried again. In a third arm D's patch passes
/// the ranges a staged write takes, so the whole list goes, staged, to the
/// oldest region (the write a build makes), and that region must be
/// tagged the same way.
#[test]
fn a_list_staged_by_a_frame_that_does_not_read_it_is_not_written_under_its_copy() {
    common::busy_group();
    for arm in [StagedArm::Drawn, StagedArm::NotDrawn, StagedArm::Whole] {
        let armed = (0..4).any(|_| list_staged_then_patched(arm));
        assert!(armed, "{arm:?}: the GPU never held the writes staged");
    }
}

/// How frame D of [`list_staged_then_patched`] changes the lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StagedArm {
    /// D shortens segment 0, on the target: drawn in rects, its patch
    /// staged as ranges.
    Drawn,
    /// D shortens segment 1, off the target: not drawn, its patch staged
    /// as ranges.
    NotDrawn,
    /// As `NotDrawn`, and D shortens every other one of [`WIDE`] runs off
    /// the target: more ranges than a staged write takes (64), so the
    /// whole list goes to the oldest region, staged, as a build's would.
    Whole,
}

/// The runs of four quads off the target that [`StagedArm::Whole`] adds
/// after segment 5; D shortens half of them, each apart from the next.
const WIDE: u32 = 140;

/// D as `arm` says. Returns whether the busy GPU held B's and D's writes
/// staged, so the run checked something.
fn list_staged_then_patched(arm: StagedArm) -> bool {
    let drawn = arm == StagedArm::Drawn;
    let shared = common::shared();
    let mut pair = Pair::new(config(CLEAR));
    // Long enough that the first busy pass outlasts frames A to D (a pass
    // of 20,000 iterations sometimes did not).
    let busy = common::busy_pipeline(&shared, 200_000);
    let busy_target = target();
    let submit = |busy_pass: bool| {
        let mut encoder = shared
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        if busy_pass {
            common::busy_pass(&mut encoder, &busy, &busy_target);
        }
        shared
            .submit(encoder.finish())
            .expect("a live device submits")
    };
    // Segment 0 on the target, 1 off it, 2 the one rewritten to stage; the
    // wide runs after them.
    let mut delta = one_quad(2, [100.0, 60.0, 120.0, 80.0]);
    write_quads(&mut delta, 0, &staged_run(20.0, 1, 0));
    write_quads(&mut delta, 1, &staged_run(400.0, 1, 0));
    if arm == StagedArm::Whole {
        for index in 0..WIDE {
            write_quads(&mut delta, 6 + index, &staged_run(400.0, 4, 0));
        }
    }
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    while !pair.damaged.poll_completion() {
        std::thread::yield_now();
    }
    let b_staged = staged_frames_a_to_c(&mut pair, submit);
    let readers = submit(false);
    submit(true);
    // D: a run a quad shorter, patched into C's region, which C still
    // reads: staged (in the whole arm, the whole list into the oldest
    // region, which A still reads).
    let encode = pair.damaged.counters().encode;
    delta.reset();
    if drawn {
        write_quads(&mut delta, 0, &staged_run(20.0, 1, 1));
    } else {
        write_quads(&mut delta, 1, &staged_run(400.0, 1, 1));
    }
    if arm == StagedArm::Whole {
        for index in (0..WIDE).step_by(2) {
            write_quads(&mut delta, 6 + index, &staged_run(400.0, 3, 1));
        }
    }
    pair.apply(&delta);
    let alone = pair.damaged.counters().damage.copies_alone;
    let report = pair.render();
    if drawn {
        assert!(matches!(report.outcome, Outcome::Damaged(_)), "{report:?}");
    } else {
        assert_eq!(report.outcome, Outcome::IdenticalComposite);
    }
    assert!(
        report.lists_patched && !report.lists_built,
        "{arm:?}: {report:?}"
    );
    let now = pair.damaged.counters().encode;
    if !b_staged || now.order_staged == encode.order_staged {
        return false;
    }
    assert_eq!(
        now.order_patch_fallbacks > encode.order_patch_fallbacks,
        arm == StagedArm::Whole,
        "{arm:?}: only the whole arm's patch passes the staged ranges"
    );
    if !drawn {
        assert_eq!(
            pair.damaged.counters().damage.copies_alone,
            alone + 1,
            "the identical frame's staged copy went out alone"
        );
    }
    let (tag, last) = pair.damaged.order_region_tag();
    assert_eq!(
        tag, last,
        "{arm:?}: D's region is tagged with the submission carrying its copy"
    );
    // E: A to C done. Segment 2 rewritten (staged, in the staging region B
    // used) and segment 0 in new colours, a quad longer than D left it or
    // a quad shorter than C did, which the lists' room holds: patched.
    shared
        .wait(&readers, std::time::Duration::from_secs(10))
        .expect("the full frames complete");
    delta.reset();
    write_quad(&mut delta, 2, [100.0, 60.0, 120.0, 80.0], BLUE);
    let count = if drawn { 2 } else { 1 };
    write_quads(&mut delta, 0, &staged_run(20.0, count, 2));
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        matches!(report.outcome, Outcome::Damaged(_)),
        "{arm:?}: {report:?}"
    );
    assert!(report.lists_patched, "{arm:?}: {report:?}");
    while !pair.damaged.poll_completion() {
        std::thread::yield_now();
    }
    pair.damaged.render_full(&pair.a);
    assert_eq!(
        pair.differing(),
        0,
        "{arm:?}: the full lists hold the patch"
    );
    true
}

/// Frames A to C of [`list_staged_then_patched`], each drawn whole, the
/// first busy pass submitted after A's apply. A (written in place: the GPU
/// was idle at its apply) and B (segment 2 rewritten in place in its
/// block, staged): each lists built again (a segment added). C: segments
/// 0 and 1 a quad longer, which the exact lists have no room for: built
/// again with room. Returns whether B's write was staged.
fn staged_frames_a_to_c(pair: &mut Pair, submit: impl Fn(bool) -> wgpu::SubmissionIndex) -> bool {
    let staged = |pair: &Pair| pair.damaged.counters().upload.frames_staged;
    let mut delta = FrameDelta::new();
    let mut b_staged = false;
    for index in 3..6u32 {
        if index < 5 {
            let x = 30.0 * index as f32;
            write_quad(&mut delta, index, [x, 120.0, x + 20.0, 140.0], BLUE);
        } else {
            write_quads(&mut delta, 0, &staged_run(20.0, 2, 0));
            write_quads(&mut delta, 1, &staged_run(400.0, 2, 0));
        }
        if index == 4 {
            write_quad(&mut delta, 2, [100.0, 60.0, 120.0, 80.0], RED);
        }
        let before = staged(pair);
        pair.apply(&delta);
        delta.reset();
        if index == 3 {
            submit(true);
        }
        let report = if index < 5 {
            pair.damaged.render_full(&pair.a)
        } else {
            pair.render()
        };
        assert_eq!(report.outcome, Outcome::Full, "frame {index}");
        assert!(report.lists_built, "frame {index}");
        assert_eq!(
            report.spare_slots > 0,
            index == 5,
            "frame {index}: only C's lists have room"
        );
        if index == 3 {
            assert_eq!(staged(pair), before, "A is written in place");
        } else if index == 4 {
            b_staged = staged(pair) > before;
        }
    }
    b_staged
}

/// A run of `count` quads from `x`, each its own colour, `set` the write's
/// ([`list_staged_then_patched`]): a count's change readdresses only the
/// run's records, and a list that kept a write's addresses draws that
/// write's colours.
fn staged_run(x: f32, count: u32, set: u8) -> Vec<QuadRec> {
    (0..count)
        .map(|at| {
            let x = x + 4.0 * at as f32;
            let color = Color::rgba(200 - 60 * set, 40 * at as u8, 60 + 60 * set, 255);
            literal([x, 20.0, x + 4.0, 40.0], color, 0)
        })
        .collect()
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
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), scroll);
    pair.apply(&delta);
    let report = pair.render();
    assert_ne!(report.outcome, Outcome::IdenticalComposite, "a viewport");
    assert_eq!(pair.differing(), 0, "a viewport");
    // Plain again: the quad the viewport hid is drawn again in rects.
    delta.reset();
    delta.write_row(PropId::new(1, 0).expect("small"), plain);
    pair.damaged_holding(&delta, [150, 100, 180, 130], "plain again");
}

/// Damage lists with full records: a grid of cells, each one run of
/// quads (a flat rounded outer one, a middle one that is now and then a
/// gradient, and on some cells an inset shadow), under big translucent
/// overlays. At a slim threshold of 0 every slim block between full entries
/// is cut out, so an overlay's damage rect, over many cells, draws its
/// cells' list in several slim and full draws. Frame upon frame of
/// recoloured overlays and flipped cells is drawn in damaged rects and
/// equals a full redraw by the full pipeline alone.
#[test]
fn damage_lists_with_full_records_draw_right() {
    const COLUMNS: u32 = 12;
    const CELLS: u32 = COLUMNS * 9;
    const OVERLAYS: u32 = 3;
    let cell = |index: u32, gradient: bool| -> Vec<QuadRec> {
        let (x, y) = (
            (index % COLUMNS) as f32 * 20.0,
            (index / COLUMNS) as f32 * 20.0,
        );
        let outer = literal([x + 2.0, y + 2.0, x + 18.0, y + 18.0], BLUE, 0).with_radii([3.0; 4]);
        let middle = literal([x + 4.0, y + 4.0, x + 16.0, y + 16.0], RED, 0);
        let middle = if gradient {
            middle.with_gradient(Paint::Literal(Color::rgba(250, 220, 40, 230)), 135.0)
        } else {
            middle
        };
        let mut quads = vec![outer, middle];
        if index.is_multiple_of(5) {
            quads.push(QuadRec::inset_shadow(
                [x + 3.0, y + 3.0, x + 17.0, y + 17.0],
                Paint::Literal(Color::rgba(10, 10, 20, 200)),
                [1.5, 1.5],
                2.0,
                0.0,
                RowIndex::ZERO,
            ));
        }
        quads
    };
    let overlay = |index: u32, shade: u8| -> QuadRec {
        let left = 15.0 + index as f32 * 70.0;
        literal(
            [left, 25.0, left + 90.0, 150.0],
            Color::rgba(shade, 255 - shade, 128, 90),
            0,
        )
    };
    let mut pair = Pair::new(config(CLEAR));
    pair.damaged.set_quad_split(0, true);
    pair.reference.set_quad_split(SLIM_MIN, false);
    let mut rng = Rng(0x3c6e_f372_fe94_f82b);
    let mut gradients: Vec<bool> = (0..CELLS).map(|_| rng.below(4) == 0).collect();
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    for index in 0..CELLS {
        write_quads(&mut delta, index, &cell(index, gradients[index as usize]));
    }
    for index in 0..OVERLAYS {
        write_quads(&mut delta, CELLS + index, &[overlay(index, 40)]);
    }
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    assert_eq!(pair.differing(), 0, "the first frame");
    let (mut damaged, mut split) = (0u32, 0u32);
    for frame in 1..=40u32 {
        delta.reset();
        if frame % 2 == 1 {
            let index = rng.below(u64::from(OVERLAYS)) as u32;
            write_quads(
                &mut delta,
                CELLS + index,
                &[overlay(index, (frame * 37) as u8)],
            );
        } else {
            for _ in 0..=rng.below(2) {
                let index = rng.below(u64::from(CELLS)) as u32;
                gradients[index as usize] = !gradients[index as usize];
                write_quads(&mut delta, index, &cell(index, gradients[index as usize]));
            }
        }
        pair.apply(&delta);
        let report = pair.render();
        let what = format!("frame {frame}");
        if matches!(report.outcome, Outcome::Damaged(_)) {
            damaged += 1;
            // Under an overlay's rect the cells' list is cut: slim draws
            // between the full ones.
            split += u32::from(report.full_draws > 0 && report.draws > report.full_draws + 1);
        }
        pair.assert_reserved(&what);
        assert_eq!(pair.differing(), 0, "{what}: {report:?}");
    }
    assert!(damaged > 30, "{damaged} frames drawn in rects");
    assert!(split > 10, "{split} frames drew split damage lists");
}

/// Segments 0 and 1 as two quads side by side, drawn whole: the lists
/// built, nothing waiting.
fn lists_built_once(config: WindowConfig) -> Pair {
    let mut delta = one_quad(0, [10.0, 10.0, 30.0, 30.0]);
    write_quad(&mut delta, 1, [40.0, 10.0, 60.0, 30.0], BLUE);
    lists_built_from(config, &delta)
}

/// `delta` drawn whole: the lists built (exactly, the first build),
/// nothing waiting.
fn lists_built_from(config: WindowConfig, delta: &FrameDelta) -> Pair {
    let mut pair = Pair::new(config);
    pair.apply(delta);
    let report = pair.render();
    assert!(
        report.outcome == Outcome::Full && report.lists_built,
        "{report:?}"
    );
    assert!(!pair.damaged.lists_waiting());
    pair
}

/// A frame drawn in rects (or not drawn) that changed the lists builds
/// nothing and leaves them waiting (F-771), and its picture equals a full
/// redraw.
fn left_waiting(pair: &mut Pair, delta: &FrameDelta, drawn: bool, what: &str) -> FrameReport {
    let builds = pair.damaged.counters().encode.list_builds;
    pair.apply(delta);
    let report = pair.render();
    if drawn {
        assert!(
            matches!(report.outcome, Outcome::Damaged(_)),
            "{what}: {report:?}"
        );
    } else {
        assert_eq!(report.outcome, Outcome::IdenticalComposite, "{what}");
    }
    assert!(
        !report.lists_built && !report.lists_patched && report.order_bytes == 0,
        "{what}: {report:?}"
    );
    assert!(pair.damaged.lists_waiting(), "{what}: the lists wait");
    assert_eq!(pair.damaged.counters().encode.list_builds, builds, "{what}");
    assert_eq!(pair.differing(), 0, "{what}");
    report
}

/// The next frame drawn whole builds the lists that waited: its report
/// says so and its order bytes are the whole list's (the count reported
/// is the built lists'); the lists equal what building the same painter
/// list and layers again gives; and the picture equals a full redraw.
/// Ends on a frame drawn whole that keeps its picture.
fn built_whole(pair: &mut Pair, what: &str) -> FrameReport {
    assert!(pair.damaged.lists_waiting(), "{what}: the lists wait");
    let report = pair.damaged.render_full(&pair.a);
    assert!(
        report.lists_built && !pair.damaged.lists_waiting(),
        "{what}: {report:?}"
    );
    assert_eq!(
        report.order_bytes,
        u64::from(report.ordered_instances.max(4)) * 4,
        "{what}: the whole list written: {report:?}"
    );
    assert_eq!(pair.differing(), 0, "{what}");
    let built = pair.damaged.draw_lists();
    pair.damaged.build_lists_again();
    assert!(pair.damaged.render_full(&pair.a).lists_built, "{what}");
    assert_eq!(
        pair.damaged.draw_lists(),
        built,
        "{what}: the lists a fresh build gives"
    );
    // A frame drawn whole through `render` keeps its picture, so frames in
    // rects may follow; with current lists it builds nothing.
    let again = pair.render();
    assert!(
        again.outcome == Outcome::Full && !again.lists_built && !again.lists_patched,
        "{what}: {again:?}"
    );
    report
}

/// Frames drawn in rects that add segments build no lists: the next frame
/// drawn whole builds them once, and draws them (F-771).
#[test]
fn frames_drawn_in_rects_leave_the_lists_to_the_next_frame_drawn_whole() {
    let mut pair = lists_built_once(config(CLEAR));
    let mut delta = FrameDelta::new();
    for index in 2..5u32 {
        delta.reset();
        let x = 10.0 + 30.0 * (index - 2) as f32;
        write_quad(&mut delta, index, [x, 100.0, x + 20.0, 120.0], RED);
        left_waiting(&mut pair, &delta, true, &format!("segment {index} added"));
    }
    let report = built_whole(&mut pair, "three segments added");
    assert_eq!(report.ordered_instances, 5, "{report:?}");
    #[cfg(feature = "metrics")]
    assert!(
        report.lists_built_deferred,
        "the build waited for a frame drawn whole: {report:?}"
    );
}

/// A layer change alone (a quad moved over a line, its records as many)
/// drawn in rects leaves the lists waiting too. A quad moved over a quad
/// would not do: runs of one kind share a layer. Lists not built again
/// would draw the quad under the line (quads draw first in a layer), so
/// the picture tells too.
#[test]
fn a_layer_change_drawn_in_rects_leaves_the_lists_waiting() {
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    let line = LineRec::new(
        [10.0, 20.0],
        [40.0, 20.0],
        6.0,
        Paint::Literal(BLUE),
        RowIndex::ZERO,
    );
    write_lines(&mut delta, 0, &[line]);
    write_quad(&mut delta, 1, [60.0, 10.0, 80.0, 30.0], RED);
    let mut pair = lists_built_from(config(CLEAR), &delta);
    let layers = pair.damaged.layers();
    delta.reset();
    write_quad(&mut delta, 1, [15.0, 10.0, 35.0, 30.0], RED);
    left_waiting(&mut pair, &delta, true, "the quad over the line");
    assert_ne!(pair.damaged.layers(), layers, "a layer changed");
    built_whole(&mut pair, "a layer change");
}

/// Lists that wait for a build are not patched: a frame drawn in rects
/// that changes only addresses tries no patch (no `order_patches`, no
/// `order_relayouts`), and the next frame drawn whole builds them.
#[test]
fn lists_that_wait_are_not_patched() {
    let mut pair = lists_built_once(config(CLEAR));
    let mut delta = FrameDelta::new();
    write_quad(&mut delta, 2, [10.0, 100.0, 30.0, 120.0], RED);
    left_waiting(&mut pair, &delta, true, "segment 2 added");
    let before = pair.damaged.counters().encode;
    delta.reset();
    let quads = [
        literal([10.0, 10.0, 30.0, 30.0], RED, 0),
        literal([10.0, 40.0, 30.0, 60.0], RED, 0),
    ];
    write_quads(&mut delta, 0, &quads);
    left_waiting(&mut pair, &delta, true, "segment 0 a quad longer");
    let after = pair.damaged.counters().encode;
    assert_eq!(
        (after.order_patches, after.order_relayouts),
        (before.order_patches, before.order_relayouts),
        "no patch tried"
    );
    // The frame drawn whole changes addresses too. The address change in
    // rects asked for room (F-855): had the build been made then, this
    // frame's change would have patched it, so the build is one that
    // waited.
    delta.reset();
    write_quads(&mut delta, 0, &quads[..1]);
    pair.apply(&delta);
    let report = built_whole(&mut pair, "an address change on waiting lists");
    #[cfg(feature = "metrics")]
    assert!(report.lists_built_deferred, "{report:?}");
    #[cfg(not(feature = "metrics"))]
    let _ = report;
}

/// A structural change drawn in rects, then the first address change on a
/// frame drawn whole: that frame asks for room and builds with it, a build
/// of its own (had the exact build been made when asked for, its patch
/// would have failed on it and built).
#[test]
fn the_first_address_change_drawn_whole_builds_its_own_lists_with_room() {
    let mut pair = left_exact(None, 1);
    let mut delta = FrameDelta::new();
    write_quads(&mut delta, 0, &room_column());
    pair.apply(&delta);
    let report = built_whole(&mut pair, "an address change drawn whole");
    assert!(report.spare_slots > 0, "built with room: {report:?}");
    #[cfg(feature = "metrics")]
    assert!(!report.lists_built_deferred, "{report:?}");
}

/// Five quads in a column: segment 0's in the tests of lists with room.
fn room_column() -> Vec<QuadRec> {
    (0..5)
        .map(|at| {
            let top = 10.0 + 30.0 * at as f32;
            literal([10.0, top, 30.0, top + 20.0], RED, 0)
        })
        .collect()
}

/// Segment 0 four quads of [`room_column`] and segment 1 one quad, the
/// lists built (exactly); then segment 0 a quad longer on a frame drawn in
/// rects: the exact lists have no room, so they wait for a build with
/// room. A build with room keeps a quarter of the records as slack, so the
/// lists need four records for a spare slot.
fn left_without_room() -> Pair {
    let quads = room_column();
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    write_quads(&mut delta, 0, &quads[..4]);
    write_quad(&mut delta, 1, [40.0, 10.0, 60.0, 30.0], BLUE);
    let mut pair = lists_built_from(config(CLEAR), &delta);
    let relayouts = pair.damaged.counters().encode.order_relayouts;
    delta.reset();
    write_quads(&mut delta, 0, &quads);
    left_waiting(&mut pair, &delta, true, "segment 0 a quad longer");
    assert_eq!(
        pair.damaged.counters().encode.order_relayouts,
        relayouts + 1,
        "the exact lists had no room"
    );
    pair
}

/// [`left_without_room`], then the next frame drawn whole: it builds the
/// lists with spare slots, a build that waited for it.
fn lists_with_room() -> Pair {
    let mut pair = left_without_room();
    let report = built_whole(&mut pair, "a patch with no room");
    assert!(report.spare_slots > 0, "built with room: {report:?}");
    #[cfg(feature = "metrics")]
    assert!(report.lists_built_deferred, "{report:?}");
    pair
}

/// A patch the lists have no room for, on a frame drawn in rects, leaves
/// them waiting for a build with room: the next frame drawn whole builds
/// them with spare slots, and a later frame drawn in rects patches them.
#[test]
fn a_patch_with_no_room_drawn_in_rects_leaves_a_build_with_room() {
    let mut pair = lists_with_room();
    // The room takes the next such change, drawn in rects.
    let mut delta = FrameDelta::new();
    write_quads(&mut delta, 0, &room_column()[..4]);
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        matches!(report.outcome, Outcome::Damaged(_)) && report.lists_patched,
        "{report:?}"
    );
    assert!(!pair.damaged.lists_waiting());
    assert_eq!(pair.differing(), 0);
}

/// A patch that fails partway, on a frame drawn in rects, leaves the lists
/// it wrote part of waiting: a later address frame in rects tries no patch
/// on them, and the next frame drawn whole builds what a fresh build
/// gives.
#[test]
fn a_patch_that_fails_partway_leaves_the_lists_to_a_whole_build() {
    let mut pair = lists_with_room();
    let before = pair.damaged.counters().encode;
    let lists = pair.damaged.draw_lists();
    // Segment 0 a quad shorter, which fits its span (written first), and
    // segment 1 seven quads longer, which no spare slot in reach holds.
    let long: Vec<QuadRec> = (0..8)
        .map(|at| {
            let left = 40.0 + 22.0 * at as f32;
            literal([left, 10.0, left + 20.0, 30.0], BLUE, 0)
        })
        .collect();
    let mut delta = FrameDelta::new();
    write_quads(&mut delta, 0, &room_column()[..4]);
    write_quads(&mut delta, 1, &long);
    left_waiting(&mut pair, &delta, true, "a patch that failed partway");
    let after = pair.damaged.counters().encode;
    assert_eq!(
        (after.order_relayouts, after.order_patches),
        (before.order_relayouts + 1, before.order_patches),
        "the patch failed"
    );
    assert_ne!(
        pair.damaged.draw_lists().0,
        lists.0,
        "segment 0's span was written before the patch failed"
    );
    // Segment 0 back: an address change, and no patch tried on lists that
    // wait.
    delta.reset();
    write_quads(&mut delta, 0, &room_column());
    left_waiting(&mut pair, &delta, true, "segment 0 back");
    assert_eq!(
        pair.damaged.counters().encode.order_relayouts,
        after.order_relayouts
    );
    built_whole(&mut pair, "lists a failed patch wrote part of");
}

/// A structural change after a patch with no room, both on frames drawn
/// in rects, leaves an exact build waiting: a structural frame built its
/// lists exactly before builds waited, and still does.
#[test]
fn a_structural_change_after_a_failed_patch_builds_exactly() {
    let mut pair = left_without_room();
    let mut delta = FrameDelta::new();
    write_quad(&mut delta, 2, [40.0, 150.0, 60.0, 170.0], RED);
    left_waiting(&mut pair, &delta, true, "segment 2 added");
    let report = built_whole(&mut pair, "a structural change after a failed patch");
    assert_eq!(report.spare_slots, 0, "built exactly: {report:?}");
}

/// Segment 0 four quads of [`room_column`], segment 1 `ones` quads in a
/// row, drawn whole (the lists built exactly, `direct_min` set first);
/// then segment 2 added on a frame drawn in rects: an exact build waits.
fn left_exact(direct_min: Option<u32>, ones: u32) -> Pair {
    let mut pair = Pair::new(config(CLEAR));
    if let Some(direct_min) = direct_min {
        pair.damaged.set_direct_min(direct_min);
    }
    let row: Vec<QuadRec> = (0..ones)
        .map(|at| {
            let left = 40.0 + 22.0 * at as f32;
            literal([left, 10.0, left + 20.0, 30.0], BLUE, 0)
        })
        .collect();
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    write_quads(&mut delta, 0, &room_column()[..4]);
    write_quads(&mut delta, 1, &row);
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        report.outcome == Outcome::Full && report.lists_built && report.spare_slots == 0,
        "built exactly: {report:?}"
    );
    delta.reset();
    write_quad(&mut delta, 2, [40.0, 150.0, 60.0, 170.0], RED);
    left_waiting(&mut pair, &delta, true, "segment 2 added");
    pair
}

/// A structural change, then an address change, on frames drawn in rects:
/// the exact build that waits takes the room the address change's patch
/// would have asked for on it, so the next frame drawn whole builds the
/// lists with spare slots once and a later address change drawn in rects
/// patches them, where an exact build would fail that patch and build
/// again (F-855).
#[test]
fn an_address_change_on_lists_waiting_for_an_exact_build_asks_for_room() {
    let mut pair = left_exact(None, 1);
    let builds = pair.damaged.counters().encode.list_builds;
    let quads = room_column();
    let mut delta = FrameDelta::new();
    write_quads(&mut delta, 0, &quads);
    left_waiting(&mut pair, &delta, true, "segment 0 a quad longer");
    let report = built_whole(&mut pair, "a structural, then an address change");
    assert!(report.spare_slots > 0, "built with room: {report:?}");
    // Built once, and once more by `built_whole`'s own check.
    let builds = builds + 2;
    assert_eq!(pair.damaged.counters().encode.list_builds, builds);
    delta.reset();
    write_quads(&mut delta, 0, &quads[..4]);
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        matches!(report.outcome, Outcome::Damaged(_)) && report.lists_patched,
        "the next address change patched: {report:?}"
    );
    assert!(!pair.damaged.lists_waiting());
    assert_eq!(pair.damaged.counters().encode.list_builds, builds);
    assert_eq!(pair.differing(), 0);
}

/// An address change that slack cannot take (its segment holds
/// `direct_min` records of its kind) on lists waiting for an exact build
/// leaves the build exact, as its failed patch would have.
#[test]
fn an_address_change_past_the_direct_minimum_on_waiting_lists_builds_exactly() {
    // Segment 1's four quads stay ordered, so a build with slack would
    // keep a spare slot.
    let mut pair = left_exact(Some(5), 4);
    let mut delta = FrameDelta::new();
    write_quads(&mut delta, 0, &room_column());
    left_waiting(&mut pair, &delta, true, "segment 0 at the direct minimum");
    let report = built_whole(&mut pair, "an address change slack cannot take");
    assert_eq!(report.spare_slots, 0, "built exactly: {report:?}");
}

/// A wish for room is kept: an address change that slack cannot take,
/// after one that asked for room, on lists waiting for an exact build,
/// leaves the build with spans, which the next address change patches.
#[test]
fn a_wish_for_room_outlasts_a_later_address_change_slack_cannot_take() {
    // Segment 1's five quads stay ordered until they reach the direct
    // minimum, six.
    let mut pair = left_exact(Some(6), 5);
    let mut delta = FrameDelta::new();
    write_quads(&mut delta, 0, &room_column());
    left_waiting(&mut pair, &delta, true, "segment 0 a quad longer");
    delta.reset();
    let row: Vec<QuadRec> = (0..6)
        .map(|at| {
            let left = 40.0 + 22.0 * at as f32;
            literal([left, 10.0, left + 20.0, 30.0], BLUE, 0)
        })
        .collect();
    write_quads(&mut delta, 1, &row);
    left_waiting(&mut pair, &delta, true, "segment 1 at the direct minimum");
    built_whole(&mut pair, "a wish for room, then one slack cannot take");
    // Built with spans (its six ordered records, their slack shared out by
    // sub-list and rounded down, keep no spare slot): the next address
    // change in rects patches them, where exact lists would fail the patch
    // and wait.
    delta.reset();
    write_quads(&mut delta, 0, &room_column()[..4]);
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        matches!(report.outcome, Outcome::Damaged(_)) && report.lists_patched,
        "built with spans, so patched: {report:?}"
    );
    assert!(!pair.damaged.lists_waiting());
    assert_eq!(pair.differing(), 0);
}

/// Address changes past what the store notes, on lists waiting for an
/// exact build: no verdict is read, so the build stays exact, as a patch
/// past the notes builds. 80 one-quad segments off the target (the
/// notes hold 64 with these runs), each a quad longer on a frame not
/// drawn.
#[test]
fn address_changes_past_the_notes_on_waiting_lists_build_exactly() {
    const SEGMENTS: u32 = 80;
    let config = WindowConfig {
        max_runs: 1024,
        ..config(CLEAR)
    };
    let off = |index: u32, quads: u32| -> Vec<QuadRec> {
        let x = 300.0 + 4.0 * index as f32;
        (0..quads)
            .map(|at| {
                literal(
                    [x, 10.0 + 2.0 * at as f32, x + 1.0, 11.0 + 2.0 * at as f32],
                    RED,
                    0,
                )
            })
            .collect()
    };
    let mut delta = FrameDelta::new();
    delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    write_quad(&mut delta, 0, [10.0, 10.0, 30.0, 30.0], BLUE);
    for index in 1..=SEGMENTS {
        write_quads(&mut delta, index, &off(index, 1));
    }
    let mut pair = lists_built_from(config, &delta);
    delta.reset();
    write_quad(&mut delta, SEGMENTS + 1, [40.0, 10.0, 60.0, 30.0], RED);
    left_waiting(&mut pair, &delta, true, "a segment added");
    delta.reset();
    for index in 1..=SEGMENTS {
        write_quads(&mut delta, index, &off(index, 2));
    }
    left_waiting(
        &mut pair,
        &delta,
        false,
        "80 segments a quad longer, off the target",
    );
    let report = built_whole(&mut pair, "address changes past the notes");
    assert_eq!(report.spare_slots, 0, "built exactly: {report:?}");
}

/// Lists that pass the order ring's first region (256 Ki instances) while
/// frames are not drawn grow the ring on the frame drawn whole that builds
/// them, not before: 270 segments of 1,000 quads off the target (each
/// segment at its own point, so none overlaps another) make an identical
/// frame, which builds nothing and grows nothing.
#[test]
fn lists_past_the_ring_left_waiting_grow_it_when_built() {
    const SEGMENTS: u32 = 270;
    let config = WindowConfig {
        max_quads: 1 << 19,
        max_segments: 512,
        ..config(CLEAR)
    };
    let mut pair = lists_built_once(config);
    let mut delta = FrameDelta::new();
    for index in 0..SEGMENTS {
        let x = 300.0 + 2.0 * index as f32;
        let quads = vec![literal([x, 10.0, x + 1.0, 11.0], RED, 0); 1_000];
        write_quads(&mut delta, 2 + index, &quads);
    }
    left_waiting(&mut pair, &delta, false, "270,000 quads off the target");
    assert_eq!(pair.damaged.counters().encode.ring_grows, 0);
    let report = built_whole(&mut pair, "lists past the ring");
    assert_eq!(pair.damaged.counters().encode.ring_grows, 1);
    assert_eq!(report.ordered_instances, 2 + 1_000 * SEGMENTS, "{report:?}");
}

/// A structural frame whose damage turns it whole builds its lists itself,
/// with what an earlier frame in rects left waiting: a build of its own,
/// not one that waited.
#[test]
fn a_structural_frame_drawn_whole_builds_its_own_lists() {
    let mut pair = lists_built_once(config(CLEAR));
    let mut delta = FrameDelta::new();
    write_quad(&mut delta, 2, [10.0, 100.0, 30.0, 120.0], RED);
    left_waiting(&mut pair, &delta, true, "segment 2 added");
    delta.reset();
    write_quad(&mut delta, 3, [0.0, 0.0, WIDTH as f32, HEIGHT as f32], BLUE);
    pair.apply(&delta);
    let report = pair.render();
    assert!(
        report.outcome == Outcome::Full && report.lists_built,
        "{report:?}"
    );
    #[cfg(feature = "metrics")]
    assert!(!report.lists_built_deferred, "{report:?}");
    assert!(!pair.damaged.lists_waiting());
    assert_eq!(pair.differing(), 0);
}

/// Lists left waiting, then a switch to the per-run reference and back:
/// each frame after a switch is drawn whole and builds what it draws.
#[test]
fn waiting_lists_then_a_mode_switch_draw_what_a_full_redraw_does() {
    let mut pair = lists_built_once(config(CLEAR));
    let mut delta = FrameDelta::new();
    write_quad(&mut delta, 2, [10.0, 100.0, 30.0, 120.0], RED);
    left_waiting(&mut pair, &delta, true, "segment 2 added");
    for mode in [EncodeMode::PerRun, EncodeMode::Layered] {
        pair.damaged.set_encode_mode(mode);
        let report = pair.render();
        assert!(
            report.outcome == Outcome::Full && report.lists_built,
            "{mode:?}: {report:?}"
        );
        assert!(!pair.damaged.lists_waiting(), "{mode:?}");
        assert_eq!(pair.differing(), 0, "{mode:?}");
    }
}

/// Segment `index` (key `index`) as a column at `index`'s place: a first
/// run of `first` quads, then a line and a quad by turns, `runs` runs in
/// all (a quad after a line starts a run), every box in `color`.
fn write_column(delta: &mut FrameDelta, index: u32, runs: u32, first: u32, color: Color) {
    let x = 10.0 + 45.0 * index as f32;
    let mut segment = delta.begin_segment(header(index));
    let quads: Vec<QuadRec> = (0..first)
        .map(|at| {
            let y = 4.0 + 10.0 * at as f32;
            literal([x, y, x + 8.0, y + 8.0], color, 0)
        })
        .collect();
    segment.push(&quads);
    for at in 1..runs {
        let y = 4.0 + 10.0 * (first + at) as f32;
        if at % 2 == 1 {
            let line = LineRec::new(
                [x + 12.0, y],
                [x + 30.0, y + 6.0],
                2.0,
                Paint::Literal(color),
                RowIndex::ZERO,
            );
            segment.push(&[line]);
        } else {
            segment.push(&[literal([x + 12.0, y, x + 30.0, y + 6.0], color, 0)]);
        }
    }
    segment.finish();
}

/// One frame of two deltas: segment 1 two runs longer, which the store
/// splices into its painter list, then segment 3's first run a quad longer
/// (its records move, its runs stay), whose addresses it reads at their
/// moved place (F-771). Drawn in its damaged rects and then whole, the
/// picture equals a fresh window's fed the scene in one delta.
#[test]
fn a_splice_and_a_later_address_change_equal_a_fresh_window() {
    let shared = common::shared();
    let mut pair = Pair::new(config(CLEAR));
    let scene = |delta: &mut FrameDelta, runs: [u32; 5], first: [u32; 5]| {
        delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
        for index in 0..5u32 {
            let color = if index % 2 == 0 { RED } else { BLUE };
            let at = index as usize;
            write_column(delta, index, runs[at], first[at], color);
        }
    };
    let mut delta = FrameDelta::new();
    scene(&mut delta, [3; 5], [2; 5]);
    pair.apply(&delta);
    assert_eq!(pair.render().outcome, Outcome::Full);
    let rebuilds = pair.damaged.counters().store.rebuilds;
    #[cfg(feature = "metrics")]
    let splices = pair.damaged.counters().store.splices;
    delta.reset();
    write_column(&mut delta, 1, 5, 2, BLUE);
    pair.apply(&delta);
    delta.reset();
    write_column(&mut delta, 3, 3, 3, BLUE);
    pair.apply(&delta);
    let report = pair.render();
    assert!(matches!(report.outcome, Outcome::Damaged(_)), "{report:?}");
    assert_eq!(
        pair.damaged.counters().store.rebuilds,
        rebuilds,
        "anchor: spliced, not walked"
    );
    #[cfg(feature = "metrics")]
    assert_eq!(pair.damaged.counters().store.splices, splices + 1);
    let mut fresh = WindowRenderer::new(&shared, config(CLEAR));
    delta.reset();
    scene(&mut delta, [3, 5, 3, 3, 3], [2, 2, 2, 3, 2]);
    fresh.apply(&delta);
    assert_eq!(fresh.render_full(&pair.b).outcome, Outcome::Full);
    let picture = |pair: &Pair| pair.a.read_pixels(&shared);
    let fresh_picture = pair.b.read_pixels(&shared);
    assert_eq!(
        differing(&picture(&pair), &fresh_picture),
        0,
        "drawn in rects"
    );
    while !pair.damaged.poll_completion() {
        std::thread::yield_now();
    }
    pair.damaged.render_full(&pair.a);
    assert_eq!(differing(&picture(&pair), &fresh_picture), 0, "drawn whole");
}
