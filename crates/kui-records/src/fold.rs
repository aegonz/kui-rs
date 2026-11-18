//! Folding a displaced delta into the one that displaced it.
//!
//! When a publication finds an unconsumed delta in the mailbox slot, the
//! older delta's changes must not be lost: they are merged into the newer
//! one under the mailbox lock, and the older shell goes back to the pool.

use crate::delta::{DeltaFlags, FrameDelta, PaletteWrite, Run, SegmentWrite, not_older};

impl FrameDelta {
    /// Merge `older`, a delta this one displaced, into this one, so that
    /// applying the result equals applying `older` and then `self`.
    ///
    /// - The newest write per segment index wins; an older write survives
    ///   only if this delta neither writes its index nor removes its exact
    ///   id (a removal after a write wins). A surviving write's run bytes
    ///   are copied into this delta's arena.
    /// - Older removals are kept (a write with a new generation after a
    ///   removal wins, by the apply order), without repeats.
    /// - Older order edits survive only if this delta neither writes their
    ///   index nor removes their id; of two edits of one index, the later
    ///   generation's wins, and the newer delta's on a tie.
    /// - The newest row per row index wins.
    /// - Older palette writes are applied before this delta's.
    /// - Riders: this delta's own request wins; an empty one takes the
    ///   older one's.
    /// - If this delta is [`DeltaFlags::FULL`], it already holds every
    ///   segment and row, so only the riders and the palette writes (which
    ///   a full delta need not repeat) are folded. If `older` is full, the
    ///   result is full.
    ///
    /// The work is bounded by `older`'s size: each of its entries costs one
    /// lookup in this delta's index, plus the copy of its surviving bytes.
    /// The one exception is the palette, whose few writes are shifted to
    /// put the older ones first.
    pub fn absorb_displaced(&mut self, older: &Self) {
        self.riders.fold_displaced(&older.riders);
        debug_assert!(older.ranges().is_empty(), "range writes are not built yet");
        if !older.palette.is_empty() {
            for write in &older.palette {
                let offset = self.bytes.push(older.palette_entries(write));
                self.palette.push(PaletteWrite { offset, ..*write });
            }
            self.palette.rotate_right(older.palette.len());
            self.flags.insert(DeltaFlags::PALETTE);
        }
        if self.flags.contains(DeltaFlags::FULL) {
            return;
        }
        self.flags = self.flags | older.flags;

        // Each older entry is checked against this delta's own entries
        // only: order edits before the older writes are folded in (a
        // folded delta can hold a write and a later edit of one index),
        // and the older removals last.
        for edit in &older.order {
            let index = edit.id.index();
            if self.writes_index(index) || self.removes(edit.id) {
                continue;
            }
            match self.order_edit_of(index) {
                None => self.push_order_edit(*edit),
                // This delta's edit is of an earlier generation, so it is
                // the no-op and the older delta's edit is the live one's.
                Some(at) if !not_older(self.order[at].id, edit.id) => self.order[at] = *edit,
                Some(_) => {}
            }
        }
        for write in &older.segments {
            let index = write.id.index();
            if self.writes_index(index) || self.removes(write.id) {
                continue;
            }
            let run_start = self.runs.len() as u32;
            for run in older.runs_of(write) {
                let offset = self.bytes.push(older.run_bytes(run));
                self.runs.push(Run { offset, ..*run });
            }
            self.push_write(SegmentWrite {
                run_start,
                ..*write
            });
        }
        for row in &older.rows {
            if !self.writes_row(row.id.index()) {
                self.push_row(*row);
            }
        }
        for &id in &older.removed {
            if !self.removes(id) {
                self.push_remove(id);
            }
        }
    }
}
