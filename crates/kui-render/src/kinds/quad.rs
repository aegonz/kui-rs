//! Quads: `QuadRec` rounded rects with a fill and an inset border, and
//! blurred shadow boxes.

const QUAD_WGSL: &str = include_str!("../shaders/quad.wgsl");

/// The quad pipelines.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    (layout, beside_slotted): (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
) -> super::KindPipelines {
    super::pipelines(
        device,
        layout,
        beside_slotted,
        "kui quad",
        QUAD_WGSL,
        "fs_quad",
    )
}
