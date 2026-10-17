//! Text rendering system using cosmic-text.
//!
//! Provides font loading, text shaping, glyph rasterization, and the
//! CPU-side caches that feed the unified GPU renderer's atlas.
//!
//! The live render path is `TextSystem`, `TextBufferCache` (shaped text),
//! and `GlyphRasterCache` (per-glyph bitmap cache, queried before swash
//! rasterization). The GPU atlas itself lives in
//! `render::gpu::unified_atlas::UnifiedAtlas`.

mod buffer_cache;
mod counters;
mod measurer;
mod raster_cache;
pub(crate) mod separators;
pub mod shape_cache;
mod system;

pub(crate) use buffer_cache::PhysicalPositionedGlyph;
pub use buffer_cache::{CacheStats, GlyphRun, PositionedGlyph, ShapedText, TextBufferCache};
pub use counters::TextCounters;
pub(crate) use counters::{lock_text_system, note_shape};
pub use measurer::{TextMeasurer, TextMetrics};
pub use raster_cache::{GlyphRasterCache, RasterCacheStats, RasterizedGlyph};
pub use shape_cache::{ShapeCache, ShapeKey};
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
