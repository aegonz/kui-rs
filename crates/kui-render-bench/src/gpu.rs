//! A headless device with the features measurement needs, for scenes that do
//! not bring their own (the renderer's scenes use its device instead).

use crate::noadapter::{FORCE_NO_ADAPTER, env_flag};

/// A device, its queue and what it runs on.
pub struct BenchGpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
}

/// Why a scene could not be opened.
#[derive(Debug)]
pub enum OpenError {
    /// No adapter: the bench prints the banner and writes no GPU rows.
    NoAdapter(String),
    /// Anything else.
    Other(String),
}

/// The high-performance adapter on the platform's primary backend, with
/// `TIMESTAMP_QUERY` and `MAPPABLE_PRIMARY_BUFFERS` when offered, and the
/// adapter's own limits. No surface: headless only.
pub fn open() -> Result<BenchGpu, OpenError> {
    if env_flag(FORCE_NO_ADAPTER) {
        return Err(OpenError::NoAdapter(format!("{FORCE_NO_ADAPTER}=1")));
    }
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::PRIMARY;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|err| OpenError::NoAdapter(err.to_string()))?;
    let wanted = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("kui-render-bench device"),
        required_features: adapter.features() & wanted,
        required_limits: adapter.limits(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .map_err(|err| OpenError::Other(format!("request_device: {err}")))?;
    Ok(BenchGpu {
        device,
        queue,
        info: adapter.get_info(),
    })
}
