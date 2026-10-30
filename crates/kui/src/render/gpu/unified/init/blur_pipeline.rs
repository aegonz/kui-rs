//! Blur + composite pipelines (shared bind group layouts and sampler).
//!
//! - `blur_pipeline` runs the Gaussian blur on an offscreen scratch
//!   texture; the scratch pass declares no depth attachment, so this
//!   pipeline likewise declares no depth state.
//! - `composite_pipeline` runs in the main pass alongside the shape
//!   pipelines; with Phase B.5 every pipeline bound in the main pass
//!   must declare the shared `Depth32Float` depth-stencil state. Its
//!   blend mode is the premultiplied-alpha composite that puts the
//!   blurred scratch back over the framebuffer.

use std::sync::Arc;
use wgpu::{BindGroupLayout, ColorTargetState, Device, RenderPipeline, Sampler, TextureFormat};

use crate::render::gpu::shaders;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;
use crate::render::gpu::unified::premultiplied_alpha_blend;

use super::compile::{compile_module, compile_pipeline};

pub(super) struct BlurPipelines {
    pub(super) blur_pipeline: RenderPipeline,
    pub(super) composite_pipeline: RenderPipeline,
    /// Depth-noop variant of [`Self::composite_pipeline`] (`Always`
    /// compare, no depth write). Bound for the group-blur and
    /// backdrop-blur composite quads (audit E3): `vs_composite` writes
    /// `position.z = 0.0` — a placeholder, not a `batch_sort` depth
    /// slot — so the GreaterEqual variant rejected the quad wherever
    /// any opaque primitive wrote a positive depth this frame, making
    /// frosted panels vanish over opaque content. Same mechanism as
    /// the promoted-boundary composite (audit D5).
    pub(super) composite_pipeline_no_depth: RenderPipeline,
    pub(super) blur_uniform_bind_group_layout: BindGroupLayout,
    pub(super) blur_texture_bind_group_layout: BindGroupLayout,
    pub(super) blur_sampler: Sampler,
}

pub(super) fn build(device: &Arc<Device>, format: TextureFormat) -> BlurPipelines {
    let blur_shader = compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_blur_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::BLUR_SHADER.into()),
        },
    );
    let blur_uniform_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_blur_uniform_layout"),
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
    let blur_texture_bind_group_layout =
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui_blur_texture_layout"),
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
        label: Some("kui_blur_pipeline_layout"),
        bind_group_layouts: &[
            Some(&blur_uniform_bind_group_layout),
            Some(&blur_texture_bind_group_layout),
        ],
        immediate_size: 0,
    });
    // Blur runs in a depth-less scratch pass — no depth state.
    let blur_pipeline = build_pass_pipeline(
        device,
        &pipeline_layout,
        &blur_shader,
        format,
        PassPipelineConfig {
            label: "kui_blur_pipeline",
            vs_entry: "vs_blur",
            fs_entry: "fs_blur",
            blend: None,
            depth_stencil: None,
        },
    );
    // Composite runs in the main pass — must match its depth attachment.
    // Translucent variant: composites the blurred scratch over the
    // framebuffer using premultiplied alpha. Retained for callers that
    // thread a real batch_sort depth into the quad; the blur dispatch
    // paths bind the depth-noop variant below (audit E3).
    let composite_pipeline = build_pass_pipeline(
        device,
        &pipeline_layout,
        &blur_shader,
        format,
        PassPipelineConfig {
            label: "kui_blur_composite_pipeline",
            vs_entry: "vs_composite",
            fs_entry: "fs_composite",
            blend: Some(premultiplied_alpha_blend()),
            depth_stencil: Some(depth_state_for_variant(PipelineVariant::Translucent)),
        },
    );
    // Audit E3: the composite quad's `position.z` is hard-coded to 0.0
    // in `vs_composite` — under the GreaterEqual variant it is depth-
    // rejected against any opaque content drawn this frame. Group-blur
    // and backdrop-blur composites bind this depth-noop variant
    // (`Always` compare, no depth write); painter-order dispatch
    // position carries visibility, exactly like boundary replays.
    let composite_pipeline_no_depth = build_pass_pipeline(
        device,
        &pipeline_layout,
        &blur_shader,
        format,
        PassPipelineConfig {
            label: "kui_blur_composite_pipeline_no_depth",
            vs_entry: "vs_composite",
            fs_entry: "fs_composite",
            blend: Some(premultiplied_alpha_blend()),
            depth_stencil: Some(depth_state_for_variant(PipelineVariant::DepthNoop)),
        },
    );
    let blur_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kui_blur_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    });

    BlurPipelines {
        blur_pipeline,
        composite_pipeline,
        composite_pipeline_no_depth,
        blur_uniform_bind_group_layout,
        blur_texture_bind_group_layout,
        blur_sampler,
    }
}

struct PassPipelineConfig<'a> {
    label: &'a str,
    vs_entry: &'a str,
    fs_entry: &'a str,
    blend: Option<wgpu::BlendState>,
    depth_stencil: Option<wgpu::DepthStencilState>,
}

/// Build a fullscreen-triangle pass pipeline (blur or composite).
fn build_pass_pipeline(
    device: &Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: TextureFormat,
    cfg: PassPipelineConfig<'_>,
) -> RenderPipeline {
    compile_pipeline(
        device,
        &wgpu::RenderPipelineDescriptor {
            label: Some(cfg.label),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some(cfg.vs_entry),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(cfg.fs_entry),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: cfg.blend,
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
            depth_stencil: cfg.depth_stencil,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        },
    )
}
