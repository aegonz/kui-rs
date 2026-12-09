//! Shared deterministic `FrameDelta` -> `kui_oracle` mirror for `kui-app`
//! GPU pixel oracle integration tests.

use std::collections::BTreeMap;

use kui_oracle::{GlyphSlot, Glyphs, Item, OracleFrame, Scene};
use kui_records::{
    DashEntry, DeltaFlags, FrameDelta, GlyphRec, Layer, LineRec, PaletteEntry, QuadRec, RowKind,
    RowLocal, RowResolved, SegmentId,
};
use kui_render::{DeviceShared, GlyphRaster};
use kui_text::{FontLibrary, GlyphKey, GlyphRasterizer, RasterFaces, RasterImage};

struct OwnedRaster {
    generation: u8,
    size: [u16; 2],
    bearing: [i16; 2],
    /// The raster's format, as kui-text drew it (RGBA for a colour glyph).
    format: kui_records::SlotFormat,
    coverage: Vec<u8>,
}

struct MirrorSeg {
    id: SegmentId,
    layer: Layer,
    order_key: u64,
    items: Vec<Item>,
}

/// Deterministic CPU mirror of `FrameDelta` (palette writes, quads, lines,
/// glyphs, glyph slot assignments, and rows) feeding
/// `kui_oracle::render_with_glyphs`.
pub struct OracleMirror {
    faces: RasterFaces,
    rasterizer: GlyphRasterizer,
    image: RasterImage,
    slots: Vec<OwnedRaster>,
    palette: Vec<PaletteEntry>,
    segments: BTreeMap<u32, MirrorSeg>,
    rows: BTreeMap<u32, RowLocal>,
    row_gens: BTreeMap<u32, u32>,
}

impl OracleMirror {
    pub fn new(lib: &FontLibrary) -> Self {
        Self {
            faces: lib.raster_faces(),
            rasterizer: GlyphRasterizer::new(),
            image: RasterImage::new(),
            slots: Vec::new(),
            palette: vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10],
            segments: BTreeMap::new(),
            rows: BTreeMap::new(),
            row_gens: BTreeMap::new(),
        }
    }

    pub fn apply(&mut self, shared: &DeviceShared, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) {
            self.segments.clear();
            self.rows.clear();
            self.row_gens.clear();
            self.slots.clear();
        } else if delta.flags.contains(DeltaFlags::SLOTS_RESET) {
            self.slots.clear();
        }
        for pw in delta.palette_writes() {
            let start = pw.first as usize;
            let entries = delta.palette_entries(pw);
            if self.palette.len() < start + entries.len() {
                self.palette
                    .resize(start + entries.len(), PaletteEntry { rgba: [0.0; 4] });
            }
            self.palette[start..start + entries.len()].copy_from_slice(entries);
        }
        self.apply_slots(shared, delta);
        self.apply_segments_and_rows(delta);
    }

    fn apply_slots(&mut self, shared: &DeviceShared, delta: &FrameDelta) {
        for assign in delta.slot_assignments() {
            let idx = assign.slot.index() as usize;
            if self.slots.len() <= idx {
                self.slots.resize_with(idx + 1, || OwnedRaster {
                    generation: 0,
                    size: [0, 0],
                    bearing: [0, 0],
                    format: kui_records::SlotFormat::Coverage,
                    coverage: Vec::new(),
                });
            }
            let key = GlyphKey::from_bits(assign.key.words()).expect("valid glyph key");
            let drawn = self
                .faces
                .rasterize(key, &mut self.rasterizer, &mut self.image)
                .expect("bundled font face");
            if drawn {
                let [w, h] = self.image.size();
                let [bx, by] = self.image.offset();
                let size = [u16::try_from(w).unwrap(), u16::try_from(h).unwrap()];
                let bearing = [i16::try_from(bx).unwrap(), i16::try_from(by).unwrap()];
                let coverage = self.image.pixels().to_vec();
                let format = if self.image.is_color() {
                    kui_records::SlotFormat::Rgba8
                } else {
                    kui_records::SlotFormat::Coverage
                };
                if size[0] > 0 && size[1] > 0 {
                    shared
                        .fill_glyph(
                            assign.key,
                            &GlyphRaster {
                                size,
                                bearing,
                                format,
                                pixels: &coverage,
                            },
                        )
                        .expect("glyph heap room");
                }
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size,
                    bearing,
                    format,
                    coverage,
                };
            } else {
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size: [0, 0],
                    bearing: [0, 0],
                    format: kui_records::SlotFormat::Coverage,
                    coverage: Vec::new(),
                };
            }
        }
    }

    fn apply_segments_and_rows(&mut self, delta: &FrameDelta) {
        for &id in delta.removed() {
            if self
                .segments
                .get(&id.index())
                .is_some_and(|s| s.id.generation() <= id.generation())
            {
                self.segments.remove(&id.index());
            }
        }
        for edit in delta.order_edits().iter().chain(delta.rekeys()) {
            if let Some(seg) = self.segments.get_mut(&edit.id.index())
                && seg.id == edit.id
            {
                seg.order_key = edit.key;
            }
        }
        for write in delta.segments() {
            let mut items = Vec::new();
            for run in delta.runs_of(write) {
                if let Some(quads) = delta.run_records::<QuadRec>(run) {
                    items.extend(quads.iter().copied().map(Item::Quad));
                } else if let Some(lines) = delta.run_records::<LineRec>(run) {
                    items.extend(lines.iter().copied().map(Item::Line));
                } else if let Some(glyphs) = delta.run_records::<GlyphRec>(run) {
                    items.extend(glyphs.iter().copied().map(Item::Glyph));
                }
            }
            self.segments.insert(
                write.id.index(),
                MirrorSeg {
                    id: write.id,
                    layer: write.layer,
                    order_key: write.order_key,
                    items,
                },
            );
        }
        for &id in delta.removed_rows() {
            if self
                .row_gens
                .get(&id.index())
                .is_some_and(|&g| g <= id.generation())
            {
                self.rows.remove(&id.index());
                self.row_gens.remove(&id.index());
            }
        }
        for write in delta.rows() {
            let idx = write.id.index();
            if self
                .row_gens
                .get(&idx)
                .is_none_or(|&g| write.id.generation() >= g)
            {
                self.rows.insert(idx, write.row);
                self.row_gens.insert(idx, write.id.generation());
            }
        }
    }

    fn resolve_rows(&self) -> Vec<RowResolved> {
        let len = self
            .rows
            .keys()
            .next_back()
            .map_or(0, |&max| max as usize + 1);
        let mut out: Vec<Option<RowResolved>> = vec![None; len];
        fn resolve_one(
            idx: usize,
            rows: &BTreeMap<u32, RowLocal>,
            out: &mut [Option<RowResolved>],
        ) -> RowResolved {
            if let Some(cached) = out[idx] {
                return cached;
            }
            let Some(row) = rows.get(&(idx as u32)) else {
                out[idx] = Some(RowResolved::IDENTITY);
                return RowResolved::IDENTITY;
            };
            let parent = match row.parent() {
                Some(p) if (p.get() as usize) < out.len() => {
                    resolve_one(p.get() as usize, rows, out)
                }
                _ => RowResolved::IDENTITY,
            };
            let [axis_x, axis_y, offset] = parent.affine;
            let map =
                |[x, y]: [f32; 2]| [axis_x[0] * x + axis_y[0] * y, axis_x[1] * x + axis_y[1] * y];
            let place = |pt: [f32; 2]| {
                let [x, y] = map(pt);
                [x + offset[0], y + offset[1]]
            };
            let [col_x, col_y, origin] = row.affine;
            let mut affine = [map(col_x), map(col_y), place(origin)];
            let scale = axis_x[0];
            let near = 1.02 * 1.0e-5 * scale.max(axis_y[1]);
            let is_scale = scale > 0.0
                && axis_y[1] > 0.0
                && axis_x[1].abs() <= near
                && axis_y[0].abs() <= near
                && (axis_y[1] - scale).abs() <= 2.0 * near;
            if row.row_kind() == Some(RowKind::Scroll) && is_scale {
                let [x, y] = map(origin);
                affine[2] = [offset[0] + x.round(), offset[1] + y.round()];
            }
            let mut clip_box = parent.clip_box;
            let [x0, y0, x1, y1] = row.params;
            if matches!(row.row_kind(), Some(RowKind::Scroll | RowKind::Clip)) && x0 < x1 && y0 < y1
            {
                let corners = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]].map(place);
                let (xs, ys) = (corners.map(|p| p[0]), corners.map(|p| p[1]));
                let low = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
                let high = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
                clip_box = [
                    clip_box[0].max(low(xs)),
                    clip_box[1].max(low(ys)),
                    clip_box[2].min(high(xs)),
                    clip_box[3].min(high(ys)),
                ];
            }
            let resolved = RowResolved::new(
                affine,
                parent.opacity * row.opacity,
                RowLocal::NO_CLIP,
                clip_box,
            );
            out[idx] = Some(resolved);
            resolved
        }
        for idx in 0..len {
            let _ = resolve_one(idx, &self.rows, &mut out);
        }
        out.into_iter()
            .map(|r| r.unwrap_or(RowResolved::IDENTITY))
            .collect()
    }

    pub fn render_oracle(
        &self,
        width: u32,
        height: u32,
        scale: f32,
        clear: [f32; 4],
    ) -> OracleFrame {
        let rows = self.resolve_rows();
        let mut ordered: Vec<&MirrorSeg> = self.segments.values().collect();
        ordered.sort_by_key(|s| (s.layer as u8, s.order_key));
        let mut items = Vec::new();
        for seg in ordered {
            items.extend_from_slice(&seg.items);
        }
        let slots: Vec<GlyphSlot<'_>> = self
            .slots
            .iter()
            .map(|s| GlyphSlot {
                generation: s.generation,
                size: s.size,
                bearing: s.bearing,
                format: s.format,
                pixels: &s.coverage,
            })
            .collect();
        let dashes = DashEntry::default_table();
        kui_oracle::render_with_glyphs(
            &Scene {
                width,
                height,
                clear,
                rows: &rows,
                palette: &self.palette,
                dashes: &dashes,
            },
            &Glyphs {
                scale,
                slots: &slots,
            },
            &items,
        )
    }
}
