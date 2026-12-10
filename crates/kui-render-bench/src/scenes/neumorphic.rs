//! Full-fidelity neumorphic grid scene (`neumorphic/1k/{static,tick}`).
//!
//! 1,000 tactile cards combining outer shadows, angled linear gradients (with
//! 1-LSB IGN dither), inset shadows (both blurred cushions and `sigma == 0`
//! 1 px bevel catchlights), and inset borders.

use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, Layer, Paint, PaletteEntry, QuadRec, RowIndex,
    SegmentHeader, SegmentId, flags,
};
use kui_render::WindowConfig;
use kui_types::Color;

use super::SceneGrid;
use super::quads::{self, Phase, SCALE, TARGET};

/// Cards in the neumorphic grid (25 rows × 40 columns = 1,000 cards).
pub(super) const CARDS: usize = 1_000;
/// Columns per row.
const COLS: usize = 40;
/// Rows.
const ROWS: usize = CARDS / COLS;
/// Quads per card: 2 outer shadows + 1 bordered gradient face + 2 inset
/// shadows (blurred shadow + `sigma == 0` bevel catchlight).
const QUADS_PER_CARD: usize = 5;
/// Cards rewritten per `tick` frame.
pub(super) const REWRITES: usize = 100;

/// 1,000 full-fidelity neumorphic cards in 1,000 segments (`5,000` quads).
pub struct NeumorphicGrid {
    rects: Vec<[f32; 4]>,
    frame: u64,
}

/// The 1,000 cards' rects (in points, row-major), sized to [`TARGET`] at
/// [`SCALE`]: the grid the neumorphic scenes share.
pub(super) fn card_rects() -> Vec<[f32; 4]> {
    let w = TARGET.0 as f32 / SCALE;
    let h = TARGET.1 as f32 / SCALE;
    let pad = 12.0;
    let gap = 6.0;
    let cell_w = ((w - 2.0 * pad - gap * (COLS - 1) as f32) / COLS as f32).max(16.0);
    let cell_h = ((h - 2.0 * pad - gap * (ROWS - 1) as f32) / ROWS as f32).max(16.0);
    let mut rects = Vec::with_capacity(CARDS);
    for r in 0..ROWS {
        for c in 0..COLS {
            let x0 = pad + c as f32 * (cell_w + gap);
            let y0 = pad + r as f32 * (cell_h + gap);
            rects.push([x0, y0, x0 + cell_w, y0 + cell_h]);
        }
    }
    rects
}

impl NeumorphicGrid {
    /// The 1,000-card grid sized to [`TARGET`] at [`SCALE`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            rects: card_rects(),
            frame: 0,
        }
    }

    fn card_quads(&self, idx: usize, pressed: bool) -> [QuadRec; QUADS_PER_CARD] {
        let rect = self.rects[idx];
        let inner = [rect[0] + 1.0, rect[1] + 1.0, rect[2] - 1.0, rect[3] - 1.0];
        let radii = [10.0; 4];
        let inner_radii = [9.0; 4];
        if pressed {
            [
                QuadRec::shadow(
                    [rect[0], rect[1] + 1.0, rect[2], rect[3] + 1.0],
                    Paint::slot(1),
                    2.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii(radii),
                QuadRec::shadow(rect, Paint::slot(2), 1.5, 0.0, RowIndex::ZERO).with_radii(radii),
                QuadRec::new(rect, Paint::slot(5), RowIndex::ZERO)
                    .with_radii(radii)
                    .with_gradient(Paint::slot(6), 155.0)
                    .with_border(Paint::slot(7), 1.0)
                    .with_common_flags(flags::SNAP),
                QuadRec::inset_shadow(inner, Paint::slot(8), [3.5, 4.5], 5.0, 0.0, RowIndex::ZERO)
                    .with_radii(inner_radii)
                    .with_common_flags(flags::SNAP),
                QuadRec::inset_shadow(
                    inner,
                    Paint::slot(9),
                    [-2.0, -2.0],
                    2.5,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii(inner_radii)
                .with_common_flags(flags::SNAP),
            ]
        } else {
            [
                QuadRec::shadow(
                    [rect[0] + 4.0, rect[1] + 5.0, rect[2] + 4.0, rect[3] + 5.0],
                    Paint::slot(1),
                    6.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii(radii),
                QuadRec::shadow(
                    [rect[0] - 2.0, rect[1] - 2.0, rect[2] - 2.0, rect[3] - 2.0],
                    Paint::slot(2),
                    3.0,
                    0.0,
                    RowIndex::ZERO,
                )
                .with_radii(radii),
                QuadRec::new(rect, Paint::slot(3), RowIndex::ZERO)
                    .with_radii(radii)
                    .with_gradient(Paint::slot(4), 145.0)
                    .with_border(Paint::slot(7), 1.0)
                    .with_common_flags(flags::SNAP),
                QuadRec::inset_shadow(inner, Paint::slot(9), [0.0, 1.0], 0.0, 0.0, RowIndex::ZERO)
                    .with_radii(inner_radii)
                    .with_common_flags(flags::SNAP),
                QuadRec::inset_shadow(inner, Paint::slot(8), [0.0, -1.5], 2.5, 0.0, RowIndex::ZERO)
                    .with_radii(inner_radii)
                    .with_common_flags(flags::SNAP),
            ]
        }
    }

    fn write_card(&self, delta: &mut FrameDelta, idx: usize, pressed: bool) {
        let header = SegmentHeader {
            id: SegmentId::new(idx as u32, 0).expect("small id"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: idx as u64 * 16,
            clip_group: 0,
        };
        let mut seg = delta.begin_segment(header);
        seg.push_array(&self.card_quads(idx, pressed));
        seg.finish();
    }
}

impl Default for NeumorphicGrid {
    fn default() -> Self {
        Self::new()
    }
}

fn palette() -> [PaletteEntry; 10] {
    [
        Color::rgb(0x14, 0x16, 0x1a),   // 0: bg
        Color::rgba(0, 0, 0, 160),      // 1: drop shadow
        Color::rgba(255, 255, 255, 20), // 2: lift shadow
        Color::rgb(0x1d, 0x20, 0x27),   // 3: raised hi
        Color::rgb(0x17, 0x19, 0x1f),   // 4: raised lo
        Color::rgb(0x0d, 0x0f, 0x13),   // 5: pressed hi
        Color::rgb(0x15, 0x18, 0x1e),   // 6: pressed lo
        Color::rgba(255, 255, 255, 22), // 7: rim border
        Color::rgba(0, 0, 0, 200),      // 8: inset dark
        Color::rgba(255, 255, 255, 26), // 9: inset bevel/light
    ]
    .map(PaletteEntry::from_color)
}

/// The neumorphic grid's family.
pub const FAMILY: &str = "neumorphic";

impl SceneGrid for NeumorphicGrid {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        "1k"
    }

    fn records(&self) -> usize {
        CARDS * QUADS_PER_CARD
    }

    fn config(&self) -> WindowConfig {
        WindowConfig {
            max_quads: (self.records() as u32).next_power_of_two(),
            max_lines: 1024,
            max_glyphs: 1024,
            max_rows: 1024,
            max_segments: (CARDS as u32).next_power_of_two(),
            scale: SCALE,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: self.records() * size_of::<QuadRec>() + 4096,
            segments: CARDS + 16,
            runs: CARDS + 16,
            edits: 16,
            ids: 16,
        });
        delta.flags = DeltaFlags::FULL;
        quads::write_root_and_palette(&mut delta, &palette());
        for idx in 0..CARDS {
            self.write_card(&mut delta, idx, idx.is_multiple_of(5));
        }
        delta
    }

    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Static {
            return;
        }
        self.frame += 1;
        let start = ((self.frame as usize) * REWRITES) % CARDS;
        for k in 0..REWRITES {
            let idx = (start + k) % CARDS;
            let pressed = (idx + self.frame as usize).is_multiple_of(2);
            self.write_card(delta, idx, pressed);
        }
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Static, Phase::Tick]
    }
}

#[cfg(test)]
mod tests {
    use kui_records::{QuadVariant, flags};

    use super::*;

    #[test]
    fn neumorphic_grid_emits_5k_full_fidelity_quads() {
        let mut grid = NeumorphicGrid::new();
        assert_eq!(grid.records(), 5_000);
        let full = grid.full();
        assert_eq!(full.segments().len(), CARDS);
        let mut total = 0usize;
        let mut gradients = 0usize;
        let mut blurred_insets = 0usize;
        let mut bevel_insets = 0usize;
        for seg in full.segments() {
            for run in full.runs_of(seg) {
                if let Some(qs) = full.run_records::<QuadRec>(run) {
                    for q in qs {
                        total += 1;
                        assert_eq!(
                            q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
                            0
                        );
                        if q.is_gradient() {
                            gradients += 1;
                        }
                        if q.variant() == Some(QuadVariant::InsetShadow) {
                            if q.shadow_params().0 > 0.0 {
                                blurred_insets += 1;
                            } else {
                                bevel_insets += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(total, 5_000);
        assert_eq!(gradients, 1_000);
        assert!(blurred_insets >= 1_000);
        assert!(bevel_insets >= 800);

        let mut tick = FrameDelta::new();
        grid.next(Phase::Tick, &mut tick);
        assert_eq!(tick.segments().len(), REWRITES);
    }
}
