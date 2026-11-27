//! Node-scoped property rows: each node declares how many rows it owns, and
//! gets a contiguous block of row ids for its life.
//!
//! Row ids are [`PropId`]s: an index the drawing thread keeps a dense table
//! by, and a generation that tells it a write is for a new occupant. A
//! node's rows are one block, so the node keeps only the block's first
//! index and length and its row `k` is that index plus `k`. A freed block
//! goes on the free list for its exact length; the next block of that
//! length reuses its indices with the generation bumped. So churn among
//! nodes of the same row counts never grows the row space: for each
//! length, the space holds no more blocks than were ever live at once.
//!
//! The bound is per length, not on the rows live in total: freed blocks of
//! one length are not split or merged for another, so a workload that
//! moves from one row count to another grows the space by the new count's
//! peak while the old count's blocks wait. With a steady mix of counts
//! (each kind of node declares a fixed count) nothing is wasted and a
//! block is one pop. The space stops at [`PropId`]'s index range, 2^24
//! rows; an allocation past it fails with [`NodeError::RowsFull`].
//!
//! Generations never wrap, as [`PropId`] requires: a block whose
//! generation has reached `u32::MAX` is retired when it is freed.

#![forbid(unsafe_code)]

use kui_records::PropId;

use super::NodeError;
use crate::slots::NIL;

/// The most rows one node can own.
pub const MAX_NODE_ROWS: u8 = 64;

/// The link of a block that is in use.
const OCCUPIED: u32 = u32::MAX - 1;
/// The link of a block that will never be reused.
const RETIRED: u32 = u32::MAX - 2;

/// A node's block of rows as the table stores it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RowSpan {
    pub(crate) base: u32,
    pub(crate) len: u8,
}

/// A block's state, kept at its first index: its generation and its link
/// (`OCCUPIED`, `RETIRED`, or the next free block of the same length).
/// The entries for the block's other indices are unused.
#[derive(Debug, Clone, Copy)]
struct Block {
    generation: u32,
    link: u32,
}

/// The row id space: blocks by exact length, recycled.
#[derive(Debug, Clone)]
pub(crate) struct RowAlloc {
    blocks: Vec<Block>,
    /// The first free block of each length (index 0 unused).
    free: [u32; MAX_NODE_ROWS as usize + 1],
    live: u32,
    retired: u32,
    /// The largest row index the space may hand out.
    limit: u32,
}

impl RowAlloc {
    pub(crate) const fn new() -> Self {
        Self {
            blocks: Vec::new(),
            free: [NIL; MAX_NODE_ROWS as usize + 1],
            live: 0,
            retired: 0,
            limit: PropId::MAX_INDEX,
        }
    }

    pub(crate) fn with_capacity(rows: usize) -> Self {
        Self {
            blocks: Vec::with_capacity(rows),
            ..Self::new()
        }
    }

    /// A block of `len` rows (no block for 0): the last freed block of that
    /// length, or new indices at the top of the space.
    pub(crate) fn alloc(&mut self, len: u8) -> Result<RowSpan, NodeError> {
        if len > MAX_NODE_ROWS {
            return Err(NodeError::TooManyRows { asked: len });
        }
        if len == 0 {
            return Ok(RowSpan::default());
        }
        let class = len as usize;
        let base = if self.free[class] == NIL {
            let base = self.blocks.len();
            let end = base + class;
            if end - 1 > self.limit as usize {
                return Err(NodeError::RowsFull);
            }
            self.blocks.resize(
                end,
                Block {
                    generation: 0,
                    link: OCCUPIED,
                },
            );
            self.blocks[base].generation = 1;
            base as u32
        } else {
            let base = self.free[class];
            let block = &mut self.blocks[base as usize];
            self.free[class] = block.link;
            // A free block is below u32::MAX: one at the maximum is retired.
            block.generation += 1;
            block.link = OCCUPIED;
            base
        };
        self.live += u32::from(len);
        Ok(RowSpan { base, len })
    }

    /// Free a block this allocator handed out and that is in use.
    pub(crate) fn free(&mut self, span: RowSpan) {
        if span.len == 0 {
            return;
        }
        let block = &mut self.blocks[span.base as usize];
        debug_assert_eq!(block.link, OCCUPIED, "a row block freed twice");
        if block.generation == u32::MAX {
            block.link = RETIRED;
            self.retired += u32::from(span.len);
        } else {
            block.link = self.free[span.len as usize];
            self.free[span.len as usize] = span.base;
        }
        self.live -= u32::from(span.len);
    }

    /// The row ids of a block in use (or freed by the last `free`, which
    /// leaves the generation alone).
    pub(crate) fn rows(&self, span: RowSpan) -> NodeRows {
        if span.len == 0 {
            return NodeRows::EMPTY;
        }
        NodeRows {
            base: span.base,
            len: span.len,
            generation: self.blocks[span.base as usize].generation,
        }
    }

    /// Rows in use.
    pub(crate) const fn live(&self) -> u32 {
        self.live
    }

    /// The row space: one more than the largest row index ever handed out.
    pub(crate) const fn slots(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// Rows in retired blocks.
    pub(crate) const fn retired(&self) -> u32 {
        self.retired
    }

    /// Set the block at `base`'s generation, so a test reaches the
    /// retirement path (and a planted mutant keeps one).
    #[cfg(any(test, feature = "mutants"))]
    pub(crate) fn set_generation_for_test(&mut self, base: u32, generation: u32) {
        self.blocks[base as usize].generation = generation;
    }

    /// Lower the largest row index, so a test reaches `RowsFull` without
    /// 2^24 rows.
    #[cfg(test)]
    pub(crate) const fn set_limit_for_test(&mut self, limit: u32) {
        self.limit = limit;
    }
}

/// A node's rows: up to [`MAX_NODE_ROWS`] [`PropId`]s with consecutive
/// indices and one generation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct NodeRows {
    base: u32,
    len: u8,
    generation: u32,
}

impl NodeRows {
    /// No rows.
    pub const EMPTY: Self = Self {
        base: 0,
        len: 0,
        generation: 0,
    };

    /// How many rows.
    #[must_use]
    pub const fn len(self) -> usize {
        self.len as usize
    }

    /// Whether there is no row.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Row `k`, or `None` past the last.
    #[must_use]
    pub fn get(self, k: usize) -> Option<PropId> {
        if k >= self.len() {
            return None;
        }
        // The block was checked to fit `PropId`'s index range when it was cut.
        PropId::new(self.base + k as u32, self.generation).ok()
    }

    /// Every row, in order.
    #[must_use]
    pub fn iter(self) -> impl ExactSizeIterator<Item = PropId> + DoubleEndedIterator {
        (0..self.len()).map(move |k| self.get(k).expect("a row below len fits a PropId"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_freed_block_is_reused_by_a_block_of_its_length_with_the_next_generation() {
        let mut rows = RowAlloc::new();
        let three = rows.alloc(3).unwrap();
        let one = rows.alloc(1).unwrap();
        assert_eq!((three.base, one.base), (0, 3));
        let old = rows.rows(three);
        rows.free(three);
        let two = rows.alloc(2).unwrap();
        assert_eq!(two.base, 4, "a block of another length does not take it");
        let three_again = rows.alloc(3).unwrap();
        assert_eq!(three_again.base, 0, "a block of the same length does");
        let new = rows.rows(three_again);
        for (before, after) in old.iter().zip(new.iter()) {
            assert_eq!(before.index(), after.index());
            assert!(after.generation() > before.generation());
        }
        assert_eq!((rows.live(), rows.slots()), (6, 6));
    }

    #[test]
    fn row_counts_are_bounded() {
        let mut rows = RowAlloc::new();
        assert_eq!(rows.alloc(0).unwrap(), RowSpan::default());
        assert_eq!(rows.slots(), 0);
        assert_eq!(
            rows.alloc(MAX_NODE_ROWS + 1),
            Err(NodeError::TooManyRows { asked: 65 })
        );
        let full = rows.alloc(MAX_NODE_ROWS).unwrap();
        assert_eq!(rows.rows(full).len(), 64);
        assert_eq!(rows.rows(full).get(64), None);
    }

    #[test]
    fn a_block_at_the_last_generation_is_retired() {
        let mut rows = RowAlloc::new();
        let a = rows.alloc(2).unwrap();
        rows.set_generation_for_test(a.base, u32::MAX);
        rows.free(a);
        assert_eq!(rows.retired(), 2);
        let b = rows.alloc(2).unwrap();
        assert_eq!(b.base, 2, "the retired block is never reused");
    }
}
