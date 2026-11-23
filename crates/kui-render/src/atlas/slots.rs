//! A window's slot table: the [`SlotEntry`] per glyph slot the glyph kind
//! reads at `bindings::SLOTS`, and its CPU shadow.
//!
//! The app thread assigns slots in its deltas
//! ([`FrameDelta::slot_assignments`]); the drawing thread resolves each
//! assignment against the device's atlas under the atlas lock, once per
//! apply that carries any, and writes the entries that changed in one
//! batch. The shadow holds, per slot, the atlas entry it holds a reference
//! to, the generation, and the entry the GPU table holds.
//!
//! - **An assignment** to a resident raster writes its location, size,
//!   bearing and the slot's generation; one to a raster not in the heap
//!   yet, or never placed, writes [`SlotEntry::EMPTY`] (generation 0: its
//!   records draw nothing). A slot that waits stays so until it is
//!   assigned again.
//! - **A reset** ([`DeltaFlags::resets_slots`]: `SLOTS_RESET` or FULL)
//!   empties every slot before the delta's assignments, and releases its
//!   references.
//! - **References** are counted per atlas entry: a slot takes one when it
//!   shows the entry and gives it back when it is reassigned, reset, or
//!   the window is dropped ([`SlotTable::release_all`]).
//! - **Steady frames** (no assignment, no reset) do nothing here: no lock,
//!   no write.

use std::sync::Mutex;

use kui_records::{FrameDelta, GLYPH_SLOTS, SlotEntry, SlotFormat};

use super::{AtlasState, Lookup};
use crate::device::{LockWaits, lock_counted};
use crate::upload::Sink;

/// A slot that holds no atlas reference.
const NO_ENTRY: u32 = u32::MAX;

/// A window's glyph slots, cumulative counters and gauges.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GlyphStats {
    /// Slot assignments applied.
    pub assigned: u64,
    /// Of those, the ones whose raster was resident: shown at once.
    pub resident: u64,
    /// Gauge: slots waiting for a raster that is not in the heap yet; they
    /// draw nothing until assigned again.
    pub pending: u32,
    /// Assignments to a glyph that cannot be placed (the heap is full, or
    /// it is larger than the heap): drawn as nothing.
    pub unplaced: u64,
    /// Assignments over a slot that was assigned at another generation:
    /// the records of its old generation draw nothing from then on. A
    /// pending slot assigned again at its generation is not counted.
    pub invalidated: u64,
    /// Slot-table resets: a delta with `SLOTS_RESET`, or FULL.
    pub resets: u64,
    /// Slot-table entries written.
    pub entries_written: u64,
    /// Glyph records applied whose slot's generation is not the one
    /// assigned to it, or is 0: they draw nothing. The records of a slot
    /// assigned at their generation that shows nothing (pending or
    /// unplaced) are not counted here: [`Self::pending`] and
    /// [`Self::unplaced`] count their slots. Counted only while the window counts its glyph records
    /// (`testing` or `metrics`): the count scans the delta's records.
    pub stale: u64,
    /// Glyph records applied whose slot index is past the glyph slots:
    /// they draw nothing. Counted only as `stale` is.
    pub out_of_range: u64,
    /// Glyph runs applied whose row maps by more than the window's scale
    /// and a translation, drawn on the glyph kind's transformed path.
    /// Counted only as `stale` is.
    pub transformed_runs: u64,
    /// The atlas lock: taken once by each apply that assigns or resets
    /// slots, and when the window is dropped.
    pub lock: LockWaits,
}

/// What one slot shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// Nothing: never assigned, or reset.
    Empty,
    /// Its raster.
    Resident,
    /// Nothing yet: its raster is not in the heap.
    Pending,
    /// Nothing: its raster can never be placed.
    Unplaced,
}

/// One slot's shadow.
#[derive(Debug, Clone, Copy)]
struct Shadow {
    /// The entry the GPU table holds (or is about to: `dirty`).
    gpu: SlotEntry,
    /// The atlas entry it holds a reference to, or [`NO_ENTRY`].
    entry: u32,
    /// The generation assigned; 0 for an empty slot.
    generation: u8,
    shown: Shown,
    /// Its entry is written by the next [`SlotTable::write`].
    dirty: bool,
}

impl Shadow {
    const EMPTY: Self = Self {
        gpu: SlotEntry::EMPTY,
        entry: NO_ENTRY,
        generation: 0,
        shown: Shown::Empty,
        dirty: false,
    };
}

/// A window's slot table shadow and the writes it owes the GPU table.
#[derive(Debug)]
pub(crate) struct SlotTable {
    shadow: Vec<Shadow>,
    /// Slots whose entry changed since the last write, each once.
    dirty: Vec<u32>,
    /// The GPU table's contents were lost: the next apply rewrites every
    /// entry.
    lost: bool,
    stats: GlyphStats,
}

impl SlotTable {
    /// The table's bytes: one entry per glyph slot.
    pub(crate) const BYTES: u64 = GLYPH_SLOTS as u64 * size_of::<SlotEntry>() as u64;

    /// An empty table, as a zeroed slab holds it.
    pub(crate) fn new() -> Self {
        Self {
            shadow: vec![Shadow::EMPTY; GLYPH_SLOTS as usize],
            dirty: Vec::with_capacity(GLYPH_SLOTS as usize),
            lost: false,
            stats: GlyphStats::default(),
        }
    }

    /// The counters.
    pub(crate) const fn stats(&self) -> GlyphStats {
        self.stats
    }

    /// The slab's contents were lost: the next apply writes every entry
    /// again, from the shadow as that apply leaves it.
    pub(crate) const fn lose(&mut self) {
        self.lost = true;
    }

    fn mark(&mut self, index: usize) {
        let slot = &mut self.shadow[index];
        if !slot.dirty {
            slot.dirty = true;
            self.dirty.push(index as u32);
        }
    }

    /// Apply `delta`'s reset and slot assignments against the atlas's key
    /// map (`keys`): the entries to write, each 16 bytes ([`Self::write`]).
    /// A delta that neither assigns nor resets takes no lock, and writes
    /// nothing unless the table was lost.
    pub(crate) fn apply(&mut self, delta: &FrameDelta, keys: &Mutex<AtlasState>) -> u32 {
        let assignments = delta.slot_assignments();
        let reset = delta.flags.resets_slots();
        if assignments.is_empty() && !reset && !self.lost {
            return 0;
        }
        if std::mem::take(&mut self.lost) {
            // Every entry, in order: a staged write is one copy.
            self.dirty.clear();
            for (index, slot) in self.shadow.iter_mut().enumerate() {
                slot.dirty = true;
                self.dirty.push(index as u32);
            }
        }
        if assignments.is_empty() && !reset {
            return self.dirty.len() as u32;
        }
        let mut state = lock_counted(keys, &mut self.stats.lock);
        if reset {
            self.stats.resets += 1;
            for index in 0..self.shadow.len() {
                let slot = self.shadow[index];
                if slot.entry != NO_ENTRY {
                    state.release(slot.entry);
                }
                if slot.shown == Shown::Pending {
                    self.stats.pending -= 1;
                }
                let was = slot.gpu;
                self.shadow[index] = Shadow {
                    dirty: slot.dirty,
                    ..Shadow::EMPTY
                };
                if was != SlotEntry::EMPTY {
                    self.mark(index);
                }
            }
        }
        for assign in assignments {
            let index = assign.slot.index() as usize;
            let generation = assign.slot.generation();
            if index >= self.shadow.len() || generation == 0 {
                // The delta refuses both; a bug guard.
                continue;
            }
            self.stats.assigned += 1;
            let old = self.shadow[index];
            if old.shown != Shown::Empty && old.generation != generation {
                self.stats.invalidated += 1;
            }
            if old.entry != NO_ENTRY {
                state.release(old.entry);
            }
            if old.shown == Shown::Pending {
                self.stats.pending -= 1;
            }
            let (shown, entry, gpu) = match state.lookup(assign.key) {
                Lookup::Resident {
                    id,
                    location,
                    size,
                    bearing,
                } => {
                    state.retain(id);
                    self.stats.resident += 1;
                    let gpu =
                        SlotEntry::new(location, size, bearing, generation, SlotFormat::Coverage);
                    (Shown::Resident, id, gpu)
                }
                Lookup::Pending => {
                    self.stats.pending += 1;
                    (Shown::Pending, NO_ENTRY, SlotEntry::EMPTY)
                }
                Lookup::Unplaced => {
                    self.stats.unplaced += 1;
                    (Shown::Unplaced, NO_ENTRY, SlotEntry::EMPTY)
                }
            };
            self.shadow[index] = Shadow {
                gpu,
                entry,
                generation,
                shown,
                dirty: old.dirty,
            };
            if gpu != old.gpu {
                self.mark(index);
            }
        }
        drop(state);
        self.dirty.len() as u32
    }

    /// Write the entries [`Self::apply`] changed into the slab through
    /// `sink`, in slot order (assignments come in any order; neighbours
    /// written in order are one staged copy): the bytes written.
    pub(crate) fn write(&mut self, sink: &mut dyn Sink) -> u64 {
        let size = size_of::<SlotEntry>() as u64;
        if !self.dirty.is_sorted() {
            self.dirty.sort_unstable();
        }
        for &index in &self.dirty {
            let slot = &mut self.shadow[index as usize];
            slot.dirty = false;
            sink.write(u64::from(index) * size, bytemuck::bytes_of(&slot.gpu));
        }
        let written = self.dirty.len() as u64;
        self.dirty.clear();
        self.stats.entries_written += written;
        written * size
    }

    /// Give back every reference the table holds: the window is going.
    pub(crate) fn release_all(&mut self, keys: &Mutex<AtlasState>) {
        if self.shadow.iter().all(|slot| slot.entry == NO_ENTRY) {
            return;
        }
        let mut state = lock_counted(keys, &mut self.stats.lock);
        for slot in &mut self.shadow {
            if slot.entry != NO_ENTRY {
                state.release(slot.entry);
                slot.entry = NO_ENTRY;
            }
        }
    }

    /// Count `delta`'s glyph records that draw nothing for their slot
    /// (`stale`, `out_of_range`), as the table stands after its
    /// assignments, and its glyph runs whose row's linear part is not
    /// `scale` times the identity (`transformed_runs`), with `row` giving
    /// each run's resolved row. A scan of the delta's glyph records: for
    /// tests and measurement only.
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub(crate) fn count_records(
        &mut self,
        delta: &FrameDelta,
        scale: f32,
        row: impl Fn(u32) -> Option<kui_records::RowResolved>,
    ) {
        use kui_records::{GlyphRec, KindId};
        for write in delta.segments() {
            for run in delta.runs_of(write) {
                if run.kind != KindId::Glyph {
                    continue;
                }
                if row(run.row).is_some_and(|row| !on_scale(row.affine, scale)) {
                    self.stats.transformed_runs += 1;
                }
                for glyph in delta.run_records::<GlyphRec>(run).unwrap_or_default() {
                    let Some(slot) = self.shadow.get(glyph.slot.index() as usize) else {
                        self.stats.out_of_range += 1;
                        continue;
                    };
                    if slot.generation != glyph.slot.generation() || glyph.slot.generation() == 0 {
                        self.stats.stale += 1;
                    }
                }
            }
        }
    }

    /// Entry `index`'s shadow: what the GPU table holds and the atlas
    /// entry it references. For tests.
    #[cfg(test)]
    fn entry(&self, index: usize) -> (SlotEntry, u32) {
        (self.shadow[index].gpu, self.shadow[index].entry)
    }
}

/// Whether a row's linear part is `scale` times the identity, to a part in
/// 10^5: the glyph kind's normal path, the shader's own test.
#[cfg(any(feature = "testing", feature = "metrics"))]
fn on_scale(affine: [[f32; 2]; 3], scale: f32) -> bool {
    let tolerance = scale.abs() * 1.0e-5;
    let [ex, ey, _] = affine;
    (ex[0] - scale).abs() <= tolerance
        && ex[1].abs() <= tolerance
        && ey[0].abs() <= tolerance
        && (ey[1] - scale).abs() <= tolerance
}

#[cfg(test)]
mod tests {
    use kui_records::{DeltaFlags, GlyphKeyBits, SlotRef};

    use super::super::GlyphRaster;
    use super::super::tests::state;
    use super::*;

    fn key(n: u32) -> GlyphKeyBits {
        GlyphKeyBits::from_words([n, 0, 0, 0])
    }

    /// The table's writes, recorded.
    #[derive(Default)]
    struct Writes(Vec<(u64, SlotEntry)>);

    impl Sink for Writes {
        fn write(&mut self, offset: u64, bytes: &[u8]) {
            self.0.push((offset, *bytemuck::from_bytes(bytes)));
        }
    }

    /// An atlas state holding resident rasters for keys 1 and 2.
    fn resident(state: &mut AtlasState) -> [u32; 2] {
        [1, 2].map(|n| {
            let raster = GlyphRaster {
                size: [4, 4],
                bearing: [0, -4],
                coverage: &[],
            };
            let (id, _) = state.begin(key(n), &raster, false).unwrap().unwrap();
            state.finish(id, 16, true).unwrap();
            id
        })
    }

    fn delta(assign: &[(u32, u8, u32)], flags: DeltaFlags) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags = flags;
        for &(index, generation, n) in assign {
            delta
                .assign_slot(SlotRef::new(index, generation).unwrap(), key(n))
                .unwrap();
        }
        delta
    }

    #[test]
    fn assignments_write_what_they_show_and_count_references() {
        let atlas = Mutex::new(state(1024));
        let ids = resident(&mut atlas.lock().unwrap());
        let mut table = SlotTable::new();
        let none = FrameDelta::new();
        assert_eq!(table.apply(&none, &atlas), 0);
        assert_eq!(table.stats().lock.taken, 0, "a steady frame takes no lock");
        let first = delta(&[(3, 1, 1), (9, 2, 2), (5, 1, 7)], DeltaFlags::default());
        assert_eq!(
            table.apply(&first, &atlas),
            2,
            "the pending slot stays empty"
        );
        let mut writes = Writes::default();
        assert_eq!(table.write(&mut writes), 32);
        let offsets: Vec<u64> = writes.0.iter().map(|(at, _)| *at).collect();
        assert_eq!(offsets, [48, 144]);
        assert_eq!(writes.0[0].1.generation(), 1);
        assert_eq!(table.entry(9).1, ids[1]);
        let counted = table.stats();
        assert_eq!(
            (counted.assigned, counted.resident, counted.pending),
            (3, 2, 1)
        );
        assert_eq!(atlas.lock().unwrap().refs(ids[0]), 1);
        // Slot 3 moves to key 2: key 1 loses its reference, key 2 has two.
        let moved = delta(&[(3, 2, 2)], DeltaFlags::default());
        assert_eq!(table.apply(&moved, &atlas), 1);
        let state = atlas.lock().unwrap();
        assert_eq!((state.refs(ids[0]), state.refs(ids[1])), (0, 2));
        drop(state);
        assert_eq!(table.stats().invalidated, 1);
        table.write(&mut Writes::default());
        // The pending slot assigned again at its generation: still
        // pending, and no generation of it was invalidated.
        let again = delta(&[(5, 1, 7)], DeltaFlags::default());
        assert_eq!(table.apply(&again, &atlas), 0);
        let counted = table.stats();
        assert_eq!((counted.invalidated, counted.pending), (1, 1));
        // A reset empties every slot and gives every reference back.
        let reset = delta(&[], DeltaFlags::SLOTS_RESET);
        assert_eq!(table.apply(&reset, &atlas), 2, "the two shown slots");
        assert_eq!(table.stats().pending, 0);
        assert_eq!(atlas.lock().unwrap().refs(ids[1]), 0);
        let mut writes = Writes::default();
        table.write(&mut writes);
        assert!(writes.0.iter().all(|(_, entry)| *entry == SlotEntry::EMPTY));
        // Assignments in any order are written in slot order.
        let unordered = delta(&[(12, 1, 1), (4, 1, 2), (10, 1, 1)], DeltaFlags::default());
        assert_eq!(table.apply(&unordered, &atlas), 3);
        let mut writes = Writes::default();
        table.write(&mut writes);
        let offsets: Vec<u64> = writes.0.iter().map(|(at, _)| *at).collect();
        assert_eq!(offsets, [64, 160, 192]);
    }

    #[test]
    fn a_lost_table_is_written_whole_and_dropping_releases() {
        let atlas = Mutex::new(state(1024));
        let ids = resident(&mut atlas.lock().unwrap());
        let mut table = SlotTable::new();
        table.apply(&delta(&[(0, 1, 1)], DeltaFlags::default()), &atlas);
        table.write(&mut Writes::default());
        table.lose();
        let full = delta(&[(0, 1, 1), (7, 1, 2)], DeltaFlags::FULL);
        assert_eq!(table.apply(&full, &atlas), GLYPH_SLOTS);
        let mut writes = Writes::default();
        assert_eq!(table.write(&mut writes), SlotTable::BYTES);
        assert_eq!(writes.0[0].1.location(), table.entry(0).0.location());
        assert!(
            writes.0.iter().zip(0..).all(|((at, _), n)| *at == n * 16),
            "every entry, in slot order"
        );
        // A loss with nothing assigned writes the table whole, unlocked.
        let taken = table.stats().lock.taken;
        table.lose();
        assert_eq!(table.apply(&FrameDelta::new(), &atlas), GLYPH_SLOTS);
        assert_eq!(table.write(&mut Writes::default()), SlotTable::BYTES);
        assert_eq!(table.stats().lock.taken, taken, "no lock");
        table.release_all(&atlas);
        assert_eq!(atlas.lock().unwrap().refs(ids[0]), 0);
    }
}
