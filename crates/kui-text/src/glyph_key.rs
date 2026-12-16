//! What names one rastered glyph outside this crate: [`GlyphKey`], four
//! plain words.
//!
//! Paint turns a shape into glyph records: each glyph's key (which atlas
//! slot it draws from) and its whole-pixel position relative to the
//! text's top-left ([`crate::GlyphRun::located`]). The key crosses to the
//! drawing thread as its words ([`GlyphKey::to_bits`]), and a raster
//! thread turns it back into pixels ([`crate::RasterFaces::rasterize`]).
//! Neither side names a cosmic-text type.

use cosmic_text::{CacheKey, CacheKeyFlags, SubpixelBin};

/// The face index no face has: an engine's glyphs carry it until the
/// engine names their face, the glyphs of a shape made outside a
/// [`crate::TextEngine`] (only tests make one) keep it, and no library's
/// table reaches it.
pub(crate) const NO_FACE: u16 = u16::MAX;

// `GlyphKey::of` shifts the flags unmasked: a flag past bit 7 would land
// in the variant.
const _: () = assert!(CacheKeyFlags::all().bits() <= 0xff);

/// Word 3's fields.
const X_BIN_SHIFT: u32 = 0;
const Y_BIN_SHIFT: u32 = 2;
const FLAGS_SHIFT: u32 = 4;
const FLAGS_MASK: u32 = 0xff << FLAGS_SHIFT;
const VARIANT_SHIFT: u32 = 12;
const VARIANT_MASK: u32 = 0xf << VARIANT_SHIFT;
const WEIGHT_SHIFT: u32 = 16;

/// One glyph as the raster cache and an atlas slot know it, in four plain
/// words ([`Self::to_bits`]):
///
/// | Word | Contents |
/// |---|---|
/// | 0 | the font library's tag ([`crate::FontLibrary::library_tag`]), never 0 |
/// | 1 | the face's index in the library's face table (bits 16-31) and the glyph id (bits 0-15) |
/// | 2 | the size in device pixels, as f32 bits |
/// | 3 | the x subpixel bin (bits 0-1), the y bin (bits 2-3), the raster flags (bits 4-11: synthesized italic, no hinting, pixel font), the variant (bits 12-15, 0 = coverage) and the weight (bits 16-31) |
///
/// Equal keys raster to equal pixels. A key names its face by an index
/// into its library's face table, which never changes, under a tag no other
/// library has, so two libraries on one device never alias and a key is
/// plain data: compare and hash it, or send its words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey([u32; 4]);

impl GlyphKey {
    /// The key of cosmic-text's `key` for the face at `face` in the table
    /// of the library tagged `tag`.
    #[inline]
    pub(crate) const fn of(tag: u32, face: u16, key: &CacheKey) -> Self {
        Self([
            tag,
            (face as u32) << 16 | key.glyph_id as u32,
            key.font_size_bits,
            (key.x_bin as u32) << X_BIN_SHIFT
                | (key.y_bin as u32) << Y_BIN_SHIFT
                | key.flags.bits() << FLAGS_SHIFT
                | (key.font_weight.0 as u32) << WEIGHT_SHIFT,
        ])
    }

    /// An icon's key: `glyph` of the face at `face`, `px` whole device
    /// pixels to the em, drawn `y_bin` quarter pixels above its origin's
    /// row, for the library tagged `tag`.
    ///
    /// Coverage (variant 0), its x on a whole pixel (bin 0), never hinted:
    /// hinting would move an icon's strokes off the box measured from its
    /// outline, and a key with no raster flag is hinted. The weight is 400
    /// whatever the face's own: an icon's stroke weight is its face.
    #[inline]
    pub(crate) const fn outline(tag: u32, face: u16, glyph: u16, px: u16, y_bin: u32) -> Self {
        Self([
            tag,
            (face as u32) << 16 | glyph as u32,
            (px as f32).to_bits(),
            (y_bin & 3) << Y_BIN_SHIFT
                | CacheKeyFlags::DISABLE_HINTING.bits() << FLAGS_SHIFT
                | (fontdb::Weight::NORMAL.0 as u32) << WEIGHT_SHIFT,
        ])
    }

    /// This key with its face named again: the face at `face` in the table
    /// of the library tagged `tag`. [`Self::of`] with the same cosmic-text
    /// key gives the same words.
    #[inline]
    #[must_use]
    pub(crate) const fn placed(self, tag: u32, face: u16) -> Self {
        let [_, glyph, size, rest] = self.0;
        Self([tag, (face as u32) << 16 | (glyph & 0xffff), size, rest])
    }

    /// This key at `weight`: [`Self::of`] of the cosmic-text key with that
    /// weight gives the same words.
    #[inline]
    #[must_use]
    pub(crate) const fn weighted(self, weight: fontdb::Weight) -> Self {
        let [tag, glyph, size, rest] = self.0;
        let low = rest & ((1 << WEIGHT_SHIFT) - 1);
        Self([tag, glyph, size, low | (weight.0 as u32) << WEIGHT_SHIFT])
    }

    /// The key's words, which [`Self::from_bits`] takes back.
    #[must_use]
    pub const fn to_bits(self) -> [u32; 4] {
        self.0
    }

    /// The key `words` hold, or `None` for words no key has: tag 0, the
    /// face index no table reaches, a raster flag cosmic-text does not
    /// define, or a size that is not a positive finite number. Whether
    /// the face index is in its table is checked where a face table is
    /// ([`crate::RasterFaces::rasterize`]).
    #[must_use]
    pub fn from_bits(words: [u32; 4]) -> Option<Self> {
        let size = f32::from_bits(words[2]);
        let flags = (words[3] & FLAGS_MASK) >> FLAGS_SHIFT;
        let known = CacheKeyFlags::all().bits();
        let face = (words[1] >> 16) as u16;
        (words[0] != 0 && face != NO_FACE && flags & !known == 0 && size.is_finite() && size > 0.0)
            .then_some(Self(words))
    }

    /// The tag of the font library whose face table the face index is in.
    #[must_use]
    pub const fn library_tag(self) -> u32 {
        self.0[0]
    }

    /// The face's index in its library's face table.
    #[must_use]
    pub const fn face_index(self) -> u16 {
        (self.0[1] >> 16) as u16
    }

    /// The glyph's id in its face.
    #[must_use]
    pub const fn glyph_id(self) -> u16 {
        self.0[1] as u16
    }

    /// The size it is rastered at, in device pixels.
    #[must_use]
    pub const fn font_size(self) -> f32 {
        f32::from_bits(self.0[2])
    }

    /// The weight it is drawn at: its face's own for a face with no `wght`
    /// axis, whatever weight was asked; for a variable face, the asked
    /// weight clamped to its `wght` axis, rounded outward to a whole weight
    /// (past a fractional axis end it can read up to 1 beyond the axis).
    /// An icon's key ([`crate::FontLibrary::icon`]) says 400 in every face.
    #[must_use]
    pub const fn weight(self) -> u16 {
        (self.0[3] >> WEIGHT_SHIFT) as u16
    }

    /// The x subpixel bin it is rastered at: 0 to 3, a quarter pixel each
    /// ([`kui_types::subpixel_split`]).
    #[must_use]
    pub const fn x_bin(self) -> u32 {
        (self.0[3] >> X_BIN_SHIFT) & 3
    }

    /// The y subpixel bin, quarter pixels up: always 0 for a shaped glyph,
    /// whose y is a whole pixel before binning; for an icon, where its
    /// baseline falls between pixels ([`crate::FontLibrary::icon`]).
    #[must_use]
    pub const fn y_bin(self) -> u32 {
        (self.0[3] >> Y_BIN_SHIFT) & 3
    }

    /// Its variant: 0, the coverage a shape gives; an atlas may mark
    /// others (bits 12-15, which this crate never sets).
    #[must_use]
    pub const fn variant(self) -> u32 {
        (self.0[3] & VARIANT_MASK) >> VARIANT_SHIFT
    }

    /// The same key with variant `variant`, of which the low 4 bits are
    /// kept.
    #[must_use]
    pub const fn with_variant(mut self, variant: u32) -> Self {
        self.0[3] = self.0[3] & !VARIANT_MASK | (variant & 0xf) << VARIANT_SHIFT;
        self
    }

    /// Its raster flags.
    pub(crate) const fn flags(self) -> CacheKeyFlags {
        CacheKeyFlags::from_bits_truncate((self.0[3] & FLAGS_MASK) >> FLAGS_SHIFT)
    }

    /// The same key with `flags` as its raster flags.
    #[cfg(test)]
    pub(crate) const fn with_flags(mut self, flags: CacheKeyFlags) -> Self {
        self.0[3] = self.0[3] & !FLAGS_MASK | flags.bits() << FLAGS_SHIFT;
        self
    }

    /// cosmic-text's key for the glyph, in the face whose font-database id
    /// is `id` (the face at [`Self::face_index`] in its library's table).
    pub(crate) const fn cache_key(self, id: fontdb::ID) -> CacheKey {
        CacheKey {
            font_id: id,
            glyph_id: self.glyph_id(),
            font_size_bits: self.0[2],
            x_bin: bin(self.x_bin()),
            y_bin: bin(self.y_bin()),
            font_weight: fontdb::Weight(self.weight()),
            flags: self.flags(),
        }
    }
}

/// The bin `bits` (0 to 3) names.
const fn bin(bits: u32) -> SubpixelBin {
    match bits {
        0 => SubpixelBin::Zero,
        1 => SubpixelBin::One,
        2 => SubpixelBin::Two,
        _ => SubpixelBin::Three,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosmic(font_id: fontdb::ID) -> CacheKey {
        CacheKey {
            font_id,
            glyph_id: 0xbeef,
            font_size_bits: 13.5_f32.to_bits(),
            x_bin: SubpixelBin::Three,
            y_bin: SubpixelBin::Two,
            font_weight: fontdb::Weight(0xfedc),
            flags: CacheKeyFlags::all(),
        }
    }

    /// Every field takes its widest value and comes back, in its own bits.
    #[test]
    fn every_field_round_trips_at_its_bounds() {
        let id = fontdb::ID::dummy();
        let key = GlyphKey::of(u32::MAX, 0xfffe, &cosmic(id));
        assert_eq!(
            key.to_bits(),
            [
                u32::MAX,
                0xfffe_beef,
                13.5_f32.to_bits(),
                0xfedc_0000 | 0x7 << 4 | 2 << 2 | 3
            ]
        );
        assert_eq!(GlyphKey::from_bits(key.to_bits()), Some(key));
        assert_eq!(
            (key.library_tag(), key.face_index(), key.glyph_id()),
            (u32::MAX, 0xfffe, 0xbeef)
        );
        assert_eq!((key.font_size(), key.weight()), (13.5, 0xfedc));
        assert_eq!((key.x_bin(), key.y_bin(), key.variant()), (3, 2, 0));
        assert_eq!(key.flags(), CacheKeyFlags::all());
        assert_eq!(key.cache_key(id), cosmic(id));
        let marked = key.with_variant(0x1f);
        assert_eq!(marked.variant(), 0xf);
        assert_eq!(marked.with_variant(0), key);
        assert_eq!(GlyphKey::from_bits(marked.to_bits()), Some(marked));
    }

    /// An icon's key is coverage on a whole x pixel, unhinted, at weight
    /// 400, and its words come back.
    #[test]
    fn icon_key_unhinted() {
        let key = GlyphKey::outline(7, 0xfffe, 0xbeef, 24, 3);
        assert_eq!(key.flags(), CacheKeyFlags::DISABLE_HINTING);
        assert_eq!((key.x_bin(), key.y_bin(), key.variant()), (0, 3, 0));
        assert_eq!((key.library_tag(), key.face_index()), (7, 0xfffe));
        assert_eq!((key.glyph_id(), key.font_size()), (0xbeef, 24.0));
        assert_eq!(key.weight(), 400);
        assert_eq!(GlyphKey::from_bits(key.to_bits()), Some(key));
        // Control: a small key with no flag is one cosmic-text hints.
        let plain = key.with_flags(CacheKeyFlags::empty());
        assert_ne!(plain, key);
    }

    /// Words no key has are refused: tag 0, the face index no table
    /// reaches, an undefined flag, a size that is not a positive finite
    /// number.
    #[test]
    fn words_no_key_has_are_refused() {
        let good = GlyphKey::of(7, 3, &cosmic(fontdb::ID::dummy())).to_bits();
        let mut bad = Vec::new();
        bad.push([0, good[1], good[2], good[3]]);
        bad.push([good[0], u32::from(NO_FACE) << 16 | 5, good[2], good[3]]);
        bad.push([good[0], good[1], good[2], good[3] | 0x8 << 4]);
        for size in [0.0, -1.0, f32::NAN, f32::INFINITY, -0.0] {
            bad.push([good[0], good[1], f32::to_bits(size), good[3]]);
        }
        for words in bad {
            assert_eq!(GlyphKey::from_bits(words), None, "{words:x?}");
        }
        assert!(GlyphKey::from_bits(good).is_some());
    }

    /// `kui_types::subpixel_split`, the rule a draw re-derives a glyph's
    /// pixel by, is cosmic-text's, which chose the bin in the key: at
    /// every quarter edge and a float either side of it, both signs, near
    /// 0 and past a million pixels, and at scattered floats below 2^29.
    #[test]
    fn the_exported_subpixel_rule_is_cosmic_text_s() {
        let mut xs = vec![0.0_f32, -0.0];
        for whole in [
            0.0_f32,
            1.0,
            2.0,
            7.0,
            255.0,
            4096.0,
            1_048_576.0,
            2_097_152.0,
        ] {
            for quarter in 0..8 {
                let x = whole + quarter as f32 * 0.125;
                for x in [x, -x] {
                    xs.extend([x.next_down(), x, x.next_up()]);
                }
            }
        }
        for step in -40_000..=40_000 {
            xs.push(step as f32 / 997.0);
        }
        // Scattered floats: a fixed LCG over the bits below 2^29.
        let mut bits: u32 = 0x9e37_79b9;
        let below = 2.0_f32.powi(29).to_bits();
        for _ in 0..200_000 {
            bits = bits.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let magnitude = f32::from_bits((bits & 0x7fff_ffff) % below);
            xs.push(if bits & 1 == 0 { magnitude } else { -magnitude });
        }
        for x in xs {
            let (whole, bin) = SubpixelBin::new(x);
            assert_eq!(
                kui_types::subpixel_split(x),
                (whole, bin as u32),
                "{x} ({:#x})",
                x.to_bits()
            );
        }
        assert_eq!(kui_types::SUBPIXEL_BINS, 4, "cosmic-text's four bins");
    }

    /// A key named again ([`GlyphKey::placed`]) or put at a new weight
    /// ([`GlyphKey::weighted`]) holds the words [`GlyphKey::of`] gives
    /// cosmic-text's key with that face or weight, over every bin, every
    /// raster flag and the weights' ends; a weight leaves the variant as
    /// it was (F-966: a glyph's kept key is patched this way).
    #[test]
    fn a_patched_key_is_the_key_of_its_patched_glyph() {
        let bins = [
            SubpixelBin::Zero,
            SubpixelBin::One,
            SubpixelBin::Two,
            SubpixelBin::Three,
        ];
        let flags = (0..8)
            .map(|bit| CacheKeyFlags::from_bits_truncate(1 << bit))
            .chain([CacheKeyFlags::empty(), CacheKeyFlags::all()]);
        let mut checked = 0;
        for flags in flags {
            for (x_bin, y_bin) in bins.into_iter().zip(bins.into_iter().rev()) {
                let key = CacheKey {
                    x_bin,
                    y_bin,
                    flags,
                    font_weight: fontdb::Weight(400),
                    ..cosmic(fontdb::ID::dummy())
                };
                for (tag, face) in [(1, 0), (7, 3), (u32::MAX, 0xfffe)] {
                    let named = GlyphKey::of(0, NO_FACE, &key).placed(tag, face);
                    assert_eq!(named, GlyphKey::of(tag, face, &key), "{key:?}");
                    for weight in [1, 400, 700, 1000, u16::MAX] {
                        let weight = fontdb::Weight(weight);
                        let at = CacheKey {
                            font_weight: weight,
                            ..key
                        };
                        assert_eq!(named.weighted(weight), GlyphKey::of(tag, face, &at));
                        assert_eq!(
                            named.with_variant(5).weighted(weight),
                            GlyphKey::of(tag, face, &at).with_variant(5),
                            "the variant kept"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 10 * 4 * 3 * 5, "anchor");
    }
}
