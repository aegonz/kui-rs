//! Synthetic scenes on plain wgpu: the harness's own fixtures. They need no
//! renderer, so the harness's tests and the bench's checks run on them.
//!
//! - `synthetic/clear`: one pass that clears the retained target.
//! - `synthetic/fill`: the product's pass structure: a retained pass of
//!   eight blended full-target draws, then a composite pass that reads the
//!   retained target with `textureLoad` onto the drawable.
//! - `synthetic/overrun`: `clear` plus 12 ms of CPU sleep per frame, which
//!   cannot hold 120 Hz (the pacing check's positive control).

use std::time::Duration;

use crate::counters::Region;
use crate::gpu::{self, BenchGpu, OpenError};
use crate::harness::{FrameCx, OpenCx, Scene, SceneEntry};

pub const SCENES: &[SceneEntry] = &[
    SceneEntry {
        name: "synthetic/clear",
        about: "one pass clearing the retained target",
        open: open_clear,
    },
    SceneEntry {
        name: "synthetic/fill",
        about: "8 blended full-target draws, then a composite onto the drawable",
        open: open_fill,
    },
    SceneEntry {
        name: "synthetic/overrun",
        about: "synthetic/clear plus 12 ms of CPU per frame (cannot hold 120 Hz)",
        open: open_overrun,
    },
];

const WGSL: &str = "
@group(0) @binding(0) var retained: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs_fill(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(fract(pos.x / 97.0), fract(pos.y / 89.0), 0.5, 0.125);
}
@fragment fn fs_composite(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(retained, vec2<i32>(floor(pos.xy)), 0);
}
";

const FILL_DRAWS: u32 = 8;

struct Synthetic {
    gpu: BenchGpu,
    retained: wgpu::TextureView,
    drawable: wgpu::TextureView,
    fill: wgpu::RenderPipeline,
    composite: Option<(wgpu::RenderPipeline, wgpu::BindGroup)>,
    draws: u32,
    cpu: Duration,
    passes: &'static [&'static str],
}

fn open_clear(cx: &OpenCx) -> Result<Box<dyn Scene>, OpenError> {
    open(cx, 0, false, Duration::ZERO)
}

fn open_fill(cx: &OpenCx) -> Result<Box<dyn Scene>, OpenError> {
    open(cx, FILL_DRAWS, true, Duration::ZERO)
}

fn open_overrun(cx: &OpenCx) -> Result<Box<dyn Scene>, OpenError> {
    open(cx, 0, false, Duration::from_millis(12))
}

fn target(
    device: &wgpu::Device,
    spec: crate::harness::TargetSpec,
    label: &str,
) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: spec.width,
                height: spec.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: spec.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry: &str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: None,
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn open(
    cx: &OpenCx,
    draws: u32,
    composite: bool,
    cpu: Duration,
) -> Result<Box<dyn Scene>, OpenError> {
    let gpu = gpu::open()?;
    let device = &gpu.device;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kui-render-bench synthetic"),
        source: wgpu::ShaderSource::Wgsl(WGSL.into()),
    });
    let retained = target(device, cx.retained, "synthetic retained");
    let drawable = target(device, cx.drawable, "synthetic drawable");
    let fill = pipeline(
        device,
        &module,
        "fs_fill",
        cx.retained.format,
        Some(wgpu::BlendState::ALPHA_BLENDING),
    );
    let composite = composite.then(|| {
        let pipe = pipeline(device, &module, "fs_composite", cx.drawable.format, None);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("synthetic composite"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&retained),
            }],
        });
        (pipe, bind)
    });
    let passes: &'static [&'static str] = if composite.is_some() {
        &["retained", "composite"]
    } else {
        &["retained"]
    };
    Ok(Box::new(Synthetic {
        gpu,
        retained,
        drawable,
        fill,
        composite,
        draws,
        cpu,
        passes,
    }))
}

impl Scene for Synthetic {
    fn passes(&self) -> &'static [&'static str] {
        self.passes
    }

    fn device(&self) -> &wgpu::Device {
        &self.gpu.device
    }

    fn queue(&self) -> &wgpu::Queue {
        &self.gpu.queue
    }

    fn frame(&mut self, cx: &mut FrameCx<'_>) {
        if !self.cpu.is_zero() {
            std::thread::sleep(self.cpu);
            cx.mark("cpu");
        }
        let commands = {
            let _wgpu = Region::Wgpu.enter();
            let mut encoder =
                self.gpu
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("synthetic frame"),
                    });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("synthetic retained"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.retained,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.1,
                                g: 0.1,
                                b: 0.12,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: cx.timestamps(0),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                if self.draws > 0 {
                    pass.set_pipeline(&self.fill);
                    pass.draw(0..3, 0..self.draws);
                }
            }
            if let Some((pipe, bind)) = &self.composite {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("synthetic composite"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.drawable,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: cx.timestamps(1),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipe);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
            encoder.finish()
        };
        cx.mark("encode");
        cx.submit(std::iter::once(commands));
    }
}
