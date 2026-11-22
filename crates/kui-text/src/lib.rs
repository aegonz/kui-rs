//! KUI's text engine.
//!
//! It owns font loading and the font system, shaping and line layout
//! through cosmic-text, the shaped-text cache that layout, damage and the
//! renderer look text up in, text measurement, the CPU glyph raster cache,
//! and the text style those take.
//!
//! The old core's path is `TextSystem`, `ShapedTextCache` (shaped text
//! that layout, damage and render look up by `TextKey`), and
//! `GlyphRasterCache` (per-glyph bitmap cache, queried before swash
//! rasterization), shared behind a lock.
//!
//! The new core's path is an owned [`TextEngine`] per thread, built from
//! one [`FontLibrary`], with no lock in its API: it shapes and caches with
//! the same keys and rules. A raster thread rasterizes from the faces an
//! engine hands over ([`RasterFonts`]) with a [`GlyphRasterizer`] of its
//! own. The `engine_api_gate` test fails when a public item outside
//! `internal` names a lock, apart from the old core's allowlisted ones.
//! The library is built on its own thread ([`FontLibraryBuilder::spawn`]),
//! and each engine prewarms the styles the app declares
//! ([`TextEngine::prewarm`]) before its first frame.
//!
//! It must never depend on a KUI crate but `kui-types` (not the core,
//! kui-frame or the renderer), wgpu, winit or a window. The GPU side of
//! text (the glyph atlas, glyph uploads and text vertices) is the
//! renderer's, `kui-render`, which draws no glyphs yet, and no crate
//! re-exports this crate's API. Its plain values (`Size`, `Rect`, `Color`)
//! come from `kui-types`, and so does the thread class its font-scan
//! counter reads. kui-core's `tests/dependency_gate.rs` checks the
//! dependency rule and holds this crate's direct dependencies to a reviewed
//! list: a new one is added there too.

mod buffer_cache;
mod builder;
mod counters;
mod engine;
mod family;
mod font_match_scans;
mod glyph_key;
mod library;
mod match_ledger;
mod measurer;
mod numeric;
#[cfg(feature = "incremental-oracle")]
mod oracle;
mod prewarm;
mod qos;
mod raster;
mod raster_cache;
mod separators;
mod shaped_text_cache;
mod style;
mod system;
#[cfg(feature = "testing")]
pub mod testing;

pub use buffer_cache::{GlyphRun, PositionedGlyph, ShapedText};
pub use builder::{
    CURATED_FALLBACK_FAMILIES, CURATED_SYMBOL_FAMILIES, FONTS_THREAD, FontLibraryBuilder,
    LibraryBuild, PendingLibrary, SystemFonts,
};
pub use counters::TextCounters;
pub(crate) use counters::note_shape;
pub use engine::{StyleId, TextEngine};
pub use family::FontFamily;
pub use font_match_scans::FontMatchScans;
pub use glyph_key::GlyphKey;
pub use library::{FamilyStatus, FontLibrary};
pub use measurer::{TextMeasurer, TextMetrics};
pub use numeric::{
    ALPHABET, FailClosed, GlyphPlace, NUMERIC_THREAD, NumericFace, NumericKey, ProofCost,
    ProofDigest,
};
pub use prewarm::{FontSpec, PrewarmReport, SHAPE_PLAN_CACHE_LIMIT, StylePrewarm};
pub use raster::{FaceKey, GlyphRasterizer, RasterFont, RasterFonts, RasterImage};
pub use raster_cache::{GlyphRasterCache, RasterCacheStats, RasterizedGlyph};
pub(crate) use shaped_text_cache::shape_cached;
pub use shaped_text_cache::{ShapedTextCache, TextKey, WidthKey};
pub use style::{
    FontStyle, FontWeight, ShapeAttrs, TextDecoration, TextOverflow, TextShaping, TextStyle,
};
pub use system::{FontId, TextBuffer, TextSystem};

/// Default font family for the application.
///
/// This is stored in the Environment and used by TextElement when
/// no explicit font family is set on the TextStyle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultFontFamily(pub FontFamily);

impl DefaultFontFamily {
    /// Create a new default font family.
    pub fn new(family: impl Into<FontFamily>) -> Self {
        Self(family.into())
    }

    /// The font family.
    pub const fn family(&self) -> FontFamily {
        self.0
    }

    /// Get the font family name.
    pub fn name(&self) -> &'static str {
        self.0.name()
    }
}

/// Items `kui` needs across the crate boundary: its renderer, its metrics
/// collector and its incremental oracle. Not part of the stable API: they
/// may change or go without notice. `kui`'s `internal_seam_gate` test fails
/// when any other crate names this module.
#[doc(hidden)]
pub mod internal {
    pub use crate::buffer_cache::PhysicalPositionedGlyph;
    pub use crate::counters::lock_text_system;
    #[cfg(feature = "metrics")]
    pub use crate::counters::{FRAME_TEXT_COUNTERS, FrameTextCounters};
    pub use crate::separators::is_unsplit_paragraph_separator;

    /// The incremental oracle's switches for the shaped-text cache.
    #[cfg(feature = "incremental-oracle")]
    pub mod oracle {
        pub use crate::oracle::*;
    }

    /// The get-or-shape path of layout, damage, atlas preparation and
    /// tessellation, through `measurer`'s system and that system's own
    /// shaped-text cache, so the two cannot be mismatched.
    #[inline]
    pub fn shape_cached(
        measurer: &crate::TextMeasurer,
        content: &str,
        style: &crate::TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> std::sync::Arc<crate::ShapedText> {
        measurer.shape(content, style, max_width, scale)
    }

    /// The same get-or-shape path on a one-entry cache of its own: the
    /// text is shaped afresh on every call and nothing is kept.
    pub fn shape_once(
        system: &std::sync::Mutex<crate::TextSystem>,
        content: &str,
        style: &crate::TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> std::sync::Arc<crate::ShapedText> {
        crate::shape_cached(
            system,
            &crate::ShapedTextCache::with_capacity(1),
            content,
            style,
            max_width,
            scale,
        )
    }

    /// A shaped glyph resolved, for kui's renderer, to a physical pixel
    /// position for a final run origin and its raster cache key.
    #[inline]
    #[must_use]
    pub fn physical(glyph: &crate::PositionedGlyph, offset: (f32, f32)) -> PhysicalPositionedGlyph {
        glyph.physical(offset)
    }
}
