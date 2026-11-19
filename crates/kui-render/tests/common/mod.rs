//! Shared by the renderer's GPU tests: the device, small windows, and
//! deltas built from an app-side mirror.

#![allow(dead_code)]

use std::sync::{Arc, OnceLock};

use kui_records::{
    DeltaFlags, FrameDelta, Layer, PaletteEntry, PropId, QuadRec, RowIndex, RowKind, RowLocal,
    SegmentHeader, SegmentId,
};
use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};

/// The Metal device, once per test binary. No adapter is a failure: these
/// tests are never skipped.
pub fn shared() -> Arc<DeviceShared> {
    static SHARED: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| device(&DeviceOptions::default())))
}

/// A device with `options`; panics without an adapter.
pub fn device(options: &DeviceOptions) -> Arc<DeviceShared> {
    DeviceShared::new(options)
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"))
}

/// A small window's capacities.
pub fn small_config() -> WindowConfig {
    WindowConfig {
        max_quads: 8192,
        max_rows: 16,
        max_segments: 1024,
        staging_region_bytes: 256 << 10,
        ..WindowConfig::default()
    }
}

/// A window and a target of `width` × `height`.
pub fn window(
    shared: &Arc<DeviceShared>,
    width: u32,
    height: u32,
) -> (WindowRenderer, RetainedTarget) {
    (
        WindowRenderer::new(shared, small_config()),
        RetainedTarget::new(shared, width, height),
    )
}

/// One segment per entry of `segments`, keyed by position, each written
/// with its quads.
pub struct Mirror {
    pub segments: Vec<Vec<QuadRec>>,
    pub keys: Vec<u64>,
    pub palette: Vec<PaletteEntry>,
    pub root: RowLocal,
}

impl Mirror {
    pub fn header(&self, index: usize) -> SegmentHeader {
        SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("small index"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: self.keys[index],
            clip_group: 0,
        }
    }

    pub fn write_segment(&self, delta: &mut FrameDelta, index: usize) {
        let mut segment = delta.begin_segment(self.header(index));
        segment.push(&self.segments[index]);
        segment.finish();
    }

    /// A FULL delta of everything: every segment, the root row and the
    /// whole palette.
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.segments.len() {
            self.write_segment(&mut delta, index);
        }
        delta.write_row(root_prop(), self.root);
        delta.write_palette(0, &self.palette).expect("palette fits");
        delta
    }
}

pub fn root_prop() -> PropId {
    PropId::new(0, 0).expect("row 0")
}

/// A root row scaled by `scale` and translated by `dx, dy` device pixels.
pub fn root_row(scale: f32, dx: f32, dy: f32) -> RowLocal {
    RowLocal::new(None, RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [dx, dy]])
}

/// A full-screen pass whose fragments spin `iterations` times, to keep the
/// GPU busy. Drawn into a frame's own target ahead of its draws, Metal
/// runs the frame's pass after it; the frame's clear hides its pixels.
pub fn busy_pipeline(shared: &DeviceShared, iterations: u32) -> wgpu::RenderPipeline {
    let source = format!(
        "
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {{
    let x = f32((i << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(i & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {{
    var acc = p.x * 0.001 + p.y * 0.002;
    for (var i = 0u; i < {iterations}u; i++) {{
        acc = fract(sin(acc) * 43758.547 + p.x);
    }}
    return vec4(acc, acc, acc, 1.0);
}}
"
    );
    let device = shared.device();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("busy"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("busy"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            targets: &[Some(RetainedTarget::FORMAT.into())],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Encode the busy pass into `target`.
pub fn busy_pass(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    target: &RetainedTarget,
) {
    let view = target
        .texture()
        .create_view(&wgpu::TextureViewDescriptor::default());
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("busy"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.draw(0..3, 0..1);
}

/// A target's pixels (B, G, R, A) reordered to R, G, B, A.
pub fn to_rgba(mut pixels: Vec<u8>) -> Vec<u8> {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    pixels
}

/// Pixels that differ between two images of 4-byte pixels.
pub fn differing(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len(), "images of different sizes");
    a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| x != y).count()
}

/// A small deterministic generator.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
}
