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

/// A fragment that adds a fixed 0.25 of red with no coverage (so the
/// premultiplied blend adds it), whatever the quad: with it a frame counts
/// the fragments each pixel ran. Tests only ([`pipelines`]' `cover`).
const COVER_WGSL: &str = "
@fragment
fn fs_cover(in: QuadOut) -> @location(0) vec4<f32> {
    return vec4(0.25, 0.0, 0.0, 0.0);
}
";

/// The quad pipelines: the slim ones, then the full ones. With `cover`
/// (tests only) the full ones count fragments ([`COVER_WGSL`]); the vertex
/// shaders are the same.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    layouts: (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
    cover: bool,
) -> [super::KindPipelines; 2] {
    let (source, fragment) = if cover {
        (format!("{QUAD_WGSL}{COVER_WGSL}"), "fs_cover")
    } else {
        (QUAD_WGSL.to_owned(), "fs_quad")
    };
    let module = super::module(device, "kui quad", &source);
    let slim = super::pipelines_in(device, &module, layouts, "kui quad slim", SLIM_ENTRIES);
    let full = super::pipelines_in(
        device,
        &module,
        layouts,
        "kui quad",
        [bindings::VS_DIRECT, bindings::VS_ORDERED, fragment],
    );
    [slim, full]
}
