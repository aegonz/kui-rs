//! Quad scenes: a grid of one-quad segments over the retained target,
//! drawn at scale 2, and the deltas that drive it.
//!
//! The flat grid's quads are snapped with square corners; the rounded grid
//! is the scene the old renderer was recorded on (`recorded.rs`): the same
//! rects, corner radius 1 pt, not snapped.
//!
//! - **static**: an empty delta every frame.
//! - **tick**: 100 single-quad rewrites a frame (4,800 bytes of records),
//!   chosen by a fixed generator, each a new literal colour in the same
//!   rect, so no frame changes the structure.
//! - **churn**: 1 % of the segments (at least one) change size class each
//!   frame: each picked segment goes from its one quad to that quad drawn
//!   twice, or back, so its block moves and the picture stays the same.
//! - **churn_mixed**, on a grid made by [`QuadGrid::mixed`]: every segment
//!   draws its quad 1 to [`MIXED_MAX`] times, and 1 % of them (at least
//!   one) take a new count each frame, all drawn from a fixed seed, so
//!   blocks of many size classes are freed and taken side by side. The
//!   copies past the first are one device pixel at the quad's corner, so
//!   the scene covers the target about once: drawn whole, they blended
//!   about 62 targets a frame and made the GPU, not the store, the limit.
//! - **class_flip**: a gradient roams over the grid: each frame the quad
//!   made a gradient the frame before is a flat fill again, and another,
//!   from the fixed generator, turns to a gradient (a class flip each way,
//!   no count or box changed).
//! - **churn_held**: churn with one quad held a gradient (a pointer resting
//!   on a control while prices tick): the first frame turns the grid's
//!   middle quad to a gradient, which moves to the next quad every
//!   [`HOLD_FRAMES`] frames, while 1 % of the segments change size class
//!   each frame, as in churn and from the same generator.
//!
//! [`QuadGrid::gradient_mix`] makes every (B+1)-th quad of a rounded grid a
//! gradient: the `quad_mix` scenes, which measure the quad split's slim
//! blocks of B records between full ones.

use kui_records::{
    DeltaFlags, Footprint, FrameDelta, Layer, Paint, PaletteEntry, PropId, QuadRec, RowIndex,
    RowKind, RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::WindowConfig;
use kui_types::Color;

use super::SceneGrid;

/// The retained target, in device pixels: a 1512 × 982 point window at 2x.
pub const TARGET: (u32, u32) = (3024, 1964);
/// The root row's scale.
pub const SCALE: f32 = 2.0;
/// Quads rewritten by one tick.
pub const TICK_REWRITES: usize = 100;
/// The most copies of its quad a segment of a mixed grid draws.
pub const MIXED_MAX: usize = 130;
/// The frames the churn_held phase's gradient rests on one quad.
pub const HOLD_FRAMES: u32 = 16;
/// The rounded style's corner radius, in points (the recorded row's).
pub const ROUNDED_RADIUS_PT: f32 = 1.0;
const PALETTE: usize = 8;

/// How many quads a scene draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridSize {
    /// 40 × 25 quads.
    K1,
    /// 500 × 290 quads, about 4 × 5 device pixels each.
    K145,
    /// 116 × 75 quads (8,700), about 24 × 24 device pixels each: the
    /// `quad_mix` scenes' large quads. Twenty thousand of that size would
    /// cover the target twice, so the grid holds what covers it once.
    K9,
}

impl GridSize {
    /// The name in reports and bench IDs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::K1 => "1k",
            Self::K145 => "145k",
            Self::K9 => "9k",
        }
    }

    /// Columns and rows.
    pub const fn dims(self) -> (u32, u32) {
        match self {
            Self::K1 => (40, 25),
            Self::K145 => (500, 290),
            Self::K9 => (116, 75),
        }
    }
}

/// How a grid's quads are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuadStyle {
    /// Snapped, square corners.
    Flat,
    /// The old renderer's recorded scene: corner radius 1 pt, not snapped.
    Rounded,
}

impl QuadStyle {
    /// The scene family's name in reports and bench IDs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Flat => "quads",
            Self::Rounded => "rrect",
        }
    }
}

/// What each frame's delta carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Nothing.
    Static,
    /// [`TICK_REWRITES`] single-quad rewrites.
    Tick,
    /// 1 % of the segments change size class.
    Churn,
    /// 1 % of the segments of a mixed grid take a new count of 1 to
    /// [`MIXED_MAX`] quads.
    ChurnMixed,
    /// The list scene's whole scene as a FULL delta (`super::list`).
    First,
    /// The list scene's whole palette rewritten.
    FullTheme,
    /// The list scene's scroll row moved.
    FullScroll,
    /// The list scene's segments re-recorded at a new width.
    Resize,
    /// The list scene's crosshair, two hairs on transform rows under the
    /// root, moved a step.
    Move,
    /// The same crosshair on rows inside the list's scroll content.
    MoveFlat,
    /// One list row re-recorded wider, or back.
    Reshape,
    /// One list row on screen recoloured: a damaged frame's smallest tick.
    TickRow,
    /// [`super::list::TICK_ROWS`] list rows on screen recoloured.
    TickRows,
    /// Row-tree scene (`super::rows`): scroll pane 0 by 1.5 pt (3 px at 2×).
    RowScroll1,
    /// Row-tree scene (`super::rows`): sub-pixel scroll of pane 0 staying on
    /// the same whole device pixel (`IdenticalComposite`).
    RowScrollSubpx,
    /// Row-tree scene (`super::rows`): pan pane 0's container by 1 pt (2 px).
    RowPanPane,
    /// Row-tree scene (`super::rows`): translate root row 0 by 1 pt (2 px).
    RowWhole,
    /// A gradient roams over a quad grid: the last frame's gradient quad
    /// is a flat fill again and another turns to a gradient.
    ClassFlip,
    /// Churn with one quad held a gradient, moved to the next quad every
    /// [`HOLD_FRAMES`] frames.
    ChurnHeld,
}

impl Phase {
    /// The name in reports and bench IDs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Tick => "tick",
            Self::Churn => "churn",
            Self::ChurnMixed => "churn_mixed",
            Self::First => "first",
            Self::FullTheme => "full_theme",
            Self::FullScroll => "full_scroll",
            Self::Resize => "resize",
            Self::Move => "move",
            Self::MoveFlat => "move_flat",
            Self::Reshape => "reshape",
            Self::TickRow => "tick_row",
            Self::TickRows => "tick_rows",
            Self::RowScroll1 => "row_scroll_1",
            Self::RowScrollSubpx => "row_scroll_subpx",
            Self::RowPanPane => "row_pan_pane",
            Self::RowWhole => "row_whole",
            Self::ClassFlip => "class_flip",
            Self::ChurnHeld => "churn_held",
        }
    }
}

/// The app side of a quad grid: every quad as it stands.
#[derive(Debug, Clone)]
pub struct QuadGrid {
    size: GridSize,
    style: QuadStyle,
    quads: Vec<QuadRec>,
    /// How many times each segment draws its quad: 1, 2 in the churn
    /// phase, up to [`MIXED_MAX`] on a mixed grid.
    counts: Vec<u8>,
    /// Made by [`Self::mixed`].
    mixed: bool,
    /// The class_flip and churn_held phases' gradient quad, and its flat
    /// fill.
    roaming: Option<(usize, QuadRec)>,
    /// The churn_held phase's frames so far.
    held: u32,
    palette: Vec<PaletteEntry>,
    rng: u64,
}

impl QuadGrid {
    /// The flat grid of `size`.
    pub fn new(size: GridSize) -> Self {
        Self::with_style(size, QuadStyle::Flat)
    }

    /// The grid of `size` drawn in `style`, half its quads filled from the
    /// palette and half with literal colours.
    pub fn with_style(size: GridSize, style: QuadStyle) -> Self {
        let (cols, rows) = size.dims();
        let (width, height) = (TARGET.0 as f32 / SCALE, TARGET.1 as f32 / SCALE);
        let (cell_w, cell_h) = (width / cols as f32, height / rows as f32);
        let quads: Vec<QuadRec> = (0..rows)
            .flat_map(|row| (0..cols).map(move |col| (col, row)))
            .enumerate()
            .map(|(index, (col, row))| {
                let (x, y) = (col as f32 * cell_w, row as f32 * cell_h);
                let rect = [x + 0.5, y + 0.5, x + cell_w - 0.5, y + cell_h - 0.5];
                let fill = if index.is_multiple_of(2) {
                    Paint::slot((index % PALETTE) as u16)
                } else {
                    Paint::Literal(color(index as u64))
                };
                let quad = QuadRec::new(rect, fill, RowIndex::ZERO);
                match style {
                    QuadStyle::Flat => quad.with_common_flags(flags::SNAP),
                    QuadStyle::Rounded => quad.with_radii([ROUNDED_RADIUS_PT; 4]),
                }
            })
            .collect();
        let palette = (0..PALETTE as u64)
            .map(|i| PaletteEntry::from_color(color(i * 7919)))
            .collect();
        Self {
            size,
            style,
            counts: vec![1; quads.len()],
            mixed: false,
            roaming: None,
            held: 0,
            quads,
            palette,
            rng: 0x2545_f491_4f6c_dd1d,
        }
    }

    /// The grid of `size` with each segment drawing its quad 1 to
    /// [`MIXED_MAX`] times, counts from a fixed seed: for the churn_mixed
    /// phase. On the 1k grid (about 65k quads); the 145k grid's segments
    /// would need about 9.5 M quads, past what a window's slab addresses
    /// with class rounding.
    pub fn mixed(size: GridSize) -> Self {
        let mut grid = Self::new(size);
        grid.mixed = true;
        for index in 0..grid.len() {
            grid.counts[index] = grid.mixed_count();
        }
        grid
    }

    /// The rounded grid of `size` with every (`block` + 1)-th quad a
    /// gradient: slim blocks of `block` records between full ones, for the
    /// `quad_mix` scenes.
    pub fn gradient_mix(size: GridSize, block: usize) -> Self {
        let mut grid = Self::with_style(size, QuadStyle::Rounded);
        for quad in grid.quads.iter_mut().skip(block).step_by(block + 1) {
            *quad = quad.with_gradient(Paint::slot(1), 90.0);
        }
        grid
    }

    /// The scene's size.
    pub const fn size(&self) -> GridSize {
        self.size
    }

    /// The scene's style.
    pub const fn style(&self) -> QuadStyle {
        self.style
    }

    /// Quads (one per segment).
    pub fn len(&self) -> usize {
        self.quads.len()
    }

    /// Whether the grid has no quads.
    pub fn is_empty(&self) -> bool {
        self.quads.is_empty()
    }

    /// A window's capacities for this grid: room for every segment to
    /// hold two quads (the churn phase), or on a mixed grid four times the
    /// most its segments can hold, so the slab's end never caps the
    /// fragmentation churn_mixed measures.
    pub fn config(&self) -> WindowConfig {
        let segments = (self.len() as u32).next_power_of_two().max(4096);
        let most = if self.mixed { 4 * MIXED_MAX } else { 2 };
        WindowConfig {
            max_quads: ((most * self.len()) as u32).next_power_of_two().max(4096),
            max_rows: 16,
            max_segments: segments,
            ..WindowConfig::default()
        }
    }

    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let mut segment = delta.begin_segment(header(index));
        let count = usize::from(self.counts[index]);
        if count == 1 {
            segment.push(&self.quads[index..=index]);
        } else {
            // The same quad over itself: the picture does not change. On a
            // mixed grid the copies past the first are one device pixel at
            // its corner, inside it: the same records, a pixel of fill each.
            let mut copies = [self.quads[index]; MIXED_MAX];
            if self.mixed {
                for copy in &mut copies[1..] {
                    let [x, y, _, _] = copy.rect;
                    copy.rect = [x, y, x + 1.0 / SCALE, y + 1.0 / SCALE];
                }
            }
            segment.push(&copies[..count]);
        }
        segment.finish();
    }

    /// Everything, as a FULL delta: every segment, the root row at
    /// [`SCALE`] and the whole palette.
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.len() {
            self.write(&mut delta, index);
        }
        write_root_and_palette(&mut delta, &self.palette);
        delta
    }

    /// Reset `delta` and record the next frame of `phase` into it.
    pub fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        match phase {
            // The list scene's phases leave a grid as it is.
            Phase::Static
            | Phase::First
            | Phase::FullTheme
            | Phase::FullScroll
            | Phase::Resize
            | Phase::Move
            | Phase::MoveFlat
            | Phase::Reshape
            | Phase::TickRow
            | Phase::TickRows
            | Phase::RowScroll1
            | Phase::RowScrollSubpx
            | Phase::RowPanPane
            | Phase::RowWhole => {}
            Phase::Tick => {
                for _ in 0..TICK_REWRITES {
                    let index = (self.step() % self.len() as u64) as usize;
                    let fill = Paint::Literal(color(self.step()));
                    self.quads[index] = self.quads[index].with_fill(fill);
                    self.write(delta, index);
                }
            }
            Phase::Churn | Phase::ChurnHeld => {
                if phase == Phase::ChurnHeld {
                    self.hold(delta);
                }
                for _ in 0..self.churn_rewrites() {
                    let index = (self.step() % self.len() as u64) as usize;
                    self.counts[index] = if self.counts[index] == 1 { 2 } else { 1 };
                    self.write(delta, index);
                }
            }
            Phase::ChurnMixed => {
                for _ in 0..self.churn_rewrites() {
                    let index = (self.step() % self.len() as u64) as usize;
                    self.counts[index] = self.mixed_count();
                    self.write(delta, index);
                }
            }
            Phase::ClassFlip => {
                if let Some((index, flat)) = self.roaming.take() {
                    self.quads[index] = flat;
                    self.write(delta, index);
                }
                let index = (self.step() % self.len() as u64) as usize;
                let flat = self.quads[index];
                self.quads[index] = flat.with_gradient(Paint::slot(1), 90.0);
                self.write(delta, index);
                self.roaming = Some((index, flat));
            }
        }
    }

    /// The churn_held phase's gradient: the grid's middle quad from the
    /// first frame, moved to the next quad every [`HOLD_FRAMES`] frames.
    /// The first frame builds the lists, which draw the gradient's run as
    /// a sub-list of its own; each move then cuts a slim draw around the
    /// new one in a patch, so most frames' patches follow the pieces (a
    /// frame built again puts the gradient in a sub-list of its own until
    /// the next move). The churn takes the same generator steps as churn.
    fn hold(&mut self, delta: &mut FrameDelta) {
        if self.held.is_multiple_of(HOLD_FRAMES) {
            let index = match self.roaming.take() {
                Some((index, flat)) => {
                    self.quads[index] = flat;
                    self.write(delta, index);
                    (index + 1) % self.len()
                }
                None => self.len() / 2,
            };
            let flat = self.quads[index];
            self.quads[index] = flat.with_gradient(Paint::slot(1), 90.0);
            self.write(delta, index);
            self.roaming = Some((index, flat));
        }
        self.held += 1;
    }

    fn mixed_count(&mut self) -> u8 {
        1 + (self.step() % MIXED_MAX as u64) as u8
    }

    /// Segments the churn phases rewrite a frame: 1 %, at least one.
    pub fn churn_rewrites(&self) -> usize {
        (self.len() / 100).max(1)
    }

    fn step(&mut self) -> u64 {
        step(&mut self.rng)
    }
}

impl SceneGrid for QuadGrid {
    fn family(&self) -> &'static str {
        self.style.name()
    }

    fn size_name(&self) -> &'static str {
        self.size.name()
    }

    fn records(&self) -> usize {
        self.len()
    }

    fn config(&self) -> WindowConfig {
        Self::config(self)
    }

    fn full(&self) -> FrameDelta {
        Self::full(self)
    }

    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        Self::next(self, phase, delta);
    }

    /// Churn on the flat grids only: it draws a segment's quad over itself,
    /// which leaves a flat quad's picture as it was but not a soft edge's.
    fn phases(&self) -> &'static [Phase] {
        match self.style {
            QuadStyle::Flat => &[Phase::Static, Phase::Tick, Phase::Churn],
            QuadStyle::Rounded => &[Phase::Static, Phase::Tick],
        }
    }
}

/// The header of grid segment `index`, keyed in index order.
fn header(index: usize) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index as u32, 0).expect("a grid index fits"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: index as u64 * 16,
        clip_group: 0,
    }
}

/// The root row at [`SCALE`] and `palette`, into a FULL delta.
pub(crate) fn write_root_and_palette(delta: &mut FrameDelta, palette: &[PaletteEntry]) {
    let root =
        RowLocal::new(None, RowKind::Affine).with_affine([[SCALE, 0.0], [0.0, SCALE], [0.0, 0.0]]);
    delta.write_row(PropId::new(0, 0).expect("row 0"), root);
    delta.write_palette(0, palette).expect("the palette fits");
}

/// Write record `index` of `records` as its own segment.
pub(crate) fn write_one<R: Footprint>(delta: &mut FrameDelta, records: &[R], index: usize) {
    let mut segment = delta.begin_segment(header(index));
    segment.push(&records[index..=index]);
    segment.finish();
}

/// A FULL delta of `records`, one per segment, the root row at [`SCALE`]
/// and `palette`.
pub(crate) fn full_delta<R: Footprint>(records: &[R], palette: &[PaletteEntry]) -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    for index in 0..records.len() {
        write_one(&mut delta, records, index);
    }
    write_root_and_palette(&mut delta, palette);
    delta
}

/// The scenes' fixed generator: one xorshift step.
pub(crate) fn step(rng: &mut u64) -> u64 {
    *rng ^= *rng << 13;
    *rng ^= *rng >> 7;
    *rng ^= *rng << 17;
    *rng
}

/// The record bytes `delta`'s segment writes carry (a superseded write's
/// runs stay in the arena, unlisted).
pub fn run_bytes(delta: &FrameDelta) -> u64 {
    let runs = delta
        .segments()
        .iter()
        .flat_map(|write| delta.runs_of(write));
    runs.map(|run| run.byte_len() as u64).sum()
}

pub(crate) fn color(seed: u64) -> Color {
    let mixed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
    Color::rgb(mixed as u8, (mixed >> 8) as u8, (mixed >> 16) as u8)
}
