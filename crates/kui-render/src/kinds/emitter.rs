//! Overlay-band emitter pipeline (`KindId::Emitter`): bind group layout and
//! closed-form `vs_emitter` / `fs_emitter` render pipeline.

use std::num::NonZeroU64;

use kui_records::{
    EmitterGlobals, EmitterRec, FrameGlobals, PaletteEntry, RowResolved, bindings, wgsl,
};

use crate::kinds::TARGET_FORMAT;

const SHADER: &str = include_str!("../shaders/emitter.wgsl");

const fn sized(size: usize) -> Option<NonZeroU64> {
    NonZeroU64::new(size as u64)
}

const fn entry(
    binding: u32,
    ty: wgpu::BufferBindingType,
    min: usize,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: sized(min),
        },
        count: None,
    }
}

const STORAGE: wgpu::BufferBindingType = wgpu::BufferBindingType::Storage { read_only: true };

const ENTRIES: [wgpu::BindGroupLayoutEntry; 5] = [
    entry(
        bindings::emitter::GLOBALS,
        wgpu::BufferBindingType::Uniform,
        size_of::<FrameGlobals>(),
    ),
    entry(bindings::emitter::ROWS, STORAGE, size_of::<RowResolved>()),
    entry(
        bindings::emitter::PALETTE,
        STORAGE,
        size_of::<PaletteEntry>(),
    ),
    entry(
        bindings::emitter::EMITTERS,
        STORAGE,
        size_of::<EmitterRec>(),
    ),
    entry(
        bindings::emitter::TIME,
        wgpu::BufferBindingType::Uniform,
        size_of::<EmitterGlobals>(),
    ),
];

/// Build the emitter bind group layout and its premultiplied-alpha
/// pipeline (handles both `Over` and `Add` via alpha-0 fragment output),
/// then the same with [`super::DIMMED_BLEND`] for an emitter under a modal.
pub(crate) fn layout_and_pipelines(
    device: &wgpu::Device,
) -> (wgpu::BindGroupLayout, [wgpu::RenderPipeline; 2]) {
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kui emitter"),
        entries: &ENTRIES,
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui emitter"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let mut source = String::with_capacity(wgsl::EMITTER_PRELUDE_WGSL.len() + SHADER.len());
    source.push_str(wgsl::EMITTER_PRELUDE_WGSL);
    source.push_str(SHADER);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kui emitter"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let pipeline = |blend| {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kui emitter"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_emitter"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_emitter"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: TARGET_FORMAT,
                    blend: Some(blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    };
    let pipelines = [
        pipeline(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        pipeline(super::DIMMED_BLEND),
    ];
    (layout, pipelines)
}
