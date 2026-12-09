//! Glyphs: `GlyphRec` rasters from the device's glyph heap, placed by the
//! window's slot table: coverage tinted by their paint, and (the colour
//! pipeline) RGBA in their own colour.

use kui_records::bindings;

const GLYPH_WGSL: &str = include_str!("../shaders/glyph.wgsl");

/// The glyph pipelines, `[plain, colour]`, from one module: the plain
/// pipeline draws coverage rasters and nothing for an RGBA one; the colour
/// pipeline draws both.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    over: (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
) -> [super::KindPipelines; 2] {
    let module = super::module(device, "kui glyph", GLYPH_WGSL);
    let plain = super::pipelines_in(
        device,
        &module,
        over,
        "kui glyph",
        [bindings::VS_DIRECT, bindings::VS_ORDERED, "fs_glyph"],
    );
    let color = super::pipelines_in(
        device,
        &module,
        over,
        "kui glyph colour",
        ["vs_direct_color", "vs_ordered_color", "fs_glyph_color"],
    );
    [plain, color]
}
