//! The 4-byte colour word and the palette entry.

use bytemuck::{Pod, Zeroable};
use kui_types::Color;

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

/// Precomputed 8-bit sRGB to linear light (`kui_types::srgb_to_linear(c as f32 / 255.0)`)
/// lookup table, avoiding three `f32::powf` calls per [`PaletteEntry::from_color`].
const SRGB_TO_LINEAR_U8: [f32; 256] = [
    0.0,
    0.000_303_527,
    0.000_607_054,
    0.000_910_581,
    0.001_214_108,
    0.001_517_635,
    0.001_821_162,
    0.002_124_688_8,
    0.002_428_216,
    0.002_731_743,
    0.003_035_27,
    0.003_346_535_6,
    0.003_676_507,
    0.004_024_717,
    0.004_391_442,
    0.004_776_953_3,
    0.005_181_517,
    0.005_605_391_7,
    0.006_048_832_6,
    0.006_512_091,
    0.006_995_41,
    0.007_499_031_7,
    0.008_023_192,
    0.008_568_125,
    0.009_134_057,
    0.009_721_218,
    0.010_329_823,
    0.010_960_094,
    0.011_612_245,
    0.012_286_487,
    0.012_983_031,
    0.013_702_081,
    0.014_443_844,
    0.015_208_514,
    0.015_996_292,
    0.016_807_375,
    0.017_641_952,
    0.018_500_218,
    0.019_382_361,
    0.020_288_562,
    0.021_219_01,
    0.022_173_883,
    0.023_153_365,
    0.024_157_63,
    0.025_186_857,
    0.026_241_222,
    0.027_320_892,
    0.028_426_038,
    0.029_556_833,
    0.030_713_44,
    0.031_896_03,
    0.033_104_762,
    0.034_339_808,
    0.035_601_314,
    0.036_889_445,
    0.038_204_364,
    0.039_546_236,
    0.040_915_2,
    0.042_311_41,
    0.043_735_027,
    0.045_186_203,
    0.046_665_084,
    0.048_171_822,
    0.049_706_563,
    0.051_269_468,
    0.052_860_655,
    0.054_480_28,
    0.056_128_494,
    0.057_805_434,
    0.059_511_24,
    0.061_246_07,
    0.063_010_04,
    0.064_803_28,
    0.066_625_95,
    0.068_478_18,
    0.070_360_11,
    0.072_271_86,
    0.074_213_58,
    0.076_185_39,
    0.078_187_43,
    0.080_219_83,
    0.082_282_715,
    0.084_376_216,
    0.086_500_466,
    0.088_655_606,
    0.090_841_73,
    0.093_058_98,
    0.095_307_484,
    0.097_587_36,
    0.099_898_74,
    0.102_241_75,
    0.104_616_49,
    0.107_023_11,
    0.109_461_72,
    0.111_932_434,
    0.114_435_38,
    0.116_970_67,
    0.119_538_434,
    0.122_138_8,
    0.124_771_84,
    0.127_437_7,
    0.130_136_49,
    0.132_868_33,
    0.135_633_35,
    0.138_431_62,
    0.141_263_3,
    0.144_128_49,
    0.147_027_28,
    0.149_959_8,
    0.152_926_16,
    0.155_926_47,
    0.158_960_86,
    0.162_029_4,
    0.165_132_22,
    0.168_269_4,
    0.171_441_1,
    0.174_647_39,
    0.177_888_41,
    0.181_164_23,
    0.184_474_99,
    0.187_820_76,
    0.191_201_67,
    0.194_617_81,
    0.198_069_3,
    0.201_556_24,
    0.205_078_7,
    0.208_636_85,
    0.212_230_73,
    0.215_860_53,
    0.219_526_23,
    0.223_227_98,
    0.226_965_89,
    0.230_740_07,
    0.234_550_65,
    0.238_397_66,
    0.242_281_2,
    0.246_201_4,
    0.250_158_37,
    0.254_152_18,
    0.258_182_9,
    0.262_250_72,
    0.266_355_66,
    0.270_497_86,
    0.274_677_37,
    0.278_894_34,
    0.283_148_8,
    0.287_440_9,
    0.291_770_7,
    0.296_138_32,
    0.300_543_84,
    0.304_987_37,
    0.309_468_95,
    0.313_988_75,
    0.318_546_83,
    0.323_143_24,
    0.327_778_13,
    0.332_451_58,
    0.337_163_66,
    0.341_914_45,
    0.346_704_1,
    0.351_532_7,
    0.356_400_25,
    0.361_306_88,
    0.366_252_7,
    0.371_237_78,
    0.376_262_22,
    0.381_326_1,
    0.386_429_52,
    0.391_572_56,
    0.396_755_3,
    0.401_977_87,
    0.407_240_3,
    0.412_542_7,
    0.417_885_15,
    0.423_267_75,
    0.428_690_55,
    0.434_153_7,
    0.439_657_24,
    0.445_201_25,
    0.450_785_85,
    0.456_411_1,
    0.462_077_05,
    0.467_783_84,
    0.473_531_54,
    0.479_320_23,
    0.485_149_98,
    0.491_020_9,
    0.496_933_04,
    0.502_886_6,
    0.508_881_45,
    0.514_917_8,
    0.520_995_7,
    0.527_115_2,
    0.533_276_5,
    0.539_479_6,
    0.545_724_6,
    0.552_011_5,
    0.558_340_5,
    0.564_711_63,
    0.571_124_9,
    0.577_580_5,
    0.584_078_5,
    0.590_618_9,
    0.597_201_9,
    0.603_827_4,
    0.610_495_6,
    0.617_206_63,
    0.623_960_44,
    0.630_757_2,
    0.637_596_96,
    0.644_479_75,
    0.651_405_7,
    0.658_374_85,
    0.665_387_33,
    0.672_443_2,
    0.679_542_54,
    0.686_685_44,
    0.693_871_9,
    0.701_102,
    0.708_375_93,
    0.715_693_65,
    0.723_055_24,
    0.730_460_9,
    0.737_910_57,
    0.745_404_36,
    0.752_942_3,
    0.760_524_63,
    0.768_151_3,
    0.775_822_34,
    0.783_537_9,
    0.791_298_03,
    0.799_102_84,
    0.806_952_36,
    0.814_846_7,
    0.822_785_85,
    0.830_769_96,
    0.838_799_1,
    0.846_873_3,
    0.854_992_7,
    0.863_157_3,
    0.871_367_2,
    0.879_622_34,
    0.887_923_2,
    0.896_269_4,
    0.904_661_36,
    0.913_098_7,
    0.921_582_04,
    0.930_110_9,
    0.938_685_9,
    0.947_306_6,
    0.955_973_5,
    0.964_686_3,
    0.973_445_5,
    0.982_250_6,
    0.991_102_2,
    1.0,
];

impl PaletteEntry {
    /// The entry for a straight-alpha sRGB8 colour.
    #[inline]
    pub const fn from_color(color: Color) -> Self {
        let a = color.a as f32 / 255.0;
        Self {
            rgba: [
                SRGB_TO_LINEAR_U8[color.r as usize] * a,
                SRGB_TO_LINEAR_U8[color.g as usize] * a,
                SRGB_TO_LINEAR_U8[color.b as usize] * a,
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
    fn srgb_lut_matches_kui_types_for_all_u8() {
        assert_eq!(SRGB_TO_LINEAR_U8[0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(SRGB_TO_LINEAR_U8[255].to_bits(), 1.0_f32.to_bits());
        for c in 0..=u8::MAX {
            let lut = SRGB_TO_LINEAR_U8[usize::from(c)];
            let computed = kui_types::srgb_to_linear(f32::from(c) / 255.0);
            assert!(
                lut.to_bits().abs_diff(computed.to_bits()) <= 1,
                "sRGB LUT mismatch at {c}: lut={lut:?} ({:#010x}) computed={computed:?} ({:#010x})",
                lut.to_bits(),
                computed.to_bits()
            );
            let entry = PaletteEntry::from_color(Color::rgba(c, 255 - c, c / 2, c));
            let a = f32::from(c) / 255.0;
            assert_eq!(entry.rgba[3].to_bits(), a.to_bits());
            assert!(entry.rgba[0].to_bits().abs_diff((computed * a).to_bits()) <= 1);
        }
    }
}
