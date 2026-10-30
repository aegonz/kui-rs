//! Text rendering system using cosmic-text.
//!
//! Provides font loading, text shaping, glyph rasterization, and the
//! CPU-side caches that feed the unified GPU renderer's atlas.
//!
//! The live render path is `TextSystem`, `ShapedTextCache` (shaped text
//! that layout, damage and render look up by `TextKey`), and
//! `GlyphRasterCache` (per-glyph bitmap cache, queried before swash
//! rasterization). The GPU atlas itself lives in
//! `render::gpu::unified_atlas::UnifiedAtlas`.

mod buffer_cache;
mod counters;
mod match_ledger;
mod measurer;
mod raster_cache;
pub(crate) mod separators;
mod shaped_text_cache;
mod system;

pub(crate) use buffer_cache::PhysicalPositionedGlyph;
pub use buffer_cache::{GlyphRun, PositionedGlyph, ShapedText};
pub use counters::TextCounters;
pub(crate) use counters::{lock_text_system, note_shape};
pub use measurer::{TextMeasurer, TextMetrics};
pub use raster_cache::{GlyphRasterCache, RasterCacheStats, RasterizedGlyph};
pub(crate) use shaped_text_cache::shape_cached;
pub use shaped_text_cache::{ShapedTextCache, TextKey, WidthKey};
pub use system::{FontId, TextBuffer, TextSystem};

/// Default font family for the application.
///
/// This is stored in the Environment and used by TextElement when
/// no explicit font family is set on the TextStyle.
#[derive(Debug, Clone)]
pub struct DefaultFontFamily(pub String);

impl DefaultFontFamily {
    /// Create a new default font family.
    pub fn new(family: impl Into<String>) -> Self {
        Self(family.into())
    }

    /// Get the font family name.
    pub fn name(&self) -> &str {
        &self.0
    }
}
