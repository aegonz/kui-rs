//! Per-window glyph slot cache ([`LocalSlots`]): maps each [`GlyphKey`] to a
//! window [`SlotRef`] (`0..GLYPH_SLOTS`) with zero heap allocations, locks,
//! atomics, or clock reads on steady-frame hits.
//!
//! Each new assignment queues a [`SlotAssign`] that [`LocalSlots::publish`]
//! emits into [`FrameDelta`] before segment writes (matching `kui-render`'s
//! `SlotTable::apply`). When the table fills or the window's scale changes,
//! [`LocalSlots::begin_paint`] resets the table, bumps the generation
//! (`1..=255`, skipping `0`), emits `SLOTS_RESET`, and tells `Phases` to
//! re-paint glyph-bearing segments so every live record carries the new
//! generation.

use kui_records::{FrameDelta, GLYPH_SLOTS, GlyphKeyBits, SlotAssign, SlotRef};
use kui_text::GlyphKey;

/// Empty bucket sentinel in [`LocalSlots::buckets`].
const EMPTY: u32 = u32::MAX;

/// What a window's glyph slot cache did since the window was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlotStats {
    /// Glyph keys assigned to slots (first uses and post-reset assignments).
    pub assigned: u64,
    /// Slot-table resets: table cleared, generation bumped, `SLOTS_RESET` sent.
    pub resets: u64,
    /// Lookups that missed while the table was full and returned
    /// [`SlotRef::NULL`].
    pub full: u64,
    /// Steady-frame cache hits. Counted only in this crate's tests so release
    /// builds pay nothing on hits.
    #[cfg(test)]
    pub hits: u64,
}

/// Mix a 128-bit [`GlyphKey`] into a bucket index with a fast non-cryptographic
/// avalanche (zero external crate dependencies).
#[inline]
fn hash_key(key: GlyphKey) -> usize {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let [w0, w1, w2, w3] = key.to_bits();
    let lo = (u64::from(w0) << 32) | u64::from(w1);
    let hi = (u64::from(w2) << 32) | u64::from(w3);
    let mut h = lo.wrapping_mul(K) ^ hi.rotate_left(27).wrapping_mul(K);
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h as usize
}

/// Advance `generation` in `1..=255`, never returning `0` (generation `0` is
/// [`SlotRef::NULL`] and never draws).
#[inline]
const fn next_generation(generation: u8) -> u8 {
    if generation == u8::MAX {
        1
    } else {
        generation + 1
    }
}

/// Per-window first-level cache from [`GlyphKey`] to [`SlotRef`].
///
/// Backed by a fixed-capacity open-addressed linear-probing table sized at
/// `2 * capacity` (rounded up to a power of two, load factor `<= 0.5`), plus
/// dense `entries` and `pending` vectors pre-allocated to `capacity`.
#[derive(Debug)]
pub(crate) struct LocalSlots {
    capacity: usize,
    mask: usize,
    buckets: Box<[u32]>,
    entries: Vec<(GlyphKey, SlotRef)>,
    pending: Vec<SlotAssign>,
    generation: u8,
    scale: f32,
    reset_pending: bool,
    full_sticky: bool,
    /// An earlier frame overflowed: reset at the start of the next frame's
    /// Paint pass so dead glyphs are reclaimed. Cleared when a frame overflows
    /// immediately after a reset so a live screen past `capacity` cannot loop.
    recovery_owed: bool,
    /// `Phases::relayout_all` requested a full rebuild (e.g. font library change).
    force_reset: bool,
    reset_this_frame: bool,
    stats: SlotStats,
}

impl LocalSlots {
    /// A full-sized per-window table holding up to [`GLYPH_SLOTS`] glyphs.
    pub(crate) fn new() -> Self {
        Self::with_capacity(GLYPH_SLOTS as usize)
    }

    /// A table holding up to `capacity` glyphs (`1..=GLYPH_SLOTS`), allocated
    /// whole up front so steady frames never allocate.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        assert!(
            capacity > 0 && capacity <= GLYPH_SLOTS as usize,
            "glyph slot capacity {capacity} must be in 1..={GLYPH_SLOTS}"
        );
        let bucket_count = (capacity * 2).next_power_of_two();
        Self {
            capacity,
            mask: bucket_count - 1,
            buckets: vec![EMPTY; bucket_count].into_boxed_slice(),
            entries: Vec::with_capacity(capacity),
            pending: Vec::with_capacity(capacity),
            generation: 1,
            scale: 0.0,
            reset_pending: false,
            full_sticky: false,
            recovery_owed: false,
            force_reset: false,
            reset_this_frame: false,
            stats: SlotStats::default(),
        }
    }

    /// Look up `key` without mutating the table.
    #[inline]
    fn find(&self, key: GlyphKey) -> Option<SlotRef> {
        let mut bucket = hash_key(key) & self.mask;
        loop {
            let idx = self.buckets[bucket];
            if idx == EMPTY {
                return None;
            }
            let (stored, slot) = self.entries[idx as usize];
            if stored == key {
                return Some(slot);
            }
            bucket = (bucket + 1) & self.mask;
        }
    }

    /// Look up `key` without mutating the table or queueing an assignment: for
    /// [`crate::phase::Phases::recheck_paint`]. Returns [`SlotRef::NULL`] when
    /// `key` is not assigned.
    #[inline]
    pub(crate) fn lookup_readonly(&self, key: GlyphKey) -> SlotRef {
        self.find(key).unwrap_or(SlotRef::NULL)
    }

    /// Return `key`'s slot, assigning a fresh one at the current generation on
    /// a miss and queueing its [`SlotAssign`]. Returns [`SlotRef::NULL`] when
    /// the table is full without overwriting any live slot.
    #[inline]
    pub(crate) fn slot(&mut self, key: GlyphKey) -> SlotRef {
        let mut bucket = hash_key(key) & self.mask;
        loop {
            let idx = self.buckets[bucket];
            if idx == EMPTY {
                break;
            }
            let (stored, slot) = self.entries[idx as usize];
            if stored == key {
                #[cfg(test)]
                {
                    self.stats.hits += 1;
                }
                return slot;
            }
            bucket = (bucket + 1) & self.mask;
        }
        if self.entries.len() == self.capacity {
            self.full_sticky = true;
            if !self.reset_this_frame {
                self.recovery_owed = true;
            }
            self.stats.full += 1;
            return SlotRef::NULL;
        }
        let index = self.entries.len() as u32;
        let slot = SlotRef::new(index, self.generation).expect("glyph slot fits GLYPH_SLOTS");
        self.buckets[bucket] = index;
        self.entries.push((key, slot));
        self.pending.push(SlotAssign {
            slot,
            key: GlyphKeyBits::from_words(key.to_bits()),
        });
        self.stats.assigned += 1;
        slot
    }

    /// Request a reset before the next Paint pass (for [`crate::phase::Phases::relayout_all`]).
    pub(crate) const fn mark_reset(&mut self) {
        self.force_reset = true;
    }

    /// Prepare the table before a frame's Paint pass at `scale`.
    ///
    /// Resets the table (clearing all entries, bumping `generation`, and
    /// arming `SLOTS_RESET`) when either:
    /// - `scale` changed while the table holds glyphs from the previous scale
    ///   (F-398: evicts stale-scale keys in O(1) so every visible text re-keys
    ///   at the new device scale in the same frame),
    /// - `mark_reset` was requested while the table holds glyphs, or
    /// - an earlier frame overflowed the table (`recovery_owed`).
    ///
    /// Returns `true` when a reset occurred, signaling the caller to mark all
    /// glyph-bearing nodes for `PAINT` so no stored segment keeps stale slots.
    pub(crate) fn begin_paint(&mut self, scale: f32) -> bool {
        self.reset_this_frame = false;
        let scale_changed = self.scale != 0.0 && self.scale != scale;
        let forced = std::mem::take(&mut self.force_reset);
        self.scale = scale;
        if ((scale_changed || forced) && !self.entries.is_empty()) || self.recovery_owed {
            self.reset();
            self.reset_this_frame = true;
            true
        } else {
            false
        }
    }

    /// Clear pending incremental state after a FULL publish has already replayed
    /// all live entries.
    pub(crate) fn clear_pending(&mut self) {
        self.reset_pending = false;
        self.pending.clear();
    }

    /// Clear all live slots, bump `generation` (`1..=255`), and mark a
    /// `SLOTS_RESET` pending for the next incremental publish.
    pub(crate) fn reset(&mut self) {
        self.buckets.fill(EMPTY);
        self.entries.clear();
        self.pending.clear();
        self.generation = next_generation(self.generation);
        self.reset_pending = true;
        self.full_sticky = false;
        self.recovery_owed = false;
        self.stats.resets += 1;
    }

    /// Whether an earlier overflow owes a one-shot recovery frame.
    #[inline]
    pub(crate) const fn needs_recovery(&self) -> bool {
        self.recovery_owed
    }

    /// Whether a reset or new slot assignment waits to be published.
    #[inline]
    pub(crate) const fn has_pending(&self) -> bool {
        self.reset_pending || !self.pending.is_empty()
    }

    /// Publish pending slot updates (or all live slots on `full`) into `delta`.
    /// Must run before segment writes in `FrameDelta`. Returns whether anything
    /// was written into `delta`.
    pub(crate) fn publish(
        &mut self,
        delta: &mut FrameDelta,
        full: bool,
        skip_assign: bool,
    ) -> bool {
        if full {
            self.reset_pending = false;
            self.pending.clear();
            if skip_assign {
                return false;
            }
            for &(key, slot) in &self.entries {
                delta
                    .assign_slot(slot, GlyphKeyBits::from_words(key.to_bits()))
                    .expect("live glyph slots fit GLYPH_SLOTS with non-zero generation");
            }
            return !self.entries.is_empty();
        }
        if !self.has_pending() {
            return false;
        }
        let mut wrote = false;
        if self.reset_pending {
            delta.reset_slots();
            self.reset_pending = false;
            wrote = true;
        }
        if skip_assign {
            self.pending.clear();
            return wrote;
        }
        for assign in self.pending.drain(..) {
            delta
                .assign_slot(assign.slot, assign.key)
                .expect("queued glyph slots fit GLYPH_SLOTS with non-zero generation");
            wrote = true;
        }
        wrote
    }

    /// Replay every live slot assignment into a FULL `delta` without mutating
    /// `self` (`Phases::replay`).
    pub(crate) fn replay(&self, delta: &mut FrameDelta, skip_assign: bool) {
        if skip_assign {
            return;
        }
        for &(key, slot) in &self.entries {
            delta
                .assign_slot(slot, GlyphKeyBits::from_words(key.to_bits()))
                .expect("live glyph slots fit GLYPH_SLOTS with non-zero generation");
        }
    }

    /// Cumulative statistics.
    pub(crate) const fn stats(&self) -> SlotStats {
        self.stats
    }

    /// Current generation (`1..=255`).
    #[cfg(test)]
    pub(crate) const fn generation(&self) -> u8 {
        self.generation
    }

    /// Number of currently live slots.
    #[cfg(test)]
    pub(crate) const fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui_records::DeltaFlags;

    fn key(id: u16) -> GlyphKey {
        // Tag 1, face 0, glyph `id`, size 14.0 px, bin 0, flags 0, weight 400.
        GlyphKey::from_bits([1, u32::from(id), 14.0_f32.to_bits(), 400 << 16]).expect("valid key")
    }

    #[test]
    fn distinct_keys_get_distinct_slots_and_repeats_hit() {
        let mut slots = LocalSlots::with_capacity(16);
        assert!(!slots.begin_paint(1.0));
        let a = slots.slot(key(1));
        let b = slots.slot(key(2));
        assert_ne!(a, b);
        assert_eq!(a.generation(), 1);
        assert_eq!(b.generation(), 1);
        assert_eq!(slots.slot(key(1)), a);
        assert_eq!(slots.lookup_readonly(key(2)), b);
        assert_eq!(slots.lookup_readonly(key(99)), SlotRef::NULL);
        assert_eq!(slots.stats().assigned, 2);
        assert_eq!(slots.stats().hits, 1);
        assert_eq!(slots.stats().full, 0);

        let mut delta = FrameDelta::new();
        assert!(slots.publish(&mut delta, false, false));
        assert!(!delta.flags.contains(DeltaFlags::SLOTS_RESET));
        assert_eq!(delta.slot_assignments().len(), 2);
        assert!(!slots.has_pending());

        // Steady frame: no pending writes.
        delta.reset();
        assert!(!slots.publish(&mut delta, false, false));
        assert!(delta.is_empty());
    }

    #[test]
    fn full_table_returns_null_then_recovers_on_next_frame_without_looping() {
        let mut slots = LocalSlots::with_capacity(4);
        assert!(!slots.begin_paint(1.0));
        for id in 0..4 {
            assert_ne!(slots.slot(key(id)), SlotRef::NULL);
        }
        assert!(!slots.needs_recovery());
        // Fifth distinct key overflows on a non-reset frame -> recovery owed.
        assert_eq!(slots.slot(key(4)), SlotRef::NULL);
        assert!(slots.needs_recovery());
        assert_eq!(slots.stats().full, 1);

        // Next frame resets and bumps generation 1 -> 2.
        assert!(slots.begin_paint(1.0));
        assert_eq!(slots.generation(), 2);
        assert_eq!(slots.len(), 0);
        assert!(!slots.needs_recovery());
        let reassigned = slots.slot(key(10));
        assert_eq!(reassigned.index(), 0);
        assert_eq!(reassigned.generation(), 2);

        let mut delta = FrameDelta::new();
        assert!(slots.publish(&mut delta, false, false));
        assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
        assert_eq!(delta.slot_assignments().len(), 1);
        assert_eq!(delta.slot_assignments()[0].slot, reassigned);

        // Overflowing within the same frame that just reset does NOT re-arm
        // recovery_owed (prevents infinite reset loops on >capacity screens).
        for id in 11..14 {
            assert_ne!(slots.slot(key(id)), SlotRef::NULL);
        }
        assert_eq!(slots.slot(key(99)), SlotRef::NULL);
        assert!(!slots.needs_recovery());
    }

    #[test]
    fn generation_wraps_skipping_zero_and_scale_change_resets_live_entries() {
        let mut slots = LocalSlots::with_capacity(8);
        assert!(!slots.begin_paint(2.0));
        // Scale change on an empty table does not reset or bump generation.
        assert!(!slots.begin_paint(1.0));
        assert_eq!(slots.generation(), 1);
        assert_eq!(slots.stats().resets, 0);

        let s1 = slots.slot(key(1));
        assert_eq!(s1.generation(), 1);
        // Scale change with live entries resets and bumps generation.
        assert!(slots.begin_paint(2.0));
        assert_eq!(slots.generation(), 2);
        assert_eq!(slots.stats().resets, 1);

        // Wrap generation all the way past 255 -> 1 (never 0).
        for _ in 0..254 {
            slots.reset();
            assert_ne!(slots.generation(), 0);
        }
        assert_eq!(slots.generation(), 1);
    }

    #[test]
    fn full_publish_and_replay_emit_all_live_slots() {
        let mut slots = LocalSlots::with_capacity(8);
        let s0 = slots.slot(key(5));
        let s1 = slots.slot(key(6));
        let mut delta = FrameDelta::new();
        assert!(slots.publish(&mut delta, false, false));
        assert_eq!(delta.slot_assignments().len(), 2);

        // Replay does not mutate state and emits every live slot.
        let mut replayed = FrameDelta::new();
        slots.replay(&mut replayed, false);
        assert_eq!(replayed.slot_assignments().len(), 2);
        assert_eq!(replayed.slot_assignments()[0].slot, s0);
        assert_eq!(replayed.slot_assignments()[1].slot, s1);

        // Full publish emits every live slot and clears pending/reset flags.
        let mut full = FrameDelta::new();
        assert!(slots.publish(&mut full, true, false));
        assert_eq!(full.slot_assignments().len(), 2);
        assert!(!slots.has_pending());
    }
}
