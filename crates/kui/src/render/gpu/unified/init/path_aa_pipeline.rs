//! Path-AA pipeline + its vertex buffer.
//!
//! Shares the unified viewport uniform bind-group layout (group 0).
//! Smoothstep+fwidth coverage runs entirely off the per-vertex
//! `signed_distance` attribute.

use std::sync::Arc;
use wgpu::{BindGroupLayout, Buffer, ColorTargetState, Device, RenderPipeline, TextureFormat};

use crate::render::gpu::shaders;
use crate::render::gpu::types::PathAAVertex;
use crate::render::gpu::unified::UnifiedRenderer;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;

use super::compile::{compile_module, compile_pipeline};

pub(super) struct PathAAPipeline {
    pub(super) pipeline: RenderPipeline,
    pub(super) pipeline_opaque: RenderPipeline,
    /// Depth-noop variant (Phase C.1.2.5): alpha blending, no depth
    /// write, `Always` depth compare. Bound by the boundary-slice
    /// dispatch (cached + snapshot paths) so cached `depth = 0.0`
    /// vertices paint regardless of the buffer's contents.
    pub(super) pipeline_no_depth: RenderPipeline,
    pub(super) vertex_buffer: Buffer,
}

pub(super) fn build(
    device: &Arc<Device>,
    uniform_bind_group_layout: &BindGroupLayout,
    format: TextureFormat,
) -> PathAAPipeline {
    let shader = compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_path_aa_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::PATH_AA_SHADER.into()),
        },
    );
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui_path_aa_pipeline_layout"),
        bind_group_layouts: &[Some(uniform_bind_group_layout)],
        immediate_size: 0,
    });
    let pipeline = build_variant(
        device,
        &pipeline_layout,
        &shader,
        format,
        PipelineVariant::Translucent,
    );
    let pipeline_opaque = build_variant(
        device,
        &pipeline_layout,
        &shader,
        format,
        PipelineVariant::Opaque,
    );
    let pipeline_no_depth = build_variant(
        device,
        &pipeline_layout,
        &shader,
        format,
        PipelineVariant::DepthNoop,
    );
    let vertex_buffer = UnifiedRenderer::create_path_aa_vertex_buffer(
        device,
        UnifiedRenderer::INITIAL_VERTEX_CAPACITY,
    );

    PathAAPipeline {
        pipeline,
        pipeline_opaque,
        pipeline_no_depth,
        vertex_buffer,
    }
}

fn build_variant(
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
                PipelineVariant::Translucent => "kui_path_aa_pipeline_translucent",
                PipelineVariant::Opaque => "kui_path_aa_pipeline_opaque",
                PipelineVariant::DepthNoop => "kui_path_aa_pipeline_no_depth",
            }),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(PathAAVertex::desc())],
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
