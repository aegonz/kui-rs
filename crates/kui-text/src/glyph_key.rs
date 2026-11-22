//! What names one rastered glyph outside this crate: [`GlyphKey`], the
//! owned form of cosmic-text's glyph cache key.
//!
//! The new core's paint turns a shape into glyph records: each glyph's
//! key (which atlas slot it draws from) and its whole-pixel position
//! relative to the text's top-left ([`crate::PositionedGlyph::locate`]).
//! A raster thread turns a key back into pixels
//! ([`crate::GlyphRasterizer::rasterize_key`], with the face
//! [`crate::RasterFonts::for_key`] finds). Neither side names a
//! cosmic-text type.

use cosmic_text::CacheKey;

use crate::FaceKey;

/// One glyph as the raster cache and an atlas slot know it.
///
/// It names the face, the glyph id, the pixel size, the subpixel bins and
/// the raster flags (synthesized italic, hinting). Equal keys raster to
/// equal pixels. Its fields are private: compare, hash and order it, and read its face
/// ([`Self::face`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GlyphKey(CacheKey);

impl GlyphKey {
    pub(crate) const fn new(key: CacheKey) -> Self {
        Self(key)
    }

    pub(crate) const fn cache_key(self) -> CacheKey {
        self.0
    }

    /// The face the glyph is drawn from.
    #[must_use]
    pub const fn face(self) -> FaceKey {
        FaceKey::of(&self.0)
    }

    /// The glyph's id in its face.
    #[must_use]
    pub const fn glyph_id(self) -> u16 {
        self.0.glyph_id
    }

    /// The pixel size it is rastered at.
    #[must_use]
    pub const fn font_size(self) -> f32 {
        f32::from_bits(self.0.font_size_bits)
    }
}
