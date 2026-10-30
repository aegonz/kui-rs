//! `UnifiedRenderer::new` orchestration and idle-buffer shrink helpers.
//!
//! Each render pipeline (unified, rounded-rect, blur, static-graphic,
//! line-AA, path-AA, user-shader registry) builds its own bind group
//! layouts, samplers, and resources inside a dedicated sibling module
//! under `init/`. `new()` is the conductor: it threads shared
//! infrastructure (the uniform BGL, the blur texture BGL) between
//! builders and assembles the final `UnifiedRenderer`.

mod blur_pipeline;
mod compile;
mod line_aa_pipeline;
mod path_aa_pipeline;
mod rounded_rect_pipeline;
mod shader_pipelines;
mod static_graphic_pipeline;
mod unified_pipeline;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use wgpu::{Device, Queue, TextureFormat};

use lru::LruCache;

use crate::graphics::GpuErrorCount;
use crate::render::ShaderRegistry;
use crate::text::{GlyphRasterCache, TextSystem};

use super::UnifiedRenderer;
use super::boundary_buffers;
use super::boundary_cache::BoundaryCacheMap;
use super::frame_arena_pool;
use super::scratch_textures::ScratchTexturePool;
use super::upload_cache;

impl UnifiedRenderer {
    pub(super) const INITIAL_VERTEX_CAPACITY: usize = 16384;
    pub(super) const INITIAL_INDEX_CAPACITY: usize = 32768;
    pub(super) const BUFFER_POOL_LIMIT: usize = 4;
    /// Number of frames between shrink evaluations for scratch buffers.
    /// At 60 fps this is one second of observation before reclaiming a spike's
    /// capacity.
    const SCRATCH_SHRINK_WINDOW_FRAMES: u32 = 60;
    const STATIC_GRAPHIC_CACHE_CAPACITY: usize = 256;
    /// Room reserved for the blocks of entries a frame drops after it has
    /// replayed them: one for each boundary that has two slices in the
    /// frame, the second of which finds the first one's entry stale. A
    /// frame with more of them grows the list once.
    const RETIRED_BLOCKS_RESERVED: usize = 8;

    /// Create a new unified renderer.
    ///
    /// `gpu_errors` is the count of uncaptured errors on `device`, from the
    /// handler [`crate::graphics::install_gpu_error_handlers`] put on it
    /// (`GraphicsContext::gpu_errors` for a window's device). A count that
    /// moved since the renderer's last frame makes its next frame drop what
    /// it retained for its boundaries. Pass `GpuErrorCount::default()` for a
    /// device that keeps wgpu's own handler, which panics on the first
    /// uncaptured error.
    #[allow(
        clippy::too_many_lines,
        reason = "field initializer enumerates the renderer's full field list (vertex/index buffers, \
                  pipeline variants, scratch + cache state); splitting into helpers obscures the \
                  field layout"
    )]
    pub fn new(
        device: Arc<Device>,
        queue: Arc<Queue>,
        format: TextureFormat,
        text_system: Arc<Mutex<TextSystem>>,
        shader_registry: &ShaderRegistry,
        gpu_errors: GpuErrorCount,
    ) -> Self {
        let unified = unified_pipeline::build(&device, &queue, format);
        let rounded_rect =
            rounded_rect_pipeline::build(&device, &unified.uniform_bind_group_layout, format);

        let vertex_buffer = Self::create_vertex_buffer(&device, Self::INITIAL_VERTEX_CAPACITY);
        let rounded_rect_vertex_buffer =
            Self::create_rounded_rect_vertex_buffer(&device, Self::INITIAL_VERTEX_CAPACITY);
        let index_buffer = Self::create_index_buffer(&device, Self::INITIAL_INDEX_CAPACITY);

        // Build blur + composite pipelines up-front so the first blurred
        // subtree doesn't pay shader-compile latency.
        let blur = blur_pipeline::build(&device, format);
        let static_graphic = static_graphic_pipeline::build(&device, format);
        let line_aa = line_aa_pipeline::build(&device, &queue, format);
        let path_aa = path_aa_pipeline::build(&device, &unified.uniform_bind_group_layout, format);

        let scratch_textures = ScratchTexturePool::new(device.clone());

        let shader = shader_pipelines::build(
            &device,
            shader_registry,
            &blur.blur_texture_bind_group_layout,
            format,
        );

        let boundary_buffers = boundary_buffers::BoundaryBufferSet::new(&device);
        let frame_arena_pool = frame_arena_pool::BufferPool::new(device.clone());
        #[cfg(feature = "gpu-timing")]
        let gpu_pass_timer = super::super::gpu_pass_timer::GpuPassTimer::new(&device);
        let shaped_text_cache = crate::text::lock_text_system(&text_system).shaped_text_cache();

        Self {
            device,
            queue,
            pipeline: unified.pipeline,
            pipeline_opaque: unified.pipeline_opaque,
            pipeline_no_depth: unified.pipeline_no_depth,
            rounded_rect_pipeline: rounded_rect.translucent,
            rounded_rect_pipeline_opaque: rounded_rect.opaque,
            rounded_rect_pipeline_no_depth: rounded_rect.no_depth,
            line_aa_pipeline: line_aa.pipeline,
            line_aa_pipeline_opaque: line_aa.pipeline_opaque,
            line_aa_pipeline_no_depth: line_aa.pipeline_no_depth,
            path_aa_pipeline: path_aa.pipeline,
            path_aa_pipeline_opaque: path_aa.pipeline_opaque,
            path_aa_pipeline_no_depth: path_aa.pipeline_no_depth,
            vertex_buffer,
            vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            vertex_buffer_pool: Vec::new(),
            rounded_rect_vertex_buffer,
            rounded_rect_vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            rounded_rect_vertex_buffer_pool: Vec::new(),
            line_aa_vertex_buffer: line_aa.vertex_buffer,
            line_aa_vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            line_aa_vertex_buffer_pool: Vec::new(),
            path_aa_vertex_buffer: path_aa.vertex_buffer,
            path_aa_vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            path_aa_vertex_buffer_pool: Vec::new(),
            index_buffer,
            index_capacity: Self::INITIAL_INDEX_CAPACITY,
            index_buffer_pool: Vec::new(),
            atlas: unified.atlas,
            uniform_buffer: unified.uniform_buffer,
            uniform_bind_group: unified.uniform_bind_group,
            uniform_bind_group_layout: unified.uniform_bind_group_layout,
            raster_cache: GlyphRasterCache::new(),
            // The TextSystem's shaped-text cache: strings layout shaped are
            // render hits at scale 1, and every window's renderer shares it.
            shaped_text_cache,
            text_system,
            scratch_vertices: Vec::with_capacity(Self::INITIAL_VERTEX_CAPACITY),
            scratch_rounded_rect_vertices: Vec::with_capacity(Self::INITIAL_VERTEX_CAPACITY),
            scratch_line_aa_vertices: Vec::with_capacity(Self::INITIAL_VERTEX_CAPACITY),
            scratch_path_aa_vertices: Vec::with_capacity(Self::INITIAL_VERTEX_CAPACITY),
            scratch_indices: Vec::with_capacity(Self::INITIAL_INDEX_CAPACITY),
            scratch_batches: Vec::new(),
            scratch_blur_jobs: Vec::new(),
            scratch_static_graphic_jobs: Vec::new(),
            scratch_backdrop_blur_jobs: Vec::new(),
            scratch_vertex_highwater: 0,
            scratch_rounded_rect_vertex_highwater: 0,
            scratch_line_aa_vertex_highwater: 0,
            scratch_path_aa_vertex_highwater: 0,
            scratch_index_highwater: 0,
            scratch_batch_highwater: 0,
            scratch_shrink_window_frames: Self::SCRATCH_SHRINK_WINDOW_FRAMES,
            blur_pipeline: blur.blur_pipeline,
            composite_pipeline: blur.composite_pipeline,
            composite_pipeline_no_depth: blur.composite_pipeline_no_depth,
            static_graphic_pipeline: static_graphic.pipeline,
            static_graphic_pipeline_opaque: static_graphic.pipeline_opaque,
            static_graphic_pipeline_no_depth: static_graphic.pipeline_no_depth,
            blur_uniform_bind_group_layout: blur.blur_uniform_bind_group_layout,
            blur_texture_bind_group_layout: blur.blur_texture_bind_group_layout,
            blur_sampler: blur.blur_sampler,
            static_graphic_uniform_bind_group_layout: static_graphic.uniform_bind_group_layout,
            static_graphic_texture_bind_group_layout: static_graphic.texture_bind_group_layout,
            static_graphic_linear_sampler: static_graphic.linear_sampler,
            static_graphic_nearest_sampler: static_graphic.nearest_sampler,
            line_aa_uniform_bind_group_layout: line_aa.uniform_bind_group_layout,
            line_aa_lut_bind_group_layout: line_aa.lut_bind_group_layout,
            line_aa_uniform_buffer: line_aa.uniform_buffer,
            line_aa_uniform_bind_group: line_aa.uniform_bind_group,
            line_aa_lut_bind_group: line_aa.lut_bind_group,
            line_aa_lut_texture: line_aa.lut_texture,
            line_aa_lut_sampler: line_aa.lut_sampler,
            scratch_textures,
            scratch_format: format,
            static_graphic_cache: LruCache::new(
                NonZeroUsize::new(Self::STATIC_GRAPHIC_CACHE_CAPACITY)
                    .expect("static graphic cache capacity must be non-zero"),
            ),
            shader_engine_bind_group_layout: shader.engine_bind_group_layout,
            shader_user_bind_group_layout: shader.user_bind_group_layout,
            shader_pipelines: shader.pipelines,
            scratch_shader_paint_jobs: Vec::new(),
            scratch_shader_effect_jobs: Vec::new(),
            boundary_geometry_cache: BoundaryCacheMap::default(),
            boundary_segment_lists: super::boundary_cache::SegmentListPool::new(),
            boundary_populations_closed: false,
            scratch_population_copies: Vec::new(),
            retired_boundary_blocks: Vec::with_capacity(Self::RETIRED_BLOCKS_RESERVED),
            seen_gpu_errors: gpu_errors.get(),
            gpu_errors,
            frame_counter: 0,
            population_gate: super::population_gate::PopulationGate::default(),
            #[cfg(test)]
            boundary_populations: 0,
            #[cfg(test)]
            boundary_raster_captures: 0,
            #[cfg(test)]
            boundary_snapshot_measures: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            raster_composites: 0,
            frame_work: super::RenderWorkCounts::default(),
            #[cfg(any(test, feature = "test-introspection"))]
            work_total: super::RenderWorkCounts::default(),
            #[cfg(feature = "gpu-timing")]
            gpu_pass_timer,
            upload_cache: upload_cache::UploadCache::default(),
            boundary_buffers,
            boundary_raster_cache: super::boundary_raster_cache::BoundaryRasterCache::new(),
            scratch_boundary_raster_capture_jobs: Vec::new(),
            scratch_boundary_raster_composite_jobs: Vec::new(),
            scratch_boundary_uniform_overrides: Vec::new(),
            frame_arena_pool,
            depth_texture: None,
            depth_view: None,
            depth_texture_size: (0, 0),
            tessellating_boundary_slice_no_depth: false,
            tessellating_boundary_slice_uniform_override: None,
            scratch_materialized_source: Vec::new(),
        }
    }

    /// Track per-frame scratch usage and reclaim capacity that has stayed
    /// far below the recent high-water mark for a full window.
    ///
    /// Called once at the end of each `render()` (including no-op frames).
    /// Shrinks the scratch buffers to roughly twice the highest usage seen in
    /// the window when that usage is below 25% of allocated capacity, which
    /// keeps a spike's allocation around long enough to not re-grow on the
    /// very next frame but reclaims it on long-tail idle periods.
    pub(super) fn update_scratch_shrink_window(
        &mut self,
        vertex_usage: usize,
        rounded_rect_vertex_usage: usize,
        line_aa_vertex_usage: usize,
        path_aa_vertex_usage: usize,
        index_usage: usize,
        batch_usage: usize,
    ) {
        self.scratch_vertex_highwater = self.scratch_vertex_highwater.max(vertex_usage);
        self.scratch_rounded_rect_vertex_highwater = self
            .scratch_rounded_rect_vertex_highwater
            .max(rounded_rect_vertex_usage);
        self.scratch_line_aa_vertex_highwater = self
            .scratch_line_aa_vertex_highwater
            .max(line_aa_vertex_usage);
        self.scratch_path_aa_vertex_highwater = self
            .scratch_path_aa_vertex_highwater
            .max(path_aa_vertex_usage);
        self.scratch_index_highwater = self.scratch_index_highwater.max(index_usage);
        self.scratch_batch_highwater = self.scratch_batch_highwater.max(batch_usage);

        self.scratch_shrink_window_frames = self.scratch_shrink_window_frames.saturating_sub(1);
        if self.scratch_shrink_window_frames > 0 {
            return;
        }

        Self::shrink_if_idle(
            &mut self.scratch_vertices,
            self.scratch_vertex_highwater,
            Self::INITIAL_VERTEX_CAPACITY,
        );
        Self::shrink_if_idle(
            &mut self.scratch_rounded_rect_vertices,
            self.scratch_rounded_rect_vertex_highwater,
            Self::INITIAL_VERTEX_CAPACITY,
        );
        Self::shrink_if_idle(
            &mut self.scratch_line_aa_vertices,
            self.scratch_line_aa_vertex_highwater,
            Self::INITIAL_VERTEX_CAPACITY,
        );
        Self::shrink_if_idle(
            &mut self.scratch_path_aa_vertices,
            self.scratch_path_aa_vertex_highwater,
            Self::INITIAL_VERTEX_CAPACITY,
        );
        Self::shrink_if_idle(
            &mut self.scratch_indices,
            self.scratch_index_highwater,
            Self::INITIAL_INDEX_CAPACITY,
        );
        Self::shrink_if_idle(&mut self.scratch_batches, self.scratch_batch_highwater, 0);

        self.scratch_vertex_highwater = 0;
        self.scratch_rounded_rect_vertex_highwater = 0;
        self.scratch_line_aa_vertex_highwater = 0;
        self.scratch_path_aa_vertex_highwater = 0;
        self.scratch_index_highwater = 0;
        self.scratch_batch_highwater = 0;
        self.scratch_shrink_window_frames = Self::SCRATCH_SHRINK_WINDOW_FRAMES;
    }

    pub(super) fn shrink_if_idle<T>(buffer: &mut Vec<T>, highwater: usize, floor_capacity: usize) {
        let capacity = buffer.capacity();
        if capacity == 0 {
            return;
        }
        // 25% threshold: capacity / 4. saturating_mul guards usize overflow on
        // pathological capacities (cannot occur in practice).
        let threshold = capacity / 4;
        if highwater >= threshold {
            return;
        }
        let target = highwater.saturating_mul(2).max(floor_capacity);
        if target < capacity {
            buffer.shrink_to(target);
        }
    }
}
