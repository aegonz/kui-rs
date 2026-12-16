//! The delta's byte arena: 16-aligned at its base and at every push.

use bytemuck::{Pod, Zeroable};

/// Sixteen bytes at alignment 16: the arena's unit.
#[repr(C, align(16))]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Block([u8; 16]);

/// A growable byte buffer whose base address and every push offset are
/// multiples of 16. Its capacity is kept across [`AlignedArena::clear`],
/// so a reused arena allocates nothing.
#[derive(Default)]
pub struct AlignedArena {
    blocks: Vec<Block>,
}

impl AlignedArena {
    /// An empty arena with room for `bytes` bytes.
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            blocks: Vec::with_capacity(bytes.div_ceil(16)),
        }
    }

    /// Append `items`' bytes, padded with zeros to a multiple of 16, and
    /// return the offset they start at (a multiple of 16).
    ///
    /// # Panics
    /// If the arena would pass 4 GiB: offsets are `u32`.
    pub fn push<T: Pod>(&mut self, items: &[T]) -> u32 {
        let offset = self.len();
        let bytes: &[u8] = bytemuck::cast_slice(items);
        assert!(
            u32::try_from(offset as usize + bytes.len()).is_ok(),
            "a delta arena holds at most 4 GiB"
        );
        if let Ok(blocks) = bytemuck::try_cast_slice::<u8, Block>(bytes) {
            // Records are 16-aligned multiples of 16: one copy.
            self.blocks.extend_from_slice(blocks);
        } else {
            let start = self.blocks.len();
            self.blocks
                .resize(start + bytes.len().div_ceil(16), Block::zeroed());
            let dst: &mut [u8] = bytemuck::cast_slice_mut(&mut self.blocks[start..]);
            dst[..bytes.len()].copy_from_slice(bytes);
        }
        offset
    }

    /// Write `items`' bytes at `offset`, over bytes already written. The
    /// bytes after them up to the next multiple of 16 keep what they held.
    ///
    /// # Panics
    /// If they would pass the bytes written so far.
    pub(crate) fn overwrite<T: Pod>(&mut self, offset: u32, items: &[T]) {
        let bytes: &[u8] = bytemuck::cast_slice(items);
        let start = offset as usize;
        let dst: &mut [u8] = bytemuck::cast_slice_mut(&mut self.blocks);
        dst[start..start + bytes.len()].copy_from_slice(bytes);
    }

    /// The bytes written so far.
    pub fn as_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.blocks)
    }

    /// The bytes written so far, as a length.
    pub fn len(&self) -> u32 {
        (self.blocks.len() * 16) as u32
    }

    /// Whether nothing is written.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// The bytes the arena holds without growing.
    pub fn capacity(&self) -> usize {
        self.blocks.capacity() * 16
    }

    /// Forget everything written, keeping the capacity.
    pub fn clear(&mut self) {
        self.blocks.clear();
    }

    /// Drop everything written at or after `len` (a multiple of 16).
    pub(crate) fn truncate(&mut self, len: u32) {
        self.blocks.truncate(len as usize / 16);
    }
}

impl std::fmt::Debug for AlignedArena {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlignedArena")
            .field("len", &self.len())
            .field("capacity", &self.capacity())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LineRec, Paint, PaletteEntry, QuadRec, RowIndex};

    #[test]
    fn every_push_starts_16_aligned_at_an_aligned_base() {
        let mut arena = AlignedArena::with_capacity(0);
        let offsets = [
            arena.push(&[1u8, 2, 3]),
            arena.push(&[QuadRec::new([0.0; 4], Paint::slot(1), RowIndex::ZERO)]),
            arena.push(&[7u32; 5]),
            arena.push(&[LineRec::default(); 3]),
            arena.push(&[PaletteEntry::default()]),
            arena.push::<u8>(&[]),
        ];
        assert_eq!(offsets, [0, 16, 64, 96, 192, 208]);
        assert_eq!(arena.as_bytes().as_ptr() as usize % 16, 0);
        assert_eq!(&arena.as_bytes()[..4], &[1, 2, 3, 0], "padding is zero");
        assert_eq!(&arena.as_bytes()[84..96], &[0; 12], "padding is zero");
        assert_eq!(&arena.as_bytes()[64..68], &7u32.to_ne_bytes());
    }

    #[test]
    fn clear_keeps_the_capacity() {
        let mut arena = AlignedArena::with_capacity(1024);
        arena.push(&[0u8; 1000]);
        let capacity = arena.capacity();
        arena.clear();
        assert!(arena.is_empty());
        assert_eq!(arena.capacity(), capacity);
    }
}
