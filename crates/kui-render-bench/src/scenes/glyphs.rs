//! The glyph scenes: 2,000 labels of eight glyphs, and the same labels as
//! quads.
//!
//! The labels are 16,000 `GlyphRec`s over the retained target at scale 2,
//! one label per segment; the quads are the quad kind's equivalent, which
//! the glyph kind's GPU time is read against.
//!
//! The glyphs are synthetic: 64 coverage rasters of glyph-like sizes (10
//! to 14 by 16 to 22 device pixels, about half their texels ink), put in
//! the device's glyph heap through kui-render's test-only fill path
//! ([`SceneGrid::prepare`]) with the empty border the raster worker gives
//! every raster (12 to 16 by 18 to 24 texels drawn), one slot each.
//! [`GlyphLabels::source`] gives the same rasters to a raster worker. The
//! labels are 25 across and 80 down, eight glyphs 7 points apart from a
//! fractional origin, coloured from the palette.
//!
//! - **static**: an empty delta every frame.
//! - **tick**: 200 labels (10 %) rewritten a frame, each with new glyphs
//!   (other slots) in the same place; the slot table does not change.
//!
//! The styles ([`GlyphStyle`]): the glyphs on the root row (the normal
//! path, origins snapped), the glyphs on a row under the root turned 3
//! degrees about the target's centre (the transformed path's four-tap
//! filter), and each glyph's ink box (its raster before the border) as
//! one flat quad on either row (snapped on the root row).
//!
//! [`EmojiLabels`] are the labels on the root row with every tenth label's
//! first glyph an RGBA raster, an emoji's stand-in: 200 colour runs spread
//! among 1,800 plain ones, too close for the list split to cut a plain
//! block out (9 labels, 72 records, under `SLIM_MIN`), so the bucket draws
//! on the colour glyph pipeline. It is what plain text pays inside an emoji
//! layer, and whether glyphs need their own split minimum.
//!
//! [`MixedLabels`] (its GPU time read in the acceptance run's glyph family,
//! outside its summary) stacks the two kinds: the
//! same labels on the root row, each glyph over a quad that also covers
//! the glyph before it, so a label is 16 layers, quad and glyph in turn,
//! and a frame's one pass switches from quads to glyphs 8 times. It is a
//! type of its own so that the glyph styles' writer, whose code their rows
//! measure, stays as it was (F-297: a mixed branch in it, even dispatched
//! to a function kept out of line, cost each of their label writes about
//! 120 instructions).

use kui_records::{
    AA_PAD_PX, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, Layer, Paint, PaletteEntry, PropId,
    QuadRec, RowIndex, RowKind, RowLocal, Run, SegmentHeader, SegmentId, SlotRef, flags,
};
use kui_render::{DeviceShared, GlyphRaster, RasterOut, RasterSource, WindowConfig, pad_raster};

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
    /// Each glyph's ink box (its raster before the worker's border) as a
    /// flat quad on the root row, snapped.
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

    /// It as the raster worker puts it in the heap: with an empty border.
    fn placed(&self) -> Self {
        let mut padded = Vec::new();
        let raster = pad_raster(&self.as_glyph(), &mut padded).expect("a glyph-sized raster");
        Self {
            size: raster.size,
            bearing: raster.bearing,
            coverage: raster.pixels.to_vec(),
        }
    }

    fn as_glyph(&self) -> GlyphRaster<'_> {
        GlyphRaster {
            size: self.size,
            bearing: self.bearing,
            format: kui_records::SlotFormat::Coverage,
            pixels: &self.coverage,
        }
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

/// Every raster's box about a glyph's origin, in points: the widest
/// (14 pixels) and the tallest (22, its top 19 above the baseline).
const RASTERS_BOX: [f32; 4] = [0.5, -9.5, 7.5, 1.5];

/// Raster `n`'s key.
fn key(n: usize) -> GlyphKeyBits {
    GlyphKeyBits::from_words([KEY_TAG, n as u32, 0, 0])
}

/// Raster `n`'s slot: index `n`, generation 1.
fn slot(n: usize) -> SlotRef {
    SlotRef::new(n as u32, 1).expect("a small index")
}

/// The scene's rasters as a raster source, by key.
///
/// It gives them before the worker's border, so a raster worker run on it
/// puts in the heap what [`SceneGrid::prepare`] puts there. A key the
/// scene did not make is an unknown face.
#[derive(Debug, Clone)]
pub struct LabelRasters(Vec<Raster>);

impl RasterSource for LabelRasters {
    fn rasterize(&mut self, key: GlyphKeyBits, out: &mut RasterOut) -> kui_render::Raster {
        let [tag, n, ..] = key.words();
        match self.0.get(n as usize) {
            Some(raster) if tag == KEY_TAG => {
                out.pixels.extend_from_slice(&raster.coverage);
                kui_render::Raster::Coverage {
                    size: raster.size,
                    bearing: raster.bearing,
                }
            }
            _ => kui_render::Raster::UnknownFace,
        }
    }
}

/// The app side of the glyph labels: each label's rasters as they stand.
#[derive(Debug, Clone)]
pub struct GlyphLabels {
    style: GlyphStyle,
    /// The rasters as a source gives them: the quads' boxes and the glyph
    /// runs' ink bounds (the worker's 1-texel empty border draws no ink,
    /// and its 0.5-texel transformed filter reach stays inside `AA_PAD_PX`,
    /// keeping the 80 rows' footprints disjoint).
    rasters: Vec<Raster>,
    /// The same, as the heap holds them (padded with a 1-texel empty
    /// border): what the GPU shades.
    placed: Vec<Raster>,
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
        let rasters: Vec<Raster> = (0..RASTERS).map(Raster::new).collect();
        Self {
            style,
            placed: rasters.iter().map(Raster::placed).collect(),
            rasters,
            labels,
            palette,
            rng,
        }
    }

    /// The scene's rasters for a raster worker ([`LabelRasters`]).
    pub fn source(&self) -> LabelRasters {
        LabelRasters(self.rasters.clone())
    }

    /// Assign every raster slot `n` the raster `shift` places on (modulo
    /// the rasters): a frame that changes every slot's entry, as a theme's
    /// new font would.
    pub fn reassign(delta: &mut FrameDelta, shift: usize) {
        for n in 0..RASTERS {
            delta
                .assign_slot(slot(n), key((n + shift) % RASTERS))
                .expect("a glyph slot");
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
                let b = self.rasters[n].rect(origin);
                bounds = [
                    bounds[0].min(b[0]),
                    bounds[1].min(b[1]),
                    bounds[2].max(b[2]),
                    bounds[3].max(b[3]),
                ];
                GlyphRec::new(origin, slot(n), paint, row).with_common_flags(snap)
            });
            // Coverage rasters only: the plain glyph pipeline, as text.
            segment
                .push_with_bounds_flagged(&glyphs, bounds, AA_PAD_PX, Run::SLIM)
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

/// The glyph scenes' family: the labels, mixed labels and emoji labels.
pub const FAMILY: &str = "glyphs";

impl SceneGrid for GlyphLabels {
    fn family(&self) -> &'static str {
        FAMILY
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

    /// Put the rasters in the device's heap as the raster worker would,
    /// border included (a key already there is left as it is).
    fn prepare(&self, shared: &DeviceShared) {
        if !self.style.glyphs() {
            return;
        }
        for (n, raster) in self.placed.iter().enumerate() {
            shared
                .fill_glyph(key(n), &raster.as_glyph())
                .expect("the glyph heap holds the scene's rasters");
        }
    }
}

/// The glyph labels on the root row, each glyph over a flat quad.
///
/// A quad spans the glyph before's pen position to its own glyph's
/// advance: quad, glyph, quad, glyph in each label's segment, each quad
/// over the glyph before it, so the labels' 16 layers alternate the two
/// kinds (16,000 quads and 16,000 glyphs). The phases and the rewritten
/// labels are [`GlyphLabels`]'s.
#[derive(Debug, Clone)]
pub struct MixedLabels {
    /// The labels, in [`GlyphStyle::Glyphs`].
    labels: GlyphLabels,
}

impl Default for MixedLabels {
    fn default() -> Self {
        Self::new()
    }
}

impl MixedLabels {
    /// The scene's size name in the acceptance run's rows.
    pub const SIZE_NAME: &'static str = "2k_mixed";

    /// The 2,000 labels, each glyph over a quad.
    pub fn new() -> Self {
        Self {
            labels: GlyphLabels::new(GlyphStyle::Glyphs),
        }
    }

    /// Whether `outer` holds `inner`.
    fn holds(outer: [f32; 4], inner: [f32; 4]) -> bool {
        outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
    }

    /// Write label `index` as its own segment: each glyph's quad spans its
    /// pen position and the one before (the first's, its own), within
    /// every raster's height, in the next palette colour. Each glyph's
    /// bounds are every raster's box at its origin, so a tick's new glyphs
    /// move no footprint: the frame relayers nothing, and its cost is
    /// mostly the writes and the draws. The quads end 0.5 points inside
    /// the rasters' box, so rows of quads sit 2.275 points apart; the
    /// 16-draw assert in `mixed_labels_stack_the_two_kinds_in_turn` holds
    /// the layers.
    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let labels = &self.labels;
        let header = SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("a label index fits"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: index as u64 * 16,
            clip_group: 0,
        };
        let (row, snap) = (RowIndex::ZERO, flags::SNAP);
        let paint = Paint::slot((index % PALETTE) as u16);
        let behind = Paint::slot(((index + 1) % PALETTE) as u16);
        let mut segment = delta.begin_segment(header);
        let mut pen = GlyphLabels::origin(index, 0)[0];
        for k in 0..GLYPHS {
            let n = usize::from(labels.labels[index][k]);
            let origin = GlyphLabels::origin(index, k);
            let [x, y] = origin;
            let quad = [pen, y - 9.0, x + ADVANCE, y + 1.0];
            pen = x;
            segment.push(&[QuadRec::new(quad, behind, row).with_common_flags(snap)]);
            let glyph = GlyphRec::new(origin, slot(n), paint, row).with_common_flags(snap);
            let every = [
                x + RASTERS_BOX[0],
                y + RASTERS_BOX[1],
                x + RASTERS_BOX[2],
                y + RASTERS_BOX[3],
            ];
            debug_assert!(Self::holds(every, labels.rasters[n].rect(origin)));
            segment
                .push_with_bounds_flagged(&[glyph], every, AA_PAD_PX, Run::SLIM)
                .expect("one row");
        }
        segment.finish();
    }
}

impl SceneGrid for MixedLabels {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        Self::SIZE_NAME
    }

    fn records(&self) -> usize {
        2 * LABELS * GLYPHS
    }

    fn config(&self) -> WindowConfig {
        let config = self.labels.config();
        WindowConfig {
            max_quads: config.max_glyphs,
            ..config
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..LABELS {
            self.write(&mut delta, index);
        }
        quads::write_root_and_palette(&mut delta, &self.labels.palette);
        for n in 0..RASTERS {
            delta.assign_slot(slot(n), key(n)).expect("a glyph slot");
        }
        delta
    }

    /// Only the tick phase writes anything; every other is static.
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Tick {
            for _ in 0..TICK_LABELS {
                let labels = &mut self.labels;
                let index = (quads::step(&mut labels.rng) % LABELS as u64) as usize;
                for k in 0..GLYPHS {
                    labels.labels[index][k] = (quads::step(&mut labels.rng) % RASTERS as u64) as u8;
                }
                self.write(delta, index);
            }
        }
    }

    fn phases(&self) -> &'static [Phase] {
        self.labels.phases()
    }

    fn prepare(&self, shared: &DeviceShared) {
        self.labels.prepare(shared);
    }
}

/// Labels whose first glyph is an RGBA raster: one in [`EMOJI_EVERY`].
pub const EMOJI_EVERY: usize = 10;
/// RGBA rasters, in the slots after the coverage ones.
const EMOJI: usize = 8;

/// One synthetic RGBA raster (straight alpha, sRGB-encoded): a disc 14
/// device pixels across, opaque inside, its edge texels part covered, in
/// two colours by halves; inside every coverage raster's box.
#[derive(Debug, Clone)]
struct Emoji {
    size: [u16; 2],
    bearing: [i16; 2],
    pixels: Vec<u8>,
}

impl Emoji {
    fn new(n: usize) -> Self {
        const SIDE: usize = 14;
        let (top, bottom) = (
            quads::color(n as u64 * 7919 + 1),
            quads::color(n as u64 * 104_729 + 5),
        );
        let pixels = (0..SIDE * SIDE)
            .flat_map(|texel| {
                let (x, y) = (texel % SIDE, texel / SIDE);
                let centre = SIDE as f32 / 2.0;
                let (dx, dy) = (x as f32 + 0.5 - centre, y as f32 + 0.5 - centre);
                let inside = (centre - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                let color = if y < SIDE / 2 { top } else { bottom };
                [color.r, color.g, color.b, (inside * 255.0).round() as u8]
            })
            .collect();
        let raster = Self {
            size: [SIDE as u16; 2],
            bearing: [1, -12],
            pixels,
        };
        let mut padded = Vec::new();
        let placed = pad_raster(&raster.as_glyph(), &mut padded).expect("a glyph-sized raster");
        Self {
            size: placed.size,
            bearing: placed.bearing,
            pixels: placed.pixels.to_vec(),
        }
    }

    fn as_glyph(&self) -> GlyphRaster<'_> {
        GlyphRaster {
            size: self.size,
            bearing: self.bearing,
            format: kui_records::SlotFormat::Rgba8,
            pixels: &self.pixels,
        }
    }
}

/// The glyph labels on the root row, every [`EMOJI_EVERY`]th one's first
/// glyph an RGBA raster (one of eight, in turn).
///
/// An emoji label's run is pushed without `Run::SLIM`. The phases and the
/// rewritten labels are [`GlyphLabels`]'s; a rewritten emoji label keeps
/// its emoji. A type of its own for the reason [`MixedLabels`] is.
#[derive(Debug, Clone)]
pub struct EmojiLabels {
    /// The labels, in [`GlyphStyle::Glyphs`].
    labels: GlyphLabels,
    /// The RGBA rasters as the heap holds them, border included.
    emoji: Vec<Emoji>,
}

impl Default for EmojiLabels {
    fn default() -> Self {
        Self::new()
    }
}

impl EmojiLabels {
    /// The scene's size name in the acceptance run's rows.
    pub const SIZE_NAME: &'static str = "2k_emoji";

    /// The 2,000 labels, 200 of them with an emoji.
    pub fn new() -> Self {
        Self {
            labels: GlyphLabels::new(GlyphStyle::Glyphs),
            emoji: (0..EMOJI).map(Emoji::new).collect(),
        }
    }

    /// Write label `index` as its own segment, as [`GlyphLabels`] writes
    /// it; an emoji label's run with its emoji first and no class.
    fn write(&self, delta: &mut FrameDelta, index: usize) {
        let labels = &self.labels;
        let header = SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("a label index fits"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: index as u64 * 16,
            clip_group: 0,
        };
        let paint = Paint::slot((index % PALETTE) as u16);
        let emoji = index
            .is_multiple_of(EMOJI_EVERY)
            .then_some(index / EMOJI_EVERY % EMOJI);
        let mut segment = delta.begin_segment(header);
        let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let glyphs: [GlyphRec; GLYPHS] = std::array::from_fn(|k| {
            let origin = GlyphLabels::origin(index, k);
            let (n, rect) = match emoji {
                Some(e) if k == 0 => (RASTERS + e, RASTERS_BOX),
                _ => {
                    let n = usize::from(labels.labels[index][k]);
                    let [x, y] = origin;
                    let b = labels.rasters[n].rect(origin);
                    (n, [b[0] - x, b[1] - y, b[2] - x, b[3] - y])
                }
            };
            bounds = [
                bounds[0].min(origin[0] + rect[0]),
                bounds[1].min(origin[1] + rect[1]),
                bounds[2].max(origin[0] + rect[2]),
                bounds[3].max(origin[1] + rect[3]),
            ];
            GlyphRec::new(origin, slot(n), paint, RowIndex::ZERO).with_common_flags(flags::SNAP)
        });
        let class = if emoji.is_some() { 0 } else { Run::SLIM };
        segment
            .push_with_bounds_flagged(&glyphs, bounds, AA_PAD_PX, class)
            .expect("one row");
        segment.finish();
    }
}

impl SceneGrid for EmojiLabels {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        Self::SIZE_NAME
    }

    fn records(&self) -> usize {
        LABELS * GLYPHS
    }

    fn config(&self) -> WindowConfig {
        self.labels.config()
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..LABELS {
            self.write(&mut delta, index);
        }
        quads::write_root_and_palette(&mut delta, &self.labels.palette);
        for n in 0..RASTERS + EMOJI {
            delta.assign_slot(slot(n), key(n)).expect("a glyph slot");
        }
        delta
    }

    /// Only the tick phase writes anything; every other is static.
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Tick {
            for _ in 0..TICK_LABELS {
                let labels = &mut self.labels;
                let index = (quads::step(&mut labels.rng) % LABELS as u64) as usize;
                for k in 0..GLYPHS {
                    labels.labels[index][k] = (quads::step(&mut labels.rng) % RASTERS as u64) as u8;
                }
                self.write(delta, index);
            }
        }
    }

    fn phases(&self) -> &'static [Phase] {
        self.labels.phases()
    }

    /// The coverage rasters as [`GlyphLabels`] puts them, then the emoji.
    fn prepare(&self, shared: &DeviceShared) {
        self.labels.prepare(shared);
        for (e, raster) in self.emoji.iter().enumerate() {
            shared
                .fill_glyph(key(RASTERS + e), &raster.as_glyph())
                .expect("the glyph heap holds the scene's emoji");
        }
    }
}
