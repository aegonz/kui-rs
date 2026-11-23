//! Handles: a dense index plus a generation.
//!
//! The owner of an id space recycles indices, and bumps the generation
//! each time an index is reused, so a handle to the previous occupant
//! never matches the new one. The drawing thread keeps dense tables by
//! index; a write whose generation differs from the table's replaces the
//! old occupant.
//!
//! Segment, row and range generations **never wrap**: a later generation
//! is always numerically greater, and [`SegmentId::reused`] returns `None`
//! once an index has reached `u32::MAX`, so the owner retires that index.
//! Indices are limited to 24 bits, so the dense tables (and each delta's
//! lookup, whose memory is proportional to the largest live index) stay
//! bounded.

use bytemuck::{Pod, Zeroable};

/// An index past [`SegmentId::MAX_INDEX`] (24 bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IndexTooLarge {
    /// The index asked for.
    pub index: u32,
}

impl std::fmt::Display for IndexTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "handle index {} does not fit in 24 bits", self.index)
    }
}

impl std::error::Error for IndexTooLarge {}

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
            /// The largest index.
            pub const MAX_INDEX: u32 = (1 << 24) - 1;

            /// The handle for `index` at `generation`, or an error if the
            /// index does not fit in 24 bits.
            pub const fn new(index: u32, generation: u32) -> Result<Self, IndexTooLarge> {
                if index > Self::MAX_INDEX {
                    Err(IndexTooLarge { index })
                } else {
                    Ok(Self { index, generation })
                }
            }

            /// The dense index.
            pub const fn index(self) -> u32 {
                self.index
            }

            /// The generation of the index's current occupant.
            pub const fn generation(self) -> u32 {
                self.generation
            }

            /// The handle for the next occupant of the same index, with the
            /// generation bumped; `None` when the generation is already
            /// `u32::MAX` (generations never wrap: the index is retired).
            pub const fn reused(self) -> Option<Self> {
                match self.generation.checked_add(1) {
                    Some(generation) => Some(Self { index: self.index, generation }),
                    None => None,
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

/// A resolved-row index, as records, local rows and segments name a row.
///
/// It is limited to 24 bits like every other index, so a wild row index
/// cannot be written into a record. The drawing thread still bounds-checks
/// it against its table.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Pod, Zeroable)]
pub struct RowIndex(u32);

impl RowIndex {
    /// The largest row index.
    pub const MAX_INDEX: u32 = (1 << 24) - 1;
    /// Row 0.
    pub const ZERO: Self = Self(0);

    /// The row index `index`, or an error if it does not fit in 24 bits.
    pub const fn new(index: u32) -> Result<Self, IndexTooLarge> {
        if index > Self::MAX_INDEX {
            Err(IndexTooLarge { index })
        } else {
            Ok(Self(index))
        }
    }

    /// The index.
    pub const fn get(self) -> u32 {
        self.0
    }
    /// Row `index` in this crate's tests, which name small rows only.
    #[cfg(test)]
    pub(crate) const fn test(index: u32) -> Self {
        assert!(index <= Self::MAX_INDEX);
        Self(index)
    }

    /// A word this crate wrote from a `RowIndex`.
    pub(crate) const fn from_trusted(index: u32) -> Self {
        debug_assert!(index <= Self::MAX_INDEX);
        Self(index)
    }
}

/// The number of glyph slots in a window: glyph slot indices are
/// `0..GLYPH_SLOTS`.
///
/// The one capacity both sides size from. kui-core's `LocalSlots` hands out
/// at most this many glyph slots; a pooled delta's slot assignment list
/// holds this many without growing, so folding a FULL delta's whole map
/// never grows a list under the mailbox lock and folding an ordinary or
/// reset delta's never overflows; the window's slot table holds this glyph
/// range; and sprite and image slots take the indices from `GLYPH_SLOTS`
/// up.
pub const GLYPH_SLOTS: u32 = 4096;

/// A slot in a window's slot table (glyph slots `0..GLYPH_SLOTS`, sprite
/// and image slots above), at [`crate::bindings::SLOTS`].
///
/// A 24-bit index and an 8-bit generation in one word, as the GPU reads it
/// from a record. The table is per window: the same reference means
/// different slots in two windows. A record whose generation differs from
/// its slot's [`crate::SlotEntry`] draws nothing. Unlike the handles above,
/// the 8-bit generation wraps, and it skips 0: generation 0 is never live,
/// so [`SlotRef::NULL`] (and a zeroed record) draws nothing. Whoever hands
/// the slots out owns their generations and decides when one may wrap
/// (for glyph slots, kui-core's `LocalSlots`).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Pod, Zeroable)]
pub struct SlotRef(u32);

impl SlotRef {
    /// The largest slot index.
    pub const MAX_INDEX: u32 = (1 << 24) - 1;
    /// The first bit of the generation.
    pub const GENERATION_SHIFT: u32 = 24;
    /// A reference that is never live: slot 0, generation 0.
    pub const NULL: Self = Self(0);

    /// The reference to `index` at `generation`; `None` if the index does
    /// not fit in 24 bits. Generation 0 makes a reference that is never
    /// live.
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
    /// wrapping from 255 to 1 (never to the null generation 0).
    pub const fn reused(self) -> Self {
        let next = match self.generation() {
            255 => 1,
            generation => generation + 1,
        };
        Self(self.index() | (next as u32) << Self::GENERATION_SHIFT)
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
        let id = SegmentId::new(7, 3).unwrap();
        let next = id.reused().unwrap();
        assert_eq!((next.index(), next.generation()), (7, 4));
        assert_ne!(id, next, "the old occupant's handle no longer matches");
        assert!(id.same_index(next));
        assert_eq!(
            PropId::new(1, u32::MAX).unwrap().reused(),
            None,
            "generations never wrap"
        );
        assert_eq!(
            RangeId::new(2, 0).unwrap().reused().unwrap().generation(),
            1
        );
        assert_eq!(size_of::<SegmentId>(), 8);
    }

    #[test]
    fn indices_are_limited_to_24_bits() {
        assert!(SegmentId::new(SegmentId::MAX_INDEX, 0).is_ok());
        assert_eq!(
            SegmentId::new(1 << 24, 0),
            Err(IndexTooLarge { index: 1 << 24 })
        );
        assert!(PropId::new(u32::MAX, 0).is_err());
        assert!(RangeId::new(1 << 24, 0).is_err());
        assert_eq!(
            RowIndex::new(RowIndex::MAX_INDEX).map(RowIndex::get),
            Ok(RowIndex::MAX_INDEX)
        );
        assert_eq!(
            RowIndex::new(1 << 24),
            Err(IndexTooLarge { index: 1 << 24 })
        );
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
        assert_eq!(
            (wrapped.index(), wrapped.generation()),
            (5, 1),
            "wraps past the null generation"
        );
        assert_eq!(SlotRef::default(), SlotRef::NULL);
        assert_ne!(SlotRef::new(5, 1), SlotRef::new(5, 2));
    }
}
