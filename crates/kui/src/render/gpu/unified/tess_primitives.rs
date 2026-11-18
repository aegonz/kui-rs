//! Primitive- and text-level tessellation.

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

use crate::layout::{Rect, Size};
use crate::text::PhysicalGlyph as _;
use crate::text::ShapedText;

use super::super::tessellation::color_to_linear;
use super::super::types::{LineAAVertex, PathAAVertex, RoundedRectVertex, UnifiedVertex};
use super::super::unified_atlas::AtlasImage;
use crate::metrics::metrics;
use crate::render::{ImagePrimitive, Primitive, TextPrimitive};

use super::support::{DrawBatch, FrameGlyph, GeometryPipeline};
use super::{TextRasterizationPolicy, UnifiedRenderer, clamp_image_source_rect};

impl UnifiedRenderer {
    /// Tessellate primitives into the vertex/index buffers for a blur scratch
    /// pass, recording draw batches so mixed unified/SDF children preserve
    /// primitive order in the offscreen pass.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_primitives_scratch(
        &mut self,
        primitives: &[Primitive],
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        viewport: Size,
        vertices: &mut Vec<UnifiedVertex>,
        rounded_rect_vertices: &mut Vec<RoundedRectVertex>,
        line_aa_vertices: &mut Vec<LineAAVertex>,
        path_aa_vertices: &mut Vec<PathAAVertex>,
        indices: &mut Vec<u32>,
        batches: &mut Vec<DrawBatch>,
    ) {
        for primitive in primitives {
            if let Primitive::Group(group) = primitive {
                self.tessellate_primitives_scratch(
                    &group.primitives,
                    white_uv,
                    scale_factor,
                    clip_rect,
                    viewport,
                    vertices,
                    rounded_rect_vertices,
                    line_aa_vertices,
                    path_aa_vertices,
                    indices,
                    batches,
                );
            } else {
                self.tessellate_primitive_and_push_batch(
                    primitive,
                    white_uv,
                    scale_factor,
                    clip_rect,
                    viewport,
                    vertices,
                    rounded_rect_vertices,
                    line_aa_vertices,
                    path_aa_vertices,
                    indices,
                    batches,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_primitive_and_push_batch(
        &mut self,
        primitive: &Primitive,
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        viewport: Size,
        vertices: &mut Vec<UnifiedVertex>,
        rounded_rect_vertices: &mut Vec<RoundedRectVertex>,
        line_aa_vertices: &mut Vec<LineAAVertex>,
        path_aa_vertices: &mut Vec<PathAAVertex>,
        indices: &mut Vec<u32>,
        batches: &mut Vec<DrawBatch>,
    ) {
        // Phase C.1.3.5 follow-up: pipeline classification is now
        // sourced exclusively from `batch_sort::pipeline_for`. The
        // earlier buffer-inspection logic (capture pre-state of every
        // scratch buffer, tessellate, see which one grew) was the
        // legacy main-pass classifier; it drifted from the v2
        // dispatcher's `pipeline_for` (which Phase B encoded
        // separately) and silently mis-rendered text — the legacy
        // path tessellated text into the unified buffer and read
        // back "Unified", while the v2 dispatcher classified text as
        // LineAA and bound the wrong pipeline. A single source of
        // truth in `pipeline_for` makes the drift impossible.
        //
        // `pipeline_for` is panicking for `Primitive::Group(_)` and
        // returns `Backdrop` / `Shader` tiers that don't map to a
        // geometry pipeline; callers are responsible for routing
        // those primitives via `tessellate_group_primitive` /
        // `tessellate_backdrop_blur` / `tessellate_shader_paint`
        // BEFORE reaching this function (see `tess_dispatch.rs`'s
        // `tessellate_one_primitive` match arms). The `None` arm of
        // `from_tier` is a defensive no-op.
        let Some(pipeline) =
            GeometryPipeline::from_tier(super::batch_sort::pipeline_for(primitive))
        else {
            return;
        };

        let start_index = indices.len() as u32;

        self.tessellate_primitive(
            primitive,
            white_uv,
            scale_factor,
            clip_rect,
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
        );

        // No indices produced — nothing to draw (the primitive's
        // `tessellate_*` returned early, e.g. transparent shadow,
        // zero-width line, empty text content).
        if indices.len() as u32 == start_index {
            return;
        }

        // Classify the primitive's opacity (B.5.1). `is_opaque` is a
        // dimension on the batch grouping key, so opaque and
        // translucent primitives split into separate
        // `DrawBatch::Geometry` even at the same pipeline + scissor.
        // The dispatcher binds the matching pipeline variant (B.5.3)
        // at draw time.
        let is_opaque = primitive.is_opaque();

        // Phase C.1.2.5: when this tessellate call is happening
        // inside a boundary slice's snapshot path (or the
        // per-primitive fallback for an uncacheable / non-cache-hit
        // slice), tag the batch with `no_depth = true`. The
        // boundary's vertices carry `depth = 0.0` placeholders and
        // would be depth-rejected against any positive pre-slice
        // depth under the `GreaterEqual` test if dispatched through
        // the regular opaque/translucent variant. `no_depth` is also
        // a coalesce key, which prevents the slice's batch from
        // merging into a surrounding pre-slice batch that carries
        // the wrong (incompatible) depth-test variant.
        let no_depth = self.tessellating_boundary_slice_no_depth;
        // A boundary slice drawn uncached from captured-frame bytes
        // carries its translate as a uniform override; outside such a
        // slice this is `None` (the frame-global uniform).
        let uniform_override = self.tessellating_boundary_slice_uniform_override;

        DrawBatch::push_with_depth_mode(
            batches,
            pipeline,
            clip_rect,
            viewport,
            is_opaque,
            no_depth,
            uniform_override,
            start_index,
            indices.len() as u32,
        );
    }

    /// Tessellate a single primitive.
    ///
    /// Counts one tessellated primitive in the frame's work, whether or not
    /// the primitive emits geometry.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_primitive(
        &mut self,
        primitive: &Primitive,
        white_uv: [f32; 2],
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        rounded_rect_vertices: &mut Vec<RoundedRectVertex>,
        line_aa_vertices: &mut Vec<LineAAVertex>,
        path_aa_vertices: &mut Vec<PathAAVertex>,
        indices: &mut Vec<u32>,
    ) {
        self.frame_work.tessellated_primitives += 1;
        match primitive {
            Primitive::Rect(rect) => {
                self.tessellate_rect(
                    rect,
                    white_uv,
                    scale_factor,
                    clip_rect,
                    vertices,
                    rounded_rect_vertices,
                    indices,
                );
            }
            Primitive::Circle(circle) => {
                self.tessellate_circle(
                    circle,
                    white_uv,
                    scale_factor,
                    clip_rect,
                    vertices,
                    indices,
                );
            }
            Primitive::Line(line) => {
                let _ = (white_uv, clip_rect);
                Self::tessellate_line_aa(line, scale_factor, line_aa_vertices, indices);
            }
            Primitive::Path(path) => {
                let _ = (white_uv, vertices);
                Self::tessellate_path_aa(path, scale_factor, path_aa_vertices, indices);
            }
            Primitive::Text(text) => {
                self.tessellate_text(text, scale_factor, clip_rect, vertices, indices);
            }
            Primitive::Image(image) => {
                self.tessellate_image(image, scale_factor, clip_rect, vertices, indices);
            }
            Primitive::Group(_) => {}
            Primitive::StaticGraphic(_) => {
                // Static graphics are handled in `tessellate_primitives`
                // because they may emit a resolve job plus composite batch.
            }
            Primitive::Shadow(shadow) => {
                self.tessellate_shadow(
                    shadow,
                    white_uv,
                    scale_factor,
                    clip_rect,
                    vertices,
                    rounded_rect_vertices,
                    indices,
                );
            }
            Primitive::BackdropBlur(_) => {
                // Backdrop blur is handled out-of-band: it splits the unified
                // pass into sub-passes so the framebuffer can be sampled and
                // blurred between them. The IR is processed in
                // `tessellate_primitives` directly (it pushes a
                // `BackdropBlurJob` and a `DrawBatch::BackdropBlurComposite`
                // alongside whichever batch boundary it falls on); this
                // tessellate-primitive entry point is unreachable for
                // BackdropBlur and emits no geometry.
            }
            Primitive::Shader(_) => {
                // Shader primitives run on their own per-id `RenderPipeline`
                // and emit a `DrawBatch::Shader` from `tessellate_primitives`
                // directly. The tessellate-primitive entry point doesn't
                // produce unified-pipeline geometry for them.
            }
        }
    }

    pub(super) fn tessellate_image(
        &mut self,
        image: &ImagePrimitive,
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        if !image.is_visible() {
            return;
        }

        let variant = image.document.select_variant(scale_factor);
        let sprite = if let Some(sprite) = self.atlas.get_image(variant.id()) {
            sprite
        } else {
            match self.atlas.insert_image(AtlasImage {
                key: variant.id(),
                width: variant.width(),
                height: variant.height(),
                data: variant.rgba8(),
            }) {
                Some(sprite) => sprite,
                None => return,
            }
        };
        if sprite.is_empty() {
            return;
        }

        let source = clamp_image_source_rect(
            image
                .source_rect
                .unwrap_or_else(|| Rect::new(crate::layout::Point::ZERO, image.document.size())),
            image.document.size(),
        );
        if source.width() <= 0.0 || source.height() <= 0.0 {
            return;
        }

        let source_left_px = source.left() * variant.scale_factor();
        let source_top_px = source.top() * variant.scale_factor();
        let source_right_px = source.right() * variant.scale_factor();
        let source_bottom_px = source.bottom() * variant.scale_factor();

        let u_span = sprite.u1 - sprite.u0;
        let v_span = sprite.v1 - sprite.v0;
        let u0 = sprite.u0 + (source_left_px / variant.width() as f32) * u_span;
        let v0 = sprite.v0 + (source_top_px / variant.height() as f32) * v_span;
        let u1 = sprite.u0 + (source_right_px / variant.width() as f32) * u_span;
        let v1 = sprite.v0 + (source_bottom_px / variant.height() as f32) * v_span;

        // Resolve to world space first via the per-primitive transform
        // (ADR-003 / C1 Phase 5). Identity transform is a no-op.
        let world = image.world_bounds();
        let left = world.left() * scale_factor;
        let top = world.top() * scale_factor;
        let right = world.right() * scale_factor;
        let bottom = world.bottom() * scale_factor;
        let color = [1.0, 1.0, 1.0, image.opacity.clamp(0.0, 1.0)];

        let base_idx = vertices.len() as u32;
        vertices.extend([
            UnifiedVertex::textured([left, top], [u0, v0], color, clip_rect),
            UnifiedVertex::textured([right, top], [u1, v0], color, clip_rect),
            UnifiedVertex::textured([left, bottom], [u0, v1], color, clip_rect),
            UnifiedVertex::textured([right, bottom], [u1, v1], color, clip_rect),
        ]);
        indices.extend([
            base_idx,
            base_idx + 1,
            base_idx + 2,
            base_idx + 2,
            base_idx + 1,
            base_idx + 3,
        ]);
    }

    /// Tessellate text using multi-tier caching.
    ///
    /// Caching strategy:
    /// 1. ShapedTextCache (Tier 1): one `TextKey` lookup shared with layout and damage
    /// 2. GlyphAtlas (Tier 2): Check atlas BEFORE rasterizing glyphs
    ///
    /// Text positioning is resolved in physical pixels before glyph key
    /// generation. Low-density displays snap the final text block origin to
    /// whole physical pixels, while HiDPI keeps fractional placement and lets
    /// Cosmic/Swash encode the final subpixel bins into each glyph key.
    pub(super) fn tessellate_text(
        &mut self,
        text: &TextPrimitive,
        scale_factor: f32,
        clip_rect: [f32; 4],
        vertices: &mut Vec<UnifiedVertex>,
        indices: &mut Vec<u32>,
    ) {
        if text.content.is_empty() {
            return;
        }

        let shaped_text = self.shaped_text_for(text, scale_factor);
        let (base_x, base_y) = Self::compute_glyph_run_origin(text, &shaped_text, scale_factor);
        let color = color_to_linear(text.style.color);

        for run in &shaped_text.glyph_runs {
            for glyph in &run.glyphs {
                let physical = glyph.physical((base_x, base_y + run.line_y));
                let Some(sprite) = self.resolve_glyph_sprite(&physical) else {
                    continue;
                };
                if sprite.is_empty() {
                    continue;
                }
                emit_glyph_quad(vertices, indices, &physical, &sprite, color, clip_rect);
            }
        }
    }

    /// The shaped text for `text` at this frame's `scale_factor`: one
    /// lookup in the shared shaped-text cache, shaping at physical size on
    /// a miss. Atlas preparation and tessellation both call it with the
    /// same key, so tessellation draws the shape whose glyphs atlas
    /// preparation rasterized, unless a font load or an eviction drops the
    /// entry in between; tessellation then reshapes and rasterizes the
    /// glyphs the atlas lacks (`resolve_glyph_sprite`).
    pub(super) fn shaped_text_for(
        &self,
        text: &TextPrimitive,
        scale_factor: f32,
    ) -> Arc<ShapedText> {
        let effective_scale = text.transform.scale_factor() * scale_factor;
        crate::text::shape_cached(
            &self.text_system,
            &self.shaped_text_cache,
            &text.content,
            &text.style,
            text.max_width,
            effective_scale,
        )
    }

    /// Resolve `shaped_text` to a physical glyph-run origin under the
    /// active text-rasterization policy. The shaped buffer's size is
    /// physical pixels (cosmic-text shaped at the effective scale); we
    /// convert back to logical, apply the primitive's alignment to its
    /// layout bounds, then re-scale to physical for the per-glyph
    /// `physical()` call to use.
    pub(super) fn compute_glyph_run_origin(
        text: &TextPrimitive,
        shaped_text: &ShapedText,
        scale_factor: f32,
    ) -> (f32, f32) {
        // C1 Phase 5(Text): `text` stores position + style in LOCAL CSS
        // points. The shaper ran with `effective_scale =
        // text.transform.scale_factor() * scale_factor` (see
        // `shaped_text_for`), so `shaped_text.size` is in
        // physical pixels. To compute the world-space layout rect we
        // de-scale to local CSS points, run `layout_bounds_for_size`
        // (local), then `transform_rect` to world, then scale to
        // physical.
        let effective_scale = text.transform.scale_factor() * scale_factor;
        let local_text_size = if effective_scale > 0.0 {
            Size::new(
                shaped_text.size.width / effective_scale,
                shaped_text.size.height / effective_scale,
            )
        } else {
            shaped_text.size
        };
        let local_bounds = text.layout_bounds_for_size(local_text_size);
        let world_bounds = if text.transform.is_identity() {
            local_bounds
        } else {
            text.transform.transform_rect(local_bounds)
        };
        let scaled_bounds = Rect::from_xywh(
            world_bounds.origin.x * scale_factor,
            world_bounds.origin.y * scale_factor,
            world_bounds.size.width * scale_factor,
            world_bounds.size.height * scale_factor,
        );
        let origin =
            Self::position_shaped_text_in_bounds(shaped_text, scaled_bounds, text.style.align);
        TextRasterizationPolicy::for_scale_factor(scale_factor).place_origin(origin)
    }

    /// TIER 2 / TIER 3: return the atlas-resident sprite for
    /// `physical`. Try the GPU atlas first; on miss, rasterize through
    /// the CPU raster cache, build a `FrameGlyph`, and insert into the
    /// atlas. Returns `None` for whitespace, empty rasters, or atlas
    /// overflow.
    fn resolve_glyph_sprite(
        &mut self,
        physical: &crate::text::PhysicalPositionedGlyph,
    ) -> Option<super::super::unified_atlas::GlyphSprite> {
        if let Some(cached) = self.atlas.get(&physical.cache_key) {
            metrics().inc_atlas_hit();
            return Some(cached);
        }
        metrics().inc_atlas_miss();
        let mut text_system = crate::text::lock_text_system(&self.text_system);
        let rasterized = self
            .raster_cache
            .get_or_rasterize(text_system.cosmic_font_system_mut(), physical.cache_key)?;
        drop(text_system);
        if rasterized.is_empty() {
            return None;
        }
        let frame_glyph = FrameGlyph::from_rasterized(physical.cache_key, &rasterized);
        let sprite = self.atlas.insert(frame_glyph.as_atlas_glyph());
        if sprite.is_none() {
            tracing::warn!(
                width = rasterized.width,
                height = rasterized.height,
                "glyph could not fit in the unified atlas"
            );
        }
        sprite
    }

    /// Position shaped text within bounds based on alignment.
    pub(super) fn position_shaped_text_in_bounds(
        shaped: &ShapedText,
        bounds: Rect,
        align: crate::layout::Align2,
    ) -> (f32, f32) {
        use crate::layout::Align;

        let text_size = shaped.size;

        let x = match align.horizontal() {
            Align::Min => bounds.left(),
            Align::Center => bounds.left() + (bounds.width() - text_size.width) / 2.0,
            Align::Max => bounds.right() - text_size.width,
        };

        let y = match align.vertical() {
            Align::Min => bounds.top(),
            Align::Center => bounds.top() + (bounds.height() - text_size.height) / 2.0,
            Align::Max => bounds.bottom() - text_size.height,
        };

        (x, y)
    }
}

/// Emit one glyph's textured quad (4 vertices + 6 indices) into the
/// unified vertex / index buffers. Color glyphs sample at full white
/// modulated by `color`'s alpha; monochrome glyphs use `color` as-is
/// for tinting.
fn emit_glyph_quad(
    vertices: &mut Vec<UnifiedVertex>,
    indices: &mut Vec<u32>,
    physical: &crate::text::PhysicalPositionedGlyph,
    sprite: &super::super::unified_atlas::GlyphSprite,
    color: [f32; 4],
    clip_rect: [f32; 4],
) {
    let x = physical.x as f32 + sprite.bearing_x as f32;
    let y = physical.y as f32 - sprite.bearing_y as f32;
    let w = sprite.width as f32;
    let h = sprite.height as f32;
    let glyph_color = if sprite.is_color {
        [1.0, 1.0, 1.0, color[3]]
    } else {
        color
    };

    let base_idx = vertices.len() as u32;
    vertices.extend([
        UnifiedVertex::textured([x, y], [sprite.u0, sprite.v0], glyph_color, clip_rect),
        UnifiedVertex::textured([x + w, y], [sprite.u1, sprite.v0], glyph_color, clip_rect),
        UnifiedVertex::textured([x, y + h], [sprite.u0, sprite.v1], glyph_color, clip_rect),
        UnifiedVertex::textured(
            [x + w, y + h],
            [sprite.u1, sprite.v1],
            glyph_color,
            clip_rect,
        ),
    ]);
    indices.extend([
        base_idx,
        base_idx + 1,
        base_idx + 2,
        base_idx + 2,
        base_idx + 1,
        base_idx + 3,
    ]);
}
