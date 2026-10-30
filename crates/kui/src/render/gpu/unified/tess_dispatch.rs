//! Top-level tessellation dispatch over primitive lists.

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

use super::super::types::{LineAAVertex, PathAAVertex, RoundedRectVertex, UnifiedVertex};
use crate::render::{BoundarySlice, GroupEffect, Primitive};

use super::UnifiedRenderer;
use super::boundary_cache::CacheVersion;
use super::support::{DrawBatch, physical_clip};

impl UnifiedRenderer {
    /// Tessellate all primitives in order.
    ///
    /// `boundary_slices` carries per-`RepaintBoundary` annotations from
    /// the framework's primitive recording. Slices are only meaningful at
    /// the top-level call (recursive calls into groups pass `&[]`). For
    /// each top-level slice that is fully cacheable, the renderer either:
    /// 1. replays a prior frame's tessellation from
    ///    [`Self::boundary_geometry_cache`] when `cache_hit` is true and a
    ///    cache entry exists with matching [`CacheVersion`] that was
    ///    populated from the slice's capture, or
    /// 2. tessellates the slice normally and snapshots the resulting
    ///    vertex/index/batch contribution into the cache for next frame.
    ///
    /// `cache_version` gates cache reuse: viewport/scale changes drop the
    /// cache before this function runs (in [`Self::render`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_primitives(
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
        boundary_slices: &[BoundarySlice],
        cache_version: CacheVersion,
    ) {
        // Fast path: no boundary annotations → preserve the original
        // straight-line per-primitive loop with zero overhead.
        if boundary_slices.is_empty() {
            for primitive in primitives {
                self.tessellate_one_primitive(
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
                    cache_version,
                );
            }
            return;
        }

        // Build a position -> slice lookup. Slices whose indices have
        // been invalidated by a post-recording drain (a `with_blur` /
        // `with_compositing_group` enclosing the boundary) are filtered
        // out so they can't redirect tessellation onto wrong primitives.
        let mut slice_at_start: std::collections::HashMap<usize, &BoundarySlice> =
            std::collections::HashMap::with_capacity(boundary_slices.len());
        for slice in boundary_slices {
            if slice.start < slice.end && slice.end <= primitives.len() {
                slice_at_start.insert(slice.start, slice);
            }
        }

        let mut i = 0;
        while i < primitives.len() {
            if let Some(&slice) = slice_at_start.get(&i)
                && self.try_handle_boundary_slice(
                    slice,
                    primitives,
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
                    cache_version,
                )
            {
                i = slice.end;
                continue;
            }
            self.tessellate_one_primitive(
                &primitives[i],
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
                cache_version,
            );
            i += 1;
        }
    }

    /// Tessellate exactly one primitive at the top of the iteration.
    /// Extracted from [`Self::tessellate_primitives`] so the slice
    /// replay/snapshot wrapper can also re-enter it for the
    /// snapshot-mode cache-miss case.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tessellate_one_primitive(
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
        cache_version: CacheVersion,
    ) {
        // The three singletons count as tessellated here, before their own
        // early returns, as a leaf counts whether or not it emits geometry.
        // Every other leaf counts in `tessellate_primitive`, and a group's
        // children count where they land, so a group adds nothing itself.
        match primitive {
            Primitive::StaticGraphic(graphic) => {
                self.frame_work.tessellated_primitives += 1;
                self.tessellate_static_graphic(graphic, scale_factor, clip_rect, viewport, batches);
            }
            Primitive::BackdropBlur(b) => {
                self.frame_work.tessellated_primitives += 1;
                self.tessellate_backdrop_blur(b, scale_factor, clip_rect, viewport, batches);
            }
            Primitive::Shader(shader) => {
                self.frame_work.tessellated_primitives += 1;
                self.tessellate_shader_paint(shader, scale_factor, clip_rect, viewport, batches);
            }
            Primitive::Group(group) => {
                self.tessellate_group_primitive(
                    group,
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
                    cache_version,
                );
            }
            _ => {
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

    /// Dispatch a [`Primitive::Group`] through its [`GroupEffect`]
    /// runner if present, or fall through to a recursive
    /// `tessellate_primitives` with the group's own clip rect.
    #[allow(clippy::too_many_arguments)]
    fn tessellate_group_primitive(
        &mut self,
        group: &crate::render::primitives::GroupPrimitive,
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
        cache_version: CacheVersion,
    ) {
        if let Some(effect) = &group.effect {
            match effect {
                GroupEffect::Blur(radius) => self.tessellate_blur_group(
                    &group.primitives,
                    *radius,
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
                ),
                GroupEffect::VectorSupersample(policy) => self.tessellate_vector_supersample_group(
                    &group.primitives,
                    *policy,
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
                ),
                GroupEffect::Composite | GroupEffect::DrawingGroup { .. } => self
                    .tessellate_compositing_group(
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
                    ),
                GroupEffect::Shader {
                    shader_id,
                    uniforms,
                } => self.tessellate_shader_effect_group(
                    &group.primitives,
                    *shader_id,
                    uniforms.clone(),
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
                ),
                GroupEffect::Mask {
                    mask_primitive_count,
                } => self.tessellate_mask_fallback(
                    group,
                    *mask_primitive_count,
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
                ),
            }
            return;
        }

        self.tessellate_group_no_effect(
            group,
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
            cache_version,
        );
    }

    /// Recurse into the group's children using either the group's own
    /// `clip` rect (in CSS pixels, converted to physical pixels via
    /// `scale_factor`) or the inherited `clip_rect` if none was set.
    /// No-op `GroupEffect` means structural-only grouping for clipping.
    #[allow(clippy::too_many_arguments)]
    fn tessellate_group_no_effect(
        &mut self,
        group: &crate::render::primitives::GroupPrimitive,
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
        cache_version: CacheVersion,
    ) {
        let child_clip = group
            .clip
            .map_or(clip_rect, |rect| physical_clip(rect, scale_factor));
        self.tessellate_primitives(
            &group.primitives,
            white_uv,
            scale_factor,
            child_clip,
            viewport,
            vertices,
            rounded_rect_vertices,
            line_aa_vertices,
            path_aa_vertices,
            indices,
            batches,
            &[],
            cache_version,
        );
    }

    /// `GroupEffect::Mask` v1 fallback: alpha-mask compositing ships
    /// in a follow-up renderer phase, so for now skip the leading
    /// `mask_primitive_count` primitives and tessellate the content
    /// half through the compositing-group path.
    #[allow(clippy::too_many_arguments)]
    fn tessellate_mask_fallback(
        &mut self,
        group: &crate::render::primitives::GroupPrimitive,
        mask_primitive_count: u32,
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
        let split = (mask_primitive_count as usize).min(group.primitives.len());
        let content = &group.primitives[split..];
        self.tessellate_compositing_group(
            content,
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
