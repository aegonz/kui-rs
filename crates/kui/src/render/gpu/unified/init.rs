//! `UnifiedRenderer` construction from the device's pipeline set, and the
//! idle-buffer shrink helpers.
//!
//! Each sibling module under `init/` holds one pipeline family: its shader
//! module, its pipeline descriptor and the resources each renderer owns
//! (uniform buffers, bind groups, samplers, the atlas, the line-AA LUT).
//! `layouts` holds every bind-group and pipeline layout, built once per
//! device. `compile` is the one door for compiles. The functions here
//! dispatch a `PipelineDesc` to its family for the `PipelineSet`.

mod blur_pipeline;
mod compile;
pub(super) mod layouts;
mod line_aa_pipeline;
mod path_aa_pipeline;
mod rounded_rect_pipeline;
mod shader_pipelines;
mod static_graphic_pipeline;
mod unified_pipeline;

pub(crate) use shader_pipelines::depth_variant_for_flavor;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use wgpu::{Device, Queue, RenderPipeline, ShaderModule, TextureFormat};

use lru::LruCache;

use crate::graphics::GpuErrorCount;
use crate::render::{RegisteredShader, ShaderRegistry};
use crate::text::{GlyphRasterCache, TextSystem};

use super::UnifiedRenderer;
use super::boundary_buffers;
use super::boundary_cache::BoundaryCacheMap;
use super::frame_arena_pool;
use super::pipeline_variant::PipelineVariant;
use super::pipelines::{
    EngineModule, PipelineDesc, PipelineKind, PipelineReady, PipelineSet, Repaint,
};
use super::scratch_textures::ScratchTexturePool;
use super::upload_cache;
use layouts::SharedLayouts;

/// Build one engine shader module. The set calls it once per device.
pub(super) fn build_engine_module(device: &Device, module: EngineModule) -> ShaderModule {
    match module {
        EngineModule::Unified => unified_pipeline::module(device),
        EngineModule::RoundedRect => rounded_rect_pipeline::module(device),
        EngineModule::LineAA => line_aa_pipeline::module(device),
        EngineModule::PathAA => path_aa_pipeline::module(device),
        EngineModule::StaticGraphic => static_graphic_pipeline::module(device),
        EngineModule::Blur => blur_pipeline::module(device),
    }
}

/// Build one user shader's module. The set calls it once per device.
pub(super) fn build_user_module(device: &Device, shader: &RegisteredShader) -> ShaderModule {
    shader_pipelines::module(device, shader)
}

/// Build the pipeline `desc` names from `module`, against the device's
/// shared layouts.
pub(super) fn build_pipeline(
    device: &Device,
    layouts: &SharedLayouts,
    registry: &ShaderRegistry,
    module: &ShaderModule,
    desc: PipelineDesc,
) -> RenderPipeline {
    let (format, variant) = (desc.format(), desc.variant());
    match desc.kind() {
        PipelineKind::Unified => {
            unified_pipeline::pipeline(device, &layouts.unified, module, format, variant)
        }
        PipelineKind::RoundedRect => {
            rounded_rect_pipeline::pipeline(device, &layouts.rounded_rect, module, format, variant)
        }
        PipelineKind::LineAA => {
            line_aa_pipeline::pipeline(device, &layouts.line_aa, module, format, variant)
        }
        PipelineKind::PathAA => {
            path_aa_pipeline::pipeline(device, &layouts.path_aa, module, format, variant)
        }
        PipelineKind::StaticGraphic => static_graphic_pipeline::pipeline(
            device,
            &layouts.static_graphic,
            module,
            format,
            variant,
        ),
        PipelineKind::Blur => blur_pipeline::blur(device, &layouts.blur, module, format),
        PipelineKind::BlurComposite => {
            blur_pipeline::composite(device, &layouts.blur, module, format, variant)
        }
        PipelineKind::User(shader) => shader_pipelines::pipeline(
            device,
            layouts,
            registry.lookup(shader),
            module,
            format,
            variant,
        ),
    }
}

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

    /// Create a renderer with its own pipeline set, built now: the set's
    /// worker and the calling thread build it together, so every pipeline
    /// exists when this returns. An app's windows use
    /// [`Self::with_pipelines`] over the device's set instead, so each
    /// pipeline is built once per device and format.
    pub fn new(
        device: Arc<Device>,
        queue: Arc<Queue>,
        format: TextureFormat,
        text_system: Arc<Mutex<TextSystem>>,
        shader_registry: &ShaderRegistry,
        gpu_errors: GpuErrorCount,
    ) -> Self {
        let pipelines = PipelineSet::new(device, Arc::new(shader_registry.clone()));
        Self::with_pipelines(&pipelines, queue, format, text_system, gpu_errors)
    }

    /// Create a renderer for `format` whose pipelines come from `pipelines`,
    /// the device's set.
    ///
    /// Waits, off the frame path, for every pipeline the renderer draws
    /// with: the 18 engine pipelines of `format` and one per registered user
    /// shader (computed). A renderer for a format the set has built compiles
    /// nothing. The renderer draws on the set's device.
    ///
    /// `gpu_errors` is the count of uncaptured errors on the set's device,
    /// from the handler [`crate::graphics::install_gpu_error_handlers`] put on it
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
    pub fn with_pipelines(
        pipelines: &Arc<PipelineSet>,
        queue: Arc<Queue>,
        format: TextureFormat,
        text_system: Arc<Mutex<TextSystem>>,
        gpu_errors: GpuErrorCount,
    ) -> Self {
        let device = Arc::clone(pipelines.device());
        let layouts = pipelines.layouts();
        // Queue this format for the set's worker, so its pipelines build in
        // parallel while this thread waits for, or builds, each in turn.
        pipelines.prewarm(format);
        // Every pipeline this renderer draws with, waited for here, off the
        // frame path. The set builds each one once per format.
        let engine = |kind: PipelineKind, variant: PipelineVariant| {
            pipelines.wait(PipelineDesc::new(kind, variant, format).expect("an engine pipeline"))
        };
        let registry = pipelines.registry();
        let shader_pipelines: Vec<Option<RenderPipeline>> = registry
            .ids()
            .map(|shader| {
                let flavor = registry.lookup(shader).flavor;
                Some(pipelines.wait(PipelineDesc::user(shader, flavor, format)))
            })
            .collect();
        let unified = unified_pipeline::resources(&device, &queue, layouts);

        let vertex_buffer = Self::create_vertex_buffer(&device, Self::INITIAL_VERTEX_CAPACITY);
        let rounded_rect_vertex_buffer =
            Self::create_rounded_rect_vertex_buffer(&device, Self::INITIAL_VERTEX_CAPACITY);
        let index_buffer = Self::create_index_buffer(&device, Self::INITIAL_INDEX_CAPACITY);

        let blur_sampler = blur_pipeline::sampler(&device);
        let (static_graphic_linear_sampler, static_graphic_nearest_sampler) =
            static_graphic_pipeline::samplers(&device);
        let line_aa = line_aa_pipeline::resources(&device, &queue, layouts);
        let path_aa_vertex_buffer =
            Self::create_path_aa_vertex_buffer(&device, Self::INITIAL_VERTEX_CAPACITY);

        let scratch_textures = ScratchTexturePool::new(device.clone());

        let boundary_buffers = boundary_buffers::BoundaryBufferSet::new(&device);
        let frame_arena_pool = frame_arena_pool::BufferPool::new(device.clone());
        #[cfg(feature = "gpu-timing")]
        let gpu_pass_timer = super::super::gpu_pass_timer::GpuPassTimer::new(&device);
        let shaped_text_cache = crate::text::lock_text_system(&text_system).shaped_text_cache();

        Self {
            device,
            queue,
            pipeline: engine(PipelineKind::Unified, PipelineVariant::Translucent),
            pipeline_opaque: engine(PipelineKind::Unified, PipelineVariant::Opaque),
            pipeline_no_depth: engine(PipelineKind::Unified, PipelineVariant::DepthNoop),
            rounded_rect_pipeline: engine(PipelineKind::RoundedRect, PipelineVariant::Translucent),
            rounded_rect_pipeline_opaque: engine(
                PipelineKind::RoundedRect,
                PipelineVariant::Opaque,
            ),
            rounded_rect_pipeline_no_depth: engine(
                PipelineKind::RoundedRect,
                PipelineVariant::DepthNoop,
            ),
            line_aa_pipeline: engine(PipelineKind::LineAA, PipelineVariant::Translucent),
            line_aa_pipeline_opaque: engine(PipelineKind::LineAA, PipelineVariant::Opaque),
            line_aa_pipeline_no_depth: engine(PipelineKind::LineAA, PipelineVariant::DepthNoop),
            path_aa_pipeline: engine(PipelineKind::PathAA, PipelineVariant::Translucent),
            path_aa_pipeline_opaque: engine(PipelineKind::PathAA, PipelineVariant::Opaque),
            path_aa_pipeline_no_depth: engine(PipelineKind::PathAA, PipelineVariant::DepthNoop),
            vertex_buffer,
            vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            vertex_buffer_pool: Vec::new(),
            rounded_rect_vertex_buffer,
            rounded_rect_vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            rounded_rect_vertex_buffer_pool: Vec::new(),
            line_aa_vertex_buffer: line_aa.vertex_buffer,
            line_aa_vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            line_aa_vertex_buffer_pool: Vec::new(),
            path_aa_vertex_buffer,
            path_aa_vertex_capacity: Self::INITIAL_VERTEX_CAPACITY,
            path_aa_vertex_buffer_pool: Vec::new(),
            index_buffer,
            index_capacity: Self::INITIAL_INDEX_CAPACITY,
            index_buffer_pool: Vec::new(),
            atlas: unified.atlas,
            uniform_buffer: unified.uniform_buffer,
            uniform_bind_group: unified.uniform_bind_group,
            uniform_bind_group_layout: layouts.unified_uniform.clone(),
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
            blur_pipeline: engine(PipelineKind::Blur, PipelineVariant::Translucent),
            composite_pipeline: engine(PipelineKind::BlurComposite, PipelineVariant::Translucent),
            composite_pipeline_no_depth: engine(
                PipelineKind::BlurComposite,
                PipelineVariant::DepthNoop,
            ),
            static_graphic_pipeline: engine(
                PipelineKind::StaticGraphic,
                PipelineVariant::Translucent,
            ),
            static_graphic_pipeline_opaque: engine(
                PipelineKind::StaticGraphic,
                PipelineVariant::Opaque,
            ),
            static_graphic_pipeline_no_depth: engine(
                PipelineKind::StaticGraphic,
                PipelineVariant::DepthNoop,
            ),
            blur_uniform_bind_group_layout: layouts.blur_uniform.clone(),
            blur_texture_bind_group_layout: layouts.blur_texture.clone(),
            blur_sampler,
            static_graphic_uniform_bind_group_layout: layouts.static_graphic_uniform.clone(),
            static_graphic_texture_bind_group_layout: layouts.static_graphic_texture.clone(),
            static_graphic_linear_sampler,
            static_graphic_nearest_sampler,
            line_aa_uniform_bind_group_layout: layouts.line_aa_uniform.clone(),
            line_aa_lut_bind_group_layout: layouts.line_aa_lut.clone(),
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
            shader_engine_bind_group_layout: layouts.shader_engine.clone(),
            shader_user_bind_group_layout: layouts.shader_user.clone(),
            shader_pipelines,
            pipelines: Arc::clone(pipelines),
            pending_user_pipelines: Vec::new(),
            skipped_primitive: false,
            repaint: None,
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
            uniform_ring: super::uniform_ring::UniformRing::default(),
            depth_texture: None,
            depth_view: None,
            depth_texture_size: (0, 0),
            tessellating_boundary_slice_no_depth: false,
            tessellating_boundary_slice_uniform_override: None,
            scratch_materialized_source: Vec::new(),
        }
    }

    /// The pipeline set this renderer's pipelines come from.
    pub fn pipelines(&self) -> &Arc<PipelineSet> {
        &self.pipelines
    }

    /// Note that a primitive was skipped because what it draws with is not
    /// ready. The compositor then draws the next frame in full, and the
    /// window repaints when the missing piece lands. A glyph that is not
    /// rasterized yet is skipped the same way.
    pub(crate) fn set_skipped_primitive(&mut self) {
        self.skipped_primitive = true;
    }

    /// Take the skipped-primitive flag (the compositor, before its damage
    /// diff).
    pub(crate) fn take_skipped_primitive(&mut self) -> bool {
        std::mem::take(&mut self.skipped_primitive)
    }

    /// Install the window's Paint-frame request (the render thread, once).
    pub(crate) fn set_repaint(&mut self, repaint: Repaint) {
        self.repaint = Some(repaint);
    }

    /// The window's Paint-frame request, for a worker that finishes
    /// something this renderer skipped.
    #[expect(
        dead_code,
        reason = "no worker outside the pipeline set finishes what a renderer skipped yet"
    )]
    pub(crate) fn repaint_handle(&self) -> Option<&Repaint> {
        self.repaint.as_ref()
    }

    /// Ask the window for a Paint-lane frame, if a request is installed.
    #[expect(
        dead_code,
        reason = "only the pipeline set asks for a repaint yet, through the handle it holds"
    )]
    pub(crate) fn request_repaint(&self) {
        if let Some(repaint) = &self.repaint {
            repaint.request();
        }
    }

    /// Install each pending user pipeline that has landed, and register this
    /// window's repaint on the rest. Runs at frame start; with nothing
    /// pending it is one length check, with no lock and no allocation.
    pub(super) fn poll_pending_user_pipelines(&mut self) {
        if self.pending_user_pipelines.is_empty() {
            return;
        }
        let pipelines = &self.pipelines;
        let repaint = self.repaint.as_ref();
        let shader_pipelines = &mut self.shader_pipelines;
        self.pending_user_pipelines.retain(|&(index, desc)| {
            let ready = match repaint {
                Some(repaint) => pipelines.get_or_notify(desc, repaint),
                None => pipelines.get(desc),
            };
            match ready {
                PipelineReady::Ready(pipeline) => {
                    shader_pipelines[index] = Some(pipeline);
                    false
                }
                PipelineReady::Pending => true,
            }
        });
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
