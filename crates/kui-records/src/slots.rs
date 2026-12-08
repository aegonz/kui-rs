//! Glyph slots: the key a window's slot names, the assignment that
//! crosses in a delta, and the slot table entry the GPU reads.
//!
//! The app thread gives each glyph a per-window [`SlotRef`] (kui-core's
//! `LocalSlots`, which owns the generations) and sends the assignment of a
//! slot to a key in the frame's delta ([`crate::FrameDelta::assign_slot`]).
//! The drawing thread resolves each key against the device's atlas and
//! writes the window's slot table at [`crate::bindings::SLOTS`], one
//! [`SlotEntry`] per slot. Glyph slots are `0..GLYPH_SLOTS`; sprite and
//! image slots take the indices above.

use std::mem::offset_of;

use bytemuck::{Pod, Zeroable};

use crate::handles::{GLYPH_SLOTS, SlotRef};

/// A glyph's raster key in plain words: what a slot is assigned to.
///
/// The words are opaque here. kui-text's `GlyphKey` owns their layout
/// (`to_bits` and `from_bits`); this crate only stores, compares and
/// hashes them.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Pod, Zeroable)]
pub struct GlyphKeyBits([u32; 4]);

impl GlyphKeyBits {
    /// The key whose words are `words`.
    pub const fn from_words(words: [u32; 4]) -> Self {
        Self(words)
    }

    /// The words.
    pub const fn words(self) -> [u32; 4] {
        self.0
    }
}

/// One slot assignment in a delta: from the delta on, `slot`'s index shows
/// the glyph `key` names, for records holding `slot`'s generation.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Pod, Zeroable)]
pub struct SlotAssign {
    /// The slot: an index below [`GLYPH_SLOTS`] and a live (non-zero)
    /// generation.
    pub slot: SlotRef,
    /// The glyph.
    pub key: GlyphKeyBits,
}

const _: () = {
    assert!(size_of::<SlotAssign>() == 20);
    assert!(offset_of!(SlotAssign, slot) == 0);
    assert!(offset_of!(SlotAssign, key) == 4);
};

/// A slot assignment the delta refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotAssignError {
    /// The index is not below [`GLYPH_SLOTS`].
    OutOfRange {
        /// The index asked for.
        index: u32,
    },
    /// The generation is 0, which is never live.
    NullGeneration {
        /// The slot's index.
        index: u32,
    },
}

impl std::fmt::Display for SlotAssignError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::OutOfRange { index } => write!(
                f,
                "glyph slot {index} is past the glyph range (0..{GLYPH_SLOTS})"
            ),
            Self::NullGeneration { index } => {
                write!(f, "glyph slot {index} assigned at the null generation 0")
            }
        }
    }
}

impl std::error::Error for SlotAssignError {}

/// What a slot's content is, in [`SlotEntry`]'s `info` bits 8-15. Both
/// formats live in the glyph heap at [`crate::bindings::GLYPH_HEAP`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SlotFormat {
    /// One byte of coverage per pixel, four pixels to a heap word, low
    /// byte first.
    #[default]
    Coverage = 0,
    /// Four bytes per pixel, one heap word each: red, green, blue and
    /// alpha from the low byte. The alpha is straight (the colour is not
    /// multiplied by it) and the colour is sRGB-encoded, so a texel decodes
    /// as a literal paint does. Colour glyphs name it; sprites and images
    /// are to share it.
    Rgba8 = 1,
}

impl SlotFormat {
    /// The format whose value is `value`; `None` for a reserved value.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Coverage),
            1 => Some(Self::Rgba8),
            _ => None,
        }
    }

    /// The bytes one pixel of a raster in this format takes: 1 for
    /// coverage, 4 for RGBA.
    pub const fn bytes_per_texel(self) -> u32 {
        match self {
            Self::Coverage => 1,
            Self::Rgba8 => 4,
        }
    }
}

/// One entry of a window's slot table, 16 bytes, alignment 16: where a
/// slot's raster is and how it sits on the glyph origin.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `location` | the byte offset in the glyph heap of a w × h block, rows top to bottom, w × [`SlotFormat::bytes_per_texel`] bytes each |
/// | 4 | `size` | w (low 16 bits) and h (high 16), device px |
/// | 8 | `aux` | the bearing: x (low) and y (high) as i16 device px, y down, from the glyph's whole device pixel to the raster's top-left (the rasterizer's placement, `[left, -top]`) |
/// | 12 | `info` | the generation (bits 0-7) and the [`SlotFormat`] (bits 8-15); bits 16-31 are 0 |
///
/// A record draws nothing from an entry whose generation differs from its
/// [`SlotRef`]'s, from one of generation 0 (an assignment whose raster is
/// not resident yet), or from one with w or h of 0. A zeroed entry,
/// [`SlotEntry::EMPTY`], draws nothing.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Pod, Zeroable)]
pub struct SlotEntry {
    pub(crate) location: u32,
    pub(crate) size: u32,
    pub(crate) aux: u32,
    pub(crate) info: u32,
}

const _: () = {
    assert!(size_of::<SlotEntry>() == 16);
    assert!(align_of::<SlotEntry>() == 16);
    assert!(offset_of!(SlotEntry, location) == 0);
    assert!(offset_of!(SlotEntry, size) == 4);
    assert!(offset_of!(SlotEntry, aux) == 8);
    assert!(offset_of!(SlotEntry, info) == 12);
};

impl SlotEntry {
    /// The entry that draws nothing: generation 0.
    pub const EMPTY: Self = Self {
        location: 0,
        size: 0,
        aux: 0,
        info: 0,
    };
    /// The bits of `info` that hold the generation.
    pub const GENERATION_MASK: u32 = 0xff;
    /// The first bit of the format in `info`.
    pub const FORMAT_SHIFT: u32 = 8;
    /// The bits of `info` that hold the format.
    pub const FORMAT_MASK: u32 = 0xff << Self::FORMAT_SHIFT;

    /// The entry for a resident raster: `size` is w and h, `bearing` the
    /// offset from the glyph's whole device pixel to the raster's top-left
    /// (y down), and `generation` the slot's, which records must hold to
    /// draw it.
    pub const fn new(
        location: u32,
        size: [u16; 2],
        bearing: [i16; 2],
        generation: u8,
        format: SlotFormat,
    ) -> Self {
        Self {
            location,
            size: size[0] as u32 | (size[1] as u32) << 16,
            aux: bearing[0] as u16 as u32 | (bearing[1] as u16 as u32) << 16,
            info: generation as u32 | (format as u32) << Self::FORMAT_SHIFT,
        }
    }

    /// Where the raster is.
    pub const fn location(self) -> u32 {
        self.location
    }

    /// w and h, device px.
    pub const fn size(self) -> [u16; 2] {
        [self.size as u16, (self.size >> 16) as u16]
    }

    /// The offset from the glyph's whole device pixel to the raster's
    /// top-left, x and y (y down), device px.
    pub const fn bearing(self) -> [i16; 2] {
        [self.aux as u16 as i16, (self.aux >> 16) as u16 as i16]
    }

    /// The generation records must hold to draw it; 0 draws nothing.
    pub const fn generation(self) -> u8 {
        (self.info & Self::GENERATION_MASK) as u8
    }

    /// The format; `None` for a reserved value.
    pub const fn format(self) -> Option<SlotFormat> {
        SlotFormat::from_u8(((self.info & Self::FORMAT_MASK) >> Self::FORMAT_SHIFT) as u8)
    }

    /// Whether a record holding `slot` draws from this entry: the
    /// generations match, the generation is live and the raster is not
    /// empty. The shader's test, on the CPU.
    pub const fn draws_for(self, slot: SlotRef) -> bool {
        let [w, h] = self.size();
        self.generation() != 0 && self.generation() == slot.generation() && w != 0 && h != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_packs_and_reads_back_every_field() {
        let entry = SlotEntry::new(0x0012_3450, [17, 300], [-3, -12], 9, SlotFormat::Coverage);
        assert_eq!(entry.location(), 0x0012_3450);
        assert_eq!(entry.size(), [17, 300]);
        assert_eq!(entry.bearing(), [-3, -12], "negative bearings survive");
        assert_eq!(entry.generation(), 9);
        assert_eq!(entry.format(), Some(SlotFormat::Coverage));
        assert_eq!(entry.info >> 16, 0, "the high info bits stay 0");
        let rgba = SlotEntry::new(0, [1, 1], [i16::MIN, i16::MAX], 255, SlotFormat::Rgba8);
        assert_eq!(rgba.bearing(), [i16::MIN, i16::MAX]);
        assert_eq!(
            (rgba.generation(), rgba.format()),
            (255, Some(SlotFormat::Rgba8))
        );
    }

    #[test]
    fn only_a_matching_live_non_empty_entry_draws() {
        let slot = SlotRef::new(5, 3).unwrap();
        let entry = SlotEntry::new(64, [8, 10], [1, -9], 3, SlotFormat::Coverage);
        assert!(entry.draws_for(slot));
        assert!(
            !entry.draws_for(slot.reused()),
            "a stale record draws nothing"
        );
        assert!(
            !SlotEntry::EMPTY.draws_for(SlotRef::NULL),
            "generation 0 never draws"
        );
        let pending = SlotEntry::new(64, [8, 10], [1, -9], 0, SlotFormat::Coverage);
        assert!(!pending.draws_for(SlotRef::new(5, 0).unwrap()));
        for size in [[0, 10], [10, 0]] {
            let empty = SlotEntry::new(64, size, [0, 0], 3, SlotFormat::Coverage);
            assert!(!empty.draws_for(slot), "an empty raster draws nothing");
        }
        assert_eq!(SlotEntry::EMPTY, SlotEntry::zeroed());
    }

    #[test]
    fn a_coverage_texel_is_one_byte_and_an_rgba_texel_one_word() {
        assert_eq!(SlotFormat::Coverage.bytes_per_texel(), 1);
        assert_eq!(SlotFormat::Rgba8.bytes_per_texel(), 4);
        assert_eq!(SlotFormat::default(), SlotFormat::Coverage);
    }

    #[test]
    fn reserved_formats_read_as_none() {
        let mut entry = SlotEntry::new(0, [1, 1], [0, 0], 1, SlotFormat::Coverage);
        entry.info |= 7 << SlotEntry::FORMAT_SHIFT;
        assert_eq!(entry.format(), None);
        assert_eq!(
            entry.generation(),
            1,
            "the format never reaches the generation"
        );
    }

    #[test]
    fn key_words_round_trip() {
        let words = [1, 0xdead_beef, 13.5f32.to_bits(), u32::MAX];
        assert_eq!(GlyphKeyBits::from_words(words).words(), words);
        assert_ne!(
            GlyphKeyBits::from_words(words),
            GlyphKeyBits::from_words([1, 0xdead_beef, 13.5f32.to_bits(), 0])
        );
    }
}
