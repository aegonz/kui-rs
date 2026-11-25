//! The oracle's drawing side ([`Drawn`]): what kui-render would hold after
//! applying every delta a window published, kept as plain maps with no
//! GPU, so the oracle can compare it with the reference's records.
//!
//! A delta applies in its own order: a FULL delta clears everything
//! first; then removals (an index's live segment of a generation no newer
//! than the removal's), the order edits and rekeys (the live segment of
//! the same id takes the key), the segment writes (each replaces its
//! index), the row writes and the palette writes.
//!
//! A window's tap ([`tap`], `Harness::tapped`) applies each frame's delta
//! to a shared [`Tapped`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use kui_records::{
    DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, KindId, Layer, LineRec, PaletteEntry, QuadRec,
    Record, RowIndex, RowLocal, SegmentId,
};

/// One record, as its kind and bytes.
pub type Rec = (KindId, Vec<u8>);

/// A live segment on the drawing side.
#[derive(Debug, Clone, PartialEq)]
pub struct Seg {
    /// Its id.
    pub id: SegmentId,
    /// Its layer.
    pub layer: Layer,
    /// The row its order hangs from.
    pub root_row: RowIndex,
    /// Its painter's-order key.
    pub key: u64,
    /// Its records, in recording order.
    pub records: Vec<Rec>,
    /// The bounds and pad of each given-bounds run (glyphs, series draws), in
    /// recording order, as the delta carries them.
    pub bounds: Vec<([f32; 4], f32)>,
}

/// What the last delta carried.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Last {
    /// It was FULL.
    pub full: bool,
    /// The segments it wrote.
    pub written: Vec<SegmentId>,
    /// The segments it removed.
    pub removed: Vec<SegmentId>,
    /// Its order edits and rekeys.
    pub key_edits: usize,
    /// Its row writes.
    pub rows: usize,
    /// Its palette writes.
    pub palette: usize,
    /// Its glyph slot assignments.
    pub slot_assigns: usize,
    /// Whether `SLOTS_RESET` was set.
    pub slot_reset: bool,
    /// It carried nothing.
    pub empty: bool,
}

/// The drawing side: segments by index, rows by index, the palette, and the
/// window's glyph slot table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Drawn {
    /// Live segments, by index.
    pub segments: BTreeMap<u32, Seg>,
    /// Local rows written, by index.
    pub rows: BTreeMap<u32, RowLocal>,
    /// Live generation of each occupied row index, matching `kui-render`'s
    /// generation validation on `remove_row` / `write_row`.
    row_gens: BTreeMap<u32, u32>,
    /// The palette's slots written.
    pub palette: Vec<PaletteEntry>,
    /// Live glyph slot assignments, by slot index: `(generation, key)`.
    pub slots: BTreeMap<u32, (u8, GlyphKeyBits)>,
    /// Deltas applied.
    pub deltas: u64,
}

/// The drawing side a window's frames built, and what each delta carried
/// since the last [`Tapped::take`].
#[derive(Debug, Default)]
pub struct Tapped {
    /// The drawing side.
    pub drawn: Drawn,
    lasts: Vec<Last>,
}

impl Tapped {
    /// What each delta carried since the last take, in order.
    pub fn take(&mut self) -> Vec<Last> {
        std::mem::take(&mut self.lasts)
    }
}

/// A window tap that applies every delta to `shared`.
pub fn tap(shared: &Arc<Mutex<Tapped>>) -> impl FnMut(&FrameDelta) + Send + 'static {
    let shared = Arc::clone(shared);
    move |delta| {
        let mut tapped = shared.lock().unwrap_or_else(PoisonError::into_inner);
        let last = tapped.drawn.apply(delta);
        tapped.lasts.push(last);
    }
}

/// `delta`'s records of `write`, in recording order.
pub fn records_of(delta: &FrameDelta, write: &kui_records::SegmentWrite) -> Vec<Rec> {
    let mut records = Vec::new();
    for run in delta.runs_of(write) {
        if let Some(quads) = delta.run_records::<QuadRec>(run) {
            records.extend(
                quads
                    .iter()
                    .map(|quad| (KindId::Quad, bytemuck::bytes_of(quad).to_vec())),
            );
        } else if let Some(lines) = delta.run_records::<LineRec>(run) {
            records.extend(
                lines
                    .iter()
                    .map(|line| (KindId::Line, bytemuck::bytes_of(line).to_vec())),
            );
        } else if let Some(glyphs) = delta.run_records::<GlyphRec>(run) {
            records.extend(
                glyphs
                    .iter()
                    .map(|glyph| (KindId::Glyph, bytemuck::bytes_of(glyph).to_vec())),
            );
        } else {
            panic!(
                "the oracle draws quads, lines and glyphs, not {:?}",
                run.kind
            );
        }
    }
    records
}

/// The bounds and pad of each given-bounds run of `write`, in recording order.
pub fn bounds_of(delta: &FrameDelta, write: &kui_records::SegmentWrite) -> Vec<([f32; 4], f32)> {
    delta
        .runs_of(write)
        .iter()
        .filter(|run| matches!(run.kind, KindId::Glyph | KindId::SeriesDraw))
        .map(|run| (run.bounds, run.pad))
        .collect()
}

/// A record's bytes.
pub fn rec<R: Record>(record: &R) -> Rec {
    (R::KIND, bytemuck::bytes_of(record).to_vec())
}

impl Drawn {
    /// Apply `delta`; returns what it carried.
    pub fn apply(&mut self, delta: &FrameDelta) -> Last {
        self.deltas += 1;
        let full = delta.flags.contains(DeltaFlags::FULL);
        let slot_reset = delta.flags.contains(DeltaFlags::SLOTS_RESET);
        if full {
            self.segments.clear();
            self.rows.clear();
            self.row_gens.clear();
            self.palette.clear();
            self.slots.clear();
        } else if slot_reset {
            self.slots.clear();
        }
        for assign in delta.slot_assignments() {
            self.slots
                .insert(assign.slot.index(), (assign.slot.generation(), assign.key));
        }
        for &id in delta.removed() {
            if self
                .segments
                .get(&id.index())
                .is_some_and(|seg| seg.id.generation() <= id.generation())
            {
                self.segments.remove(&id.index());
            }
        }
        for edit in delta.order_edits().iter().chain(delta.rekeys()) {
            if let Some(seg) = self.segments.get_mut(&edit.id.index())
                && seg.id == edit.id
            {
                seg.key = edit.key;
            }
        }
        for write in delta.segments() {
            self.segments.insert(
                write.id.index(),
                Seg {
                    id: write.id,
                    layer: write.layer,
                    root_row: write.root_row,
                    key: write.order_key,
                    records: records_of(delta, write),
                    bounds: bounds_of(delta, write),
                },
            );
        }
        for &id in delta.removed_rows() {
            if self
                .row_gens
                .get(&id.index())
                .is_some_and(|&generation| generation <= id.generation())
            {
                self.rows.remove(&id.index());
                self.row_gens.remove(&id.index());
            }
        }
        for write in delta.rows() {
            let index = write.id.index();
            if self
                .row_gens
                .get(&index)
                .is_none_or(|&generation| write.id.generation() >= generation)
            {
                self.rows.insert(index, write.row);
                self.row_gens.insert(index, write.id.generation());
            }
        }
        for write in delta.palette_writes() {
            let end = (write.first + write.count) as usize;
            if self.palette.len() < end {
                self.palette.resize(end, PaletteEntry::default());
            }
            self.palette[write.first as usize..end].copy_from_slice(delta.palette_entries(write));
        }
        Last {
            full,
            written: delta.segments().iter().map(|write| write.id).collect(),
            removed: delta.removed().to_vec(),
            key_edits: delta.order_edits().len() + delta.rekeys().len(),
            rows: delta.rows().len(),
            palette: delta.palette_writes().len(),
            slot_assigns: delta.slot_assignments().len(),
            slot_reset,
            empty: delta.is_empty(),
        }
    }

    /// Compare two drawing-side states for semantic equivalence, normalizing
    /// glyph slot indices through each side's `slots` table so an incremental
    /// window (whose slot table saw earlier historical strings) matches a fresh
    /// window displaying the exact same scene.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic describing the first mismatch in palette, rows,
    /// segments, or records.
    pub fn check_equivalent(&self, other: &Self) -> Result<(), String> {
        if self.palette != other.palette {
            return Err(format!(
                "palette differs: {} vs {} entries",
                self.palette.len(),
                other.palette.len()
            ));
        }
        if self.rows != other.rows {
            return Err(format!(
                "rows differ: {} vs {} rows",
                self.rows.len(),
                other.rows.len()
            ));
        }
        if self.segments.len() != other.segments.len() {
            return Err(format!(
                "segment count differs: {} vs {}",
                self.segments.len(),
                other.segments.len()
            ));
        }
        for ((&idx_a, seg_a), (&idx_b, seg_b)) in self.segments.iter().zip(other.segments.iter()) {
            if idx_a != idx_b {
                return Err(format!("segment index differs: {idx_a} vs {idx_b}"));
            }
            if seg_a.layer != seg_b.layer
                || seg_a.root_row != seg_b.root_row
                || seg_a.key != seg_b.key
                || seg_a.bounds != seg_b.bounds
            {
                return Err(format!("segment {idx_a} header/bounds differ"));
            }
            if seg_a.records.len() != seg_b.records.len() {
                return Err(format!(
                    "segment {idx_a} record count differs: {} vs {}",
                    seg_a.records.len(),
                    seg_b.records.len()
                ));
            }
            for (r, ((kind_a, bytes_a), (kind_b, bytes_b))) in
                seg_a.records.iter().zip(seg_b.records.iter()).enumerate()
            {
                if kind_a != kind_b {
                    return Err(format!(
                        "segment {idx_a} rec {r} kind differs: {kind_a:?} vs {kind_b:?}"
                    ));
                }
                if *kind_a == KindId::Glyph {
                    let ga: &GlyphRec = bytemuck::from_bytes(bytes_a);
                    let gb: &GlyphRec = bytemuck::from_bytes(bytes_b);
                    let key_a = self.resolve_glyph_slot(ga.slot)?;
                    let key_b = other.resolve_glyph_slot(gb.slot)?;
                    if ga.origin != gb.origin
                        || ga.color() != gb.color()
                        || ga.row() != gb.row()
                        || ga.flags() != gb.flags()
                        || key_a != key_b
                    {
                        return Err(format!(
                            "segment {idx_a} glyph {r} differs: ({:?}, {:?}) vs ({:?}, {:?})",
                            ga.origin, key_a, gb.origin, key_b
                        ));
                    }
                } else if bytes_a != bytes_b {
                    return Err(format!("segment {idx_a} rec {r} ({kind_a:?}) bytes differ"));
                }
            }
        }
        Ok(())
    }

    fn resolve_glyph_slot(&self, slot: kui_records::SlotRef) -> Result<GlyphKeyBits, String> {
        let Some(&(generation, key)) = self.slots.get(&slot.index()) else {
            return Err(format!("unassigned glyph slot index {}", slot.index()));
        };
        if generation != slot.generation() {
            return Err(format!(
                "stale glyph slot {}: rec gen {} != table gen {}",
                slot.index(),
                slot.generation(),
                generation
            ));
        }
        Ok(key)
    }
}
