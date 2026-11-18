//! Folding a newer delta into the accumulated one it would displace.
//!
//! When a publication finds an unconsumed delta in the mailbox slot, the
//! newer delta is absorbed into that accumulated one under the mailbox
//! lock, and the newer shell goes back to the pool. The work is bounded by
//! the newer delta, one frame's changes, however long the drawing thread
//! has been away.

use crate::delta::{ARENA_BUDGET_BYTES, DeltaFlags, FrameDelta, Run, SegmentWrite};

/// What one fold did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FoldReport {
    /// The newer delta's entries replayed: removals, segment writes, runs,
    /// order edits, rows and palette writes.
    pub entries: usize,
    /// Bytes copied into the accumulated arena.
    pub bytes_copied: usize,
    /// Whether this fold would have passed the arena budget, so the
    /// accumulated delta was marked [`DeltaFlags::OVERFLOWED`]. The caller
    /// counts it and publishes a [`DeltaFlags::FULL`] delta next.
    pub overflowed: bool,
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
    /// `newer` is replayed onto this delta in its apply order (removals,
    /// writes, order edits, rows, palette writes) through the builder's own
    /// rules, so each of its entries costs O(1) lookups plus the copy of
    /// its bytes, and this delta's size never enters the cost. Superseded
    /// runs and bytes stay here as garbage until the shell is reset. The
    /// sequence number and target come from `newer`; each rider is
    /// `newer`'s when it has one.
    ///
    /// - A `newer` that is [`DeltaFlags::FULL`] replaces every segment and
    ///   row; this delta's palette writes are kept (moved to the front of
    ///   the arena), since a full delta keeps the palette.
    /// - If the arena holds bytes and would pass `budget_bytes`, the
    ///   changes are dropped
    ///   and the result is [`DeltaFlags::OVERFLOWED`]: riders only, until a
    ///   full delta is absorbed.
    ///
    /// Nothing is allocated when this delta's capacities hold the result.
    pub fn absorb_newer_within(&mut self, newer: &Self, budget_bytes: usize) -> FoldReport {
        debug_assert!(newer.ranges().is_empty(), "range writes are not built yet");
        self.seq = newer.seq;
        self.target = newer.target;
        self.riders.absorb_newer(&newer.riders);
        let newer_full = newer.flags.contains(DeltaFlags::FULL);

        if self.flags.contains(DeltaFlags::OVERFLOWED) {
            if !newer_full {
                return FoldReport::default();
            }
            // The full delta answering the overflow writes the whole
            // palette, so nothing of this one is kept.
            self.clear_changes();
            self.palette.clear();
            self.bytes.clear();
            self.flags = DeltaFlags::EMPTY;
        } else if newer_full {
            self.clear_changes();
            self.compact_palette();
            self.flags = if self.palette.is_empty() {
                DeltaFlags::EMPTY
            } else {
                DeltaFlags::PALETTE
            };
        }

        // An empty arena takes any delta: the budget bounds accumulation,
        // and a single delta built past it is already counted by its
        // builder (`arena_over_budget`).
        if !self.bytes.is_empty()
            && self.bytes.len() as usize + newer.bytes.len() as usize > budget_bytes
        {
            self.clear_changes();
            self.palette.clear();
            self.bytes.clear();
            self.flags = DeltaFlags::OVERFLOWED;
            return FoldReport {
                overflowed: true,
                ..FoldReport::default()
            };
        }
        self.flags = self.flags | newer.flags;

        let mut report = FoldReport::default();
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
        for row in &newer.rows {
            self.write_row(row.id, row.row);
        }
        for write in &newer.palette {
            let entries = newer.palette_entries(write);
            self.push_palette(write.first, entries);
            report.bytes_copied += size_of_val(entries);
        }
        report.entries += newer.removed.len()
            + newer.segments.len()
            + newer.order.len()
            + newer.rows.len()
            + newer.palette.len();
        report
    }

    /// Move the palette writes' entries to the front of the arena, in
    /// order, and drop everything after them.
    fn compact_palette(&mut self) {
        let mut end = 0;
        for write in &mut self.palette {
            let len = write.count * 16;
            self.bytes.copy_within(write.offset, len, end);
            write.offset = end;
            end += len;
        }
        self.bytes.truncate(end);
    }
}
