//! Text rendering system using cosmic-text.
//!
//! The text engine (font loading, shaping, the shaped-text cache, text
//! measurement and the CPU glyph raster cache) lives in the `kui-text`
//! crate; this module re-exports its public API at the paths kui has
//! always used.
//!
//! The live render path is `TextSystem`, `ShapedTextCache` (shaped text
//! that layout, damage and render look up by `TextKey`), and
//! `GlyphRasterCache` (per-glyph bitmap cache, queried before swash
//! rasterization). The GPU atlas itself lives in
//! `render::gpu::unified_atlas::UnifiedAtlas`.

#[cfg(any(test, feature = "test-introspection"))]
pub(crate) use kui_text::internal::shape_once;
pub(crate) use kui_text::internal::{
    PhysicalPositionedGlyph, lock_text_system, physical, shape_cached,
};
pub use kui_text::{
    DefaultFontFamily, FontId, GlyphRasterCache, GlyphRun, PositionedGlyph, RasterCacheStats,
    RasterizedGlyph, ShapedText, ShapedTextCache, TextBuffer, TextCounters, TextKey, TextMeasurer,
    TextMetrics, TextSystem, WidthKey,
};

pub(crate) mod separators {
    //! The bidi paragraph separators the text engine guards before shaping.

    #[cfg(test)]
    pub(crate) use kui_text::internal::is_unsplit_paragraph_separator;
}

#[cfg(test)]
mod tests;
