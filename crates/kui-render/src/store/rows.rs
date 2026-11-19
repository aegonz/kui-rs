//! The row table: local rows from the deltas, resolved into the world rows
//! the GPU reads.
//!
//! The resolver is deliberately simple: when any local row changes, every
//! row up to the highest index written is resolved again by walking its
//! parents, and only rows whose resolved bytes changed are written. Rows
//! are few next to records. Resolving only dirty rows and their
//! descendants, clips and scroll composition come later. A row index
//! names the `PropId` index of its local row; a row with no local row is
//! the identity.

use kui_records::{FrameDelta, RowLocal, RowResolved};

use crate::upload::Sink;

/// The deepest parent chain followed; deeper rows stop at this ancestor.
const MAX_DEPTH: u32 = 64;
const ROW_SIZE: u64 = size_of::<RowResolved>() as u64;

/// Local rows and the resolved mirror of the GPU's row table.
pub(crate) struct Rows {
    local: Vec<Option<RowLocal>>,
    resolved: Vec<RowResolved>,
    /// Rows below this may differ from the identity.
    high: u32,
    /// The whole GPU table must be written (a new window: the slab starts
    /// zeroed, which is not the identity).
    whole: bool,
    pending: bool,
    /// The rows the last [`Self::resolve`] changed, for [`Self::write`];
    /// reserved at the table's size, so it never grows.
    changed: Vec<u32>,
    pub(crate) out_of_range: u64,
    pub(crate) depth_exceeded: u64,
}

impl Rows {
    pub(crate) fn new(max_rows: u32) -> Self {
        let rows = max_rows as usize;
        Self {
            local: vec![None; rows],
            resolved: vec![RowResolved::IDENTITY; rows],
            high: 0,
            whole: true,
            pending: true,
            changed: Vec::with_capacity(rows),
            out_of_range: 0,
            depth_exceeded: 0,
        }
    }

    /// Forget every local row: a FULL delta.
    pub(crate) fn reset(&mut self) {
        for row in &mut self.local[..self.high as usize] {
            *row = None;
        }
        self.pending = true;
    }

    /// The GPU's table was lost: the next resolve writes every row.
    pub(crate) const fn lose(&mut self) {
        self.whole = true;
        self.pending = true;
    }

    /// Take a delta's local rows.
    pub(crate) fn apply(&mut self, delta: &FrameDelta) {
        for write in delta.rows() {
            let index = write.id.index();
            match self.local.get_mut(index as usize) {
                Some(slot) => {
                    *slot = Some(write.row);
                    self.high = self.high.max(index + 1);
                    self.pending = true;
                }
                None => self.out_of_range += 1,
            }
        }
    }

    /// The most bytes [`Self::resolve`] can write after `delta` is applied.
    pub(crate) fn write_bound(&self, delta: &FrameDelta, full: bool) -> u64 {
        if self.whole {
            return self.local.len() as u64 * ROW_SIZE;
        }
        let mut high = self.high;
        for write in delta.rows() {
            high = high.max(write.id.index() + 1);
        }
        let changes = self.pending || full || !delta.rows().is_empty();
        if changes {
            u64::from(high.min(self.local.len() as u32)) * ROW_SIZE
        } else {
            0
        }
    }

    /// The most bytes [`Self::resolve`] writes now, with no new delta.
    pub(crate) fn pending_bound(&self) -> u64 {
        if self.whole {
            self.local.len() as u64 * ROW_SIZE
        } else if self.pending {
            u64::from(self.high) * ROW_SIZE
        } else {
            0
        }
    }

    /// Whether [`Self::resolve`] has work.
    pub(crate) const fn is_pending(&self) -> bool {
        self.pending
    }

    /// Resolve the table, noting every row whose bytes changed; returns the
    /// bytes [`Self::write`] then writes. Resolving first lets a frame with
    /// nothing to write open no batch (a staged one would take a region).
    pub(crate) fn resolve(&mut self) -> u64 {
        self.pending = false;
        self.changed.clear();
        let end = if self.whole {
            self.local.len()
        } else {
            self.high as usize
        };
        for index in 0..end {
            let row = self.resolve_one(index);
            if self.whole || row != self.resolved[index] {
                self.resolved[index] = row;
                // At most one per row: within the reservation.
                self.changed.push(index as u32);
            }
        }
        self.whole = false;
        self.changed.len() as u64 * ROW_SIZE
    }

    /// Write the rows the last [`Self::resolve`] changed; returns the bytes.
    pub(crate) fn write(&mut self, sink: &mut dyn Sink) -> u64 {
        for &index in &self.changed {
            let row = &self.resolved[index as usize];
            sink.write(u64::from(index) * ROW_SIZE, bytemuck::bytes_of(row));
        }
        let bytes = self.changed.len() as u64 * ROW_SIZE;
        self.changed.clear();
        bytes
    }

    fn resolve_one(&mut self, index: usize) -> RowResolved {
        let Some(row) = self.local[index] else {
            return RowResolved::IDENTITY;
        };
        let mut affine = row.affine;
        let mut opacity = row.opacity;
        let mut parent = row.parent();
        let mut depth = 0;
        while let Some(up) = parent {
            depth += 1;
            if depth > MAX_DEPTH {
                self.depth_exceeded += 1;
                break;
            }
            let Some(up_row) = self.local.get(up.get() as usize).copied().flatten() else {
                break;
            };
            affine = compose(up_row.affine, affine);
            opacity *= up_row.opacity;
            parent = up_row.parent();
        }
        RowResolved::new(
            affine,
            opacity,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        )
    }
}

/// `outer ∘ inner` for 2×3 affines stored as columns `[a, b], [c, d], [tx, ty]`.
fn compose(outer: [[f32; 2]; 3], inner: [[f32; 2]; 3]) -> [[f32; 2]; 3] {
    let apply = |v: [f32; 2]| {
        [
            outer[0][0] * v[0] + outer[1][0] * v[1],
            outer[0][1] * v[0] + outer[1][1] * v[1],
        ]
    };
    let [a, b] = apply(inner[0]);
    let [c, d] = apply(inner[1]);
    let [tx, ty] = apply(inner[2]);
    [[a, b], [c, d], [tx + outer[2][0], ty + outer[2][1]]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_applies_inner_first() {
        let scale2 = [[2.0, 0.0], [0.0, 2.0], [0.0, 0.0]];
        let shift = [[1.0, 0.0], [0.0, 1.0], [3.0, 4.0]];
        // Scale after shifting: (x + 3, y + 4) * 2.
        assert_eq!(compose(scale2, shift), [[2.0, 0.0], [0.0, 2.0], [6.0, 8.0]]);
        // Shift after scaling: 2x + 3.
        assert_eq!(compose(shift, scale2), [[2.0, 0.0], [0.0, 2.0], [3.0, 4.0]]);
    }
}
