//! Folding a newer delta into the accumulated one it would displace.
//!
//! When a publication finds an unconsumed delta in the mailbox slot, the
//! newer delta is absorbed into that accumulated one under the mailbox
//! lock, and the newer shell goes back to the pool. The work is bounded by
//! the newer delta, one frame's changes, however long the drawing thread
//! has been away.

use crate::delta::{ARENA_BUDGET_BYTES, DeltaFlags, FrameDelta, Run, SegmentWrite};

/// What one fold did. The caller must read it: an overflow is the
/// app thread's signal to publish a [`DeltaFlags::FULL`] delta next.
#[must_use = "an overflowed fold must be answered with a FULL delta"]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FoldReport {
    /// The newer delta's entries replayed: rekeys, removals, segment
    /// writes, runs, order edits, row removals, rows, palette writes, slot
    /// assignments, range frees and range writes.
    pub entries: usize,
    /// Bytes copied into the accumulated arena.
    pub bytes_copied: usize,
    /// Whether the accumulated delta is [`DeltaFlags::OVERFLOWED`] after
    /// this fold: newly, because the newer delta would have passed the
    /// arena budget or grown a pooled list, or still, because no FULL delta
    /// has been absorbed since. Every such fold reports it. The caller
    /// counts it and publishes a FULL delta next.
    pub overflowed: bool,
}

/// One window's arena budget for folds.
///
/// It is the larger of [`ARENA_BUDGET_BYTES`] and the largest FULL delta
/// the window has published, so a window whose whole scene is larger than
/// the default folds ordinary frames up to that size instead of
/// overflowing on them. FULL deltas are exempt from any budget: a fold
/// always takes them.
///
/// The publisher notes every delta it publishes ([`Self::observe`]) and
/// folds with [`Self::bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldBudget {
    bytes: usize,
    /// Times a FULL delta raised the budget.
    pub grows: u64,
}

impl Default for FoldBudget {
    fn default() -> Self {
        Self::new()
    }
}

impl FoldBudget {
    /// The default budget, [`ARENA_BUDGET_BYTES`].
    pub const fn new() -> Self {
        Self {
            bytes: ARENA_BUDGET_BYTES,
            grows: 0,
        }
    }

    /// The budget, for [`FrameDelta::absorb_newer_within`].
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Note a delta the window publishes: a FULL one larger than the
    /// budget raises it to its arena's size. Whether it did.
    pub fn observe(&mut self, delta: &FrameDelta) -> bool {
        let len = delta.arena().len() as usize;
        let grows = delta.flags.contains(DeltaFlags::FULL) && len > self.bytes;
        if grows {
            self.bytes = len;
            self.grows += 1;
        }
        grows
    }
}

impl FrameDelta {
    /// [`FrameDelta::absorb_newer_within`] with the default budget,
    /// [`ARENA_BUDGET_BYTES`].
    pub fn absorb_newer(&mut self, newer: &Self) -> FoldReport {
        self.absorb_newer_within(newer, ARENA_BUDGET_BYTES)
    }

    /// Absorb `newer`, the delta published after this one, so that applying
    /// the result equals applying this delta and then `newer`.
    ///
    /// `newer` is replayed onto this delta in its apply order (rekeys,
    /// removals, writes, order edits, rows, palette writes, slot
    /// assignments, range frees and writes) through the builder's own
    /// rules, so each of its entries
    /// costs O(1) lookups plus the copy of its bytes, and this delta's size
    /// never enters the cost. A rekey folded after this delta's moves may
    /// no longer keep the order against the state before them; the drawing
    /// thread's check catches that and applies the rekeys as order edits.
    /// Superseded
    /// runs and bytes stay here as garbage until the shell is reset, but a
    /// range written again reuses its space here when its points fit. The
    /// sequence number and target come from `newer`; each rider is
    /// `newer`'s when it has one.
    ///
    /// - A `newer` that is [`DeltaFlags::FULL`] replaces everything this
    ///   delta holds, its palette writes and slot assignments included
    ///   (every FULL delta writes the whole palette and assigns every live
    ///   glyph slot), and clears [`DeltaFlags::OVERFLOWED`].
    /// - A `newer` that is [`DeltaFlags::SLOTS_RESET`] drops this delta's
    ///   slot assignments before the room check, and the flag carries over,
    ///   so the result resets the table and then assigns only `newer`'s
    ///   slots.
    /// - **The fold never allocates.** If replaying `newer` would pass
    ///   `budget_bytes` or the capacity of the arena, of any list (runs,
    ///   segment writes, removals, order edits, rekeys, rows, palette
    ///   writes, slot assignments, range writes and frees) or of the
    ///   private indexes, the changes
    ///   are dropped and the result is
    ///   [`DeltaFlags::OVERFLOWED`]: riders only, until a FULL delta is
    ///   absorbed. The one exception is a delta emptied by a FULL `newer`:
    ///   it takes that delta whatever its size, since refusing could never
    ///   end, and a delta built past its shell was already counted when it
    ///   was built ([`FrameDelta::arena_over_budget`]).
    pub fn absorb_newer_within(&mut self, newer: &Self, budget_bytes: usize) -> FoldReport {
        self.seq = newer.seq;
        self.target = newer.target;
        self.riders.absorb_newer(&newer.riders);

        if newer.flags.contains(DeltaFlags::FULL) {
            self.clear_changes();
            self.palette.clear();
            self.bytes.clear();
            self.flags = DeltaFlags::EMPTY;
        } else if self.flags.contains(DeltaFlags::OVERFLOWED) {
            return FoldReport {
                overflowed: true,
                ..FoldReport::default()
            };
        } else {
            if newer.flags.contains(DeltaFlags::SLOTS_RESET) {
                // The reset drops the older assignments before `newer`'s
                // apply, and before the room check: a list without room for
                // every glyph slot then needs room for `newer`'s alone.
                self.clear_slots();
            }
            if !self.holds_room_for(newer, budget_bytes) {
                self.clear_changes();
                self.palette.clear();
                self.bytes.clear();
                self.flags = DeltaFlags::OVERFLOWED;
                return FoldReport {
                    overflowed: true,
                    ..FoldReport::default()
                };
            }
        }
        self.flags = self.flags | newer.flags;

        let mut report = FoldReport::default();
        for rekey in &newer.rekeys {
            self.rekey_keeping_order(rekey.id, rekey.key);
        }
        for &id in &newer.removed {
            self.remove_segment(id);
        }
        for write in &newer.segments {
            let run_start = self.runs.len() as u32;
            for run in newer.runs_of(write) {
                let bytes = newer.run_bytes(run);
                let offset = self.bytes.push(bytes);
                self.runs.push(Run { offset, ..*run });
                report.bytes_copied += bytes.len();
            }
            report.entries += write.run_count as usize;
            self.commit_write(SegmentWrite {
                run_start,
                ..*write
            });
        }
        for edit in &newer.order {
            self.set_order_key(edit.id, edit.key);
        }
        for &id in &newer.removed_rows {
            self.remove_row(id);
        }
        for row in &newer.rows {
            self.write_row(row.id, row.row);
        }
        for write in &newer.palette {
            let entries = newer.palette_entries(write);
            self.push_palette(write.first, entries);
            report.bytes_copied += size_of_val(entries);
        }
        for &assign in &newer.slots {
            self.put_slot(assign);
        }
        for &id in &newer.freed_ranges {
            self.free_range(id);
        }
        for write in &newer.ranges {
            let points = newer.range_points(write);
            // The newer write was built within `RANGE_MAX_POINTS` points. A
            // stale write is dropped, and copies nothing.
            if self
                .put_range(write.id, write.plot, write.base_y, points, write.in_band)
                .unwrap_or(false)
            {
                report.bytes_copied += size_of_val(points);
            }
        }
        report.entries += newer.rekeys.len()
            + newer.removed.len()
            + newer.segments.len()
            + newer.order.len()
            + newer.removed_rows.len()
            + newer.rows.len()
            + newer.palette.len()
            + newer.slots.len()
            + newer.freed_ranges.len()
            + newer.ranges.len();
        report
    }

    /// Whether replaying `newer` here stays within `budget_bytes` and every
    /// capacity, so it allocates nothing. Each of `newer`'s entries adds at
    /// most one entry here, and its index bounds say how far this delta's
    /// index would have to reach. Its arena bounds the bytes the replay
    /// pushes, less those of range writes that reuse their room here
    /// ([`FrameDelta::range_bytes_reused`]).
    fn holds_room_for(&self, newer: &Self, budget_bytes: usize) -> bool {
        let fits = |len: usize, more: usize, capacity: usize| len + more <= capacity;
        let bytes = self.bytes.len() as usize;
        // A range written again within its room here pushes nothing.
        let reused = self.range_bytes_reused(newer);
        debug_assert!(reused <= newer.bytes.len() as usize);
        let more_bytes = (newer.bytes.len() as usize).saturating_sub(reused);
        fits(bytes, more_bytes, budget_bytes.min(self.bytes.capacity()))
            && fits(self.runs.len(), newer.runs.len(), self.runs.capacity())
            && fits(
                self.segments.len(),
                newer.segments.len(),
                self.segments.capacity(),
            )
            && fits(
                self.removed.len(),
                newer.removed.len(),
                self.removed.capacity(),
            )
            && fits(self.order.len(), newer.order.len(), self.order.capacity())
            && self.rekeys_fit(newer)
            && fits(self.rows.len(), newer.rows.len(), self.rows.capacity())
            && fits(
                self.removed_rows.len(),
                newer.removed_rows.len(),
                self.removed_rows.capacity(),
            )
            && fits(
                self.palette.len(),
                newer.palette.len(),
                self.palette.capacity(),
            )
            && fits(
                self.ranges.len(),
                newer.ranges.len(),
                self.ranges.capacity(),
            )
            && fits(
                self.freed_ranges.len(),
                newer.freed_ranges.len(),
                self.freed_ranges.capacity(),
            )
            && self.index_holds(newer)
            && self.slots_hold(newer)
    }
}
