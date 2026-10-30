//! User-shader (paint + effect) pipelines compiled from the
//! `ShaderRegistry`.
//!
//! Paint-flavor pipelines bind engine + user uniforms (groups 0/1).
//! Effect-flavor pipelines additionally bind the subtree scratch
//! texture + sampler at group 2; we reuse the blur texture
//! bind-group layout since it already declares the right
//! `texture_2d<f32>` + `Filtering` sampler shape.

use std::sync::Arc;
use wgpu::{BindGroupLayout, ColorTargetState, Device, RenderPipeline, TextureFormat};

use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;
use crate::render::{ShaderFlavor, ShaderRegistry};

use super::compile::{compile_module, compile_pipeline};

pub(super) struct ShaderPipelines {
    pub(super) engine_bind_group_layout: BindGroupLayout,
    pub(super) user_bind_group_layout: BindGroupLayout,
    pub(super) pipelines: Vec<Option<RenderPipeline>>,
}

pub(super) fn build(
    device: &Arc<Device>,
    shader_registry: &ShaderRegistry,
    blur_texture_bind_group_layout: &BindGroupLayout,
    format: TextureFormat,
) -> ShaderPipelines {
    let engine_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_shader_engine_uniform_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

    let user_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_shader_user_uniform_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

    let paint_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui_shader_paint_pipeline_layout"),
        bind_group_layouts: &[
            Some(&engine_bind_group_layout),
            Some(&user_bind_group_layout),
        ],
        immediate_size: 0,
    });
    let effect_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui_shader_effect_pipeline_layout"),
        bind_group_layouts: &[
            Some(&engine_bind_group_layout),
            Some(&user_bind_group_layout),
            Some(blur_texture_bind_group_layout),
        ],
        immediate_size: 0,
    });

    let mut pipelines: Vec<Option<RenderPipeline>> = Vec::with_capacity(shader_registry.len());
    for shader in shader_registry.entries() {
        let module = compile_module(
            device,
            wgpu::ShaderModuleDescriptor {
                label: Some(shader.name),
                source: wgpu::ShaderSource::Wgsl(shader.full_wgsl_source().into()),
            },
        );
        let (layout, vs_entry, fs_entry) = match shader.flavor {
            ShaderFlavor::Paint => (&paint_pipeline_layout, "vs_paint", "fs_paint"),
            ShaderFlavor::Effect => (&effect_pipeline_layout, "vs_effect", "fs_effect"),
        };
        // Declares a depth-stencil state compatible with the main
        // pass's depth attachment; the variant depends on flavor (see
        // `depth_variant_for_flavor`). Not duplicated into an opaque
        // variant — `Primitive::is_opaque` always returns false for
        // shader primitives.
        pipelines.push(Some(build_shader_pipeline(
            device,
            &module,
            shader.name,
            layout,
            vs_entry,
            fs_entry,
            format,
            Some(depth_state_for_variant(depth_variant_for_flavor(
                shader.flavor,
            ))),
        )));
    }

    ShaderPipelines {
        engine_bind_group_layout,
        user_bind_group_layout,
        pipelines,
    }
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
fn depth_variant_for_flavor(flavor: ShaderFlavor) -> PipelineVariant {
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
