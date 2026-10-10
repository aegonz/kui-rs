use super::{AtlasGlyph, Buffer, CacheKey, RasterizedGlyph, Size};

/// Per-frame uniform override for a boundary-slice batch whose vertex
/// bytes encode the captured-frame world position but need to draw at
/// the current frame's position (translate-only animated boundary,
/// pre-promotion). The batch is a [`DrawBatch::BoundaryGeometry`] replay
/// of retained geometry, or the [`DrawBatch::Geometry`] of a slice drawn
/// uncached from the same captured-frame bytes.
///
/// Built by [`super::UnifiedRenderer::get_or_create_boundary_uniform_override`]
/// during the main pass's batch-emission phase; consumed by
/// [`super::UnifiedRenderer::dispatch_boundary_geometry`] and
/// [`super::UnifiedRenderer::dispatch_geometry`] when the matching
/// batch carries `uniform_override = Some(index)`. Two bind groups
/// because the line-AA pipeline uses a different uniform struct
/// (`LineAAUniforms`) with the origin_offset packed into the unused
/// `viewport_size.zw` lanes.
#[derive(Debug)]
pub(super) struct BoundaryUniformOverride {
    /// Origin offset (in *physical* pixels) this override encodes —
    /// used as the dedup key so two boundaries with the same delta
    /// share one set of bind groups per frame.
    pub(super) origin_offset_px: [f32; 2],
    /// Bind group for the unified / rounded-rect / path-AA pipelines.
    pub(super) unified_bg: wgpu::BindGroup,
    /// Bind group for the line-AA pipeline.
    pub(super) line_aa_bg: wgpu::BindGroup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ScissorRect {
    pub(super) x: u32,
    pub(super) y: u32,
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ClipScissor {
    Unclipped,
    Clipped(ScissorRect),
    Culled,
}

/// A recorded clip rect (logical pixels) in the tessellators'
/// physical-pixel `[left, top, right, bottom]` encoding.
///
/// In that encoding a negative bottom means "no clip"
/// ([`UnifiedVertex::NO_CLIP`](super::super::types::UnifiedVertex::NO_CLIP)),
/// and a clip that ends above the top edge of the surface has a negative
/// bottom too. Scaled as it was recorded, such a clip read as no clip at
/// all. What it should have hidden was drawn in full wherever it reached
/// into the surface, and a boundary entry populated under it passed for
/// one that holds its whole capture and covers every clip (PF-17).
///
/// The bottom of such a clip is raised to the surface's top edge. The clip
/// still holds no pixel of the surface, so [`ScissorRect::from_clip`] culls
/// what is drawn under it; and it is a clip to everything that compares
/// clips, with the left, top and right edges it had.
#[inline]
pub(super) fn physical_clip(clip: crate::layout::Rect, scale_factor: f32) -> [f32; 4] {
    [
        clip.left() * scale_factor,
        clip.top() * scale_factor,
        clip.right() * scale_factor,
        (clip.bottom() * scale_factor).max(0.0),
    ]
}

/// One unit of GPU work emitted by the tessellator, in primitive order.
///
/// Geometry batches are drawn through the unified pipeline (primitives
/// tessellated to triangles + atlas sample). Blur composite batches
/// switch to the composite pipeline and sample a scratch texture
/// produced earlier in the frame by [`BlurJob`](super::BlurJob).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum GeometryPipeline {
    Unified,
    RoundedRect,
    /// Shader-side line/stroke antialiasing via a 1-D Gaussian LUT.
    /// Emitted by `tessellate_line_aa` for `Primitive::Line`. Stroked
    /// `Primitive::Path` segments stay on the unified-feather path until
    /// path-stroke migration ships in Phase 3B.6.
    LineAA,
    /// Shader-side path antialiasing using `smoothstep(fwidth(d))` over
    /// a per-vertex signed-distance attribute. Emitted by
    /// `tessellate_path_aa` for `Primitive::Path` to replace the
    /// per-primitive 1-pixel extruded feather band with screen-space
    /// correct coverage.
    PathAA,
}

impl GeometryPipeline {
    /// Every geometry pipeline, each at its own [`Self::slot`]: the order
    /// of whatever is kept once per pipeline.
    pub(super) const ALL: [Self; 4] =
        [Self::Unified, Self::RoundedRect, Self::LineAA, Self::PathAA];

    /// The pipeline's place in [`Self::ALL`].
    pub(super) const fn slot(self) -> usize {
        match self {
            Self::Unified => 0,
            Self::RoundedRect => 1,
            Self::LineAA => 2,
            Self::PathAA => 3,
        }
    }

    /// The size of one vertex in the pipeline's vertex buffers, in bytes.
    pub(super) const fn vertex_stride(self) -> usize {
        use super::super::types::{LineAAVertex, PathAAVertex, RoundedRectVertex, UnifiedVertex};
        match self {
            Self::Unified => std::mem::size_of::<UnifiedVertex>(),
            Self::RoundedRect => std::mem::size_of::<RoundedRectVertex>(),
            Self::LineAA => std::mem::size_of::<LineAAVertex>(),
            Self::PathAA => std::mem::size_of::<PathAAVertex>(),
        }
    }

    /// Map a `batch_sort::PipelineTier` into the matching
    /// `GeometryPipeline` for geometry batch dispatch.
    ///
    /// Returns `None` for tiers that don't correspond to a geometry
    /// pipeline (`Backdrop`, `Shader`) — those primitives dispatch
    /// through their own bespoke composite paths, not as
    /// `DrawBatch::Geometry`. `Image` maps to `Unified` because
    /// `tessellate_image` writes to the unified vertex buffer with
    /// atlas UVs (the `Image` tier is a *coalesce-key* dimension, not
    /// a separate dispatch pipeline).
    ///
    /// Phase C.1.3.5 follow-up: this is the **single source of truth**
    /// for "which geometry pipeline does this primitive use." Both
    /// `emit_v2_batch` (main-pass coalesced dispatch) and
    /// `tessellate_primitive_and_push_batch` (scratch-pass per-
    /// primitive dispatch) route through this mapping so they cannot
    /// drift. The buffer-inspection fallback that the Phase B-era
    /// `tessellate_primitive_and_push_batch` used to compute its own
    /// pipeline classification has been removed; the classifier in
    /// `batch_sort::pipeline_for` is the only source.
    pub(super) fn from_tier(tier: super::batch_sort::PipelineTier) -> Option<Self> {
        use super::batch_sort::PipelineTier;
        match tier {
            PipelineTier::Unified | PipelineTier::Image => Some(Self::Unified),
            PipelineTier::RoundedRect => Some(Self::RoundedRect),
            PipelineTier::LineAA => Some(Self::LineAA),
            PipelineTier::PathAA => Some(Self::PathAA),
            PipelineTier::Backdrop | PipelineTier::Shader => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum DrawBatch {
    /// Triangle range from the unified vertex/index buffers, with an
    /// optional scissor.
    ///
    /// `is_opaque` selects between the two pipeline variants created
    /// in B.5.3 (translucent: `SrcOver` blend, no depth-write; opaque:
    /// `Src` blend, depth-write enabled). The dispatcher binds the
    /// matching variant when this batch is drawn. Mixed-opacity
    /// primitives never coalesce — see [`DrawBatch::push`].
    ///
    /// `no_depth` (Phase C.1.2.5) is set by the snapshot path of
    /// `try_handle_boundary_slice` for its just-tessellated boundary
    /// content — those vertices carry the legacy `depth = 0.0`
    /// placeholder and would fail the v2 main pass's `GreaterEqual`
    /// depth test against any positive pre-slice depth. When set,
    /// `no_depth` overrides `is_opaque`: the dispatcher binds the
    /// depth-noop variant (`Always` compare, no depth write).
    /// Surrounding (non-boundary) batches set `no_depth = false`.
    ///
    /// `uniform_override` has the meaning it has on
    /// [`Self::BoundaryGeometry`]: an index into
    /// `UnifiedRenderer::scratch_boundary_uniform_overrides` whose
    /// `origin_offset` moves the vertices at draw time. It is set for a
    /// boundary slice that is drawn uncached under a translate-only
    /// `replay_delta` (its population is deferred, or lands this
    /// frame): the just-tessellated bytes sit at the captured-frame
    /// position, exactly like the retained bytes a replay offsets.
    /// `None` binds the frame-global uniform.
    Geometry {
        pipeline: GeometryPipeline,
        scissor: Option<ScissorRect>,
        is_opaque: bool,
        no_depth: bool,
        uniform_override: Option<u32>,
        start_index: u32,
        end_index: u32,
    },
    /// Triangle range from the *retained boundary* vertex/index
    /// buffers (Phase 4 stable-slot allocator), with an optional
    /// scissor. `first_index` and `index_count` index into the shared
    /// boundary index buffer; `base_vertex` adds to every fetched
    /// index to reach the entry's block in the per-pipeline boundary
    /// vertex buffer. It is negative when the block begins before the
    /// vertices did in the frame the indices were tessellated in.
    ///
    /// `uniform_override` indexes into
    /// `UnifiedRenderer::scratch_boundary_uniform_overrides` when this
    /// batch needs a non-default `origin_offset` uniform — used for
    /// pre-promotion replay of an animated boundary whose cached
    /// vertex bytes encode the captured-frame world position
    /// (Wave 1 Phase 6 follow-up). `None` means the default
    /// frame-global uniform (origin_offset = 0) — the steady-state
    /// case for non-animated boundaries.
    ///
    /// `is_opaque` selects between the two pipeline variants from
    /// B.5.3 — same semantics as [`Self::Geometry`]. Cached at
    /// snapshot time from the underlying primitive's classification
    /// (see [`super::boundary_cache::CachedSegment`]).
    ///
    /// Under v2 dispatch (Phase C.1.2.5) the cached vertex bytes
    /// carry `depth = 0.0` placeholders, so the boundary-replay
    /// dispatch always binds the depth-noop pipeline variant
    /// regardless of `is_opaque`. Painter's order is preserved by
    /// batch_sort's BoundarySlice barrier (the slice's batches are
    /// dispatched at the correct submission-order position).
    BoundaryGeometry {
        pipeline: GeometryPipeline,
        scissor: Option<ScissorRect>,
        is_opaque: bool,
        first_index: u32,
        index_count: u32,
        base_vertex: i32,
        uniform_override: Option<u32>,
    },
    /// Composite the blur job at `job_index` into the main pass at
    /// `dest_rect` (in viewport pixel coordinates), respecting `scissor`
    /// from the surrounding clip stack.
    BlurComposite {
        job_index: usize,
        dest_rect: [f32; 4],
        scissor: Option<ScissorRect>,
    },
    /// Composite a renderer-owned static vector graphic cache entry at
    /// `job_index` into the main pass.
    StaticGraphicComposite {
        job_index: usize,
        dest_rect: [f32; 4],
        scissor: Option<ScissorRect>,
    },
    /// Paint a user shader's fragment program over `dest_rect`. The
    /// bind groups for the engine + user uniforms are stored in the
    /// renderer's `scratch_shader_paint_jobs` at `job_index`.
    ShaderPaint {
        job_index: usize,
        dest_rect: [f32; 4],
        scissor: Option<ScissorRect>,
    },
    /// Composite a shader-effect job: the subtree at `job_index` has
    /// been rendered into a scratch texture, and the user fragment
    /// shader composes it over `dest_rect` in the main pass.
    ShaderEffectComposite {
        job_index: usize,
        dest_rect: [f32; 4],
        scissor: Option<ScissorRect>,
    },
    /// Composite a snapshotted retained-boundary raster texture at
    /// `dest_rect`. The snapshot is the previously-rendered RGBA result
    /// of all the boundary's `BoundaryGeometry` triangles, captured into
    /// a scratch texture once at promotion time. Replaces N
    /// pipeline-segmented draws with one textured-quad composite for
    /// boundaries stable for >= `PROMOTION_THRESHOLD` cache-hit frames.
    /// `job_index` selects from the renderer's
    /// `scratch_boundary_raster_composite_jobs`. See ADR-002.
    /// Scaffolding for B5 — wired up by promotion + composite-dispatch
    /// commits (B5.5 / B5.6).
    #[allow(dead_code)]
    RasterCacheComposite {
        job_index: usize,
        dest_rect: [f32; 4],
        scissor: Option<ScissorRect>,
    },
    /// Sample the framebuffer behind `dest_rect`, blur it, and composite
    /// the blurred result back at `dest_rect`. Splits the unified main
    /// pass into sub-passes around the boundary so the framebuffer can be
    /// copied between sub-passes.
    BackdropBlurComposite {
        /// Index into `scratch_backdrop_blur_jobs`.
        job_index: usize,
        /// Destination rect in viewport pixel coordinates (where to
        /// composite the blurred result).
        dest_rect: [f32; 4],
        /// Source rect in viewport pixel coordinates (which area of the
        /// framebuffer to sample). Usually equals `dest_rect`.
        source_rect: [f32; 4],
        /// Effective Gaussian blur radius in physical pixels.
        radius: f32,
        scissor: Option<ScissorRect>,
    },
}

#[derive(Debug)]
pub(super) struct PooledBuffer {
    pub(super) buffer: Buffer,
    pub(super) capacity: usize,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct RoundedRectKey {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) radii: [u32; 4],
}

pub(super) struct FrameGlyph {
    pub(super) key: CacheKey,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bearing_x: i32,
    pub(super) bearing_y: i32,
    pub(super) data: Vec<u8>,
    pub(super) is_color: bool,
}

impl ScissorRect {
    pub(super) fn from_viewport(viewport: Size) -> Option<Self> {
        let width = viewport.width.ceil().max(0.0) as u32;
        let height = viewport.height.ceil().max(0.0) as u32;

        (width > 0 && height > 0).then_some(Self {
            x: 0,
            y: 0,
            width,
            height,
        })
    }

    pub(super) fn from_clip(clip_rect: [f32; 4], viewport: Size) -> ClipScissor {
        if clip_rect[3] < 0.0 {
            return ClipScissor::Unclipped;
        }

        let viewport_width = viewport.width.ceil().max(0.0);
        let viewport_height = viewport.height.ceil().max(0.0);
        if viewport_width <= 0.0 || viewport_height <= 0.0 {
            return ClipScissor::Culled;
        }

        let min_x = clip_rect[0].floor().clamp(0.0, viewport_width) as u32;
        let min_y = clip_rect[1].floor().clamp(0.0, viewport_height) as u32;
        let max_x = clip_rect[2].ceil().clamp(0.0, viewport_width) as u32;
        let max_y = clip_rect[3].ceil().clamp(0.0, viewport_height) as u32;

        if max_x > min_x && max_y > min_y {
            ClipScissor::Clipped(Self {
                x: min_x,
                y: min_y,
                width: max_x - min_x,
                height: max_y - min_y,
            })
        } else {
            ClipScissor::Culled
        }
    }

    pub(super) fn intersect(self, other: Self) -> Option<Self> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());

        if right > left && bottom > top {
            Some(Self {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            })
        } else {
            None
        }
    }

    /// Translate by a float pixel offset and clamp into `target`
    /// (audit C-020 regression). Used by the boundary raster capture
    /// pass to carry a main-viewport-space segment scissor into
    /// scratch-local space — the same `origin_offset` translation the
    /// segment's vertices get — before it reaches `set_scissor_rect`.
    /// Returns `None` when nothing of the rect lands inside `target`;
    /// the caller skips the draw.
    pub(super) fn translate_clamped(self, dx: f32, dy: f32, target: Self) -> Option<Self> {
        let left = (f64::from(self.x) + f64::from(dx)).floor().max(0.0);
        let top = (f64::from(self.y) + f64::from(dy)).floor().max(0.0);
        let right = (f64::from(self.right()) + f64::from(dx)).ceil();
        let bottom = (f64::from(self.bottom()) + f64::from(dy)).ceil();
        if right <= left || bottom <= top {
            return None;
        }
        Self {
            x: left as u32,
            y: top as u32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        }
        .intersect(target)
    }

    pub(super) fn right(self) -> u32 {
        self.x + self.width
    }

    pub(super) fn bottom(self) -> u32 {
        self.y + self.height
    }
}

impl DrawBatch {
    pub(super) fn push(
        batches: &mut Vec<Self>,
        pipeline: GeometryPipeline,
        clip_rect: [f32; 4],
        viewport: Size,
        is_opaque: bool,
        start_index: u32,
        end_index: u32,
    ) {
        Self::push_with_depth_mode(
            batches,
            pipeline,
            clip_rect,
            viewport,
            is_opaque,
            /*no_depth=*/ false,
            /*uniform_override=*/ None,
            start_index,
            end_index,
        );
    }

    /// Variant of [`Self::push`] that lets the caller force the
    /// depth-noop pipeline variant (Phase C.1.2.5) by passing
    /// `no_depth = true`. Used by the snapshot path of
    /// `try_handle_boundary_slice` after its per-primitive
    /// `tessellate_one_primitive` calls — those just-tessellated
    /// batches carry the legacy `depth = 0.0` placeholders and must
    /// dispatch through the no-depth variant. Regular callers should
    /// use [`Self::push`].
    ///
    /// `uniform_override` tags the batch with a boundary slice's
    /// `origin_offset` uniform (see [`Self::Geometry`]); every other
    /// caller passes `None`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_with_depth_mode(
        batches: &mut Vec<Self>,
        pipeline: GeometryPipeline,
        clip_rect: [f32; 4],
        viewport: Size,
        is_opaque: bool,
        no_depth: bool,
        uniform_override: Option<u32>,
        start_index: u32,
        end_index: u32,
    ) {
        if start_index == end_index {
            return;
        }

        let scissor = match ScissorRect::from_clip(clip_rect, viewport) {
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(scissor) => Some(scissor),
            ClipScissor::Culled => return,
        };

        // Coalesce contiguous geometry batches that share the same
        // (pipeline, scissor, opacity, no_depth, uniform_override).
        // All five are load-bearing dispatch keys (B.5.3 / C.1.2.5:
        // opaque + depth variants are physically distinct
        // `RenderPipeline`s with different blend / depth-write /
        // depth-compare; the uniform override is the bind group that
        // positions the vertices). Two adjacent primitives that
        // disagree on any of the five must therefore stay in separate
        // batches.
        if let Some(Self::Geometry {
            pipeline: last_pipeline,
            scissor: last_scissor,
            is_opaque: last_opaque,
            no_depth: last_no_depth,
            uniform_override: last_uniform_override,
            end_index: last_end,
            ..
        }) = batches.last_mut()
            && *last_pipeline == pipeline
            && *last_scissor == scissor
            && *last_opaque == is_opaque
            && *last_no_depth == no_depth
            && *last_uniform_override == uniform_override
            && *last_end == start_index
        {
            *last_end = end_index;
            return;
        }

        batches.push(Self::Geometry {
            pipeline,
            scissor,
            is_opaque,
            no_depth,
            uniform_override,
            start_index,
            end_index,
        });
    }

    /// Push a blur composite batch — never coalesces, always preserves
    /// the primitive-order z position.
    pub(super) fn push_blur_composite(
        batches: &mut Vec<Self>,
        clip_rect: [f32; 4],
        viewport: Size,
        job_index: usize,
        dest_rect: [f32; 4],
    ) {
        let scissor = match ScissorRect::from_clip(clip_rect, viewport) {
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(scissor) => Some(scissor),
            ClipScissor::Culled => return,
        };
        batches.push(Self::BlurComposite {
            job_index,
            dest_rect,
            scissor,
        });
    }

    /// Push a static graphic composite batch — never coalesces, preserving
    /// the graphic's primitive-order z position.
    pub(super) fn push_static_graphic_composite(
        batches: &mut Vec<Self>,
        clip_rect: [f32; 4],
        viewport: Size,
        job_index: usize,
        dest_rect: [f32; 4],
    ) {
        let scissor = match ScissorRect::from_clip(clip_rect, viewport) {
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(scissor) => Some(scissor),
            ClipScissor::Culled => return,
        };
        batches.push(Self::StaticGraphicComposite {
            job_index,
            dest_rect,
            scissor,
        });
    }

    /// Push a shader-paint batch — never coalesces. The accompanying
    /// `ShaderPaintJob` (in the renderer's scratch buffer at `job_index`)
    /// holds the bind groups for the engine + user uniforms.
    pub(super) fn push_shader_paint(
        batches: &mut Vec<Self>,
        clip_rect: [f32; 4],
        viewport: Size,
        job_index: usize,
        dest_rect: [f32; 4],
    ) {
        let scissor = match ScissorRect::from_clip(clip_rect, viewport) {
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(scissor) => Some(scissor),
            ClipScissor::Culled => return,
        };
        batches.push(Self::ShaderPaint {
            job_index,
            dest_rect,
            scissor,
        });
    }

    /// Push a shader-effect composite batch — never coalesces. The
    /// accompanying `ShaderEffectJob` (rendered into a scratch texture
    /// before the main pass) is composed back through the user fragment
    /// shader at the matching boundary.
    pub(super) fn push_shader_effect_composite(
        batches: &mut Vec<Self>,
        clip_rect: [f32; 4],
        viewport: Size,
        job_index: usize,
        dest_rect: [f32; 4],
    ) {
        let scissor = match ScissorRect::from_clip(clip_rect, viewport) {
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(scissor) => Some(scissor),
            ClipScissor::Culled => return,
        };
        batches.push(Self::ShaderEffectComposite {
            job_index,
            dest_rect,
            scissor,
        });
    }

    /// Push a raster-cache composite batch — never coalesces, preserves
    /// the boundary's primitive-order z position. See ADR-002.
    /// Scaffolding for B5; wired in B5.6.
    #[allow(dead_code)]
    pub(super) fn push_raster_cache_composite(
        batches: &mut Vec<Self>,
        clip_rect: [f32; 4],
        viewport: Size,
        job_index: usize,
        dest_rect: [f32; 4],
    ) {
        let scissor = match ScissorRect::from_clip(clip_rect, viewport) {
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(scissor) => Some(scissor),
            ClipScissor::Culled => return,
        };
        batches.push(Self::RasterCacheComposite {
            job_index,
            dest_rect,
            scissor,
        });
    }

    /// Push a backdrop-blur composite batch. The boundary marks where the
    /// main pass must end so the framebuffer can be copied into a scratch
    /// texture, blurred, and composited.
    pub(super) fn push_backdrop_blur_composite(
        batches: &mut Vec<Self>,
        clip_rect: [f32; 4],
        viewport: Size,
        job_index: usize,
        dest_rect: [f32; 4],
        source_rect: [f32; 4],
        radius: f32,
    ) {
        let scissor = match ScissorRect::from_clip(clip_rect, viewport) {
            ClipScissor::Unclipped => None,
            ClipScissor::Clipped(scissor) => Some(scissor),
            ClipScissor::Culled => return,
        };
        batches.push(Self::BackdropBlurComposite {
            job_index,
            dest_rect,
            source_rect,
            radius,
            scissor,
        });
    }
}

#[cfg(test)]
impl RoundedRectKey {
    const QUANTIZATION: f32 = 2.0;

    pub(super) fn new(width: f32, height: f32, radii: [f32; 4]) -> Self {
        Self {
            width: Self::quantize(width),
            height: Self::quantize(height),
            radii: radii.map(Self::quantize),
        }
    }

    pub(super) fn width(self) -> f32 {
        Self::dequantize(self.width)
    }

    pub(super) fn height(self) -> f32 {
        Self::dequantize(self.height)
    }

    pub(super) fn radii(self) -> [f32; 4] {
        self.radii.map(Self::dequantize)
    }

    pub(super) fn quantize(value: f32) -> u32 {
        (value.max(0.0) * Self::QUANTIZATION).round() as u32
    }

    pub(super) fn dequantize(value: u32) -> f32 {
        value as f32 / Self::QUANTIZATION
    }
}

impl FrameGlyph {
    pub(super) fn from_rasterized(key: CacheKey, rasterized: &RasterizedGlyph) -> Self {
        Self {
            key,
            width: rasterized.width,
            height: rasterized.height,
            bearing_x: rasterized.bearing_x,
            bearing_y: rasterized.bearing_y,
            data: Self::atlas_data(rasterized),
            is_color: rasterized.is_color,
        }
    }

    pub(super) fn as_atlas_glyph(&self) -> AtlasGlyph<'_> {
        AtlasGlyph {
            key: self.key,
            width: self.width,
            height: self.height,
            bearing_x: self.bearing_x,
            bearing_y: self.bearing_y,
            data: &self.data,
            is_color: self.is_color,
        }
    }

    pub(super) fn atlas_data(rasterized: &RasterizedGlyph) -> Vec<u8> {
        if rasterized.is_color {
            rasterized.data.clone()
        } else {
            let mut rgba = Vec::with_capacity(rasterized.data.len() * 4);
            for coverage in &rasterized.data {
                rgba.extend_from_slice(&[255, 255, 255, *coverage]);
            }
            rgba
        }
    }
}
