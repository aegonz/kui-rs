//! Blur + composite pipelines, their shader module and the blur sampler.
//!
//! - `blur_pipeline` runs the Gaussian blur on an offscreen scratch
//!   texture; the scratch pass declares no depth attachment, so this
//!   pipeline likewise declares no depth state.
//! - `composite_pipeline` runs in the main pass alongside the shape
//!   pipelines; with Phase B.5 every pipeline bound in the main pass
//!   must declare the shared `Depth32Float` depth-stencil state. Its
//!   blend mode is the premultiplied-alpha composite that puts the
//!   blurred scratch back over the framebuffer.

use wgpu::{ColorTargetState, Device, RenderPipeline, Sampler, TextureFormat};

use crate::render::gpu::shaders;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;
use crate::render::gpu::unified::premultiplied_alpha_blend;

use super::compile::{compile_module, compile_pipeline};

/// The blur shader module (blur pass and composite), built once per device.
pub(super) fn module(device: &Device) -> wgpu::ShaderModule {
    compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_blur_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::BLUR_SHADER.into()),
        },
    )
}

/// The Gaussian blur pass for `format`. It runs in a depth-less scratch
/// pass, so it declares no depth state and has one variant.
pub(super) fn blur(
    device: &Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: TextureFormat,
) -> RenderPipeline {
    build_pass_pipeline(
        device,
        layout,
        shader,
        format,
        PassPipelineConfig {
            label: "kui_blur_pipeline",
            vs_entry: "vs_blur",
            fs_entry: "fs_blur",
            blend: None,
            depth_stencil: None,
        },
    )
}

/// The composite that puts the blurred scratch back over the frame with
/// premultiplied alpha. It runs in the main pass, so it declares the shared
/// depth state.
///
/// The group-blur and backdrop-blur dispatch paths bind the `DepthNoop`
/// variant (audit E3): `vs_composite` writes `position.z = 0.0`, a
/// placeholder rather than a `batch_sort` depth slot, so the `GreaterEqual`
/// variant rejected the quad wherever an opaque primitive had written a
/// positive depth that frame, and frosted panels vanished over opaque
/// content. The `Translucent` variant stays for callers that thread a real
/// depth into the quad. There is no `Opaque` variant (`PipelineDesc::new`
/// rejects it).
pub(super) fn composite(
    device: &Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: TextureFormat,
    variant: PipelineVariant,
) -> RenderPipeline {
    build_pass_pipeline(
        device,
        layout,
        shader,
        format,
        PassPipelineConfig {
            label: match variant {
                PipelineVariant::DepthNoop => "kui_blur_composite_pipeline_no_depth",
                PipelineVariant::Translucent | PipelineVariant::Opaque => {
                    "kui_blur_composite_pipeline"
                }
            },
            vs_entry: "vs_composite",
            fs_entry: "fs_composite",
            blend: Some(premultiplied_alpha_blend()),
            depth_stencil: Some(depth_state_for_variant(variant)),
        },
    )
}

/// A renderer's blur sampler.
pub(super) fn sampler(device: &Device) -> Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kui_blur_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    })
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
