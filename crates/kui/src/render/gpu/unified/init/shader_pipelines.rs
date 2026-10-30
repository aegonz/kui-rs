//! User-shader (paint and effect) modules and pipelines. The device's
//! `PipelineSet` builds one module per registered shader and one pipeline
//! per (shader, format).

use wgpu::{ColorTargetState, Device, RenderPipeline, TextureFormat};

use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;
use crate::render::{RegisteredShader, ShaderFlavor};

use super::compile::{compile_module, compile_pipeline};
use super::layouts::SharedLayouts;

/// A user shader's module: the engine preamble, the generated
/// `UserUniforms` struct and the shader's own WGSL. Built once per device.
pub(super) fn module(device: &Device, shader: &RegisteredShader) -> wgpu::ShaderModule {
    compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some(shader.name),
            source: wgpu::ShaderSource::Wgsl(shader.full_wgsl_source().into()),
        },
    )
}

/// A user shader's pipeline for `format` in `variant`.
///
/// Paint shaders bind the engine and user uniforms (groups 0 and 1);
/// effect shaders also bind the subtree texture and sampler (group 2), which
/// has the blur source's layout. There is no opaque variant:
/// `Primitive::is_opaque` is false for shader primitives.
pub(super) fn pipeline(
    device: &Device,
    layouts: &SharedLayouts,
    shader: &RegisteredShader,
    module: &wgpu::ShaderModule,
    format: TextureFormat,
    variant: PipelineVariant,
) -> RenderPipeline {
    let (layout, vs_entry, fs_entry) = match shader.flavor {
        ShaderFlavor::Paint => (&layouts.shader_paint, "vs_paint", "fs_paint"),
        ShaderFlavor::Effect => (&layouts.shader_effect, "vs_effect", "fs_effect"),
    };
    build_shader_pipeline(
        device,
        module,
        shader.name,
        layout,
        vs_entry,
        fs_entry,
        format,
        Some(depth_state_for_variant(variant)),
    )
}

/// Depth-stencil variant per shader flavor (audit E3).
///
/// - **Paint**: the v2 dispatcher threads the primitive's `batch_sort`
///   depth slot into the engine uniforms
///   (`patch_shader_paint_job_depth`, Phase C.2.2), so the quad
///   participates in GreaterEqual depth testing like any translucent
///   geometry — keep [`PipelineVariant::Translucent`].
/// - **Effect**: the composite quad's engine uniforms carry
///   `depth: 0.0` — a placeholder, not a `batch_sort` slot (the
///   effect group consumes one flat-index slot but its depth is never
///   wired into the job). Under GreaterEqual the composite was
///   depth-rejected wherever any opaque primitive wrote a positive
///   depth this frame: the effect subtree vanished over opaque
///   content. [`PipelineVariant::DepthNoop`] (`Always`, no write)
///   matches the blur composites (this audit task) and the
///   promoted-boundary composite (audit D5) — painter-order dispatch
///   position carries visibility, which E2's barrier-aware draw-order
///   resolution guarantees.
pub(crate) const fn depth_variant_for_flavor(flavor: ShaderFlavor) -> PipelineVariant {
    match flavor {
        ShaderFlavor::Paint => PipelineVariant::Translucent,
        ShaderFlavor::Effect => PipelineVariant::DepthNoop,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_shader_pipeline(
    device: &Device,
    module: &wgpu::ShaderModule,
    label: &str,
    layout: &wgpu::PipelineLayout,
    vs_entry: &str,
    fs_entry: &str,
    format: TextureFormat,
    depth_stencil: Option<wgpu::DepthStencilState>,
) -> RenderPipeline {
    compile_pipeline(
        device,
        &wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some(vs_entry),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some(fs_entry),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit E3 pin: effect-flavor composites must bypass the depth
    /// test — their uniform depth is a placeholder 0.0 (regression
    /// pixel test:
    /// `kui-test/tests/shader_effect.rs::shader_effect_composites_over_opaque_content`).
    #[test]
    fn effect_flavor_builds_with_the_depth_noop_variant() {
        assert_eq!(
            depth_variant_for_flavor(ShaderFlavor::Effect),
            PipelineVariant::DepthNoop
        );
    }

    /// Companion pin: paint-flavor quads carry a real `batch_sort`
    /// depth (Phase C.2.2's `patch_shader_paint_job_depth`) and must
    /// keep GreaterEqual depth-read semantics.
    #[test]
    fn paint_flavor_keeps_the_translucent_variant() {
        assert_eq!(
            depth_variant_for_flavor(ShaderFlavor::Paint),
            PipelineVariant::Translucent
        );
    }
}
