//! Rounded-rect render pipeline.

use std::sync::Arc;
use wgpu::{BindGroupLayout, ColorTargetState, Device, RenderPipeline, TextureFormat};

use crate::render::gpu::shaders;
use crate::render::gpu::types::RoundedRectVertex;
use crate::render::gpu::unified::depth_state_for_variant;
use crate::render::gpu::unified::pipeline_variant::PipelineVariant;

use super::compile::{compile_module, compile_pipeline};

/// Translucent + opaque + depth-noop variants of the rounded-rect
/// pipeline.
///
/// The translucent variant matches the historical pre-Phase-B.5 pipeline
/// state (alpha blending, no depth write); the opaque variant overrides
/// the blend to `Src` (replace) and enables depth-write so depth-test
/// can early-reject occluded fragments. Both variants declare the same
/// `Depth32Float` depth-stencil format with `GreaterEqual` compare.
/// The depth-noop variant (Phase C.1.2.5) shares the translucent's
/// blend + no-write but uses `Always` depth compare — bound by v2's
/// boundary-slice dispatch (cached + snapshot paths) so cached
/// `depth = 0.0` vertices paint regardless of the buffer's contents.
pub(super) struct RoundedRectPipelines {
    pub(super) translucent: RenderPipeline,
    pub(super) opaque: RenderPipeline,
    /// Depth-noop variant. See [`PipelineVariant::DepthNoop`] (Phase
    /// C.1.2.5).
    pub(super) no_depth: RenderPipeline,
}

pub(super) fn build(
    device: &Arc<Device>,
    uniform_bind_group_layout: &BindGroupLayout,
    format: TextureFormat,
) -> RoundedRectPipelines {
    let shader = compile_module(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("kui_rounded_rect_shader"),
            source: wgpu::ShaderSource::Wgsl(shaders::ROUNDED_RECT_SHADER.into()),
        },
    );
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui_rounded_rect_pipeline_layout"),
        bind_group_layouts: &[Some(uniform_bind_group_layout)],
        immediate_size: 0,
    });
    let translucent = build_variant(
        device,
        &layout,
        &shader,
        format,
        PipelineVariant::Translucent,
    );
    let opaque = build_variant(device, &layout, &shader, format, PipelineVariant::Opaque);
    let no_depth = build_variant(device, &layout, &shader, format, PipelineVariant::DepthNoop);
    RoundedRectPipelines {
        translucent,
        opaque,
        no_depth,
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
