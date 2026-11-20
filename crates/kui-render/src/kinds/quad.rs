//! Quads: `QuadRec` rounded rects with a fill and an inset border, and
//! blurred shadow boxes.

const QUAD_WGSL: &str = include_str!("../shaders/quad.wgsl");

/// The quad pipelines.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> super::KindPipelines {
    super::pipelines(device, layout, "kui quad", QUAD_WGSL, "fs_quad")
}
