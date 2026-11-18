//! Off-screen job rendering: static-graphic vector rasterization, blur passes, and shader effects.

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
use wgpu::{CommandEncoder, TextureFormat};

use crate::graphic::GraphicQuality;
use crate::layout::Size;
use crate::metrics::metrics;

use super::super::line_aa::LINE_AA_INV_LUT_RANGE_HALF;
use super::super::types::{
    BlurUniforms, LineAAUniforms, ShaderEngineUniforms, StaticGraphicUniforms, Uniforms,
};

use super::render_passes::{SlotZeroUniforms, bind_uniforms};
use super::scratch_textures::ScratchTexture;
use super::support::{DrawBatch, GeometryPipeline, ScissorRect};
use super::uniform_ring::{UniformLayout, UniformSlot};
use super::{
    BlurJob, BlurOutput, BoundPipeline, PipelineVariant, ShaderEffectJob, ShaderEffectOutput,
    StaticGraphicCacheEntry, StaticGraphicJob, StaticGraphicOutput, UnifiedRenderer,
    pixel_x_to_ndc, pixel_y_to_ndc,
};

/// Pair of per-job uniform slots on the uniform ring for a scratch-target
/// inner pass (blur or shader-effect): the unified/rounded-rect/path-AA
/// pipelines share `scratch_uniform`, while the line-AA pipeline binds
/// `scratch_line_aa`.
struct ScratchPassUniforms {
    scratch_uniform: UniformSlot,
    scratch_line_aa: UniformSlot,
}

/// Build a full-screen blur pass uniform (`uv_min = 0..0`,
/// `uv_max = 1..1`, full NDC quad). Used by both the horizontal and
/// vertical separable passes — only `direction` differs (0.0 horizontal,
/// 1.0 vertical). Shared with the backdrop-blur composite path in
/// `render_passes.rs`.
pub(super) fn full_screen_blur_uniforms(
    texel_size: [f32; 2],
    radius: f32,
    direction: f32,
) -> BlurUniforms {
    BlurUniforms {
        texel_size,
        radius,
        direction,
        dest_min_ndc: [-1.0, -1.0],
        dest_max_ndc: [1.0, 1.0],
        uv_min: [0.0, 0.0],
        uv_max: [1.0, 1.0],
        corner_radii_px: [0.0; 4],
        dest_size_px: [0.0; 2],
        _pad: [0.0; 2],
    }
}

/// Build the composite-pass uniforms that map the blurred scratch
/// region onto the main viewport at `job.dest_rect`. The scratch
/// texture may be larger than `job.scratch_width × job.scratch_height`
/// due to size quantisation, so `uv_max` samples only the in-use
/// sub-region. A request past the device's limit gets a smaller texture
/// (`ScratchTexturePool::key` clamps it), so `uv_max` is then above 1 and
/// the dest past the texture's extent samples its edge (the sampler
/// clamps to the edge). Corner radii are zero (group blur emits a sharp
/// rect with AA at the edges).
fn build_blur_composite_uniforms(
    viewport: Size,
    scratch_a: &ScratchTexture,
    job: &BlurJob,
    texel_size: [f32; 2],
) -> BlurUniforms {
    let dest_min_ndc = [
        pixel_x_to_ndc(job.dest_rect[0], viewport.width),
        pixel_y_to_ndc(job.dest_rect[1], viewport.height),
    ];
    let dest_max_ndc = [
        pixel_x_to_ndc(job.dest_rect[2], viewport.width),
        pixel_y_to_ndc(job.dest_rect[3], viewport.height),
    ];
    let uv_max = [
        job.scratch_width as f32 / scratch_a.key.width as f32,
        job.scratch_height as f32 / scratch_a.key.height as f32,
    ];
    let dest_width_px = job.dest_rect[2] - job.dest_rect[0];
    let dest_height_px = job.dest_rect[3] - job.dest_rect[1];
    BlurUniforms {
        texel_size,
        radius: job.radius,
        direction: 0.0,
        dest_min_ndc,
        dest_max_ndc,
        uv_min: [0.0, 0.0],
        uv_max,
        corner_radii_px: [0.0; 4],
        dest_size_px: [dest_width_px, dest_height_px],
        _pad: [0.0; 2],
    }
}

impl UnifiedRenderer {
    /// Texture format for the static-graphic (SVG) resolve cache
    /// (audit E5). sRGB so sampling decodes resvg's sRGB-encoded
    /// output to linear — see `render_static_graphic_cache_entry`.
    pub(super) const STATIC_GRAPHIC_RESOLVE_FORMAT: TextureFormat = TextureFormat::Rgba8UnormSrgb;

    /// Resolve static vector graphics into cache textures, and stage each
    /// composite's uniforms on the uniform ring for the main render pass.
    pub(super) fn render_static_graphic_jobs(
        &mut self,
        encoder: &mut CommandEncoder,
        viewport: Size,
        jobs: &[StaticGraphicJob],
    ) -> Vec<StaticGraphicOutput> {
        if jobs.is_empty() {
            return Vec::new();
        }
        profiling::scope!("unified::render_static_graphic_jobs");

        let mut outputs = Vec::with_capacity(jobs.len());
        for job in jobs {
            let texture_bind_group = if let Some(entry) = self.static_graphic_cache.get(&job.key) {
                debug_assert_eq!(entry.width, job.texture_width);
                debug_assert_eq!(entry.height, job.texture_height);
                Arc::clone(&entry.texture_bind_group)
            } else {
                // A miss resolves the graphic into a texture of its own and
                // makes that texture's bind group.
                let entry = self.render_static_graphic_cache_entry(encoder, job);
                self.frame_work.bind_groups_created += 1;
                let texture_bind_group = Arc::clone(&entry.texture_bind_group);
                self.static_graphic_cache.put(job.key, entry);
                texture_bind_group
            };

            let dest_min_ndc = [
                pixel_x_to_ndc(job.dest_rect[0], viewport.width),
                pixel_y_to_ndc(job.dest_rect[1], viewport.height),
            ];
            let dest_max_ndc = [
                pixel_x_to_ndc(job.dest_rect[2], viewport.width),
                pixel_y_to_ndc(job.dest_rect[3], viewport.height),
            ];
            let tint = job.graphic.tint.map_or([0.0; 4], |color| {
                let [r, g, b, a] = color.to_f32();
                [r, g, b, a]
            });
            let composite_uniforms = StaticGraphicUniforms {
                dest_rect_ndc: [
                    dest_min_ndc[0],
                    dest_min_ndc[1],
                    dest_max_ndc[0],
                    dest_max_ndc[1],
                ],
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                opacity: [job.graphic.opacity.clamp(0.0, 1.0), 0.0, 0.0, 0.0],
                tint,
                // Phase C.2.1: v2 dispatch path overrides `job.depth`
                // from `batch.depths[0]` before this builder runs; the
                // legacy dispatch path leaves it at 0.0 (the historical
                // behaviour, matching the previous WGSL hard-coded
                // `0.0` in `position.z`).
                depth: job.depth,
                _padding: [0.0; 3],
            };
            let uniform_slot = self.uniform_ring.push(
                &self.device,
                &mut self.frame_arena_pool,
                self.pipelines.layouts(),
                UniformLayout::StaticGraphic,
                &composite_uniforms,
            );
            outputs.push(StaticGraphicOutput {
                uniform_slot,
                texture_bind_group,
            });
        }
        outputs
    }

    pub(super) fn render_static_graphic_cache_entry(
        &self,
        _encoder: &mut CommandEncoder,
        job: &StaticGraphicJob,
    ) -> StaticGraphicCacheEntry {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kui_static_graphic_resolve_texture"),
            size: wgpu::Extent3d {
                width: job.texture_width,
                height: job.texture_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // Audit E5: resvg/tiny-skia rasterize sRGB-encoded
            // (premultiplied) pixels. The sRGB format hardware-decodes
            // the sample to linear so the sRGB render target's encode
            // on write round-trips instead of double-encoding
            // (washed-out midtones for every SVG). Note tiny-skia
            // premultiplies in sRGB space, so decoding premultiplied
            // texels is the standard approximation every major
            // renderer accepts — exact at alpha 0 and 1, slightly off
            // only on anti-aliased edge texels.
            format: Self::STATIC_GRAPHIC_RESOLVE_FORMAT,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        if let Some(mut pixmap) =
            resvg::tiny_skia::Pixmap::new(job.texture_width, job.texture_height)
        {
            resvg::render(
                job.graphic.document.tree(),
                job.transform,
                &mut pixmap.as_mut(),
            );
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                pixmap.data(),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(job.texture_width * 4),
                    rows_per_image: Some(job.texture_height),
                },
                wgpu::Extent3d {
                    width: job.texture_width,
                    height: job.texture_height,
                    depth_or_array_layers: 1,
                },
            );
        }

        let sampler = if matches!(job.graphic.quality, GraphicQuality::Pixelated) {
            &self.static_graphic_nearest_sampler
        } else {
            &self.static_graphic_linear_sampler
        };
        let texture_bind_group =
            Arc::new(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kui_static_graphic_texture_bg"),
                layout: &self.static_graphic_texture_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            }));

        StaticGraphicCacheEntry {
            texture_bind_group,
            width: job.texture_width,
            height: job.texture_height,
        }
    }

    /// For each [`BlurJob`], render the inner primitives into a scratch
    /// texture, then run separable Gaussian blur passes (H + V) into a
    /// ping-pong scratch texture. Returns one [`BlurOutput`] per job in
    /// the same order as `jobs`.
    pub(super) fn render_blur_jobs(
        &mut self,
        encoder: &mut CommandEncoder,
        viewport: Size,
        jobs: &[BlurJob],
    ) -> Vec<BlurOutput> {
        if jobs.is_empty() {
            return Vec::new();
        }
        profiling::scope!("unified::render_blur_jobs");
        let mut outputs = Vec::with_capacity(jobs.len());
        for job in jobs {
            outputs.push(self.render_one_blur_job(encoder, viewport, job));
        }
        outputs
    }

    /// Render one [`BlurJob`]: tessellate inner subtree into scratch_a,
    /// apply separable Gaussian (scratch_a → scratch_b → scratch_a),
    /// release scratch_b, stage the composite uniforms and fetch the
    /// texture bind group that the matching `DrawBatch::BlurComposite`
    /// boundary will draw with.
    fn render_one_blur_job(
        &mut self,
        encoder: &mut CommandEncoder,
        viewport: Size,
        job: &BlurJob,
    ) -> BlurOutput {
        let key =
            self.scratch_textures
                .key(job.scratch_width, job.scratch_height, self.scratch_format);
        let scratch_a = self.scratch_textures.acquire(key);

        let inner_uniforms = self.stage_blur_inner_uniforms(&scratch_a);
        self.render_blur_inner_subtree(encoder, &scratch_a, &inner_uniforms, job);
        self.frame_work.effect_copies += 1;

        // Separable Gaussian: H pass (scratch_a → scratch_b), V pass
        // (scratch_b → scratch_a). scratch_b can then return to the pool
        // since scratch_a holds the final blurred result. Below half a
        // pixel `fs_blur` returns its sample unchanged, so both passes
        // would only copy scratch_a back onto itself: a compositing group
        // (radius 0) composites scratch_a as filled.
        let texel_size = [
            1.0 / scratch_a.key.width as f32,
            1.0 / scratch_a.key.height as f32,
        ];
        if job.radius >= 0.5 {
            let scratch_b = self.scratch_textures.acquire(key);
            self.run_blur_pass(
                encoder,
                "kui_blur_h_pass",
                &scratch_a,
                &scratch_b,
                &full_screen_blur_uniforms(texel_size, job.radius, 0.0),
            );
            self.run_blur_pass(
                encoder,
                "kui_blur_v_pass",
                &scratch_b,
                &scratch_a,
                &full_screen_blur_uniforms(texel_size, job.radius, 1.0),
            );
            self.scratch_textures.release(scratch_b);
        }

        let composite_uniforms =
            build_blur_composite_uniforms(viewport, &scratch_a, job, texel_size);
        let (uniform_slot, texture_bind_group) =
            self.build_blur_composite_bind_groups(&scratch_a, &composite_uniforms);

        BlurOutput {
            final_texture: scratch_a,
            uniform_slot,
            texture_bind_group,
        }
    }

    /// Stage the two per-job inner-pass uniforms on the uniform ring: the
    /// pseudo-viewport uniform for the unified/rounded-rect/path-AA
    /// pipelines, and the line-AA uniform for the line-AA pipeline. Both
    /// use the scratch texture's quantised size as the pseudo-viewport
    /// so the inner primitives map correctly to the scratch's NDC.
    fn stage_blur_inner_uniforms(
        &mut self,
        scratch_a: &super::scratch_textures::ScratchTexture,
    ) -> ScratchPassUniforms {
        let pseudo_viewport = Uniforms {
            viewport_size: [scratch_a.key.width as f32, scratch_a.key.height as f32],
            origin_offset: [0.0, 0.0],
        };
        let scratch_uniform = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::Unified,
            &pseudo_viewport,
        );
        let scratch_line_aa_uniforms = LineAAUniforms::new(
            scratch_a.key.width as f32,
            scratch_a.key.height as f32,
            LINE_AA_INV_LUT_RANGE_HALF,
        );
        let scratch_line_aa = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::LineAa,
            &scratch_line_aa_uniforms,
        );
        ScratchPassUniforms {
            scratch_uniform,
            scratch_line_aa,
        }
    }

    /// Render the inner subtree into `scratch_a`. The unified pipeline
    /// expects pixel coords; the pseudo-viewport in `uniforms` is sized
    /// to the scratch texture so primitives map to its NDC.
    fn render_blur_inner_subtree(
        &self,
        encoder: &mut CommandEncoder,
        scratch_a: &super::scratch_textures::ScratchTexture,
        uniforms: &ScratchPassUniforms,
        job: &BlurJob,
    ) {
        // Phase B.5: shape pipelines declare a depth-stencil state, so
        // this offscreen pass needs a matching depth attachment. Blur
        // jobs are rare (one per blur group per frame); allocate
        // transiently rather than caching.
        let depth_texture = self.alloc_offscreen_depth_attachment(
            scratch_a.key.width,
            scratch_a.key.height,
            "kui_blur_inner_depth",
        );
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kui_blur_inner_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &scratch_a.view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        let full_scissor = ScissorRect {
            x: 0,
            y: 0,
            width: scratch_a.key.width,
            height: scratch_a.key.height,
        };
        let mut current_pipeline: Option<BoundPipeline> = None;
        let mut bound = SlotZeroUniforms::default();

        for batch in &job.batches {
            let DrawBatch::Geometry {
                pipeline,
                scissor,
                is_opaque,
                // Scratch passes own their own depth attachment cleared
                // to 0.0 each pass — no pre-slice fragments to test
                // against — so the `no_depth` flag from boundary-slice
                // dispatch is meaningless here. Ignore it.
                no_depth: _,
                // A slice's uniform override is only set while a slice
                // of plain geometry is tessellated. Such a slice holds
                // no group, so no scratch batch carries one, and the
                // scratch pass binds its own uniforms.
                uniform_override: _,
                start_index,
                end_index,
            } = *batch
            else {
                continue;
            };
            // audit C-020 regression: batch scissors were built
            // against the job's (unquantised) content size; the
            // attachment is the quantised scratch. Clamp at the choke
            // point — an escaped scissor would make wgpu reject the
            // frame's whole command buffer at submit.
            let Some(scissor) = scissor.unwrap_or(full_scissor).intersect(full_scissor) else {
                continue;
            };
            let variant = if is_opaque {
                PipelineVariant::Opaque
            } else {
                PipelineVariant::Translucent
            };
            let desired = BoundPipeline::geometry(pipeline, variant);
            if current_pipeline != Some(desired) {
                self.bind_scratch_pass_pipeline(
                    &mut pass, &mut bound, pipeline, is_opaque, uniforms,
                );
                pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                current_pipeline = Some(desired);
            }
            pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            pass.draw_indexed(start_index..end_index, 0, 0..1);
            metrics().inc_render_draw_calls(1);
        }
    }

    fn bind_scratch_pass_pipeline<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'_>,
        bound: &mut SlotZeroUniforms<'a>,
        pipeline: GeometryPipeline,
        is_opaque: bool,
        uniforms: &ScratchPassUniforms,
    ) {
        match pipeline {
            GeometryPipeline::Unified => {
                let pipeline = if is_opaque {
                    &self.pipeline_opaque
                } else {
                    &self.pipeline
                };
                let (uniform, offset) = self.uniform_ring.bind(uniforms.scratch_uniform);
                pass.set_pipeline(pipeline);
                bound.bind(pass, uniform, offset);
                pass.set_bind_group(1, self.atlas.bind_group(), &[]);
                pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            }
            GeometryPipeline::RoundedRect => {
                let pipeline = if is_opaque {
                    &self.rounded_rect_pipeline_opaque
                } else {
                    &self.rounded_rect_pipeline
                };
                let (uniform, offset) = self.uniform_ring.bind(uniforms.scratch_uniform);
                pass.set_pipeline(pipeline);
                bound.bind(pass, uniform, offset);
                pass.set_vertex_buffer(0, self.rounded_rect_vertex_buffer.slice(..));
            }
            GeometryPipeline::LineAA => {
                let pipeline = if is_opaque {
                    &self.line_aa_pipeline_opaque
                } else {
                    &self.line_aa_pipeline
                };
                let (uniform, offset) = self.uniform_ring.bind(uniforms.scratch_line_aa);
                pass.set_pipeline(pipeline);
                bound.bind(pass, uniform, offset);
                pass.set_bind_group(1, &self.line_aa_lut_bind_group, &[]);
                pass.set_vertex_buffer(0, self.line_aa_vertex_buffer.slice(..));
            }
            GeometryPipeline::PathAA => {
                let pipeline = if is_opaque {
                    &self.path_aa_pipeline_opaque
                } else {
                    &self.path_aa_pipeline
                };
                let (uniform, offset) = self.uniform_ring.bind(uniforms.scratch_uniform);
                pass.set_pipeline(pipeline);
                bound.bind(pass, uniform, offset);
                pass.set_vertex_buffer(0, self.path_aa_vertex_buffer.slice(..));
            }
        }
    }

    /// Stage the composite-quad uniforms on the uniform ring and fetch the
    /// scratch texture's bind group: what the matching
    /// `DrawBatch::BlurComposite` boundary will draw with.
    fn build_blur_composite_bind_groups(
        &mut self,
        scratch_a: &super::scratch_textures::ScratchTexture,
        composite_uniforms: &BlurUniforms,
    ) -> (UniformSlot, std::sync::Arc<wgpu::BindGroup>) {
        let uniform_slot = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::Blur,
            composite_uniforms,
        );
        // Memoized per texture lifetime (audit E9).
        let texture_bind_group = scratch_a.blur_texture_bind_group(
            &self.device,
            &self.blur_texture_bind_group_layout,
            &self.blur_sampler,
            &mut self.frame_work.bind_groups_created,
        );
        (uniform_slot, texture_bind_group)
    }

    /// For each [`ShaderEffectJob`], render the inner subtree into a
    /// scratch texture, stage the engine and user uniforms on the uniform
    /// ring and fetch the scratch texture's bind group: what the matching
    /// `DrawBatch::ShaderEffectComposite` boundary will use to composite
    /// the result through the user fragment shader.
    pub(super) fn render_shader_effect_jobs(
        &mut self,
        encoder: &mut CommandEncoder,
        viewport: Size,
        jobs: &[ShaderEffectJob],
    ) -> Vec<ShaderEffectOutput> {
        if jobs.is_empty() {
            return Vec::new();
        }
        profiling::scope!("unified::render_shader_effect_jobs");
        let mut outputs = Vec::with_capacity(jobs.len());

        for job in jobs {
            let key = self.scratch_textures.key(
                job.scratch_width,
                job.scratch_height,
                self.scratch_format,
            );
            let scratch = self.scratch_textures.acquire(key);
            let uniforms = self.build_shader_effect_scratch_uniforms(&scratch);
            self.render_shader_effect_inner_subtree(encoder, &scratch, &uniforms, &job.batches);
            self.frame_work.effect_copies += 1;
            let (engine_slot, user_slot, texture_bind_group) =
                self.build_shader_effect_composite_bind_groups(&scratch, job, viewport);
            outputs.push(ShaderEffectOutput {
                final_texture: scratch,
                shader_id: job.shader_id,
                engine_slot,
                user_slot,
                texture_bind_group,
            });
        }

        outputs
    }

    /// Stage the per-job uniforms consumed by the inner shader-effect pass
    /// on the uniform ring. Mirrors `stage_blur_inner_uniforms`.
    fn build_shader_effect_scratch_uniforms(
        &mut self,
        scratch: &super::scratch_textures::ScratchTexture,
    ) -> ScratchPassUniforms {
        let pseudo_viewport = Uniforms {
            viewport_size: [scratch.key.width as f32, scratch.key.height as f32],
            origin_offset: [0.0, 0.0],
        };
        let scratch_uniform = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::Unified,
            &pseudo_viewport,
        );
        let scratch_line_aa_uniforms = LineAAUniforms::new(
            scratch.key.width as f32,
            scratch.key.height as f32,
            LINE_AA_INV_LUT_RANGE_HALF,
        );
        let scratch_line_aa = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::LineAa,
            &scratch_line_aa_uniforms,
        );
        ScratchPassUniforms {
            scratch_uniform,
            scratch_line_aa,
        }
    }

    /// Render the inner subtree of a shader-effect job into `scratch`,
    /// matching the unified/rounded-rect/line-AA/path-AA pipelines via
    /// the shared `bind_scratch_pass_pipeline`. Non-geometry batches are
    /// skipped — `tessellate_primitives_scratch` only emits Geometry.
    fn render_shader_effect_inner_subtree(
        &self,
        encoder: &mut CommandEncoder,
        scratch: &super::scratch_textures::ScratchTexture,
        uniforms: &ScratchPassUniforms,
        batches: &[DrawBatch],
    ) {
        // Phase B.5: shape pipelines bound below declare a depth-stencil
        // state — attach a transient depth texture sized to the scratch.
        let depth_texture = self.alloc_offscreen_depth_attachment(
            scratch.key.width,
            scratch.key.height,
            "kui_shader_effect_inner_depth",
        );
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kui_shader_effect_inner_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &scratch.view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        let full_scissor = ScissorRect {
            x: 0,
            y: 0,
            width: scratch.key.width,
            height: scratch.key.height,
        };
        let mut current_pipeline: Option<BoundPipeline> = None;
        let mut bound = SlotZeroUniforms::default();

        for batch in batches {
            let DrawBatch::Geometry {
                pipeline,
                scissor,
                is_opaque,
                // See the matching comment in the blur-inner scratch
                // dispatch above — scratch passes have their own depth
                // attachment, so the boundary-slice `no_depth` flag is
                // meaningless here. So is its uniform override.
                no_depth: _,
                uniform_override: _,
                start_index,
                end_index,
            } = *batch
            else {
                continue;
            };
            // audit C-020 regression: same clamp as the blur-inner
            // scratch dispatch above — the attachment is the quantised
            // scratch, and an escaped scissor rejects the whole
            // command buffer.
            let Some(scissor) = scissor.unwrap_or(full_scissor).intersect(full_scissor) else {
                continue;
            };
            let variant = if is_opaque {
                PipelineVariant::Opaque
            } else {
                PipelineVariant::Translucent
            };
            let desired = BoundPipeline::geometry(pipeline, variant);
            if current_pipeline != Some(desired) {
                self.bind_scratch_pass_pipeline(
                    &mut pass, &mut bound, pipeline, is_opaque, uniforms,
                );
                pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                current_pipeline = Some(desired);
            }

            pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);
            pass.draw_indexed(start_index..end_index, 0, 0..1);
            metrics().inc_render_draw_calls(1);
        }
    }

    /// Stage a shader-effect job's two composite uniforms on the uniform
    /// ring, engine uniforms (dest rect in NDC and the uv_rect selecting
    /// the in-use scratch sub-region) and user uniforms (job-supplied
    /// bytes), and fetch the bind group of its scratch texture and sampler.
    /// A request past the device's limit gets a smaller texture
    /// (`ScratchTexturePool::key` clamps it), so `uv_rect` then reaches
    /// past 1 and the dest past the texture's extent samples its edge (the
    /// sampler clamps to the edge).
    fn build_shader_effect_composite_bind_groups(
        &mut self,
        scratch: &super::scratch_textures::ScratchTexture,
        job: &ShaderEffectJob,
        viewport: Size,
    ) -> (UniformSlot, UniformSlot, std::sync::Arc<wgpu::BindGroup>) {
        let viewport_w = viewport.width.max(1.0);
        let viewport_h = viewport.height.max(1.0);
        let engine_uniforms = ShaderEngineUniforms {
            dest_rect_ndc: [
                pixel_x_to_ndc(job.dest_rect[0], viewport_w),
                pixel_y_to_ndc(job.dest_rect[1], viewport_h),
                pixel_x_to_ndc(job.dest_rect[2], viewport_w),
                pixel_y_to_ndc(job.dest_rect[3], viewport_h),
            ],
            uv_rect: [
                0.0,
                0.0,
                job.scratch_width as f32 / scratch.key.width as f32,
                job.scratch_height as f32 / scratch.key.height as f32,
            ],
            // Placeholder, not a batch_sort depth slot. Effect-flavor
            // pipelines are built with the DepthNoop depth state
            // (audit E3: `Always` compare, no depth write — see
            // `shader_pipelines::depth_variant_for_flavor`), so this
            // value never participates in a depth test; painter-order
            // dispatch position carries visibility, exactly like the
            // blur composites and boundary replays. Pre-E3 the
            // GreaterEqual pipeline depth-rejected the composite
            // wherever any opaque primitive wrote a positive depth.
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

        let user_bytes = job.uniforms.bytes();
        let user_slot = self.uniform_ring.push_bytes(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::ShaderUser {
                size: user_bytes.len() as u32,
            },
            user_bytes,
        );

        // Memoized per texture lifetime (audit E9).
        let texture_bind_group = scratch.blur_texture_bind_group(
            &self.device,
            &self.blur_texture_bind_group_layout,
            &self.blur_sampler,
            &mut self.frame_work.bind_groups_created,
        );

        (engine_slot, user_slot, texture_bind_group)
    }

    /// Run a single Gaussian blur pass from `src` into `dst` using the
    /// supplied uniforms, staged on the uniform ring.
    pub(super) fn run_blur_pass(
        &mut self,
        encoder: &mut CommandEncoder,
        label: &'static str,
        src: &ScratchTexture,
        dst: &ScratchTexture,
        uniforms: &BlurUniforms,
    ) {
        self.frame_work.effect_blur_passes += 1;
        let uniform_slot = self.uniform_ring.push(
            &self.device,
            &mut self.frame_arena_pool,
            self.pipelines.layouts(),
            UniformLayout::Blur,
            uniforms,
        );
        // Memoized per texture lifetime (audit E9) — the H and V
        // passes and the composite all reuse the texture's cached
        // bind group instead of creating one per pass per frame.
        let texture_bind_group = src.blur_texture_bind_group(
            &self.device,
            &self.blur_texture_bind_group_layout,
            &self.blur_sampler,
            &mut self.frame_work.bind_groups_created,
        );

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &dst.view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let (uniform, offset) = self.uniform_ring.bind(uniform_slot);
        pass.set_pipeline(&self.blur_pipeline);
        bind_uniforms(&mut pass, 0, uniform, offset);
        pass.set_bind_group(1, texture_bind_group.as_ref(), &[]);
        pass.draw(0..6, 0..1);
        metrics().inc_render_draw_calls(1);
    }
}
