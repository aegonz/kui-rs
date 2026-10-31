//! Group effect tessellation (shader, static-graphic, backdrop-blur, vector-supersample, blur, shader-effect, compositing).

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

use crate::layout::Size;

use super::super::types::{
    LineAAVertex, PathAAVertex, RoundedRectVertex, ShaderEngineUniforms, UnifiedVertex,
};
use crate::render::{GroupEffect, Primitive, ShaderId, StaticGraphicPrimitive};

use super::boundary_cache::CacheVersion;
use super::support::DrawBatch;
use super::uniform_ring::UniformLayout;
use super::{
    BackdropBlurJob, BlurJob, ShaderEffectJob, ShaderPaintJob, StaticGraphicCacheKey,
    StaticGraphicJob, UnifiedRenderer, blur_group_origin_translation, logical_bounds_to_physical,
    paint_bounds_of_primitives, pixel_x_to_ndc, pixel_y_to_ndc, snap_backdrop_blur_source_rect,
    static_graphic_resolve_plan, vector_supersample_dest_bounds,
};

impl UnifiedRenderer {
    /// Tessellate a static vector graphic through the dedicated artwork
    /// resolve/cache path.
    /// Emit a shader-paint job + draw batch for a `Primitive::Shader`.
    ///
    /// Stages the engine and user uniforms on the uniform ring, the engine
    /// uniform at depth 0 until the v2 dispatch path patches the
    /// primitive's depth into it; the matching `DrawBatch::ShaderPaint`
    /// boundary in the main render pass binds the per-id pipeline and both
    /// uniforms at their slots and draws a 6-vertex quad spanning the
    /// primitive's bounds in NDC space. Returns without drawing if the
    /// shader id is unknown or its pipeline is still building; the latter
    /// also flags a skipped primitive.
    pub(super) fn tessellate_shader_paint(
        &mut self,
        shader: &crate::render::primitives::ShaderPrimitive,
        scale_factor: f32,
        clip_rect: [f32; 4],
        viewport: Size,
        batches: &mut Vec<DrawBatch>,
    ) {
        let shader_idx = shader.shader_id.raw() as usize;
        match self.shader_pipelines.get(shader_idx) {
            Some(Some(_)) => {}
            // Registered, and its pipeline is still building: skip it this
            // frame; the next one is drawn in full.
            Some(None) => {
                self.set_skipped_primitive();
                return;
            }
            // Not a shader this renderer's registry issued.
            None => return,
        }

        // Resolve to world space first via the per-primitive transform
        // (ADR-003 / C1 Phase 5). Identity transform is a no-op.
        let world = shader.world_bounds();
        let dest_left = world.left() * scale_factor;
        let dest_top = world.top() * scale_factor;
        let dest_right = world.right() * scale_factor;
        let dest_bottom = world.bottom() * scale_factor;
        let dest_rect = [dest_left, dest_top, dest_right, dest_bottom];

        let viewport_w = viewport.width.max(1.0);
        let viewport_h = viewport.height.max(1.0);
        let ndc_min_x = pixel_x_to_ndc(dest_left, viewport_w);
        let ndc_max_x = pixel_x_to_ndc(dest_right, viewport_w);
        let ndc_min_y = pixel_y_to_ndc(dest_top, viewport_h);
        let ndc_max_y = pixel_y_to_ndc(dest_bottom, viewport_h);

        // Phase C.2.2: cache the NDC + UV rects on the job so the v2
        // dispatch path can patch the staged engine uniform with
        // `batch_sort`'s depth once that value lands. The legacy dispatch
        // path leaves `depth: 0.0` here, matching the pre-C.2.2
        // behaviour where the WGSL hard-coded `0.0` into `position.z`.
        let dest_rect_ndc = [ndc_min_x, ndc_min_y, ndc_max_x, ndc_max_y];
        let uv_rect = [0.0, 0.0, 1.0, 1.0];
        let engine_uniforms = ShaderEngineUniforms {
            dest_rect_ndc,
            uv_rect,
            depth: 0.0,
            _padding: [0.0; 3],
        };
        let engine_slot = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::ShaderEngine,
            &engine_uniforms,
        );

        // `ShaderLayout::from_schema` pads `total_size` up to a 16-byte
        // multiple with a minimum of 16, so even a zero-uniform schema
        // produces a slot satisfying wgpu's UBO minimum-size rule.
        let user_bytes = shader.uniforms.bytes();
        let user_slot = self.uniform_ring.push_bytes(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::ShaderUser {
                size: user_bytes.len() as u32,
            },
            user_bytes,
        );

        let job_index = self.scratch_shader_paint_jobs.len();
        self.scratch_shader_paint_jobs.push(ShaderPaintJob {
            shader_id: shader.shader_id,
            engine_slot,
            user_slot,
            dest_rect_ndc,
            uv_rect,
            depth: 0.0,
        });
        DrawBatch::push_shader_paint(batches, clip_rect, viewport, job_index, dest_rect);
    }

    pub(super) fn tessellate_static_graphic(
        &mut self,
        graphic: &StaticGraphicPrimitive,
        scale_factor: f32,
        clip_rect: [f32; 4],
        viewport: Size,
        batches: &mut Vec<DrawBatch>,
    ) {
        let Some(plan) = static_graphic_resolve_plan(graphic, scale_factor) else {
            return;
        };

        // Resolve to world space first via the per-primitive transform
        // (ADR-003 / C1 Phase 5). The resolve plan above already uses
        // `world_bounds().size` so the rasterized texture is sized in
        // physical pixels accounting for the parent scale.
        let dest_rect_pixels = logical_bounds_to_physical(graphic.world_bounds(), scale_factor);
        let job_index = self.scratch_static_graphic_jobs.len();
        // Phase C.2.1: legacy callers leave `depth = 0.0`. The v2
        // dispatch path overrides this in `emit_v2_batch` from the
        // batch's per-primitive depth slot before
        // `render_static_graphic_jobs` builds the uniform bind group.
        self.scratch_static_graphic_jobs.push(StaticGraphicJob {
            key: StaticGraphicCacheKey::new(
                graphic,
                plan.target_width,
                plan.target_height,
                scale_factor,
            ),
            graphic: graphic.clone(),
            dest_rect: dest_rect_pixels,
            texture_width: plan.target_width,
            texture_height: plan.target_height,
            transform: plan.transform,
            depth: 0.0,
        });
        DrawBatch::push_static_graphic_composite(
            batches,
            clip_rect,
            viewport,
            job_index,
            dest_rect_pixels,
        );
    }

    /// Emit a backdrop-blur job + composite batch for a
    /// [`Primitive::BackdropBlur`].
    ///
    /// The composite splits the unified main pass at this point; the
    /// renderer copies the framebuffer behind the rect into a scratch
    /// texture, runs separable Gaussian, and composites the result back.
    pub(super) fn tessellate_backdrop_blur(
        &mut self,
        b: &crate::render::primitives::BackdropBlurPrimitive,
        scale_factor: f32,
        clip_rect: [f32; 4],
        viewport: Size,
        batches: &mut Vec<DrawBatch>,
    ) {
        if !b.is_visible() {
            return;
        }
        let radius_clamped = b.radius.clamp(0.0, GroupEffect::MAX_BLUR_RADIUS);
        if radius_clamped < 0.5 {
            return;
        }

        // Resolve to world space first via the per-primitive transform
        // (ADR-003 / C1 Phase 5). Identity transform is a no-op.
        let world = b.world_bounds();
        let dest_left = world.left() * scale_factor;
        let dest_top = world.top() * scale_factor;
        let dest_right = world.right() * scale_factor;
        let dest_bottom = world.bottom() * scale_factor;
        let dest_width = (dest_right - dest_left).max(1.0);
        let dest_height = (dest_bottom - dest_top).max(1.0);

        // Pad the source rect by the blur radius so taps near the edges
        // have valid neighbour pixels, then snap to integer pixel
        // boundaries so the GPU copy origin and the composite UV math
        // agree exactly. Without the snap, sub-pixel source origins
        // (any widget positioned at a fractional pixel) would shift the
        // sampled backdrop by `fract(source_rect[0])` relative to the
        // unblurred pixels behind it — visible as a faint outline at
        // the rect edges where blurred and unblurred content meet.
        let padding_px = (radius_clamped * scale_factor).ceil();
        let [src_left, src_top, src_right, src_bottom] = snap_backdrop_blur_source_rect(
            [dest_left, dest_top, dest_right, dest_bottom],
            padding_px,
            viewport,
        );
        let src_width = (src_right - src_left).max(1.0);
        let src_height = (src_bottom - src_top).max(1.0);

        let scratch_width = src_width as u32;
        let scratch_height = src_height as u32;

        let radii_px = [
            b.corner_radii.top_left * scale_factor,
            b.corner_radii.top_right * scale_factor,
            b.corner_radii.bottom_right * scale_factor,
            b.corner_radii.bottom_left * scale_factor,
        ];

        let job_index = self.scratch_backdrop_blur_jobs.len();
        self.scratch_backdrop_blur_jobs.push(BackdropBlurJob {
            radius: radius_clamped * scale_factor,
            source_rect: [src_left, src_top, src_right, src_bottom],
            dest_rect: [dest_left, dest_top, dest_right, dest_bottom],
            corner_radii_px: radii_px,
            scratch_width,
            scratch_height,
        });

        DrawBatch::push_backdrop_blur_composite(
            batches,
            clip_rect,
            viewport,
            job_index,
            [dest_left, dest_top, dest_right, dest_bottom],
            [src_left, src_top, src_right, src_bottom],
            radius_clamped * scale_factor,
        );
        // Quiet unused — we intentionally pre-bake dimensions for symmetry.
        let _ = (dest_width, dest_height);
    }

    /// Tessellate a small static vector group into a higher-resolution
    /// offscreen target on low-density displays, then composite it back into
    /// the main pass. HiDPI targets and larger artwork fall through to normal
    /// inline vector tessellation.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_vector_supersample_group(
        &mut self,
        children: &[Primitive],
        policy: crate::render::primitives::VectorSupersamplingPolicy,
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
        // Text-aware scratch sizing (audit E11): the text-blind
        // `bounds_of_primitives` skipped `Text` (`Primitive::bounds()`
        // is `None`), so glyphs extending past the subtree's geometry
        // cropped at the scratch edge. `paint_bounds_of_primitives` is
        // the single sizing authority shared with the raster-snapshot
        // path (E10).
        let measurer = self.text_measurer();
        let Some(content_bounds) = paint_bounds_of_primitives(children, Some(&measurer)) else {
            return;
        };
        let factor = policy.factor_for(scale_factor, content_bounds.size);
        if factor <= 1.0 {
            self.tessellate_primitives(
                children,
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
                &[],
                CacheVersion::new(viewport, scale_factor, self.atlas.generation()),
            );
            return;
        }

        let dest_bounds = vector_supersample_dest_bounds(content_bounds, policy);
        let dest_left = dest_bounds.left();
        let dest_top = dest_bounds.top();
        let dest_right = dest_bounds.right();
        let dest_bottom = dest_bounds.bottom();
        let dest_width = (dest_right - dest_left).max(1.0);
        let dest_height = (dest_bottom - dest_top).max(1.0);

        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_width = (dest_width * scale_factor * factor).ceil().max(1.0) as u32;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_height = (dest_height * scale_factor * factor).ceil().max(1.0) as u32;

        let translation = blur_group_origin_translation(dest_left, dest_top);
        let translated_children: Vec<Primitive> = children
            .iter()
            .map(|child| child.transformed(&translation))
            .collect();
        let mut job_batches = Vec::new();
        self.tessellate_primitives_scratch(
            &translated_children,
            white_uv,
            scale_factor * factor,
            UnifiedVertex::NO_CLIP,
            Size::new(scratch_width as f32, scratch_height as f32),
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
            &mut job_batches,
        );

        let dest_rect_pixels = [
            dest_left * scale_factor,
            dest_top * scale_factor,
            dest_right * scale_factor,
            dest_bottom * scale_factor,
        ];
        let job_index = self.scratch_blur_jobs.len();
        self.scratch_blur_jobs.push(BlurJob {
            batches: job_batches,
            radius: 0.0,
            dest_rect: dest_rect_pixels,
            scratch_width,
            scratch_height,
            origin_offset: [-dest_left, -dest_top],
        });
        DrawBatch::push_blur_composite(batches, clip_rect, viewport, job_index, dest_rect_pixels);
    }

    /// Tessellate a `GroupEffect::Blur` group: collect a [`BlurJob`] for
    /// the renderer to dispatch before the main pass, and emit a
    /// composite batch in the main batch sequence to preserve z-order.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_blur_group(
        &mut self,
        children: &[Primitive],
        radius: f32,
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
        // Compute the bounding rect of the inner primitives (in logical
        // points). Skip if there's nothing to blur.
        // Text-aware scratch sizing (audit E11): the text-blind
        // `bounds_of_primitives` skipped `Text` (`Primitive::bounds()`
        // is `None`), so glyphs extending past the subtree's geometry
        // cropped at the scratch edge. `paint_bounds_of_primitives` is
        // the single sizing authority shared with the raster-snapshot
        // path (E10).
        let measurer = self.text_measurer();
        let Some(content_bounds) = paint_bounds_of_primitives(children, Some(&measurer)) else {
            return;
        };
        let radius_clamped = radius.clamp(0.0, GroupEffect::MAX_BLUR_RADIUS);
        if radius_clamped < 0.5 {
            // Below sub-pixel threshold; render inline like a normal group.
            self.tessellate_primitives(
                children,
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
                &[],
                CacheVersion::new(viewport, scale_factor, self.atlas.generation()),
            );
            return;
        }

        // Padded dest rect (logical points): outset bounds by the blur
        // radius so taps near the edges have valid neighbour pixels.
        let padding = radius_clamped;
        let dest_left = content_bounds.left() - padding;
        let dest_top = content_bounds.top() - padding;
        let dest_right = content_bounds.right() + padding;
        let dest_bottom = content_bounds.bottom() + padding;
        let dest_width = (dest_right - dest_left).max(1.0);
        let dest_height = (dest_bottom - dest_top).max(1.0);

        // Scale to physical pixels for the scratch render target.
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_width = (dest_width * scale_factor).ceil().max(1.0) as u32;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_height = (dest_height * scale_factor).ceil().max(1.0) as u32;

        // Tessellate the inner primitives translated so the dest rect's
        // top-left lands at scratch coords (0, 0). The unified shader
        // will use the scratch texture's size as the pseudo-viewport.
        let translation = blur_group_origin_translation(dest_left, dest_top);
        let scratch_clip = UnifiedVertex::NO_CLIP;
        let translated_children: Vec<Primitive> = children
            .iter()
            .map(|child| child.transformed(&translation))
            .collect();

        let mut job_batches = Vec::new();
        // Sub-tessellate children into the SAME vertex/index buffer.
        // Inner primitives use scratch-clip (no clip) since the scratch
        // texture's borders are the natural boundary.
        self.tessellate_primitives_scratch(
            &translated_children,
            white_uv,
            scale_factor,
            scratch_clip,
            Size::new(scratch_width as f32, scratch_height as f32),
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
            &mut job_batches,
        );

        // Push the BlurJob and the composite batch.
        let dest_rect_pixels = [
            dest_left * scale_factor,
            dest_top * scale_factor,
            dest_right * scale_factor,
            dest_bottom * scale_factor,
        ];
        let job_index = self.scratch_blur_jobs.len();
        self.scratch_blur_jobs.push(BlurJob {
            batches: job_batches,
            radius: radius_clamped * scale_factor,
            dest_rect: dest_rect_pixels,
            scratch_width,
            scratch_height,
            origin_offset: [-dest_left, -dest_top],
        });
        DrawBatch::push_blur_composite(batches, clip_rect, viewport, job_index, dest_rect_pixels);
    }

    /// Tessellate a [`GroupEffect::Shader`] group: render the subtree
    /// into a scratch texture, then composite it back through the user
    /// fragment shader at the matching `DrawBatch::ShaderEffectComposite`
    /// boundary.
    ///
    /// Returns without drawing if `shader_id` was not registered or its
    /// pipeline is still building; the latter also flags a skipped
    /// primitive.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_shader_effect_group(
        &mut self,
        children: &[Primitive],
        shader_id: ShaderId,
        uniforms: crate::render::ShaderUniforms,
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
        let shader_idx = shader_id.raw() as usize;
        match self.shader_pipelines.get(shader_idx) {
            Some(Some(_)) => {}
            // Registered, and its pipeline is still building: skip it this
            // frame; the next one is drawn in full.
            Some(None) => {
                self.set_skipped_primitive();
                return;
            }
            // Not a shader this renderer's registry issued.
            None => return,
        }
        // Text-aware scratch sizing (audit E11): the text-blind
        // `bounds_of_primitives` skipped `Text` (`Primitive::bounds()`
        // is `None`), so glyphs extending past the subtree's geometry
        // cropped at the scratch edge. `paint_bounds_of_primitives` is
        // the single sizing authority shared with the raster-snapshot
        // path (E10).
        let measurer = self.text_measurer();
        let Some(content_bounds) = paint_bounds_of_primitives(children, Some(&measurer)) else {
            return;
        };

        let dest_left = content_bounds.left();
        let dest_top = content_bounds.top();
        let dest_right = content_bounds.right();
        let dest_bottom = content_bounds.bottom();
        let dest_width = (dest_right - dest_left).max(1.0);
        let dest_height = (dest_bottom - dest_top).max(1.0);

        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_width = (dest_width * scale_factor).ceil().max(1.0) as u32;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_height = (dest_height * scale_factor).ceil().max(1.0) as u32;

        let translation = blur_group_origin_translation(dest_left, dest_top);
        let scratch_clip = UnifiedVertex::NO_CLIP;
        let translated_children: Vec<Primitive> = children
            .iter()
            .map(|child| child.transformed(&translation))
            .collect();

        let mut job_batches = Vec::new();
        self.tessellate_primitives_scratch(
            &translated_children,
            white_uv,
            scale_factor,
            scratch_clip,
            Size::new(scratch_width as f32, scratch_height as f32),
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
            &mut job_batches,
        );

        let dest_rect_pixels = [
            dest_left * scale_factor,
            dest_top * scale_factor,
            dest_right * scale_factor,
            dest_bottom * scale_factor,
        ];
        let job_index = self.scratch_shader_effect_jobs.len();
        self.scratch_shader_effect_jobs.push(ShaderEffectJob {
            batches: job_batches,
            shader_id,
            uniforms,
            dest_rect: dest_rect_pixels,
            scratch_width,
            scratch_height,
        });
        DrawBatch::push_shader_effect_composite(
            batches,
            clip_rect,
            viewport,
            job_index,
            dest_rect_pixels,
        );
    }

    /// Tessellate a [`GroupEffect::Composite`] group: render the children
    /// to an offscreen scratch texture and composite back into the main
    /// pass. Reuses the blur scratch + composite plumbing with effective
    /// radius 0 so the Gaussian shader degrades to identity (the
    /// precomputed weights all sample the same texel and sum to ~1).
    /// Used by `.compositing_group()` so transforms / opacity apply to
    /// the flattened image, not each child.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_compositing_group(
        &mut self,
        children: &[Primitive],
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
        // Text-aware scratch sizing (audit E11): the text-blind
        // `bounds_of_primitives` skipped `Text` (`Primitive::bounds()`
        // is `None`), so glyphs extending past the subtree's geometry
        // cropped at the scratch edge. `paint_bounds_of_primitives` is
        // the single sizing authority shared with the raster-snapshot
        // path (E10).
        let measurer = self.text_measurer();
        let Some(content_bounds) = paint_bounds_of_primitives(children, Some(&measurer)) else {
            return;
        };

        let dest_left = content_bounds.left();
        let dest_top = content_bounds.top();
        let dest_right = content_bounds.right();
        let dest_bottom = content_bounds.bottom();
        let dest_width = (dest_right - dest_left).max(1.0);
        let dest_height = (dest_bottom - dest_top).max(1.0);

        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_width = (dest_width * scale_factor).ceil().max(1.0) as u32;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let scratch_height = (dest_height * scale_factor).ceil().max(1.0) as u32;

        let translation = blur_group_origin_translation(dest_left, dest_top);
        let scratch_clip = UnifiedVertex::NO_CLIP;
        let translated_children: Vec<Primitive> = children
            .iter()
            .map(|child| child.transformed(&translation))
            .collect();

        let mut job_batches = Vec::new();
        self.tessellate_primitives_scratch(
            &translated_children,
            white_uv,
            scale_factor,
            scratch_clip,
            Size::new(scratch_width as f32, scratch_height as f32),
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
            &mut job_batches,
        );

        let dest_rect_pixels = [
            dest_left * scale_factor,
            dest_top * scale_factor,
            dest_right * scale_factor,
            dest_bottom * scale_factor,
        ];
        let job_index = self.scratch_blur_jobs.len();
        self.scratch_blur_jobs.push(BlurJob {
            batches: job_batches,
            radius: 0.0,
            dest_rect: dest_rect_pixels,
            scratch_width,
            scratch_height,
            origin_offset: [-dest_left, -dest_top],
        });
        DrawBatch::push_blur_composite(batches, clip_rect, viewport, job_index, dest_rect_pixels);
    }
}
