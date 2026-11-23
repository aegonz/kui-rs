//! Lines: `LineRec` anti-aliased segments with caps and dashes.

const LINE_WGSL: &str = include_str!("../shaders/line.wgsl");

/// The line pipelines.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    (layout, beside_slotted): (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
) -> super::KindPipelines {
    super::pipelines(
        device,
        layout,
        beside_slotted,
        "kui line",
        LINE_WGSL,
        "fs_line",
    )
}
