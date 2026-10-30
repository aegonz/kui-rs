//! Main unified tessellation pipeline + its uniform & atlas infrastructure.

use std::sync::Arc;
use wgpu::{
    BindGroup, BindGroupLayout, Buffer, BufferUsages, ColorTargetState, Device, Queue,
    RenderPipeline, TextureFormat,
};

use crate::render::gpu::shaders;
use crate::render::gpu::types::{UnifiedVertex, Uniforms};
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;
use crate::render::gpu::unified_atlas::UnifiedAtlas;

use super::compile::{compile_module, compile_pipeline};

pub(super) struct UnifiedPipeline {
    pub(super) atlas: UnifiedAtlas,
    pub(super) uniform_buffer: Buffer,
    pub(super) uniform_bind_group_layout: BindGroupLayout,
    pub(super) uniform_bind_group: BindGroup,
    /// Translucent variant: alpha blending, no depth write. Bound for
    /// batches tagged `is_opaque = false` and `no_depth = false`.
    pub(super) pipeline: RenderPipeline,
    /// Opaque variant: `Src` blend, depth-write enabled — used by
    /// `DrawOrderResolver` for batches whose primitives are all
    /// `Primitive::is_opaque()`.
    pub(super) pipeline_opaque: RenderPipeline,
    /// Depth-noop variant: alpha blending, no depth write, `Always`
    /// depth compare. Bound by the dispatcher for boundary-slice
    /// replays (cached + snapshot paths) whose vertices carry
    /// `depth = 0.0` placeholders from the legacy depth-unaware
    /// tessellator. See Phase C.1.2.5.
    pub(super) pipeline_no_depth: RenderPipeline,
}

pub(super) fn build(
    device: &Arc<Device>,
    queue: &Arc<Queue>,
    format: TextureFormat,
) -> UnifiedPipeline {
    let shader = compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_unified_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::UNIFIED_SHADER.into()),
        },
    );

    let atlas = UnifiedAtlas::new(device.clone(), queue.clone());

    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kui_unified_uniform_buffer"),
        size: std::mem::size_of::<Uniforms>() as u64,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let uniform_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_unified_uniform_layout"),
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

    let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kui_unified_uniform_bind_group"),
        layout: &uniform_bind_group_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buffer.as_entire_binding(),
        }],
    });

    // Group 0: Uniforms; Group 1: Atlas texture + sampler.
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui_unified_pipeline_layout"),
        bind_group_layouts: &[
            Some(&uniform_bind_group_layout),
            Some(atlas.bind_group_layout()),
        ],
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

    UnifiedPipeline {
        atlas,
        uniform_buffer,
        uniform_bind_group_layout,
        uniform_bind_group,
        pipeline,
        pipeline_opaque,
        pipeline_no_depth,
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
