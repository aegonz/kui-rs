//! Quads: `QuadRec` rounded rects with a fill and an inset border, and
//! blurred shadow boxes, outer and inset.
//!
//! Two pipeline sets from one shader module: the full one draws every
//! quad, and the slim one only the quads the renderer drew before inset
//! shadows and gradients came (rects with a flat fill, outer shadows),
//! with that renderer's varyings and a fragment shader without those
//! paths, so fewer registers. The lists pick one per draw
//! (`encode::lists`).

use kui_records::bindings;

const QUAD_WGSL: &str = include_str!("../shaders/quad.wgsl");

/// The slim pipelines' entry points: direct, ordered and fragment.
pub(crate) const SLIM_ENTRIES: [&str; 3] = ["vs_direct_slim", "vs_ordered_slim", "fs_quad_slim"];

/// The quad pipelines: the slim ones, then the full ones.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    layouts: (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
) -> [super::KindPipelines; 2] {
    let module = super::module(device, "kui quad", QUAD_WGSL);
    let slim = super::pipelines_in(device, &module, layouts, "kui quad slim", SLIM_ENTRIES);
    let full = super::pipelines_in(
        device,
        &module,
        layouts,
        "kui quad",
        [bindings::VS_DIRECT, bindings::VS_ORDERED, "fs_quad"],
    );
    [slim, full]
}
