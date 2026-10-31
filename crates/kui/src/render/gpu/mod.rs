//! GPU renderer for primitives.
//!
//! Converts [`Primitive`]s to GPU draw commands and renders them to a surface.
//!
//! # Rendering Approach
//!
//! Uses a unified tessellation-based approach where all primitives are converted
//! to triangles with a single vertex format and rendered in a single draw call.
//! This ensures correct z-ordering between all primitive types.
//!
//! - **Rectangles**: Tessellated with optional rounded corners
//! - **Circles/Ellipses**: Tessellated with adaptive segment count and feathering
//! - **Lines/Paths**: Tessellated with feathering for anti-aliasing
//! - **Text**: Textured quads sampling from a unified glyph atlas
//!
//! All geometry samples from a unified texture atlas that contains:
//! - A white pixel region for solid colors
//! - Rasterized font glyphs and color emoji for text

#[cfg(feature = "gpu-timing")]
mod gpu_pass_timer;
mod line_aa;
mod shaders;
mod tessellation;
mod types;
mod unified;

#[cfg(test)]
pub(crate) use unified::test_gpu_fixture::TestGpuFixture;
mod unified_atlas;

pub use unified::pipeline_variant::PipelineVariant;
pub(crate) use unified::pipelines::Repaint;
pub use unified::pipelines::{PipelineDesc, PipelineKind, PipelineReady, PipelineSet};
#[cfg(any(test, feature = "test-introspection"))]
pub use unified::{PlacedGlyphImage, placed_text_glyphs};
pub use unified::{RenderWorkCounts, UnifiedRenderer};
