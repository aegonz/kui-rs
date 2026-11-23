//! The glyph scenes: 2,000 labels of eight glyphs (16,000 `GlyphRec`s) over
//! the retained target at scale 2, one label per segment, and the same
//! labels drawn as quads, the quad kind's equivalent the glyph kind's GPU
//! time is read against.
//!
//! The bench cannot reach the text crate, so the glyphs are synthetic: 64
//! coverage rasters of glyph-like sizes (10 to 14 by 16 to 22 device
//! pixels, about half their texels ink), put in the device's glyph heap
//! through kui-render's test-only fill path ([`SceneGrid::prepare`]), one
//! slot each. The labels are 25 across and 80 down, eight glyphs 7 points
//! apart from a fractional origin, coloured from the palette.
//!
//! - **static**: an empty delta every frame.
//! - **tick**: 200 labels (10 %) rewritten a frame, each with new glyphs
//!   (other slots) in the same place; the slot table does not change.
//!
//! The styles ([`GlyphStyle`]): the glyphs on the root row (the normal
//! path, origins snapped), the glyphs on a row under the root turned 3
//! degrees about the target's centre (the transformed path's four-tap
//! filter), and each glyph's raster box as one flat quad on either row
//! (snapped on the root row).

use kui_records::{
    AA_PAD_PX, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, Layer, Paint, PaletteEntry, PropId,
    QuadRec, RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId, SlotRef, flags,
};
use kui_render::{DeviceShared, GlyphRaster, WindowConfig};

use super::SceneGrid;
use super::quads::{self, Phase, SCALE, TARGET};

/// Labels in the scene.
pub const LABELS: usize = 2_000;
/// Glyphs a label.
pub const GLYPHS: usize = 8;
/// Labels rewritten by one tick (10 %).
pub const TICK_LABELS: usize = LABELS / 10;
/// The synthetic rasters, one slot each.
pub const RASTERS: usize = 64;
/// The turned row's angle, in degrees.
pub const TURN_DEGREES: f32 = 3.0;
const COLS: usize = 25;
const ROWS: usize = 80;
/// The advance between a label's glyphs, in points.
const ADVANCE: f32 = 7.0;
const PALETTE: usize = 8;
/// The rasters' keys' first word: no other key on a bench device has it.
const KEY_TAG: u32 = 0x6b62_656e;

/// How the labels are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphStyle {
    /// Glyphs on the root row: the normal path.
    Glyphs,
    /// Glyphs on the turned row: the transformed path.
    TurnedGlyphs,
    /// Each glyph's raster box as a flat quad on the root row, snapped.
    Quads,
    /// The same quads on the turned row.
    TurnedQuads,
}

impl GlyphStyle {
    /// Every style, in the acceptance run's order.
    pub const ALL: [Self; 4] = [
        Self::Glyphs,
        Self::TurnedGlyphs,
        Self::Quads,
        Self::TurnedQuads,
    ];

    /// The scene's name in reports.
    pub const fn size_name(self) -> &'static str {
        match self {
            Self::Glyphs => "2k",
            Self::TurnedGlyphs => "2k_turned",
            Self::Quads => "2k_quads",
            Self::TurnedQuads => "2k_turned_quads",
        }
    }

    /// Whether the labels are glyph records.
    pub const fn glyphs(self) -> bool {
        matches!(self, Self::Glyphs | Self::TurnedGlyphs)
    }

    /// Whether they sit on the turned row.
    pub const fn turned(self) -> bool {
        matches!(self, Self::TurnedGlyphs | Self::TurnedQuads)
    }
}

/// One synthetic raster.
#[derive(Debug, Clone)]
struct Raster {
    size: [u16; 2],
    bearing: [i16; 2],
    coverage: Vec<u8>,
}

impl Raster {
    /// Raster `n`: 10 to 14 by 16 to 22 device pixels, its top 3 pixels
    /// above the baseline less than its height (a descender's worth
    /// below), strokes of full coverage two texels wide with soft texels
    /// beside them and clear ones between.
    fn new(n: usize) -> Self {
        let (w, h) = (10 + n % 5, 16 + (n * 3) % 7);
        let coverage = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| match (x + n + y / 4) % 5 {
                0 | 1 => 255,
                2 => ((x * 37 + y * 91 + n * 13) % 200 + 40) as u8,
                _ => 0,
            })
            .collect();
        Self {
            size: [w as u16, h as u16],
            bearing: [1, 3 - h as i16],
            coverage,
        }
    }

    /// Its box about a glyph's origin, in points, grown by a device pixel
    /// each side (the transformed path's reach).
    fn bounds(&self, origin: [f32; 2]) -> [f32; 4] {
        let [bx, by] = self.bearing.map(f32::from);
        let [w, h] = self.size.map(f32::from);
        [
            origin[0] + (bx - 1.0) / SCALE,
            origin[1] + (by - 1.0) / SCALE,
            origin[0] + (bx + w + 1.0) / SCALE,
            origin[1] + (by + h + 1.0) / SCALE,
        ]
    }

    /// Its box about a glyph's origin, in points.
    fn rect(&self, origin: [f32; 2]) -> [f32; 4] {
        let [bx, by] = self.bearing.map(f32::from);
        let [w, h] = self.size.map(f32::from);
        [
            origin[0] + bx / SCALE,
            origin[1] + by / SCALE,
            origin[0] + (bx + w) / SCALE,
            origin[1] + (by + h) / SCALE,
        ]
    }
}

/// Raster `n`'s key.
fn key(n: usize) -> GlyphKeyBits {
    GlyphKeyBits::from_words([KEY_TAG, n as u32, 0, 0])
}

/// Raster `n`'s slot: index `n`, generation 1.
fn slot(n: usize) -> SlotRef {
    SlotRef::new(n as u32, 1).expect("a small index")
}

/// The app side of the glyph labels: each label's rasters as they stand.
#[derive(Debug, Clone)]
pub struct GlyphLabels {
    style: GlyphStyle,
    rasters: Vec<Raster>,
    /// Each label's glyphs, by raster.
    labels: Vec<[u8; GLYPHS]>,
    palette: Vec<PaletteEntry>,
    rng: u64,
}

impl GlyphLabels {
    /// The 2,000 labels drawn in `style`.
    pub fn new(style: GlyphStyle) -> Self {
        let mut rng = 0x6a09_e667_f3bc_c909;
        let labels = (0..LABELS)
            .map(|_| std::array::from_fn(|_| (quads::step(&mut rng) % RASTERS as u64) as u8))
            .collect();
        let palette = (0..PALETTE as u64)
            .map(|i| PaletteEntry::from_color(quads::color(i * 7919 + 3)))
            .collect();
        Self {
            style,
            rasters: (0..RASTERS).map(Raster::new).collect(),
            labels,
            palette,
            rng,
        }
    }

    /// The row the labels sit on.
    fn row(&self) -> RowIndex {
        if self.style.turned() {
            RowIndex::new(1).expect("row 1")
        } else {
            RowIndex::ZERO
        }
    }

    /// Glyph `k` of label `index`'s origin, in points.
    fn origin(index: usize, k: usize) -> [f32; 2] {
        let (width, height) = (TARGET.0 as f32 / SCALE, TARGET.1 as f32 / SCALE);
        let (cell_w, cell_h) = (width / COLS as f32, height / ROWS as f32);
        let (col, row) = (index % COLS, index / COLS);
        [
            col as f32 * cell_w + 1.3 + k as f32 * ADVANCE,
            row as f32 * cell_h + cell_h - 2.6,
        ]
    }

    /// Write label `index` as its own segment.
    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let header = SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("a label index fits"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: index as u64 * 16,
            clip_group: 0,
        };
        let (row, paint) = (self.row(), Paint::slot((index % PALETTE) as u16));
        let snap = if self.style.turned() { 0 } else { flags::SNAP };
        let mut segment = delta.begin_segment(header);
        if self.style.glyphs() {
            let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            let glyphs: [GlyphRec; GLYPHS] = std::array::from_fn(|k| {
                let (n, origin) = (usize::from(self.labels[index][k]), Self::origin(index, k));
                let b = self.rasters[n].bounds(origin);
                bounds = [
                    bounds[0].min(b[0]),
                    bounds[1].min(b[1]),
                    bounds[2].max(b[2]),
                    bounds[3].max(b[3]),
                ];
                GlyphRec::new(origin, slot(n), paint, row).with_common_flags(snap)
            });
            segment
                .push_with_bounds(&glyphs, bounds, AA_PAD_PX)
                .expect("one row");
        } else {
            let quads: [QuadRec; GLYPHS] = std::array::from_fn(|k| {
                let (n, origin) = (usize::from(self.labels[index][k]), Self::origin(index, k));
                QuadRec::new(self.rasters[n].rect(origin), paint, row).with_common_flags(snap)
            });
            segment.push(&quads);
        }
        segment.finish();
    }

    /// The turned row: 3 degrees about the target's centre, under the root.
    fn turned_row() -> RowLocal {
        let (sin, cos) = TURN_DEGREES.to_radians().sin_cos();
        let centre = [TARGET.0 as f32 / SCALE / 2.0, TARGET.1 as f32 / SCALE / 2.0];
        let moved = [
            cos * centre[0] - sin * centre[1],
            sin * centre[0] + cos * centre[1],
        ];
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_affine([
            [cos, sin],
            [-sin, cos],
            [centre[0] - moved[0], centre[1] - moved[1]],
        ])
    }
}

impl SceneGrid for GlyphLabels {
    fn family(&self) -> &'static str {
        "glyphs"
    }

    fn size_name(&self) -> &'static str {
        self.style.size_name()
    }

    fn records(&self) -> usize {
        LABELS * GLYPHS
    }

    fn config(&self) -> WindowConfig {
        let records = (self.records() as u32).next_power_of_two();
        let (glyphs, quads) = if self.style.glyphs() {
            (records, 4096)
        } else {
            (4096, records)
        };
        WindowConfig {
            max_quads: quads,
            max_lines: 4096,
            max_glyphs: glyphs,
            max_rows: 16,
            max_segments: (LABELS as u32).next_power_of_two(),
            scale: SCALE,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..LABELS {
            self.write(&mut delta, index);
        }
        quads::write_root_and_palette(&mut delta, &self.palette);
        delta.write_row(PropId::new(1, 0).expect("row 1"), Self::turned_row());
        if self.style.glyphs() {
            for n in 0..RASTERS {
                delta.assign_slot(slot(n), key(n)).expect("a glyph slot");
            }
        }
        delta
    }

    /// Only the tick phase writes anything; every other is static.
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Tick {
            for _ in 0..TICK_LABELS {
                let index = (quads::step(&mut self.rng) % LABELS as u64) as usize;
                for k in 0..GLYPHS {
                    self.labels[index][k] = (quads::step(&mut self.rng) % RASTERS as u64) as u8;
                }
                self.write(delta, index);
            }
        }
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Static, Phase::Tick]
    }

    /// Put the rasters in the device's heap (a key already there is left
    /// as it is).
    fn prepare(&self, shared: &DeviceShared) {
        if !self.style.glyphs() {
            return;
        }
        for (n, raster) in self.rasters.iter().enumerate() {
            let raster = GlyphRaster {
                size: raster.size,
                bearing: raster.bearing,
                coverage: &raster.coverage,
            };
            shared
                .fill_glyph(key(n), &raster)
                .expect("the glyph heap holds the scene's rasters");
        }
    }
}
