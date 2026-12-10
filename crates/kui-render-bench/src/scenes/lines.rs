//! The line scene: a chart grid of 50,000 `LineRec`s over the retained
//! target at scale 2, one line per segment, and the deltas that drive it.
//!
//! Each of 200 × 125 cells has the line along its top and the line down
//! its left side, pixel-fixed (2 to 6 device px wide) and snapped, as a
//! chart's grid lines are. Half are coloured from the palette and half
//! with literal colours.
//!
//! - **static**: an empty delta every frame.
//! - **tick**: 100 single-line rewrites a frame (3,200 bytes of records),
//!   each a new literal colour on the same segment.

use kui_records::{FrameDelta, LineCap, LineRec, Paint, PaletteEntry, RowIndex, flags};
use kui_render::WindowConfig;

use super::SceneGrid;
use super::quads::{self, Phase, SCALE, TARGET, TICK_REWRITES};

/// Cells across.
pub const COLS: u32 = 200;
/// Cells down.
pub const ROWS: u32 = 125;
const PALETTE: usize = 8;

/// The app side of the line grid: every line as it stands.
#[derive(Debug, Clone)]
pub struct LineGrid {
    lines: Vec<LineRec>,
    palette: Vec<PaletteEntry>,
    rng: u64,
}

impl Default for LineGrid {
    fn default() -> Self {
        Self::new()
    }
}

impl LineGrid {
    /// The 50,000-line grid.
    pub fn new() -> Self {
        let (width, height) = (TARGET.0 as f32 / SCALE, TARGET.1 as f32 / SCALE);
        let (cell_w, cell_h) = (width / COLS as f32, height / ROWS as f32);
        let mut lines = Vec::with_capacity((COLS * ROWS * 2) as usize);
        for row in 0..ROWS {
            for col in 0..COLS {
                let (x, y) = (col as f32 * cell_w, row as f32 * cell_h);
                for end in [[x + cell_w, y], [x, y + cell_h]] {
                    let index = lines.len();
                    let color = if index.is_multiple_of(2) {
                        Paint::slot((index / 2 % PALETTE) as u16)
                    } else {
                        Paint::Literal(quads::color(index as u64))
                    };
                    let width = 2.0 + (index / 2 % 5) as f32;
                    lines.push(
                        LineRec::new([x, y], end, width, color, RowIndex::ZERO)
                            .with_cap(LineCap::Butt)
                            .with_common_flags(flags::PIXEL_FIXED | flags::SNAP),
                    );
                }
            }
        }
        let palette = (0..PALETTE as u64)
            .map(|i| PaletteEntry::from_color(quads::color(i * 7919)))
            .collect();
        Self {
            lines,
            palette,
            rng: 0x9e37_79b9_7f4a_7c15,
        }
    }

    /// Lines (one per segment).
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// Whether the grid has no lines.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

/// The line grid's family.
pub const FAMILY: &str = "lines";

impl SceneGrid for LineGrid {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        "50k"
    }

    fn records(&self) -> usize {
        self.len()
    }

    fn config(&self) -> WindowConfig {
        let lines = (self.len() as u32).next_power_of_two().max(4096);
        WindowConfig {
            max_quads: 4096,
            max_lines: lines,
            max_rows: 16,
            max_segments: lines,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        quads::full_delta(&self.lines, &self.palette)
    }

    /// Only the tick phase writes anything; every other is static.
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Tick {
            for _ in 0..TICK_REWRITES {
                let index = (quads::step(&mut self.rng) % self.len() as u64) as usize;
                let color = Paint::Literal(quads::color(quads::step(&mut self.rng)));
                self.lines[index] = self.lines[index].with_color(color);
                quads::write_one(delta, &self.lines, index);
            }
        }
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Static, Phase::Tick]
    }
}
