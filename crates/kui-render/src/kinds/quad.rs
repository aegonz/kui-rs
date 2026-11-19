//! Quads: `QuadRec` rounded rects with a fill and an inset border, and
//! blurred shadow boxes.

const QUAD_WGSL: &str = include_str!("../shaders/quad.wgsl");

/// The quad pipeline.
pub(crate) fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    super::pipeline(device, layout, "kui quad", QUAD_WGSL, "fs_quad")
}
