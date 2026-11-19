//! Lines: `LineRec` anti-aliased segments with caps and dashes.

const LINE_WGSL: &str = include_str!("../shaders/line.wgsl");

/// The line pipeline.
pub(crate) fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    super::pipeline(device, layout, "kui line", LINE_WGSL, "fs_line")
}
