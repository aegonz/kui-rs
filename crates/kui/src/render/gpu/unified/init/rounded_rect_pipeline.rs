//! Rounded-rect render pipeline.

use wgpu::{ColorTargetState, Device, RenderPipeline, TextureFormat};

use crate::render::gpu::shaders;
use crate::render::gpu::types::RoundedRectVertex;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;

use super::compile::{compile_module, compile_pipeline};

/// The rounded-rect shader module, built once per device.
pub(super) fn module(device: &Device) -> wgpu::ShaderModule {
    compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_rounded_rect_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::ROUNDED_RECT_SHADER.into()),
        },
    )
}

pub(super) fn pipeline(
    device: &Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: TextureFormat,
    variant: PipelineVariant,
) -> RenderPipeline {
    compile_pipeline(
        device,
        &wgpu::RenderPipelineDescriptor {
            label: Some(match variant {
                PipelineVariant::Translucent => "kui_rounded_rect_pipeline_translucent",
                PipelineVariant::Opaque => "kui_rounded_rect_pipeline_opaque",
                PipelineVariant::DepthNoop => "kui_rounded_rect_pipeline_no_depth",
            }),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(RoundedRectVertex::desc())],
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
