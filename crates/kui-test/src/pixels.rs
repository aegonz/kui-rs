//! Software-rasterized pixel rendering via wgpu's fallback adapter.
//!
//! When the `pixels` feature is enabled, [`crate::Harness`] can render to an
//! off-screen `wgpu::Texture` using `force_fallback_adapter: true` and read
//! back RGBA pixels into an [`image::RgbaImage`]. This mirrors the model
//! used by Chromium's `content_shell` for `*-expected.png` visual tests.
//!
//! # Design
//!
//! The renderer is *not* part of the default harness build because it
//! pulls in wgpu (multi-megabyte) and requires a system GPU stack or
//! fallback rasterizer (lavapipe on Linux, WARP on Windows, MoltenVK on
//! macOS). Tests that need pixel diffs opt in:
//!
//! ```toml
//! [dev-dependencies]
//! kui-test = { path = "...", features = ["pixels"] }
//! ```
//!
//! and call [`crate::Harness::render_to_image`] in place of
//! [`crate::Harness::snapshot`].
//!
//! # Determinism
//!
//! The wgpu adapter is forced to `force_fallback_adapter: true`, which
//! selects a software rasterizer (lavapipe / WARP) when available.
//! Fonts are still loaded from the system unless tests install a
//! deterministic font via [`crate::Harness::environment`]; v1.1 will
//! bundle a test font in `crate::fonts`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kui::render::{PipelineSet, Primitive, ShaderRegistry, UnifiedRenderer};
use kui::text::TextSystem;

/// Per-call timing split for [`PixelRenderer::render_to_image_with_timing`].
///
/// `gpu_submit` covers the CPU-side wgpu work needed to queue the frame
/// (texture/encoder creation, render-pass recording, copy-to-staging
/// queueing, and `queue.submit`). `readback` covers `map_async`, the
/// blocking `device.poll(wait_indefinitely)` that waits for GPU
/// completion, and the staging-buffer -> `RgbaImage` memcpy.
///
/// In production rendering paths (windowed via swap chain) `readback`
/// has no analogue — the framebuffer is presented, not read back to
/// CPU. Surfacing it as its own field lets the perf harness gate on
/// `gpu_submit` (production-relevant) without `readback` jitter
/// contaminating the signal.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTiming {
    pub gpu_submit: Duration,
    pub readback: Duration,
}

/// Off-screen pixel renderer. Owns a wgpu device/queue plus a
/// [`UnifiedRenderer`] configured for `Rgba8UnormSrgb`. Held by the
/// [`crate::Harness`] when the `pixels` feature is enabled.
pub struct PixelRenderer {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    text_system: Arc<Mutex<TextSystem>>,
    renderer: UnifiedRenderer,
}

impl PixelRenderer {
    /// Initialise a software-fallback wgpu adapter and unified renderer
    /// with no registered user shaders.
    ///
    /// Equivalent to [`Self::with_shader_registry`] passing an empty
    /// registry. Tests that exercise `Primitive::Shader` should use the
    /// other constructor.
    ///
    /// # Panics
    ///
    /// Panics when no adapter (not even a software fallback) can be
    /// acquired — this is a hard environment failure and there is
    /// nothing the harness can recover to.
    #[must_use]
    pub fn new() -> Self {
        Self::with_shader_registry(&ShaderRegistry::new())
    }

    /// Initialise the pixel renderer with the caller's shader registry.
    /// Each registered paint shader is compiled into a pipeline at this
    /// call site.
    ///
    /// The renderer owns a fresh system-font [`TextSystem`]. To make text
    /// rasterization deterministic, use
    /// [`Self::with_shader_registry_and_text_system`] to share a bundled
    /// font system (e.g. [`crate::fonts::text_system`]) with the layout
    /// measurer.
    ///
    /// # Panics
    ///
    /// See [`Self::new`].
    #[must_use]
    pub fn with_shader_registry(shader_registry: &ShaderRegistry) -> Self {
        Self::with_shader_registry_and_text_system(
            shader_registry,
            Arc::new(Mutex::new(TextSystem::new())),
        )
    }

    /// Initialise the pixel renderer with the caller's shader registry and
    /// a caller-provided [`TextSystem`].
    ///
    /// Sharing the system with the layout-side [`kui::text::TextMeasurer`]
    /// (built via [`kui::text::TextMeasurer::from_shared`]) makes
    /// rasterized glyphs use the same faces layout measured against — and,
    /// with the bundled deterministic font, makes pixel output
    /// reproducible across hosts. Mirrors production, where the windowed
    /// renderer and the layout measurer share one `TextSystem`.
    ///
    /// # Panics
    ///
    /// See [`Self::new`].
    #[must_use]
    pub fn with_shader_registry_and_text_system(
        shader_registry: &ShaderRegistry,
        text_system: Arc<Mutex<TextSystem>>,
    ) -> Self {
        let mut instance_descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        instance_descriptor.backends = wgpu::Backends::all();
        let instance = wgpu::Instance::new(instance_descriptor);
        // Try a software fallback first (lavapipe / WARP); fall back to a
        // real low-power adapter when the platform has no fallback path
        // (notably macOS Metal). The headless metal path on macOS is
        // GPU-backed but does not require a window — it works in CI.
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: true,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .or_else(|_| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            }))
        })
        .expect(
            "kui-test pixels: no wgpu adapter (fallback or otherwise) available. \
             On Linux install `mesa-vulkan-drivers` for lavapipe; on Windows \
             enable WARP; on macOS the Metal path is GPU-backed but should \
             always be present.",
        );

        // Conservative downlevel defaults keep the renderer's pipelines
        // valid on the software-fallback adapter, but the 2048
        // `max_texture_dimension_2d` ceiling is too small for high-DPI
        // captures (a 1280-logical surface at scale 2.0 is 2560 px). Raise
        // ONLY that ceiling to the chosen adapter's real maximum — every
        // supported backend (Metal / lavapipe / WARP) advertises far more —
        // while leaving the other downlevel limits untouched.
        let mut required_limits = wgpu::Limits::downlevel_webgl2_defaults();
        required_limits.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kui-test pixel device"),
            required_features: wgpu::Features::empty(),
            required_limits,
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::default(),
        }))
        .expect("kui-test pixels: wgpu device acquisition failed");

        let pipelines = PipelineSet::new(Arc::new(device), Arc::new(shader_registry.clone()));
        Self::with_pipelines(Arc::new(queue), pipelines, text_system)
    }

    /// A pixel renderer over an existing device's pipeline set: it clones
    /// its pipelines out of the set, so a second renderer on one set
    /// compiles nothing for a format the set has built. `queue` is the queue
    /// of the set's device.
    #[must_use]
    pub fn with_pipelines(
        queue: Arc<wgpu::Queue>,
        pipelines: Arc<PipelineSet>,
        text_system: Arc<Mutex<TextSystem>>,
    ) -> Self {
        let device = Arc::clone(pipelines.device());
        let renderer = UnifiedRenderer::with_pipelines(
            &pipelines,
            Arc::clone(&queue),
            wgpu::TextureFormat::Rgba8UnormSrgb,
            Arc::clone(&text_system),
            // No handler moves this count. The device the other constructors
            // create keeps wgpu's own uncaptured-error handler, which panics:
            // a test whose frame the GPU rejects fails there, and no frame
            // follows it. A shared device's errors are counted by whoever
            // installed its handler.
            kui::graphics::GpuErrorCount::default(),
        );
        Self {
            device,
            queue,
            text_system,
            renderer,
        }
    }

    /// Render `primitives` into a fresh off-screen texture of `width ×
    /// height` *physical* pixels at `scale_factor` and read the result
    /// back as an [`image::RgbaImage`].
    ///
    /// The texture format is `Rgba8UnormSrgb`. The result image's
    /// `(0, 0)` is the top-left of the viewport.
    #[must_use]
    pub fn render_to_image(
        &mut self,
        primitives: &[Primitive],
        boundary_slices: &[kui::render::BoundarySlice],
        logical_size: kui::layout::Size,
        scale_factor: f32,
    ) -> image::RgbaImage {
        let (image, _) = self.render_to_image_with_timing(
            primitives,
            boundary_slices,
            logical_size,
            scale_factor,
        );
        image
    }

    /// Variant of [`Self::render_to_image`] that also returns a
    /// [`RenderTiming`] split between `gpu_submit` (CPU-side wgpu queue
    /// work) and `readback` (GPU wait + staging-buffer memcpy). See
    /// [`RenderTiming`] for the production-relevance rationale.
    #[must_use]
    pub fn render_to_image_with_timing(
        &mut self,
        primitives: &[Primitive],
        boundary_slices: &[kui::render::BoundarySlice],
        logical_size: kui::layout::Size,
        scale_factor: f32,
    ) -> (image::RgbaImage, RenderTiming) {
        let gpu_submit_start = Instant::now();
        let physical_width = (logical_size.width * scale_factor).round().max(1.0) as u32;
        let physical_height = (logical_size.height * scale_factor).round().max(1.0) as u32;

        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kui-test pixel target"),
            size: wgpu::Extent3d {
                width: physical_width,
                height: physical_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kui-test pixel encoder"),
            });

        // Clear the texture to fully-transparent before the unified pass
        // so primitives composite over a deterministic background.
        {
            let _ = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kui-test pixel clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }

        // The renderer's `viewport` is in PHYSICAL pixels, not logical:
        // the WGSL shaders compute `ndc = pos_physical / viewport_size`
        // (vertex positions are pre-multiplied by `scale_factor`) and
        // the full-frame scissor is derived from it. Production matches
        // this — `surface.rs` builds the viewport from the swap chain's
        // physical config. Passing `logical_size` here clipped the
        // scissor to a logical-sized quadrant and rendered geometry at
        // `scale_factor`× zoom inside it whenever `scale_factor != 1.0`.
        let physical_viewport =
            kui::layout::Size::new(physical_width as f32, physical_height as f32);
        self.renderer.render(
            &mut encoder,
            &view,
            &texture,
            primitives,
            physical_viewport,
            scale_factor,
            None,
            boundary_slices,
        );

        // Copy texture → staging buffer with 256-byte aligned row pitch.
        let bytes_per_row = align_up(physical_width * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer_size = u64::from(bytes_per_row) * u64::from(physical_height);
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui-test pixel staging"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(physical_height),
                },
            },
            wgpu::Extent3d {
                width: physical_width,
                height: physical_height,
                depth_or_array_layers: 1,
            },
        );

        self.queue.submit(std::iter::once(encoder.finish()));
        let gpu_submit = gpu_submit_start.elapsed();

        // Map the buffer (blocks for completion) and strip the row
        // alignment padding when copying into a tightly-packed
        // RgbaImage.
        let readback_start = Instant::now();
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .expect("kui-test pixels: map_async channel closed unexpectedly")
            .expect("kui-test pixels: staging buffer map failed");

        let mut packed = Vec::with_capacity((physical_width * physical_height * 4) as usize);
        {
            let raw = slice
                .get_mapped_range()
                .expect("kui-test pixels: staging buffer mapped range unavailable");
            let bpr = bytes_per_row as usize;
            let row_bytes = (physical_width * 4) as usize;
            for row in 0..physical_height as usize {
                let start = row * bpr;
                packed.extend_from_slice(&raw[start..start + row_bytes]);
            }
        }
        staging.unmap();

        let image = image::RgbaImage::from_raw(physical_width, physical_height, packed)
            .expect("kui-test pixels: buffer length matches width*height*4");
        let readback = readback_start.elapsed();
        (
            image,
            RenderTiming {
                gpu_submit,
                readback,
            },
        )
    }

    /// How many batches this renderer's frames have composited from a
    /// boundary's raster snapshot ([`UnifiedRenderer::raster_composites`]).
    #[must_use]
    pub fn raster_composites(&self) -> u64 {
        self.renderer.raster_composites()
    }

    /// Mutable access to the underlying text system so tests can load
    /// a deterministic font.
    pub fn text_system(&self) -> Arc<Mutex<TextSystem>> {
        Arc::clone(&self.text_system)
    }

    /// The queue the renderer submits to.
    #[must_use]
    pub fn queue(&self) -> &Arc<wgpu::Queue> {
        &self.queue
    }

    /// The pipeline set the renderer's pipelines come from.
    #[must_use]
    pub fn pipelines(&self) -> &Arc<PipelineSet> {
        self.renderer.pipelines()
    }
}

impl Default for PixelRenderer {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
const fn align_up(value: u32, alignment: u32) -> u32 {
    value.div_ceil(alignment) * alignment
}
