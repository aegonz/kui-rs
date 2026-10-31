//! GPU test fixture: a real `wgpu::Device` + `Queue` plus a helper
//! that mints real `BoundaryRasterSnapshot`s for the Drop tests in
//! `boundary_raster_cache::gpu_backed_tests` (eviction must release
//! genuine GPU handles; the bookkeeping itself is covered device-free
//! via `BoundaryRasterCache<()>`).
//!
//! Mirrors the adapter-acquisition logic in
//! `crates/kui-test/src/pixels.rs` (software fallback first, then a
//! real low-power adapter), but kept inside the kui crate so tests
//! that need GPU resources don't have to depend on `kui-test`.
//!
//! Gracefully returns `None` when no adapter is available, so CI
//! environments without GPU access simply skip the GPU-backed tests
//! instead of failing them.

use std::sync::Arc;

use wgpu::{Device, Queue};

use super::boundary_raster_cache::{BoundaryGpuHandles, BoundaryRasterSnapshot};
use crate::layout::Rect;

pub(crate) struct TestGpuFixture {
    pub(crate) device: Arc<Device>,
    #[allow(dead_code)]
    pub(crate) queue: Arc<Queue>,
    /// Minimal bind group layout (texture + sampler) used to build
    /// `BoundaryRasterSnapshot::bind_group` for tests. Production
    /// uses `SharedLayouts::static_graphic_texture` (the renderer's
    /// `static_graphic_texture_bind_group_layout`), but the cache
    /// itself never reads through the bind group — it only holds the
    /// `Arc` so Drop runs cleanly on eviction.
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl TestGpuFixture {
    pub(crate) fn try_new() -> Option<Self> {
        Self::try_new_with_limits(wgpu::Limits::downlevel_webgl2_defaults())
    }

    /// A fixture whose device is given `required_limits`. [`Self::try_new`]
    /// asks for the lowest limits there are; the live `GraphicsContext`
    /// asks for `wgpu::Limits::default()`, and a test of something that
    /// depends on a limit (the largest texture, say) wants that device too.
    /// `None` also when the adapter cannot give these limits.
    pub(crate) fn try_new_with_limits(required_limits: wgpu::Limits) -> Option<Self> {
        let mut instance_descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        instance_descriptor.backends = wgpu::Backends::all();
        let instance = wgpu::Instance::new(instance_descriptor);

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
        .ok()?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kui boundary_raster_cache test fixture"),
            required_features: wgpu::Features::empty(),
            required_limits,
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::default(),
        }))
        .ok()?;

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui test fixture bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kui test fixture sampler"),
            ..Default::default()
        });

        Some(Self {
            device: Arc::new(device),
            queue: Arc::new(queue),
            bind_group_layout,
            sampler,
        })
    }

    /// Build a real `BoundaryRasterSnapshot` backed by an actual GPU
    /// texture. The texture is RGBA8 with the same usage flags the
    /// production capture pass requests, so its Drop runs the same
    /// codepaths the eviction path triggers.
    pub(super) fn make_snapshot(
        &self,
        width: u32,
        height: u32,
        last_used_frame: u64,
    ) -> BoundaryRasterSnapshot {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kui test fixture snapshot texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui test fixture snapshot bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        BoundaryRasterSnapshot {
            handles: BoundaryGpuHandles {
                texture: Arc::new(texture),
                view: Arc::new(view),
                bind_group: Arc::new(bind_group),
            },
            snapshot_size: (width, height),
            used_size: (width, height),
            captured_frame: last_used_frame,
            last_used_frame,
            origin: [0.0, 0.0],
            rounded_rect_edges: false,
            capture_bounds: Rect::from_xywh(0.0, 0.0, width as f32, height as f32),
        }
    }
}
