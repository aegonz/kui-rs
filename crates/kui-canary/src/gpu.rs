//! A headless wgpu device for the fresh-process tier (RS-05) and T2.
//!
//! No surface and no window: the device renders into textures only. The
//! limits follow kui-test's `PixelRenderer` (downlevel defaults with the
//! texture ceiling raised to the adapter's), which `UnifiedRenderer` is
//! known to build under.

use std::sync::Arc;

use anyhow::{Context, Result};

/// The format headless targets use: the macOS window surface's format.
pub const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// The adapters tried in order: the default GPU, the low-power one, then a
/// software fallback (none exists on macOS).
const ATTEMPTS: [(wgpu::PowerPreference, bool); 3] = [
    (wgpu::PowerPreference::HighPerformance, false),
    (wgpu::PowerPreference::LowPower, false),
    (wgpu::PowerPreference::LowPower, true),
];

/// A device and queue with no surface.
pub struct HeadlessGpu {
    /// The device.
    pub device: Arc<wgpu::Device>,
    /// Its queue.
    pub queue: Arc<wgpu::Queue>,
    /// The adapter it came from.
    pub info: wgpu::AdapterInfo,
}

impl HeadlessGpu {
    /// Whether the device records pass timestamps.
    pub fn has_timestamps(&self) -> bool {
        self.device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
    }
}

/// The first adapter `ATTEMPTS` finds, on an instance with no display handle.
fn headless_adapter() -> Result<wgpu::Adapter> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::all();
    let instance = wgpu::Instance::new(descriptor);
    ATTEMPTS
        .into_iter()
        .find_map(|(power_preference, force_fallback_adapter)| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference,
                force_fallback_adapter,
                compatible_surface: None,
                apply_limit_buckets: false,
            }))
            .ok()
        })
        .context("no wgpu adapter for the headless device")
}

/// Open a headless device; `timestamps` requests `TIMESTAMP_QUERY` when the
/// adapter offers it (pass-level timing only: encoder-level timestamps
/// blanked the swap chain on Metal).
pub fn headless_gpu(timestamps: bool) -> Result<HeadlessGpu> {
    let adapter = headless_adapter()?;
    let mut required_limits = wgpu::Limits::downlevel_webgl2_defaults();
    required_limits.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d;
    let required_features = if timestamps {
        adapter.features() & wgpu::Features::TIMESTAMP_QUERY
    } else {
        wgpu::Features::empty()
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("kui-canary headless device"),
        required_features,
        required_limits,
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .context("requesting the headless wgpu device")?;
    Ok(HeadlessGpu {
        device: Arc::new(device),
        queue: Arc::new(queue),
        info: adapter.get_info(),
    })
}

/// A `width` x `height` physical-pixel target that can be rendered to and copied from.
pub fn render_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kui-canary headless target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_headless_device_renders_into_a_3024x1964_target() {
        let gpu = headless_gpu(false).expect("a headless device");
        assert!(!gpu.has_timestamps(), "timestamps were not requested");
        let (_texture, view) = render_target(&gpu.device, 3024, 1964, TARGET_FORMAT);
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("clear"),
            });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        gpu.queue.submit(Some(encoder.finish()));
    }

    #[test]
    fn timestamps_are_requested_only_when_the_adapter_offers_them() {
        let gpu = headless_gpu(true).expect("a headless device");
        let adapter = headless_adapter().expect("the device's adapter");
        assert_eq!(
            adapter.get_info(),
            gpu.info,
            "the same adapter is found twice"
        );
        // Metal offers TIMESTAMP_QUERY; a software fallback may not. Either
        // way the device holds the feature exactly when its adapter offers it.
        assert_eq!(
            gpu.has_timestamps(),
            adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY)
        );
    }
}
