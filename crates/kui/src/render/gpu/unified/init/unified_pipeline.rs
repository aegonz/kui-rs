//! The unified tessellation pipeline, its shader module, and each
//! renderer's atlas and viewport uniforms.

use std::sync::Arc;

use wgpu::{
    BindGroup, Buffer, BufferUsages, ColorTargetState, Device, PipelineLayout, Queue,
    RenderPipeline, ShaderModule, TextureFormat,
};

use super::compile::{compile_module, compile_pipeline};
use super::layouts::SharedLayouts;
use crate::render::gpu::shaders;
use crate::render::gpu::types::{UnifiedVertex, Uniforms};
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;
use crate::render::gpu::unified_atlas::UnifiedAtlas;

/// A renderer's own unified-pipeline resources.
pub(super) struct UnifiedResources {
    pub(super) atlas: UnifiedAtlas,
    pub(super) uniform_buffer: Buffer,
    pub(super) uniform_bind_group: BindGroup,
}

/// The unified shader module, built once per device.
pub(super) fn module(device: &Device) -> ShaderModule {
    compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_unified_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::UNIFIED_SHADER.into()),
        },
    )
}

/// A renderer's glyph and image atlas, its viewport uniform buffer and that
/// buffer's bind group.
pub(super) fn resources(
    device: &Arc<Device>,
    queue: &Arc<Queue>,
    layouts: &SharedLayouts,
) -> UnifiedResources {
    let atlas = UnifiedAtlas::new(device.clone(), queue.clone(), layouts.atlas.clone());
    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kui_unified_uniform_buffer"),
        size: std::mem::size_of::<Uniforms>() as u64,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kui_unified_uniform_bind_group"),
        layout: &layouts.unified_uniform,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buffer.as_entire_binding(),
        }],
    });
    UnifiedResources {
        atlas,
        uniform_buffer,
        uniform_bind_group,
    }
}

/// One variant of the unified pipeline for `format`, over `layout`
/// (`SharedLayouts::unified`: uniforms in group 0, the atlas in group 1).
pub(super) fn pipeline(
    device: &Device,
    layout: &PipelineLayout,
    shader: &ShaderModule,
    format: TextureFormat,
    variant: PipelineVariant,
) -> RenderPipeline {
    compile_pipeline(
        device,
        &wgpu::RenderPipelineDescriptor {
            label: Some(match variant {
                PipelineVariant::Translucent => "kui_unified_pipeline_translucent",
                PipelineVariant::Opaque => "kui_unified_pipeline_opaque",
                PipelineVariant::DepthNoop => "kui_unified_pipeline_no_depth",
            }),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(UnifiedVertex::desc())],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_main"),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(variant.blend_state()),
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
            depth_stencil: Some(depth_state_for_variant(variant)),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        },
    )
}
