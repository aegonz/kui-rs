//! The one door for shader compiles.
//!
//! Every shader module and render pipeline KUI creates goes through these
//! two functions, so `kui::metrics::counters::PipelineCompiles` sees each
//! one with the class of thread it ran on (ADR-047 rule 5).
//! `crates/kui/tests/v2_compile_sites_gate.rs` fails on any other
//! `create_shader_module` (in any of its forms), `create_render_pipeline`,
//! `create_compute_pipeline` or `create_mesh_pipeline` call in `kui` and
//! the packages that depend on it, whether written as a method call or
//! path-qualified.

use wgpu::{
    Device, RenderPipeline, RenderPipelineDescriptor, ShaderModule, ShaderModuleDescriptor,
};

use crate::metrics::counters::note_pipeline_compile;

/// Create a shader module, counted as one compile.
pub(super) fn compile_module(
    device: &Device,
    descriptor: ShaderModuleDescriptor<'_>,
) -> ShaderModule {
    note_pipeline_compile();
    device.create_shader_module(descriptor)
}

/// Create a render pipeline, counted as one compile.
pub(super) fn compile_pipeline(
    device: &Device,
    descriptor: &RenderPipelineDescriptor<'_>,
) -> RenderPipeline {
    note_pipeline_compile();
    device.create_render_pipeline(descriptor)
}
