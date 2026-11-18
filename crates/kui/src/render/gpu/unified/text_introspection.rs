//! The glyph bitmaps a text primitive draws, placed where the unified
//! renderer draws them. kui-test's CPU oracle composites them in place of
//! glyph quads.
//!
//! The placement is `tessellate_text`'s: the same shaping, the same run
//! origin (`UnifiedRenderer::compute_glyph_run_origin`) and the same
//! bearings. `placed_text_glyphs_match_the_tessellated_glyph_quads` holds
//! the two together.

use std::sync::{Arc, Mutex};

use crate::render::TextPrimitive;
use crate::style::Color;
use crate::text::PhysicalGlyph as _;
use crate::text::{GlyphRasterCache, RasterizedGlyph, TextSystem};

use super::UnifiedRenderer;

/// One glyph's bitmap, at the physical pixel its first texel covers.
#[derive(Clone, Debug)]
pub struct PlacedGlyphImage {
    /// Physical x of the bitmap's first column.
    pub left: i32,
    /// Physical y of the bitmap's first row.
    pub top: i32,
    /// The bitmap. A monochrome glyph holds one coverage byte per pixel,
    /// row by row; a colour glyph (`is_color`) holds four.
    pub raster: Arc<RasterizedGlyph>,
}

/// The colour `text` is drawn in, and its glyph bitmaps where the unified
/// renderer draws them.
///
/// The bitmaps are at `scale_factor` physical pixels to the logical one,
/// each where the renderer puts that glyph's quad. A glyph with an empty
/// bitmap (a space) is left out, as the renderer leaves it out.
///
/// It shapes and rasterises afresh and caches nothing.
pub fn placed_text_glyphs(
    text_system: &Mutex<TextSystem>,
    text: &TextPrimitive,
    scale_factor: f32,
) -> (Color, Vec<PlacedGlyphImage>) {
    let color = text.style.color;
    if text.content.is_empty() {
        return (color, Vec::new());
    }
    // The same get-or-shape path `shaped_text_for` takes, on a one-entry
    // cache of its own: the shape tessellation draws, shaped afresh on
    // every call.
    let effective_scale = text.transform.scale_factor() * scale_factor;
    let shaped = crate::text::shape_cached(
        text_system,
        &crate::text::ShapedTextCache::with_capacity(1),
        &text.content,
        &text.style,
        text.max_width,
        effective_scale,
    );
    let (base_x, base_y) = UnifiedRenderer::compute_glyph_run_origin(text, &shaped, scale_factor);
    let mut system = crate::text::lock_text_system(text_system);
    let rasters = GlyphRasterCache::new();
    let mut glyphs = Vec::new();
    for run in &shaped.glyph_runs {
        for glyph in &run.glyphs {
            let physical = glyph.physical((base_x, base_y + run.line_y));
            let Some(raster) =
                rasters.get_or_rasterize(system.cosmic_font_system_mut(), physical.cache_key)
            else {
                continue;
            };
            if raster.is_empty() {
                continue;
            }
            glyphs.push(PlacedGlyphImage {
                left: physical.x + raster.bearing_x,
                top: physical.y - raster.bearing_y,
                raster,
            });
        }
    }
    drop(system);
    (color, glyphs)
}
