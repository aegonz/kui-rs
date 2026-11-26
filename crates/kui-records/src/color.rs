//! The 4-byte colour word and the palette entry.

use bytemuck::{Pod, Zeroable};
use kui_types::{Color, srgb8_to_linear};

/// A record's colour word, in one of two encodings. Which one is chosen
/// by the record's `LITn` flag ([`crate::flags::lit`]), not by the word:
///
/// - **Palette reference** (flag clear): bits 0-15 are the palette slot,
///   bits 16-23 an alpha multiplier (255 is 1.0), bits 24-31 are 0. The
///   palette entry is premultiplied, so the multiplier scales all four of
///   its components. A theme switch rewrites the palette and no record.
/// - **Literal** (flag set): straight-alpha sRGB8 RGBA, red in the low
///   byte, for colours not worth a slot.
///
/// The constructors cannot produce an invalid word. Write a word together
/// with its flag through [`Paint`], which the record constructors take.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Pod, Zeroable)]
pub struct Paint32(u32);

impl Paint32 {
    /// The mask of the slot bits of a palette reference.
    pub const SLOT_MASK: u32 = 0xFFFF;
    /// The first bit of a palette reference's alpha multiplier.
    pub const ALPHA_SHIFT: u32 = 16;
    /// The bits a palette reference keeps at 0.
    pub const PALETTE_RESERVED: u32 = 0xFF00_0000;

    /// A reference to palette `slot`, its four premultiplied components
    /// multiplied by `alpha / 255`.
    pub const fn palette(slot: u16, alpha: u8) -> Self {
        Self(slot as u32 | (alpha as u32) << Self::ALPHA_SHIFT)
    }

    /// A literal straight-alpha sRGB8 colour.
    pub const fn literal(color: Color) -> Self {
        Self(u32::from_le_bytes([color.r, color.g, color.b, color.a]))
    }

    /// The word as the GPU reads it.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Reconstruct a colour word from its raw GPU bits.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// The colour this word means under the given encoding; `None` for a
    /// palette reference whose reserved bits are not 0.
    pub const fn decode(self, literal: bool) -> Option<Paint> {
        if literal {
            let [r, g, b, a] = self.0.to_le_bytes();
            Some(Paint::Literal(Color { r, g, b, a }))
        } else if self.0 & Self::PALETTE_RESERVED != 0 {
            None
        } else {
            Some(Paint::Palette {
                slot: (self.0 & Self::SLOT_MASK) as u16,
                alpha: (self.0 >> Self::ALPHA_SHIFT) as u8,
            })
        }
    }
}

/// A colour as paint code chooses it: a palette slot or a literal. It
/// becomes a [`Paint32`] word and the matching `LITn` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Paint {
    /// Palette `slot`, its four premultiplied components multiplied by
    /// `alpha / 255`.
    Palette {
        /// The palette slot.
        slot: u16,
        /// The alpha multiplier; 255 is 1.0.
        alpha: u8,
    },
    /// A literal straight-alpha sRGB8 colour.
    Literal(Color),
}

impl Paint {
    /// Nothing: palette slot 0 at alpha 0, which every palette draws as
    /// clear. A border-only quad's fill.
    pub const CLEAR: Self = Self::Palette { slot: 0, alpha: 0 };

    /// Palette `slot` at full alpha.
    pub const fn slot(slot: u16) -> Self {
        Self::Palette { slot, alpha: 255 }
    }

    /// The colour word.
    pub const fn word(self) -> Paint32 {
        match self {
            Self::Palette { slot, alpha } => Paint32::palette(slot, alpha),
            Self::Literal(color) => Paint32::literal(color),
        }
    }

    /// Whether the word is a literal, so the record's `LITn` flag is set.
    pub const fn is_literal(self) -> bool {
        matches!(self, Self::Literal(_))
    }

    /// `flags` with colour word `index`'s literal flag set or cleared to
    /// match this colour.
    pub const fn apply_flag(self, flags: u32, index: u32) -> u32 {
        let bit = crate::flags::lit(index);
        if self.is_literal() {
            flags | bit
        } else {
            flags & !bit
        }
    }
}

impl From<Color> for Paint {
    fn from(color: Color) -> Self {
        Self::Literal(color)
    }
}

/// One palette slot as the GPU reads it: linear, premultiplied RGBA. The
/// palette is its own buffer, written by range.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct PaletteEntry {
    /// Linear premultiplied red, green, blue and alpha.
    pub rgba: [f32; 4],
}

const _: () = assert!(size_of::<PaletteEntry>() == 16);

impl PaletteEntry {
    /// The entry for a straight-alpha sRGB8 colour: each channel decoded
    /// by [`srgb8_to_linear`], times the alpha.
    #[inline]
    pub const fn from_color(color: Color) -> Self {
        let a = color.a as f32 / 255.0;
        Self {
            rgba: [
                srgb8_to_linear(color.r) * a,
                srgb8_to_linear(color.g) * a,
                srgb8_to_linear(color.b) * a,
                a,
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_words_round_trip_and_keep_the_top_byte_zero() {
        for slot in [0u16, 1, 255, 256, 0x1234, u16::MAX] {
            for alpha in 0..=u8::MAX {
                let word = Paint32::palette(slot, alpha);
                assert_eq!(word.bits() & Paint32::PALETTE_RESERVED, 0);
                assert_eq!(word.decode(false), Some(Paint::Palette { slot, alpha }));
                assert_eq!(Paint::Palette { slot, alpha }.word(), word);
            }
        }
    }

    #[test]
    fn literal_words_round_trip_with_red_in_the_low_byte() {
        let color = Color::rgba(0x11, 0x22, 0x33, 0x44);
        let word = Paint32::literal(color);
        assert_eq!(word.bits(), 0x4433_2211);
        assert_eq!(word.decode(true), Some(Paint::Literal(color)));
        for value in [0u8, 1, 127, 128, 254, 255] {
            let color = Color::rgba(value, 255 - value, value / 2, value);
            assert_eq!(
                Paint32::literal(color).decode(true),
                Some(Paint::Literal(color))
            );
        }
    }

    #[test]
    fn a_palette_word_with_reserved_bits_does_not_decode() {
        let word: Paint32 = bytemuck::cast(0x0100_0001u32);
        assert_eq!(word.decode(false), None);
        assert!(word.decode(true).is_some(), "every word is a valid literal");
    }

    #[test]
    fn the_literal_flag_follows_the_paint() {
        let lit = Paint::Literal(Color::RED);
        let slot = Paint::slot(3);
        assert_eq!(lit.apply_flag(0, 0), crate::flags::LIT0);
        assert_eq!(lit.apply_flag(0, 1), crate::flags::LIT1);
        assert_eq!(
            slot.apply_flag(crate::flags::LIT0 | crate::flags::SNAP, 0),
            crate::flags::SNAP
        );
    }

    #[test]
    fn palette_entries_are_linear_and_premultiplied() {
        let white = PaletteEntry::from_color(Color::WHITE);
        assert_eq!(white.rgba, [1.0, 1.0, 1.0, 1.0]);
        let half = PaletteEntry::from_color(Color::rgba(255, 0, 0, 51));
        assert!((half.rgba[0] - 0.2).abs() < 1e-6);
        assert_eq!(half.rgba[1], 0.0);
        let mid = PaletteEntry::from_color(Color::rgb(128, 128, 128));
        assert!(
            (mid.rgba[0] - 0.215_860_5).abs() < 1e-5,
            "sRGB 128 is linear 0.216"
        );
    }

    #[test]
    fn palette_entries_take_the_byte_table_times_alpha() {
        for c in 0..=u8::MAX {
            let entry = PaletteEntry::from_color(Color::rgba(c, 255 - c, c / 2, c));
            let a = f32::from(c) / 255.0;
            assert_eq!(entry.rgba[3].to_bits(), a.to_bits());
            for (channel, byte) in [c, 255 - c, c / 2].into_iter().enumerate() {
                assert_eq!(
                    entry.rgba[channel].to_bits(),
                    (srgb8_to_linear(byte) * a).to_bits(),
                    "c={c} channel={channel}"
                );
            }
        }
    }
}
