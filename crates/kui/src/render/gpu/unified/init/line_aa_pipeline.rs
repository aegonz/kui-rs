//! Line-AA pipeline + 1-D LUT texture/bind group.
//!
//! Shares the unified index buffer; vertex data has its own layout
//! (`LineAAVertex`) carrying signed-distance attributes.

use std::sync::Arc;
use wgpu::{
    BindGroup, BindGroupLayout, Buffer, BufferUsages, ColorTargetState, Device, Queue,
    RenderPipeline, Sampler, Texture, TextureFormat,
};

use crate::render::gpu::line_aa::{LINE_AA_LUT_SIZE, generate_lut};
use crate::render::gpu::shaders;
use crate::render::gpu::types::{LineAAUniforms, LineAAVertex};
use crate::render::gpu::unified::UnifiedRenderer;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;

use super::compile::{compile_module, compile_pipeline};

pub(super) struct LineAAPipeline {
    pub(super) pipeline: RenderPipeline,
    pub(super) pipeline_opaque: RenderPipeline,
    /// Depth-noop variant (Phase C.1.2.5): alpha blending, no depth
    /// write, `Always` depth compare. Bound by the boundary-slice
    /// dispatch (cached + snapshot paths) so cached `depth = 0.0`
    /// vertices paint regardless of the buffer's contents.
    pub(super) pipeline_no_depth: RenderPipeline,
    pub(super) uniform_bind_group_layout: BindGroupLayout,
    pub(super) lut_bind_group_layout: BindGroupLayout,
    pub(super) uniform_buffer: Buffer,
    pub(super) uniform_bind_group: BindGroup,
    pub(super) lut_bind_group: BindGroup,
    pub(super) lut_texture: Texture,
    pub(super) lut_sampler: Sampler,
    pub(super) vertex_buffer: Buffer,
}

pub(super) fn build(
    device: &Arc<Device>,
    queue: &Arc<Queue>,
    format: TextureFormat,
) -> LineAAPipeline {
    let shader = compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_line_aa_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::LINE_AA_SHADER.into()),
        },
    );
    let uniform_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_line_aa_uniform_layout"),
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
    let lut_bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kui_line_aa_lut_layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D1,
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
        label: Some("kui_line_aa_pipeline_layout"),
        bind_group_layouts: &[
            Some(&uniform_bind_group_layout),
            Some(&lut_bind_group_layout),
        ],
        immediate_size: 0,
    });
    let pipeline = build_line_aa_variant(
        device,
        &pipeline_layout,
        &shader,
        format,
        PipelineVariant::Translucent,
    );
    let pipeline_opaque = build_line_aa_variant(
        device,
        &pipeline_layout,
        &shader,
        format,
        PipelineVariant::Opaque,
    );
    let pipeline_no_depth = build_line_aa_variant(
        device,
        &pipeline_layout,
        &shader,
        format,
        PipelineVariant::DepthNoop,
    );
    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kui_line_aa_uniform_buffer"),
        size: std::mem::size_of::<LineAAUniforms>() as u64,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kui_line_aa_uniform_bind_group"),
        layout: &uniform_bind_group_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buffer.as_entire_binding(),
        }],
    });

    let lut = build_lut_resources(device, queue, &lut_bind_group_layout);
    let vertex_buffer = UnifiedRenderer::create_line_aa_vertex_buffer(
        device,
        UnifiedRenderer::INITIAL_VERTEX_CAPACITY,
    );

    LineAAPipeline {
        pipeline,
        pipeline_opaque,
        pipeline_no_depth,
        uniform_bind_group_layout,
        lut_bind_group_layout,
        uniform_buffer,
        uniform_bind_group,
        lut_bind_group: lut.bind_group,
        lut_texture: lut.texture,
        lut_sampler: lut.sampler,
        vertex_buffer,
    }
}

fn build_line_aa_variant(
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
                PipelineVariant::Translucent => "kui_line_aa_pipeline_translucent",
                PipelineVariant::Opaque => "kui_line_aa_pipeline_opaque",
                PipelineVariant::DepthNoop => "kui_line_aa_pipeline_no_depth",
            }),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(LineAAVertex::desc())],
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

struct LutResources {
    texture: Texture,
    sampler: Sampler,
    bind_group: BindGroup,
}

/// Build the 1-D LUT (texture + view + sampler + bind group).
///
/// Single-channel R8 texture populated once. Linear filtering across the
/// 32 entries reconstructs the Gaussian filter between texels without
/// runtime cost.
fn build_lut_resources(
    device: &Arc<Device>,
    queue: &Arc<Queue>,
    lut_bind_group_layout: &BindGroupLayout,
) -> LutResources {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kui_line_aa_lut"),
        size: wgpu::Extent3d {
            width: LINE_AA_LUT_SIZE as u32,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D1,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let lut_bytes = generate_lut();
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &lut_bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(LINE_AA_LUT_SIZE as u32),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: LINE_AA_LUT_SIZE as u32,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("kui_line_aa_lut_view"),
        format: Some(wgpu::TextureFormat::R8Unorm),
        dimension: Some(wgpu::TextureViewDimension::D1),
        ..Default::default()
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kui_line_aa_lut_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kui_line_aa_lut_bind_group"),
        layout: lut_bind_group_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
        ],
    });

    LutResources {
        texture,
        sampler,
        bind_group,
    }
}
