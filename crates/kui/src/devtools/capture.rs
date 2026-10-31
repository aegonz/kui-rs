//! UI-thread offscreen screenshotter for the devtools `Screenshot` command.
//!
//! The GPU lives on a dedicated per-window render thread (see
//! [`render_thread`][crate::app::render_thread]); we never touch it. Instead
//! this module builds a *second* [`UnifiedRenderer`] on the UI thread
//! that SHARES the live `Arc<Device>` / `Arc<Queue>` / `Arc<Mutex<TextSystem>>`
//! (all `Send + Sync`; concurrent `queue.submit` is safe). It renders the
//! container's current primitives into an offscreen `Rgba8UnormSrgb` texture
//! and reads them back into an [`image::RgbaImage`].
//!
//! The render + readback body is a faithful port of
//! `kui-test/src/pixels.rs::render_to_image_with_timing` (minus the timing
//! split), so on-screen glyphs and offscreen glyphs come out identical.

use std::sync::{Arc, Mutex};

use crate::layout::Size;
use crate::render::{BoundarySlice, PipelineSet, Primitive, UnifiedRenderer};
use crate::text::TextSystem;

/// The shared live GPU handles a [`Screenshotter`] needs to build its
/// offscreen renderer. Constructed in `event_loop::create_window` from the
/// app's [`GraphicsContext`][crate::graphics::GraphicsContext] and carried
/// into the window task's config.
///
/// `pipelines`/`queue`/`text_system` are cloned `Arc`s of the *live*
/// handles: the offscreen renderer draws with the device's pipelines, which
/// the context prewarms for `Rgba8UnormSrgb` under `devtools`, and
/// rasterizes against the same fonts as the on-screen frame. `gpu_errors` is
/// the live device's error count, which the windows' renderers share.
pub(crate) struct ScreenshotGpu {
    pub(crate) pipelines: Arc<PipelineSet>,
    pub(crate) queue: Arc<wgpu::Queue>,
    pub(crate) text_system: Arc<Mutex<TextSystem>>,
    pub(crate) gpu_errors: crate::graphics::GpuErrorCount,
}

/// UI-thread offscreen renderer for devtools screenshots. Shares the live
/// device/queue/text-system, so glyphs are identical to the on-screen frame.
pub(crate) struct Screenshotter {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    renderer: UnifiedRenderer,
}

impl Screenshotter {
    /// Build the offscreen renderer eagerly from shared live GPU handles.
    ///
    /// The pipelines come from the device's set, prewarmed for this format
    /// under `devtools`, so a screenshot asked for after startup compiles
    /// nothing on the UI thread. One asked for before the prewarm ends helps
    /// build on the UI thread, which counts as a frame-path compile.
    pub(crate) fn new(
        pipelines: &Arc<PipelineSet>,
        queue: Arc<wgpu::Queue>,
        text_system: Arc<Mutex<TextSystem>>,
        gpu_errors: crate::graphics::GpuErrorCount,
    ) -> Self {
        let device = Arc::clone(pipelines.device());
        let renderer = UnifiedRenderer::with_pipelines(
            pipelines,
            Arc::clone(&queue),
            wgpu::TextureFormat::Rgba8UnormSrgb,
            text_system,
            gpu_errors,
        );
        Self {
            device,
            queue,
            renderer,
        }
    }

    /// Render `primitives` into a fresh offscreen texture of
    /// `logical_size * scale_factor` *physical* pixels and read it back as an
    /// [`image::RgbaImage`] whose `(0, 0)` is the viewport's top-left.
    ///
    /// Ports `kui-test/src/pixels.rs::render_to_image_with_timing` (minus the
    /// timing split), substituting the shared device/queue/renderer.
    ///
    /// Returns `Err` on a GPU readback failure (e.g. device lost) rather than
    /// panicking — this runs on the live `WindowTask`, so a panic here would
    /// unwind `run()` and kill the user's window.
    pub(crate) fn capture(
        &mut self,
        primitives: &[Primitive],
        boundary_slices: &[BoundarySlice],
        logical_size: Size,
        scale_factor: f32,
    ) -> Result<image::RgbaImage, String> {
        let physical_width = (logical_size.width * scale_factor).round().max(1.0) as u32;
        let physical_height = (logical_size.height * scale_factor).round().max(1.0) as u32;

        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kui devtools screenshot target"),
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
                label: Some("kui devtools screenshot encoder"),
            });

        // Clear the texture to fully-transparent before the unified pass so
        // primitives composite over a deterministic background.
        {
            let _ = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kui devtools screenshot clear"),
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

        // The renderer's `viewport` is in PHYSICAL pixels: the WGSL shaders
        // compute `ndc = pos_physical / viewport_size` (vertex positions are
        // pre-multiplied by `scale_factor`) and the full-frame scissor is
        // derived from it. Production matches this — `surface.rs` builds the
        // viewport from the swap chain's physical config.
        let physical_viewport = Size::new(physical_width as f32, physical_height as f32);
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
            label: Some("kui devtools screenshot staging"),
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

        // Map the buffer (blocks for completion) and strip the row alignment
        // padding when copying into a tightly-packed RgbaImage.
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|_| "screenshot: map_async channel closed".to_string())?
            .map_err(|e| format!("screenshot: staging buffer map failed: {e:?}"))?;

        let mut packed = Vec::with_capacity((physical_width * physical_height * 4) as usize);
        {
            let raw = slice
                .get_mapped_range()
                .map_err(|e| format!("screenshot: mapped range unavailable: {e:?}"))?;
            let bpr = bytes_per_row as usize;
            let row_bytes = (physical_width * 4) as usize;
            for row in 0..physical_height as usize {
                let start = row * bpr;
                packed.extend_from_slice(&raw[start..start + row_bytes]);
            }
        }
        staging.unmap();

        image::RgbaImage::from_raw(physical_width, physical_height, packed)
            .ok_or_else(|| "screenshot: buffer length mismatch".to_string())
    }
}

#[inline]
const fn align_up(value: u32, alignment: u32) -> u32 {
    value.div_ceil(alignment) * alignment
}
