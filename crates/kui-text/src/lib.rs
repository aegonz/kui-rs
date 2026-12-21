//! KUI's text engine.
//!
//! An owned [`TextEngine`] per thread, built from one [`FontLibrary`],
//! shapes with no lock in its API: font matching, shaping and line layout
//! through cosmic-text, a shape cache keyed by content, style and width,
//! caret stops and each shape's ink box. Its glyph keys are plain words
//! ([`GlyphKey`]), and a raster thread rasterizes them with a
//! [`RasterFaces`] of the library and a [`GlyphRasterizer`] of its own. The
//! `engine_api_gate` test fails when a public item names a lock. The
//! library is built on its own thread ([`FontLibraryBuilder::spawn`]), and
//! each engine prewarms the styles the app declares
//! ([`TextEngine::prewarm`]) before its first frame.
//!
//! A library also holds icon sets ([`FontLibraryBuilder::icon_sets`]):
//! outline faces whose glyphs are placed from a table
//! ([`FontLibrary::icon`]), never shaped, and which text never falls back
//! to.
//!
//! It must never depend on a KUI crate but `kui-types` (not the core,
//! kui-frame or the renderer), wgpu, winit or a window. The GPU side of
//! text (the glyph atlas, glyph uploads and text vertices) is the
//! renderer's, `kui-render`. The `kui` crate re-exports this crate whole as
//! `kui::text`. Its plain values (`Size`, `Rect`, `Color`) come from
//! `kui-types`, and so does the thread class its font-scan counter reads.
//! kui-core's `tests/dependency_gate.rs` checks the dependency rule and
//! holds this crate's direct dependencies to a reviewed list: a new one is
//! added there too.

#[cfg(test)]
mod basic_fallback;
mod buffer_cache;
mod builder;
mod color_glyph;
mod color_png;
#[cfg(test)]
mod counters;
mod decoration;
#[cfg(test)]
mod drawn_weight;
pub mod edit;
mod engine;
mod face_table;
#[cfg(test)]
mod fallback_walk;
mod family;
mod font_match_scans;
mod glyph_bounds;
mod glyph_key;
mod icons;
mod library;
mod line_face;
mod match_ledger;
#[cfg(test)]
mod nearest_weight;
mod numeric;
mod prewarm;
mod qos;
mod raster;
mod raster_faces;
pub mod resample;
mod separators;
mod shape_cache;
mod style;
#[cfg(feature = "testing")]
pub mod testing;
mod text_buffer;
mod text_key;

pub use buffer_cache::{GlyphRun, ShapedText};
pub use builder::{
    CURATED_FALLBACK_FAMILIES, CURATED_SYMBOL_FAMILIES, FONTS_THREAD, FontLibraryBuilder,
    LibraryBuild, PendingLibrary, SystemFonts,
};
#[cfg(test)]
pub(crate) use counters::{TextCounters, note_cut_search, note_shape, note_text_shaped};
pub use decoration::{
    DecorationDash, DecorationGeometry, DecorationKind, DecorationLine, DecorationMetrics,
    DecorationWeight, Stroke, UnderlinePieces, underline_pieces,
};
pub use engine::{Decorated, LineBox, NumericStatus, StyleId, TextEngine};
pub use family::FontFamily;
pub use font_match_scans::FontMatchScans;
pub use glyph_key::GlyphKey;
pub use icons::{IconGlyph, icon_em_px};
pub use library::{FamilyStatus, FontLibrary};
pub use numeric::{
    ALPHABET, FailClosed, GlyphPlace, MarkStatus, NUMERIC_CODES, NUMERIC_MARKS, NUMERIC_THREAD,
    NumericFace, ProofCost, ProofDigest, snap_places, snapped_pitch, snaps_digit_pitch,
};
pub use prewarm::{
    DeclaredStyles, FontSpec, PRINTABLE_ASCII, PrewarmReport, SHAPE_PLAN_CACHE_LIMIT, StylePrewarm,
};
pub use raster::{DecodeClock, FaceKey, GlyphRasterizer, RasterFont, RasterImage};
pub use raster_faces::{RasterError, RasterFaces};
pub use shape_cache::ShapeHandle;
pub use style::{
    FontStyle, FontWeight, ShapeAttrs, TextDecoration, TextOverflow, TextShaping, TextStyle,
};
pub(crate) use text_buffer::TextBuffer;
pub use text_key::MAX_EXACT_PX;
pub(crate) use text_key::TextKey;
