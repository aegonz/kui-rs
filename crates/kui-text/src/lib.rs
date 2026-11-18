//! KUI's text engine.
//!
//! It owns font loading and the font system, shaping and line layout
//! through cosmic-text, the shaped-text cache that layout, damage and the
//! renderer look text up in, text measurement, the CPU glyph raster cache,
//! and the text style those take.
//!
//! The live path is `TextSystem`, `ShapedTextCache` (shaped text that
//! layout, damage and render look up by `TextKey`), and `GlyphRasterCache`
//! (per-glyph bitmap cache, queried before swash rasterization).
//!
//! It must never depend on `kui`, the view tree, the renderer, wgpu, winit
//! or a window. The GPU glyph atlas, glyph uploads, text vertices and the
//! text views stay in `kui`, which re-exports this crate's public API under
//! `kui::text` and `kui::style`. Its plain values (`Size`, `Rect`, `Color`)
//! come from `kui-types`, and the thread class its font-scan counter reads
//! from `kui-frame`.

mod buffer_cache;
mod counters;
mod font_match_scans;
mod match_ledger;
mod measurer;
#[cfg(feature = "incremental-oracle")]
mod oracle;
mod raster_cache;
mod separators;
mod shaped_text_cache;
mod style;
mod system;

pub use buffer_cache::{GlyphRun, PositionedGlyph, ShapedText};
pub use counters::TextCounters;
pub(crate) use counters::note_shape;
pub use font_match_scans::FontMatchScans;
pub use measurer::{TextMeasurer, TextMetrics};
pub use raster_cache::{GlyphRasterCache, RasterCacheStats, RasterizedGlyph};
pub(crate) use shaped_text_cache::shape_cached;
pub use shaped_text_cache::{ShapedTextCache, TextKey, WidthKey};
pub use style::{FontStyle, FontWeight, TextDecoration, TextOverflow, TextShaping, TextStyle};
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

/// Items `kui` needs across the crate boundary: its renderer, its metrics
/// collector and its incremental oracle. Not part of the stable API: they
/// may change or go without notice.
#[doc(hidden)]
pub mod internal {
    pub use crate::buffer_cache::PhysicalPositionedGlyph;
    pub use crate::counters::lock_text_system;
    #[cfg(feature = "metrics")]
    pub use crate::counters::{FRAME_TEXT_COUNTERS, FrameTextCounters};
    pub use crate::font_match_scans::note_font_match_scan;
    pub use crate::separators::is_unsplit_paragraph_separator;
    pub use crate::shaped_text_cache::shape_cached;

    /// The incremental oracle's switches for the shaped-text cache.
    #[cfg(feature = "incremental-oracle")]
    pub mod oracle {
        pub use crate::oracle::*;
    }

    /// [`PositionedGlyph::physical`](crate::PositionedGlyph) for kui's
    /// renderer: the glyph resolved to a physical pixel position and its
    /// raster cache key.
    pub trait PhysicalGlyph {
        /// Convert this shaped glyph into a physical glyph for a final run
        /// origin.
        fn physical(&self, offset: (f32, f32)) -> PhysicalPositionedGlyph;
    }

    impl PhysicalGlyph for crate::PositionedGlyph {
        #[inline]
        fn physical(&self, offset: (f32, f32)) -> PhysicalPositionedGlyph {
            crate::PositionedGlyph::physical(self, offset)
        }
    }
}
