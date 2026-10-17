//! Text and image atlas preparation: glyph caching, atlas upload, and ahead-of-frame collection.

//! Unified tessellation-based GPU renderer.
//!
//! This renderer converts all primitives (rectangles, circles, lines, text) into
//! triangles with a unified vertex format, then renders them in ordered scissor
//! batches. This fixes z-ordering issues between different primitive types that
//! occur with the multi-pipeline approach while keeping clipping on the GPU
//! scissor path instead of in the fragment shader.
//!
//! # Architecture
//!
//! ```text
//! Primitives → Tessellation → Unified Vertex Buffer → Ordered Scissor Batches
//! ```
//!
//! All geometry uses the same shader and samples from a unified texture atlas:
//! - Solid colors: UV points to white pixel region
//! - Text glyphs: UV points to rasterized glyph in atlas

use std::sync::Arc;

use cosmic_text::CacheKey;
use rustc_hash::FxHashSet;

use crate::layout::{Rect, Size};
use crate::text::{ShapedText, TextBufferCache};

use super::super::unified_atlas::AtlasImage;
use crate::render::{Primitive, PrimitiveSource, TextPrimitive};

use super::support::FrameGlyph;
use super::{TextRasterizationPolicy, UnifiedRenderer, scaled_text_style_and_width};

impl UnifiedRenderer {
    pub(super) fn prepare_text_atlas_source<S: PrimitiveSource + ?Sized>(
        &mut self,
        source: &S,
        scale_factor: f32,
    ) {
        let mut glyphs = Vec::new();
        let mut seen = FxHashSet::default();
        self.collect_text_glyphs_from_source(source, scale_factor, &mut seen, &mut glyphs);

        if glyphs.is_empty() {
            return;
        }

        let mut needs_rebuild = false;
        for glyph in &glyphs {
            if self.atlas.get(&glyph.key).is_some() {
                continue;
            }

            if self.atlas.insert(glyph.as_atlas_glyph()).is_none() {
                needs_rebuild = true;
                break;
            }
        }

        if needs_rebuild {
            // Try a defragmenting reinsertion first — same live set, but sorted
            // by height-descending so each opened row fits more glyphs. Falls
            // back to `rebuild_with_glyphs` only when defrag still couldn't
            // place every glyph (the live set genuinely exceeds atlas
            // capacity).
            let all_inserted = self
                .atlas
                .defragment_with_glyphs(glyphs.iter().map(FrameGlyph::as_atlas_glyph));
            if !all_inserted {
                let after_rebuild = self
                    .atlas
                    .rebuild_with_glyphs(glyphs.iter().map(FrameGlyph::as_atlas_glyph));
                if !after_rebuild {
                    tracing::warn!(
                        glyph_count = glyphs.len(),
                        "live glyph set exceeded the unified atlas capacity"
                    );
                }
            }
        } else if self.atlas.should_defragment() {
            // No rebuild was forced, but the atlas has accumulated internal
            // waste. A defrag pass — same live set, height-sorted — reclaims
            // it without dropping any cache entries.
            let _ = self
                .atlas
                .defragment_with_glyphs(glyphs.iter().map(FrameGlyph::as_atlas_glyph));
        }
    }

    pub(super) fn collect_text_glyphs_from_source<S: PrimitiveSource + ?Sized>(
        &mut self,
        source: &S,
        scale_factor: f32,
        seen: &mut FxHashSet<CacheKey>,
        glyphs: &mut Vec<FrameGlyph>,
    ) {
        source.visit_primitives(&mut |primitive| {
            self.collect_text_glyphs_from_primitive(primitive, scale_factor, seen, glyphs);
        });
    }

    pub(super) fn collect_text_glyphs(
        &mut self,
        primitives: &[Primitive],
        scale_factor: f32,
        seen: &mut FxHashSet<CacheKey>,
        glyphs: &mut Vec<FrameGlyph>,
    ) {
        for primitive in primitives {
            self.collect_text_glyphs_from_primitive(primitive, scale_factor, seen, glyphs);
        }
    }

    pub(super) fn prepare_image_atlas_source<S: PrimitiveSource + ?Sized>(
        &mut self,
        source: &S,
        scale_factor: f32,
    ) {
        let mut seen = FxHashSet::default();
        source.visit_primitives(&mut |primitive| {
            self.prepare_image_atlas_primitive(primitive, scale_factor, &mut seen);
        });
    }

    fn collect_text_glyphs_from_primitive(
        &mut self,
        primitive: &Primitive,
        scale_factor: f32,
        seen: &mut FxHashSet<CacheKey>,
        glyphs: &mut Vec<FrameGlyph>,
    ) {
        match primitive {
            Primitive::Text(text) => {
                self.collect_text_primitive_glyphs(text, scale_factor, seen, glyphs);
            }
            Primitive::Group(group) => {
                self.collect_text_glyphs(&group.primitives, scale_factor, seen, glyphs);
            }
            Primitive::Rect(_)
            | Primitive::Circle(_)
            | Primitive::Line(_)
            | Primitive::Path(_)
            | Primitive::Image(_)
            | Primitive::StaticGraphic(_)
            | Primitive::Shadow(_)
            | Primitive::BackdropBlur(_)
            | Primitive::Shader(_) => {}
        }
    }

    fn prepare_image_atlas_primitive(
        &mut self,
        primitive: &Primitive,
        scale_factor: f32,
        seen: &mut FxHashSet<u64>,
    ) {
        match primitive {
            Primitive::Image(image) => {
                let variant = image.document.select_variant(scale_factor);
                if !seen.insert(variant.id()) || self.atlas.get_image(variant.id()).is_some() {
                    return;
                }
                if self
                    .atlas
                    .insert_image(AtlasImage {
                        key: variant.id(),
                        width: variant.width(),
                        height: variant.height(),
                        data: variant.rgba8(),
                    })
                    .is_none()
                {
                    tracing::warn!(
                        width = variant.width(),
                        height = variant.height(),
                        "image could not fit in the unified atlas"
                    );
                }
            }
            Primitive::Group(group) => {
                for primitive in &group.primitives {
                    self.prepare_image_atlas_primitive(primitive, scale_factor, seen);
                }
            }
            Primitive::Rect(_)
            | Primitive::Circle(_)
            | Primitive::Line(_)
            | Primitive::Text(_)
            | Primitive::Path(_)
            | Primitive::StaticGraphic(_)
            | Primitive::Shadow(_)
            | Primitive::BackdropBlur(_)
            | Primitive::Shader(_) => {}
        }
    }

    pub(super) fn collect_text_primitive_glyphs(
        &mut self,
        text: &TextPrimitive,
        scale_factor: f32,
        seen: &mut FxHashSet<CacheKey>,
        glyphs: &mut Vec<FrameGlyph>,
    ) {
        if text.content.is_empty() {
            return;
        }

        let (scaled_style, scaled_max_width) = scaled_text_style_and_width(text, scale_factor);
        let cache_key = TextBufferCache::compute_key(
            &text.content,
            &scaled_style,
            scaled_max_width,
            self.font_db_version,
        );

        let shaped_text = if let Some(cached) = self.text_buffer_cache.get(cache_key) {
            cached
        } else {
            let mut text_system = crate::text::lock_text_system(&self.text_system);
            let buffer = text_system.create_buffer(&text.content, &scaled_style, scaled_max_width);
            drop(text_system);
            let shaped = Arc::new(ShapedText::from_buffer(&buffer));
            self.text_buffer_cache.insert(cache_key, shaped.clone());
            shaped
        };

        let logical_text_size = if scale_factor > 0.0 {
            Size::new(
                shaped_text.size.width / scale_factor,
                shaped_text.size.height / scale_factor,
            )
        } else {
            shaped_text.size
        };
        let bounds = text.layout_bounds_for_size(logical_text_size);
        let scaled_bounds = Rect::from_xywh(
            bounds.origin.x * scale_factor,
            bounds.origin.y * scale_factor,
            bounds.size.width * scale_factor,
            bounds.size.height * scale_factor,
        );
        let origin =
            Self::position_shaped_text_in_bounds(&shaped_text, scaled_bounds, scaled_style.align);
        let (base_x, base_y) =
            TextRasterizationPolicy::for_scale_factor(scale_factor).place_origin(origin);

        let mut text_system = crate::text::lock_text_system(&self.text_system);
        for run in &shaped_text.glyph_runs {
            for glyph in &run.glyphs {
                let physical = glyph.physical((base_x, base_y + run.line_y));
                if !seen.insert(physical.cache_key) {
                    continue;
                }

                let Some(rasterized) = self
                    .raster_cache
                    .get_or_rasterize(text_system.cosmic_font_system_mut(), physical.cache_key)
                else {
                    continue;
                };

                if rasterized.is_empty() {
                    continue;
                }

                glyphs.push(FrameGlyph::from_rasterized(physical.cache_key, &rasterized));
            }
        }
    }
}
