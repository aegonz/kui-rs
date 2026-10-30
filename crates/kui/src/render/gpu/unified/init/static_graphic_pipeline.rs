//! Static-graphic (cached widget) pipeline + filtering samplers.

use wgpu::{ColorTargetState, Device, RenderPipeline, Sampler, TextureFormat};

use crate::render::gpu::shaders;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;

use super::compile::{compile_module, compile_pipeline};

/// The static-graphic shader module, built once per device.
pub(super) fn module(device: &Device) -> wgpu::ShaderModule {
    compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_static_graphic_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::STATIC_GRAPHIC_SHADER.into()),
        },
    )
}

/// A renderer's linear and nearest samplers for static graphics.
pub(super) fn samplers(device: &Device) -> (Sampler, Sampler) {
    let linear = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kui_static_graphic_linear_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    });
    let nearest = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kui_static_graphic_nearest_sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    });
    (linear, nearest)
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
