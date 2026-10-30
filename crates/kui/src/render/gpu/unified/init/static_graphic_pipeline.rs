//! Static-graphic (cached widget) pipeline + filtering samplers.

use std::sync::Arc;
use wgpu::{BindGroupLayout, ColorTargetState, Device, RenderPipeline, Sampler, TextureFormat};

use crate::render::gpu::shaders;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;

use super::compile::{compile_module, compile_pipeline};

pub(super) struct StaticGraphicPipeline {
    pub(super) pipeline: RenderPipeline,
    pub(super) pipeline_opaque: RenderPipeline,
    /// Depth-noop variant (`Always` compare, no depth write). Bound for
    /// promoted-boundary raster composites (audit D5): the composite
    /// quad's uniforms carry a placeholder depth, so the GreaterEqual
    /// variants would reject it wherever any opaque primitive wrote a
    /// positive depth this frame.
    pub(super) pipeline_no_depth: RenderPipeline,
    pub(super) uniform_bind_group_layout: BindGroupLayout,
    pub(super) texture_bind_group_layout: BindGroupLayout,
    pub(super) linear_sampler: Sampler,
    pub(super) nearest_sampler: Sampler,
}

pub(super) fn build(device: &Arc<Device>, format: TextureFormat) -> StaticGraphicPipeline {
    let shader = compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_static_graphic_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::STATIC_GRAPHIC_SHADER.into()),
        },
    );
    let uniform_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_static_graphic_uniform_layout"),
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
    let texture_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_static_graphic_texture_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui_static_graphic_pipeline_layout"),
        bind_group_layouts: &[
            Some(&uniform_bind_group_layout),
            Some(&texture_bind_group_layout),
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
    let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kui_static_graphic_linear_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    });
    let nearest_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kui_static_graphic_nearest_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    });

    StaticGraphicPipeline {
        pipeline,
        pipeline_opaque,
        pipeline_no_depth,
        uniform_bind_group_layout,
        texture_bind_group_layout,
        linear_sampler,
        nearest_sampler,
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
                PipelineVariant::Translucent => "kui_static_graphic_pipeline_translucent",
                PipelineVariant::Opaque => "kui_static_graphic_pipeline_opaque",
                // Audit D5: promoted-boundary raster composites reuse the
                // static-graphic shader to draw the snapshot quad, and their
                // uniforms carry a placeholder depth — they must bypass the
                // depth test (and not write it) exactly like the geometry
                // pipelines' boundary-slice replays.
                PipelineVariant::DepthNoop => "kui_static_graphic_pipeline_no_depth",
            }),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_static_graphic"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_static_graphic"),
                targets: &[Some(ColorTargetState {
                    format,
                    // Static graphic uses premultiplied-alpha blending for
                    // its translucent variant (the shader emits already-
                    // premultiplied colors). The opaque variant still uses
                    // `REPLACE` to bypass the destination read entirely.
                    blend: Some(variant.premultiplied_blend_state()),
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
