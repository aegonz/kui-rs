//! Handles: a dense index plus a generation.
//!
//! The owner of an id space recycles indices, and bumps the generation
//! each time an index is reused, so a handle to the previous occupant
//! never matches the new one. The drawing thread keeps dense tables by
//! index; a write whose generation differs from the table's is a removal
//! of the old occupant plus an insert of the new one.

use bytemuck::{Pod, Zeroable};

macro_rules! handle {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[repr(C)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Pod, Zeroable)]
        pub struct $name {
            index: u32,
            generation: u32,
        }

        impl $name {
            /// The handle for `index` at `generation`.
            pub const fn new(index: u32, generation: u32) -> Self {
                Self { index, generation }
            }

            /// The dense index.
            pub const fn index(self) -> u32 {
                self.index
            }

            /// The generation of the index's current occupant.
            pub const fn generation(self) -> u32 {
                self.generation
            }

            /// The handle for the next occupant of the same index: the
            /// generation bumped, wrapping after 2^32 reuses.
            pub const fn reused(self) -> Self {
                Self {
                    index: self.index,
                    generation: self.generation.wrapping_add(1),
                }
            }

            /// Whether both handles name the same index, whatever their
            /// generations.
            pub const fn same_index(self, other: Self) -> bool {
                self.index == other.index
            }
        }
    };
}

handle!(
    /// One node's paint output: an ordered list of runs of records.
    /// Allocated by the app's node table at mount.
    SegmentId
);
handle!(
    /// A property row (a transform, scroll, opacity, clip or parameters),
    /// scoped to a node.
    PropId
);
handle!(
    /// A series range, resident on the GPU and edited by sub-range.
    RangeId
);

/// A slot in a device-level table (glyph atlas, sprite and image slots).
///
/// A 24-bit index and an 8-bit generation in one word, as the GPU reads
/// it from a record. A record holding a stale generation draws nothing.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Pod, Zeroable)]
pub struct SlotRef(u32);

impl SlotRef {
    /// The largest slot index.
    pub const MAX_INDEX: u32 = (1 << 24) - 1;
    /// The first bit of the generation.
    pub const GENERATION_SHIFT: u32 = 24;

    /// The reference to `index` at `generation`; `None` if the index does
    /// not fit in 24 bits.
    pub const fn new(index: u32, generation: u8) -> Option<Self> {
        if index > Self::MAX_INDEX {
            None
        } else {
            Some(Self(index | (generation as u32) << Self::GENERATION_SHIFT))
        }
    }

    /// The slot index.
    pub const fn index(self) -> u32 {
        self.0 & Self::MAX_INDEX
    }

    /// The slot's generation.
    pub const fn generation(self) -> u8 {
        (self.0 >> Self::GENERATION_SHIFT) as u8
    }

    /// The reference for the slot's next occupant: the generation bumped,
    /// wrapping after 256 reuses.
    pub const fn reused(self) -> Self {
        Self(self.index() | (self.generation().wrapping_add(1) as u32) << Self::GENERATION_SHIFT)
    }

    /// The word as the GPU reads it.
    pub const fn bits(self) -> u32 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_bumps_the_generation_and_keeps_the_index() {
        let id = SegmentId::new(7, 3);
        let next = id.reused();
        assert_eq!((next.index(), next.generation()), (7, 4));
        assert_ne!(id, next, "the old occupant's handle no longer matches");
        assert!(id.same_index(next));
        assert_eq!(
            PropId::new(1, u32::MAX).reused(),
            PropId::new(1, 0),
            "wraps"
        );
        assert_eq!(RangeId::new(2, 0).reused().generation(), 1);
        assert_eq!(size_of::<SegmentId>(), 8);
    }

    #[test]
    fn slot_refs_hold_24_bits_of_index_and_8_of_generation() {
        assert_eq!(size_of::<SlotRef>(), 4);
        let slot = SlotRef::new(SlotRef::MAX_INDEX, 0xAB).expect("fits");
        assert_eq!(slot.index(), SlotRef::MAX_INDEX);
        assert_eq!(slot.generation(), 0xAB);
        assert_eq!(slot.bits(), 0xABFF_FFFF);
        assert_eq!(
            SlotRef::new(1 << 24, 0),
            None,
            "an index past 24 bits is refused"
        );
        let wrapped = SlotRef::new(5, 255).expect("fits").reused();
        assert_eq!((wrapped.index(), wrapped.generation()), (5, 0));
        assert_ne!(SlotRef::new(5, 1), SlotRef::new(5, 2));
    }
}
