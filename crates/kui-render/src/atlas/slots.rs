//! A window's slot table: the [`SlotEntry`] per glyph slot the glyph kind
//! reads at `bindings::SLOTS`, its CPU shadow, and the window's waits for
//! rasters.
//!
//! The app thread assigns slots in its deltas
//! ([`FrameDelta::slot_assignments`]); the drawing thread resolves each
//! assignment against the device's atlas under the atlas lock, once per
//! apply that carries any, and writes the entries that changed in one
//! batch at the end of the apply. The shadow holds, per slot, the atlas
//! entry it holds a reference to, the generation, and the entry the GPU
//! table holds.
//!
//! - **An assignment** to a resident raster writes its location, size,
//!   bearing, format and the slot's generation. One to a raster not in the heap
//!   yet writes [`SlotEntry::EMPTY`] (generation 0: its records draw
//!   nothing) and waits for it: a key with no entry is queued for the
//!   raster worker as a first use, and the worker is notified after the
//!   lock. One to a raster that is never placed writes `EMPTY` for good.
//! - **First use within r** ([`SlotTable::collect`], at the end of the
//!   apply that assigned it, after the apply's other uploads): when a
//!   raster the window waits on is not done and a worker serves the atlas,
//!   the window waits once, for at most its first-use wait, on its own
//!   condvar, which the worker signals when nothing the window waits on is
//!   left (std's timed wait reads the clock two or three times; only such a
//!   frame pays them). What landed is written in that apply; the window
//!   registers for the rest.
//! - **Overflow, one frame late.** A registered window's waker is called
//!   once, after the worker's next chunk with one of its rasters. The next
//!   apply (a landing frame may carry an empty delta) collects whatever
//!   landed, with no wait. A slot whose raster is never placed leaves the
//!   wait at once and draws nothing.
//! - **Damage** ([`SlotTable::take_whole`]): a write damages the whole
//!   picture when it changes pixels outside the segments its delta
//!   rewrites: an overwrite of a slot that showed a raster, a reset of any
//!   assigned slot (it forgets the generation earlier records hold), and a
//!   landing of a slot assigned in an earlier apply. A slot assigned in
//!   this apply that shows its raster by the end of it changes only the
//!   records of this delta (a new slot and generation is given only to a
//!   segment being recorded), whose damage covers them.
//! - **A reset** ([`DeltaFlags::resets_slots`]: `SLOTS_RESET` or FULL)
//!   empties every slot before the delta's assignments, and releases its
//!   references.
//! - **References** are counted per atlas entry: a slot takes one when it
//!   shows or waits for the entry and gives it back when it is
//!   reassigned, reset, unplaced, or the window is dropped
//!   ([`SlotTable::release_all`]).
//! - **Steady frames** (no assignment, no reset, nothing waiting) do
//!   nothing here: no lock, no atomic, no write. While slots wait, an
//!   apply with no assignment reads one atomic (the landed flag), and
//!   takes the lock only when it is set.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kui_records::{FrameDelta, GLYPH_SLOTS, SlotEntry};

use super::{AtlasState, GlyphWaiter, Lookup};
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
    /// Of those, the ones whose key went to the raster worker's first-use
    /// queue: a new key, or one only prewarm had queued.
    pub requested: u64,
    /// Gauge: slots waiting for a raster that is not in the heap yet; they
    /// draw nothing until it lands.
    pub pending: u32,
    /// Slots whose raster can never be placed (the heap is full, it is
    /// larger than the heap, a colour glyph, an unknown face): drawn as
    /// nothing.
    pub unplaced: u64,
    /// First-use waits: applies that waited for rasters.
    pub waited: u64,
    /// Of those, the ones that waited their whole time; the rest were
    /// woken when nothing they waited on was left, or when the raster
    /// worker stopped or went.
    pub timed_out: u64,
    /// Slots whose raster was not in the heap at the end of the apply that
    /// assigned them: they land on a later frame.
    pub overflow: u64,
    /// Slots that waited, then showed their raster: in the apply that
    /// assigned them (within r) or later ([`Self::late_frames`]).
    pub landed: u64,
    /// Late landings by how many applies after their assignment they came:
    /// 1, 2, 3-4, 5-8, 9-16, and more.
    pub late_frames: [u64; 6],
    /// Gauge: the applies the oldest slot still waiting has waited, at the
    /// last collect.
    pub oldest_wait: u32,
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
    /// [`Self::unplaced`] count their slots. Counted only while the window
    /// counts its glyph records (`testing` or `metrics`): the count scans
    /// the delta's records.
    pub stale: u64,
    /// Glyph records applied whose slot index is past the glyph slots:
    /// they draw nothing. Counted only as `stale` is.
    pub out_of_range: u64,
    /// Glyph runs applied whose row maps by more than the window's scale
    /// and a translation, drawn on the glyph kind's transformed path.
    /// Counted only as `stale` is.
    pub transformed_runs: u64,
    /// The atlas lock: taken once by each apply that assigns or resets
    /// slots, once more by each that waits for or collects rasters, and
    /// when the window is made and dropped.
    pub lock: LockWaits,
    /// How long the first-use waits took (`metrics` only; zero otherwise).
    pub wait_times: LockWaits,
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
    /// It is in the waiting list.
    listed: bool,
    /// It was made pending by the current apply.
    fresh: bool,
    /// It waits at a generation an earlier apply gave it: that apply's
    /// records show its raster when it lands, outside later deltas'
    /// segments.
    held: bool,
    /// The apply that assigned it.
    since: u32,
}

impl Shadow {
    const EMPTY: Self = Self {
        gpu: SlotEntry::EMPTY,
        entry: NO_ENTRY,
        generation: 0,
        shown: Shown::Empty,
        dirty: false,
        listed: false,
        fresh: false,
        held: false,
        since: 0,
    };
}

/// The [`GlyphStats::late_frames`] bucket of a landing `late` applies
/// after its assignment.
const fn late_bucket(late: u32) -> usize {
    let bucket = 32 - late.saturating_sub(1).leading_zeros() as usize;
    if bucket < 5 { bucket } else { 5 }
}

/// A window's slot table shadow, the writes it owes the GPU table, and
/// its waits for rasters.
#[derive(Debug)]
pub(crate) struct SlotTable {
    shadow: Vec<Shadow>,
    /// Slots whose entry changed since the last write, each once.
    dirty: Vec<u32>,
    /// Slots that wait or waited for a raster, each once
    /// ([`Shadow::listed`]); a collect drops those that no longer wait.
    waiting: Vec<u32>,
    /// Slots the current apply made pending.
    fresh: u32,
    /// The GPU table's contents were lost: the next apply rewrites every
    /// entry.
    lost: bool,
    /// A write since the last [`Self::take_whole`] changes pixels outside
    /// its delta's segments.
    whole: bool,
    /// The window's wait index in the atlas.
    index: u32,
    waiter: Arc<GlyphWaiter>,
    /// Applies so far: what a late landing is counted in.
    applies: u32,
    stats: GlyphStats,
}

impl SlotTable {
    /// The table's bytes: one entry per glyph slot.
    pub(crate) const BYTES: u64 = GLYPH_SLOTS as u64 * size_of::<SlotEntry>() as u64;

    /// An empty table, as a zeroed slab holds it, for a window that joins
    /// the atlas behind `keys` (its lock, once).
    pub(crate) fn new(keys: &Mutex<AtlasState>) -> Self {
        let waiter = Arc::new(GlyphWaiter::new());
        let mut stats = GlyphStats::default();
        let index = lock_counted(keys, &mut stats.lock).join(Arc::clone(&waiter));
        Self {
            shadow: vec![Shadow::EMPTY; GLYPH_SLOTS as usize],
            dirty: Vec::with_capacity(GLYPH_SLOTS as usize),
            waiting: Vec::with_capacity(GLYPH_SLOTS as usize),
            fresh: 0,
            lost: false,
            whole: false,
            index,
            waiter,
            applies: 0,
            stats,
        }
    }

    /// The counters.
    pub(crate) const fn stats(&self) -> GlyphStats {
        self.stats
    }

    /// Slots waiting for rasters.
    pub(crate) const fn pending(&self) -> u32 {
        self.stats.pending
    }

    /// Whether a raster a slot waits on is done since the last collect:
    /// the next apply, even with an empty delta, lands it. Steady (nothing
    /// waiting): no atomic.
    pub(crate) fn wants_landing(&self) -> bool {
        self.stats.pending > 0 && self.waiter.landed()
    }

    /// Wake the window with `waker` when rasters it waits on land after
    /// its frame stopped waiting: false when it has one already.
    pub(crate) fn set_waker(&self, waker: Box<dyn Fn() + Send + Sync>) -> bool {
        self.waiter.set_waker(waker)
    }

    /// Whether a write since the last call changes pixels outside its
    /// delta's segments (the module doc's damage rule).
    pub(crate) const fn take_whole(&mut self) -> bool {
        std::mem::replace(&mut self.whole, false)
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
    /// map (`keys`): the entries to write, each 16 bytes ([`Self::write`]),
    /// and whether a key went to the worker's first-use queue (the caller
    /// notifies the worker, after the lock). A delta that neither assigns
    /// nor resets takes no lock, and writes nothing unless the table was
    /// lost.
    pub(crate) fn apply(&mut self, delta: &FrameDelta, keys: &Mutex<AtlasState>) -> (u32, bool) {
        self.applies = self.applies.wrapping_add(1);
        let assignments = delta.slot_assignments();
        let reset = delta.flags.resets_slots();
        if assignments.is_empty() && !reset && !self.lost {
            return (0, false);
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
            return (self.dirty.len() as u32, false);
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
                self.shadow[index] = Shadow {
                    dirty: slot.dirty,
                    listed: slot.listed,
                    ..Shadow::EMPTY
                };
                // The reset forgets the slot's generation, which earlier
                // records hold and a later assignment may give it again.
                self.whole |= slot.shown != Shown::Empty;
                if slot.gpu != SlotEntry::EMPTY {
                    self.mark(index);
                }
            }
        }
        let mut queued = false;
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
            let (lookup, pushed) = state.request(assign.key, self.index);
            queued |= pushed;
            self.stats.requested += u64::from(pushed);
            let (shown, entry, gpu) = match lookup {
                Lookup::Resident {
                    id,
                    location,
                    size,
                    bearing,
                    format,
                } => {
                    state.retain(id);
                    state.mark_shown(id);
                    self.stats.resident += 1;
                    let gpu = SlotEntry::new(location, size, bearing, generation, format);
                    (Shown::Resident, id, gpu)
                }
                Lookup::Pending { id } => {
                    state.retain(id);
                    self.stats.pending += 1;
                    (Shown::Pending, id, SlotEntry::EMPTY)
                }
                Lookup::Unplaced => {
                    self.stats.unplaced += 1;
                    (Shown::Unplaced, NO_ENTRY, SlotEntry::EMPTY)
                }
            };
            // Assigned again at the generation an earlier apply gave it:
            // that apply's records hold this slot and generation too,
            // outside this delta's segments.
            let held = old.shown != Shown::Empty
                && old.generation == generation
                && old.since != self.applies;
            let waits = shown == Shown::Pending;
            // The same waiting entry asked for again: it waits on as it
            // was (its first use, its registration, its age).
            let retry = waits
                && old.shown == Shown::Pending
                && old.generation == generation
                && old.entry == entry;
            if waits {
                self.fresh += u32::from(!retry);
                if !old.listed {
                    self.waiting.push(index as u32);
                }
            }
            // The old generation's records, wherever they are, stop
            // drawing the raster they showed; a held slot's start drawing
            // the one it shows now.
            self.whole |= (old.gpu != SlotEntry::EMPTY || held) && gpu != old.gpu;
            self.shadow[index] = Shadow {
                gpu,
                entry,
                generation,
                shown,
                dirty: old.dirty,
                listed: old.listed || waits,
                fresh: if retry { old.fresh } else { waits },
                held: waits && held,
                since: if retry { old.since } else { self.applies },
            };
            if gpu != old.gpu {
                self.mark(index);
            }
        }
        if self.stats.pending == 0 {
            // The reset or the reassignments left nothing waiting: no
            // later raster owes this window a waker call or a landing.
            state.set_registered(self.index, false);
            self.waiter.landed.store(false, Ordering::Relaxed);
            self.stats.oldest_wait = 0;
        }
        drop(state);
        (self.dirty.len() as u32, queued)
    }

    /// The end of an apply: land the rasters the waiting slots wait for
    /// that are done, first waiting for them once, for at most `wait`,
    /// when this apply made slots pending and a raster worker serves the
    /// atlas behind `keys`. Then register the window for the rest (its
    /// waker is called once after the worker's next chunk with one of
    /// them). The entries to write. Nothing waiting, or nothing new and
    /// nothing landed: no lock.
    pub(crate) fn collect(&mut self, keys: &Mutex<AtlasState>, wait: Duration) -> u32 {
        let fresh = std::mem::take(&mut self.fresh) > 0;
        if self.stats.pending == 0 || (!fresh && !self.waiter.landed()) {
            return self.dirty.len() as u32;
        }
        let mut state = lock_counted(keys, &mut self.stats.lock);
        let unfinished = |state: &AtlasState, table: &Self| {
            table.waiting.iter().any(|&index| {
                let slot = &table.shadow[index as usize];
                slot.shown == Shown::Pending && state.is_pending(slot.entry)
            })
        };
        if fresh && !wait.is_zero() && state.has_worker() && unfinished(&state, self) {
            state.set_waiting(self.index, true);
            self.stats.waited += 1;
            #[cfg(feature = "metrics")]
            let start = std::time::Instant::now();
            let index = self.index;
            let (guard, result) = self
                .waiter
                .condvar
                .wait_timeout_while(state, wait, |state| state.is_waiting(index))
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            #[cfg(feature = "metrics")]
            {
                self.stats.wait_times.taken += 1;
                self.stats.wait_times.record(start.elapsed());
            }
            state.set_waiting(self.index, false);
            self.stats.timed_out += u64::from(result.timed_out());
        }
        // Under the lock, as a writer sets it: what is done from here on
        // sets it again.
        self.waiter.landed.store(false, Ordering::Relaxed);
        let mut oldest = 0;
        let mut at = 0;
        while at < self.waiting.len() {
            let index = self.waiting[at] as usize;
            let slot = self.shadow[index];
            if slot.shown != Shown::Pending {
                self.shadow[index].listed = false;
                self.waiting.swap_remove(at);
                continue;
            }
            match state.lookup(slot.entry) {
                Lookup::Resident {
                    location,
                    size,
                    bearing,
                    format,
                    ..
                } => {
                    state.mark_shown(slot.entry);
                    // A landing after its apply, or one an earlier apply's
                    // records show, changes pixels outside this delta's
                    // segments.
                    self.whole |= !slot.fresh || slot.held;
                    if !slot.fresh {
                        let late = self.applies.wrapping_sub(slot.since);
                        self.stats.late_frames[late_bucket(late)] += 1;
                    }
                    self.stats.landed += 1;
                    self.stats.pending -= 1;
                    let gpu = SlotEntry::new(location, size, bearing, slot.generation, format);
                    self.shadow[index] = Shadow {
                        gpu,
                        shown: Shown::Resident,
                        listed: false,
                        fresh: false,
                        held: false,
                        ..slot
                    };
                    self.mark(index);
                    self.waiting.swap_remove(at);
                }
                Lookup::Unplaced => {
                    state.release(slot.entry);
                    self.stats.unplaced += 1;
                    self.stats.pending -= 1;
                    self.shadow[index] = Shadow {
                        entry: NO_ENTRY,
                        shown: Shown::Unplaced,
                        listed: false,
                        fresh: false,
                        held: false,
                        ..slot
                    };
                    self.waiting.swap_remove(at);
                }
                Lookup::Pending { .. } => {
                    if slot.fresh {
                        self.stats.overflow += 1;
                        self.shadow[index].fresh = false;
                    }
                    oldest = oldest.max(self.applies.wrapping_sub(slot.since));
                    at += 1;
                }
            }
        }
        self.stats.oldest_wait = oldest;
        state.set_registered(self.index, self.stats.pending > 0);
        drop(state);
        self.dirty.len() as u32
    }

    /// Write the entries [`Self::apply`] and [`Self::collect`] changed
    /// into the slab through `sink`, in slot order (assignments come in
    /// any order; neighbours written in order are one staged copy): the
    /// bytes written.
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

    /// Put `entry` in slot `index`'s GPU place, holding no atlas entry:
    /// the next [`Self::write`] writes it. For tests of the shader's
    /// checks ([`crate::WindowRenderer::forge_slot_entry`]).
    #[cfg(feature = "testing")]
    pub(crate) fn forge(&mut self, index: usize, entry: SlotEntry) {
        self.shadow[index].gpu = entry;
        self.mark(index);
    }

    /// Give back every reference the table holds and leave the atlas: the
    /// window is going.
    pub(crate) fn release_all(&mut self, keys: &Mutex<AtlasState>) {
        let mut state = lock_counted(keys, &mut self.stats.lock);
        for slot in &mut self.shadow {
            if slot.entry != NO_ENTRY {
                state.release(slot.entry);
                slot.entry = NO_ENTRY;
            }
        }
        state.leave(self.index);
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
    use kui_records::{DeltaFlags, GlyphKeyBits, SlotFormat, SlotRef};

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

    fn raster(size: [u16; 2]) -> GlyphRaster<'static> {
        GlyphRaster {
            size,
            bearing: [0, -4],
            format: SlotFormat::Coverage,
            pixels: &[],
        }
    }

    /// Write `n`'s raster (4 × 4) into `atlas`, as a writer does: its id.
    fn fill(atlas: &Mutex<AtlasState>, n: u32) -> u32 {
        let mut state = atlas.lock().unwrap();
        let (id, _) = state
            .begin(key(n), &raster([4, 4]), false)
            .unwrap()
            .unwrap();
        state.finish(id, 16, true).unwrap();
        id
    }

    /// An atlas state holding resident rasters for keys 1 and 2.
    fn resident(atlas: &Mutex<AtlasState>) -> [u32; 2] {
        [1, 2].map(|n| fill(atlas, n))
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

    /// One apply as the window runs it: assignments, then the collect.
    fn step(table: &mut SlotTable, delta: &FrameDelta, atlas: &Mutex<AtlasState>) -> u32 {
        table.apply(delta, atlas);
        table.collect(atlas, Duration::ZERO)
    }

    #[test]
    fn assignments_write_what_they_show_and_count_references() {
        let atlas = Mutex::new(state(1024));
        let ids = resident(&atlas);
        let mut table = SlotTable::new(&atlas);
        let taken = table.stats().lock.taken;
        let none = FrameDelta::new();
        assert_eq!(step(&mut table, &none, &atlas), 0);
        assert_eq!(
            table.stats().lock.taken,
            taken,
            "a steady frame takes no lock"
        );
        let first = delta(&[(3, 1, 1), (9, 2, 2), (5, 1, 7)], DeltaFlags::default());
        assert_eq!(
            table.apply(&first, &atlas),
            (2, true),
            "the pending slot stays empty; its new key is queued"
        );
        let mut writes = Writes::default();
        assert_eq!(table.write(&mut writes), 32);
        let offsets: Vec<u64> = writes.0.iter().map(|(at, _)| *at).collect();
        assert_eq!(offsets, [48, 144]);
        assert_eq!(writes.0[0].1.generation(), 1);
        assert_eq!(table.entry(9).1, ids[1]);
        let counted = table.stats();
        assert_eq!(
            (
                counted.assigned,
                counted.resident,
                counted.pending,
                counted.requested
            ),
            (3, 2, 1, 1)
        );
        assert!(
            !table.take_whole(),
            "fresh slots damage only their segments"
        );
        assert_eq!(atlas.lock().unwrap().refs(ids[0]), 1);
        // Slot 3 moves to key 2: key 1 loses its reference, key 2 has two,
        // and the raster slot 3 showed leaves its old records' pixels.
        let moved = delta(&[(3, 2, 2)], DeltaFlags::default());
        assert_eq!(table.apply(&moved, &atlas), (1, false));
        let state = atlas.lock().unwrap();
        assert_eq!((state.refs(ids[0]), state.refs(ids[1])), (0, 2));
        drop(state);
        assert_eq!(table.stats().invalidated, 1);
        assert!(table.take_whole(), "an overwrite of a shown slot");
        table.write(&mut Writes::default());
        // The pending slot assigned again at its generation: still
        // pending, and no generation of it was invalidated.
        let again = delta(&[(5, 1, 7)], DeltaFlags::default());
        assert_eq!(table.apply(&again, &atlas), (0, false), "queued once");
        let counted = table.stats();
        assert_eq!((counted.invalidated, counted.pending), (1, 1));
        // A reset empties every slot and gives every reference back.
        let reset = delta(&[], DeltaFlags::SLOTS_RESET);
        assert_eq!(table.apply(&reset, &atlas).0, 2, "the two shown slots");
        assert!(table.take_whole());
        assert_eq!(table.stats().pending, 0);
        assert_eq!(atlas.lock().unwrap().refs(ids[1]), 0);
        let mut writes = Writes::default();
        table.write(&mut writes);
        assert!(writes.0.iter().all(|(_, entry)| *entry == SlotEntry::EMPTY));
        // Assignments in any order are written in slot order.
        let unordered = delta(&[(12, 1, 1), (4, 1, 2), (10, 1, 1)], DeltaFlags::default());
        assert_eq!(table.apply(&unordered, &atlas).0, 3);
        let mut writes = Writes::default();
        table.write(&mut writes);
        let offsets: Vec<u64> = writes.0.iter().map(|(at, _)| *at).collect();
        assert_eq!(offsets, [64, 160, 192]);
    }

    #[test]
    fn an_rgba_raster_s_entry_names_its_format_on_assignment_and_on_landing() {
        let atlas = Mutex::new(state(1024));
        let rgba = |size| GlyphRaster {
            format: SlotFormat::Rgba8,
            ..raster(size)
        };
        // Key 1 is a resident coverage raster, key 2 a resident RGBA one
        // after it: 4 × 4 texels, 16 and 64 heap bytes.
        fill(&atlas, 1);
        let mut state = atlas.lock().unwrap();
        let (id, location) = state.begin(key(2), &rgba([4, 4]), false).unwrap().unwrap();
        assert_eq!(location, 16);
        state.finish(id, 64, true).unwrap();
        drop(state);
        let mut table = SlotTable::new(&atlas);
        table.set_waker(Box::new(|| {}));
        let shown = delta(&[(0, 1, 1), (1, 1, 2), (2, 1, 3)], DeltaFlags::default());
        step(&mut table, &shown, &atlas);
        let mut writes = Writes::default();
        table.write(&mut writes);
        let formats: Vec<_> = writes.0.iter().map(|(_, entry)| entry.format()).collect();
        assert_eq!(
            formats,
            [Some(SlotFormat::Coverage), Some(SlotFormat::Rgba8)],
            "slot 2's key 3 is pending: not written"
        );
        assert_eq!(
            (writes.0[1].1.location(), writes.0[1].1.size()),
            (16, [4, 4])
        );
        // Key 3 lands as RGBA after its apply: the landing names it too.
        let mut state = atlas.lock().unwrap();
        let (id, location) = state.begin(key(3), &rgba([2, 2]), false).unwrap().unwrap();
        assert_eq!(location, 80);
        state.finish(id, 16, true).unwrap();
        drop(state);
        assert_eq!(table.collect(&atlas, Duration::ZERO), 1);
        let mut writes = Writes::default();
        table.write(&mut writes);
        assert_eq!(writes.0.len(), 1);
        let (at, entry) = writes.0[0];
        assert_eq!(
            (at, entry.location(), entry.format(), entry.generation()),
            (32, 80, Some(SlotFormat::Rgba8), 1)
        );
    }

    #[test]
    fn a_lost_table_is_written_whole_and_dropping_releases() {
        let atlas = Mutex::new(state(1024));
        let ids = resident(&atlas);
        let mut table = SlotTable::new(&atlas);
        table.apply(&delta(&[(0, 1, 1)], DeltaFlags::default()), &atlas);
        table.write(&mut Writes::default());
        table.lose();
        let full = delta(&[(0, 1, 1), (7, 1, 2)], DeltaFlags::FULL);
        assert_eq!(table.apply(&full, &atlas).0, GLYPH_SLOTS);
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
        assert_eq!(table.apply(&FrameDelta::new(), &atlas).0, GLYPH_SLOTS);
        assert_eq!(table.write(&mut Writes::default()), SlotTable::BYTES);
        assert_eq!(table.stats().lock.taken, taken, "no lock");
        table.release_all(&atlas);
        assert_eq!(atlas.lock().unwrap().refs(ids[0]), 0);
    }

    #[test]
    fn a_raster_done_after_its_apply_lands_on_the_next_and_damages_everything() {
        let atlas = Mutex::new(state(1024));
        let mut table = SlotTable::new(&atlas);
        table.set_waker(Box::new(|| {}));
        assert_eq!(
            step(
                &mut table,
                &delta(&[(2, 1, 5), (3, 1, 6)], DeltaFlags::default()),
                &atlas
            ),
            0,
            "nothing resident yet"
        );
        let counted = table.stats();
        assert_eq!(
            (counted.pending, counted.overflow, counted.waited),
            (2, 2, 0),
            "no worker: no wait"
        );
        assert!(!table.wants_landing());
        // An apply with nothing new and nothing landed takes no lock.
        let taken = table.stats().lock.taken;
        assert_eq!(step(&mut table, &FrameDelta::new(), &atlas), 0);
        assert_eq!(table.stats().lock.taken, taken);
        // Key 5 lands: the window registered, so it is owed its waker.
        let id = fill(&atlas, 5);
        assert!(table.wants_landing());
        assert!(atlas.lock().unwrap().owed(table.index));
        assert_eq!(step(&mut table, &FrameDelta::new(), &atlas), 1);
        assert!(
            !atlas.lock().unwrap().owed(table.index),
            "the collect landed it before the writer's chunk ended: no call"
        );
        assert!(table.take_whole(), "a late landing");
        let counted = table.stats();
        assert_eq!(
            (
                counted.pending,
                counted.landed,
                counted.late_frames,
                counted.oldest_wait
            ),
            (1, 1, [0, 1, 0, 0, 0, 0], 2),
            "two applies late; key 6 has waited two"
        );
        let mut writes = Writes::default();
        table.write(&mut writes);
        assert_eq!(writes.0[0].0, 32);
        assert_eq!(writes.0[0].1.generation(), 1);
        assert_eq!(table.entry(2).1, id);
        // Key 6 is never placed: its slot leaves the wait and holds no
        // reference.
        atlas
            .lock()
            .unwrap()
            .fail(key(6), super::super::GlyphUnplaced::ColorFailed);
        assert!(table.wants_landing());
        assert_eq!(step(&mut table, &FrameDelta::new(), &atlas), 0);
        let counted = table.stats();
        assert_eq!((counted.pending, counted.unplaced), (0, 1));
        assert!(!table.wants_landing(), "nothing waits");
        assert_eq!(table.entry(3).1, NO_ENTRY);
        assert!(table.waiting.is_empty());
    }

    #[test]
    fn a_raster_done_within_its_apply_damages_only_its_segments() {
        let atlas = Mutex::new(state(1024));
        let mut table = SlotTable::new(&atlas);
        table.apply(&delta(&[(1, 1, 8)], DeltaFlags::default()), &atlas);
        // The worker writes it while the apply uploads its records.
        fill(&atlas, 8);
        assert_eq!(table.collect(&atlas, Duration::ZERO), 1);
        assert!(!table.take_whole());
        let counted = table.stats();
        assert_eq!(
            (counted.landed, counted.overflow, counted.late_frames),
            (1, 0, [0; 6])
        );
    }

    #[test]
    fn a_window_left_waiting_on_nothing_is_owed_no_call() {
        let atlas = Mutex::new(state(1024));
        let mut table = SlotTable::new(&atlas);
        step(
            &mut table,
            &delta(&[(2, 1, 5)], DeltaFlags::default()),
            &atlas,
        );
        assert_eq!(table.stats().pending, 1, "registered for key 5");
        // A reset abandons the wait before key 5 is done.
        table.apply(&delta(&[], DeltaFlags::SLOTS_RESET), &atlas);
        assert_eq!(table.stats().pending, 0);
        fill(&atlas, 5);
        assert!(!atlas.lock().unwrap().owed(table.index), "nothing to land");
        assert!(!table.wants_landing());
    }

    #[test]
    fn a_slot_assigned_again_at_its_generation_damages_whole() {
        let atlas = Mutex::new(state(1024));
        let mut table = SlotTable::new(&atlas);
        // Slot 1 waits for key 8 past its apply; assigned again at its
        // generation, it lands within that apply, and the first apply's
        // records start drawing it too.
        step(
            &mut table,
            &delta(&[(1, 1, 8)], DeltaFlags::default()),
            &atlas,
        );
        table.apply(&delta(&[(1, 1, 8)], DeltaFlags::default()), &atlas);
        fill(&atlas, 8);
        assert_eq!(table.collect(&atlas, Duration::ZERO), 1);
        assert!(table.take_whole(), "a held slot's landing");
        assert_eq!(table.stats().late_frames, [1, 0, 0, 0, 0, 0]);
        // An unplaced slot assigned again at its generation to a resident
        // key.
        step(
            &mut table,
            &delta(&[(4, 1, 9)], DeltaFlags::default()),
            &atlas,
        );
        atlas
            .lock()
            .unwrap()
            .fail(key(9), super::super::GlyphUnplaced::ColorFailed);
        step(&mut table, &FrameDelta::new(), &atlas);
        table.take_whole();
        fill(&atlas, 10);
        table.apply(&delta(&[(4, 1, 10)], DeltaFlags::default()), &atlas);
        assert!(table.take_whole(), "a held slot now shows a raster");
        table.write(&mut Writes::default());
        // A pending slot whose raster landed before it was assigned again
        // at its generation shows it at once.
        step(
            &mut table,
            &delta(&[(3, 1, 12)], DeltaFlags::default()),
            &atlas,
        );
        table.take_whole();
        fill(&atlas, 12);
        table.apply(&delta(&[(3, 1, 12)], DeltaFlags::default()), &atlas);
        assert!(table.take_whole(), "a held slot shows its raster at last");
        table.collect(&atlas, Duration::ZERO);
        table.write(&mut Writes::default());
        // The same slot at a new generation is new: its old records draw
        // nothing.
        table.apply(&delta(&[(6, 1, 11)], DeltaFlags::default()), &atlas);
        table.apply(&delta(&[(6, 2, 11)], DeltaFlags::default()), &atlas);
        fill(&atlas, 11);
        assert_eq!(table.collect(&atlas, Duration::ZERO), 1);
        assert!(!table.take_whole());
        // A reset forgets a waiting slot's generation; assigned it again in
        // the reset's delta, to a resident key, the earlier records start
        // drawing that raster.
        let mut table = SlotTable::new(&atlas);
        step(
            &mut table,
            &delta(&[(7, 1, 13)], DeltaFlags::default()),
            &atlas,
        );
        assert!(!table.take_whole());
        fill(&atlas, 14);
        table.apply(&delta(&[(7, 1, 14)], DeltaFlags::SLOTS_RESET), &atlas);
        assert!(table.take_whole(), "a reset of a waiting slot");
    }

    #[test]
    fn a_shown_slot_assigned_at_its_generation_to_a_new_key_waits_for_it() {
        let atlas = Mutex::new(state(1024));
        resident(&atlas);
        let mut table = SlotTable::new(&atlas);
        step(
            &mut table,
            &delta(&[(0, 1, 1), (1, 1, 2)], DeltaFlags::default()),
            &atlas,
        );
        table.take_whole();
        // Slot 0, at its generation, to a key with no raster: a first use
        // like any other, registered for when it does not land.
        step(
            &mut table,
            &delta(&[(0, 1, 30)], DeltaFlags::default()),
            &atlas,
        );
        assert!(table.take_whole(), "its old raster's records stop drawing");
        let counted = table.stats();
        assert_eq!(
            (counted.requested, counted.overflow, counted.pending),
            (1, 1, 1)
        );
        fill(&atlas, 30);
        assert!(atlas.lock().unwrap().owed(table.index), "its waker is owed");
        step(&mut table, &FrameDelta::new(), &atlas);
        assert!(table.take_whole());
        assert_eq!(table.stats().late_frames, [1, 0, 0, 0, 0, 0]);
        // Slot 1, at its generation, to a new key that lands within the
        // apply: the earlier records show it, so whole; not late.
        table.apply(&delta(&[(1, 1, 31)], DeltaFlags::default()), &atlas);
        table.take_whole();
        fill(&atlas, 31);
        table.collect(&atlas, Duration::ZERO);
        assert!(table.take_whole(), "the earlier records show it");
        assert_eq!(table.stats().late_frames, [1, 0, 0, 0, 0, 0], "not late");
    }

    #[test]
    fn late_landings_bucket_by_applies() {
        let buckets: Vec<usize> = [1, 2, 3, 4, 5, 8, 9, 16, 17, 1000]
            .into_iter()
            .map(late_bucket)
            .collect();
        assert_eq!(buckets, [0, 1, 2, 2, 3, 3, 4, 4, 5, 5]);
    }

    #[test]
    fn slot_table_survives_clock_eviction_and_generation_wrap_after_reset() {
        // Heap fits exactly 2 blocks of 16 bytes (32 B).
        let atlas = Mutex::new(state(32));
        let mut table = SlotTable::new(&atlas);
        let id1 = fill(&atlas, 1);
        let id2 = fill(&atlas, 2);
        // Pin key 1 at u8::MAX generation; leave key 2 unpinned.
        step(
            &mut table,
            &delta(&[(0, u8::MAX, 1)], DeltaFlags::default()),
            &atlas,
        );
        table.write(&mut Writes::default());
        assert_eq!(atlas.lock().unwrap().refs(id1), 1);
        assert_eq!(atlas.lock().unwrap().refs(id2), 0);
        // Filling key 3 evicts unpinned key 2, keeping pinned slot 0 intact.
        let id3 = fill(&atlas, 3);
        assert_eq!(table.entry(0).1, id1);
        assert_eq!(table.entry(0).0.generation(), u8::MAX);
        // SLOTS_RESET clears generation u8::MAX safely and unpins key 1;
        // reassigning slot 0 at generation 1 to evicted key 2 queues a fresh
        // first use with SlotEntry::EMPTY (gen 0) until it lands.
        let mut reset_delta = delta(&[(0, 1, 2)], DeltaFlags::SLOTS_RESET);
        reset_delta
            .assign_slot(SlotRef::new(1, 1).unwrap(), key(3))
            .unwrap();
        step(&mut table, &reset_delta, &atlas);
        table.write(&mut Writes::default());
        assert_eq!(
            table.entry(0).0,
            SlotEntry::EMPTY,
            "evicted key draws gen 0 until landed"
        );
        assert_eq!(table.entry(1).1, id3);
        assert_eq!(table.stats().pending, 1);
        // Filling key 2 evicts now-unpinned key 1, and key 2 lands at gen 1.
        fill(&atlas, 2);
        assert_eq!(step(&mut table, &FrameDelta::new(), &atlas), 1);
        assert_eq!(table.entry(0).0.generation(), 1);
        assert_eq!(table.stats().pending, 0);
        assert_eq!(atlas.lock().unwrap().stats().evicted, 2);
    }
}
