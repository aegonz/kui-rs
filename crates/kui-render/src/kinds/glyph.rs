//! Glyphs: `GlyphRec` coverage rasters from the device's glyph heap,
//! placed by the window's slot table and tinted by their paint.

const GLYPH_WGSL: &str = include_str!("../shaders/glyph.wgsl");

/// The glyph pipelines.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    (layout, beside_slotted): (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
) -> super::KindPipelines {
    super::pipelines(
        device,
        layout,
        beside_slotted,
        "kui glyph",
        GLYPH_WGSL,
        "fs_glyph",
    )
}
