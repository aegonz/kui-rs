//! The cell board `ui/board`: [`CELLS`] cells, 6 × 5 over the target.
//!
//! Each cell is two segments: a rounded background with a rule under it
//! (still), and its value, [`DIGITS`] bars in a fixed box.
//!
//! - **tick**: every cell's value a new colour, bar by bar, in the same
//!   boxes: 30 small boxes apart a frame, the shape the damage family
//!   (`acceptance --family=damage`) measures the rect cap on beside the
//!   scattered grid ticks.

use kui_records::{
    DeltaFlags, FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, QuadRec, RowIndex,
    SegmentHeader, SegmentId,
};
use kui_render::WindowConfig;
use kui_types::Color;

use super::SceneGrid;
use super::quads::{self, Phase, SCALE, TARGET};

/// The board's cells.
pub const CELLS: usize = 30;
/// Bars a value draws.
pub const DIGITS: usize = 6;
const COLUMNS: usize = 6;
const PALETTE: [Color; 4] = [
    Color::rgb(28, 30, 36),
    Color::rgb(36, 40, 48),
    Color::rgb(90, 96, 110),
    Color::rgb(200, 204, 214),
];

/// The app side of the cell board.
#[derive(Debug, Clone)]
pub struct CellBoard {
    values: Vec<[QuadRec; DIGITS]>,
    rng: u64,
}

impl Default for CellBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl CellBoard {
    /// The board with every value in its first colours.
    pub fn new() -> Self {
        let mut board = Self {
            values: Vec::with_capacity(CELLS),
            rng: 0x5eed_b0a2_d000_0030,
        };
        for cell in 0..CELLS {
            let [x, y] = origin(cell);
            let digits = std::array::from_fn(|digit| {
                let left = x + 24.0 + digit as f32 * 18.0;
                let fill = Paint::Literal(quads::color(quads::step(&mut board.rng)));
                QuadRec::new(
                    [left, y + 60.0, left + 14.0, y + 120.0],
                    fill,
                    RowIndex::ZERO,
                )
            });
            board.values.push(digits);
        }
        board
    }

    fn write_background(delta: &mut FrameDelta, cell: usize) {
        let [x, y] = origin(cell);
        let quad = QuadRec::new(
            [x + 8.0, y + 8.0, x + 244.0, y + 188.0],
            Paint::slot((cell % 2) as u16),
            RowIndex::ZERO,
        )
        .with_radii([6.0; 4]);
        let rule = LineRec::new(
            [x + 16.0, y + 176.0],
            [x + 236.0, y + 176.0],
            1.0,
            Paint::slot(2),
            RowIndex::ZERO,
        )
        .with_cap(LineCap::Butt);
        let mut segment = delta.begin_segment(header(2 * cell));
        segment.push(&[quad]);
        segment.push(&[rule]);
        segment.finish();
    }

    fn write_value(&self, delta: &mut FrameDelta, cell: usize) {
        let mut segment = delta.begin_segment(header(2 * cell + 1));
        segment.push(&self.values[cell]);
        segment.finish();
    }
}

/// Cell `cell`'s top left corner, in points.
fn origin(cell: usize) -> [f32; 2] {
    let (width, height) = (TARGET.0 as f32 / SCALE, TARGET.1 as f32 / SCALE);
    let rows = CELLS.div_ceil(COLUMNS);
    [
        (cell % COLUMNS) as f32 * width / COLUMNS as f32,
        (cell / COLUMNS) as f32 * height / rows as f32,
    ]
}

/// Segment `index`'s header, keyed in index order.
fn header(index: usize) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index as u32, 0).expect("a board index fits"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: index as u64 * 16,
        clip_group: 0,
    }
}

/// The cell board's family.
pub const FAMILY: &str = "ui/board";

impl SceneGrid for CellBoard {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        "30"
    }

    fn records(&self) -> usize {
        CELLS * (DIGITS + 2)
    }

    fn config(&self) -> WindowConfig {
        WindowConfig {
            max_quads: 4096,
            max_lines: 4096,
            max_rows: 16,
            max_segments: 4096,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for cell in 0..CELLS {
            Self::write_background(&mut delta, cell);
            self.write_value(&mut delta, cell);
        }
        let palette = PALETTE.map(PaletteEntry::from_color);
        quads::write_root_and_palette(&mut delta, &palette);
        delta
    }

    /// Only the tick phase writes anything.
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Tick {
            for cell in 0..CELLS {
                for digit in &mut self.values[cell] {
                    let fill = Paint::Literal(quads::color(quads::step(&mut self.rng)));
                    *digit = digit.with_fill(fill);
                }
                self.write_value(delta, cell);
            }
        }
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Tick]
    }
}
