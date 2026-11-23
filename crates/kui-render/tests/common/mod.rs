//! Shared by the renderer's GPU tests: the device, small windows, and
//! deltas built from an app-side mirror.

#![allow(dead_code)]

use std::sync::{Arc, OnceLock};

use image::RgbaImage;
use kui_oracle::{Item, OracleFrame, OracleReport, OracleTolerance, Scene};
use kui_records::{
    AA_PAD_PX, DashEntry, DeltaFlags, FrameDelta, Layer, LineRec, PaletteEntry, PropId, QuadRec,
    RowIndex, RowKind, RowLocal, RowResolved, SegmentHeader, SegmentId,
};
use kui_render::{
    ApplyReport, DeviceOptions, DeviceShared, RetainedTarget, WindowConfig, WindowRenderer,
};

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
        max_lines: 8192,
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

/// A root row that scales the local axes by `sx` and `sy`, then turns them
/// by `degrees` (clockwise on the device, whose y points down), then
/// translates by `dx, dy` device pixels. Its columns stay perpendicular, as
/// paint's rows do.
pub fn turned_row(sx: f32, sy: f32, degrees: f32, dx: f32, dy: f32) -> RowLocal {
    let (sin, cos) = degrees.to_radians().sin_cos();
    RowLocal::new(None, RowKind::Affine).with_affine([
        [cos * sx, sin * sx],
        [-sin * sy, cos * sy],
        [dx, dy],
    ])
}

/// A root row turned by a whole number of quarter turns (clockwise on the
/// device), scaled by `scale`, then translated: exact, with no rounding in
/// the turn.
pub fn quarter_turn_row(turns: u32, scale: f32, dx: f32, dy: f32) -> RowLocal {
    let (ex, ey) = match turns % 4 {
        0 => ([scale, 0.0], [0.0, scale]),
        1 => ([0.0, scale], [-scale, 0.0]),
        2 => ([-scale, 0.0], [0.0, -scale]),
        _ => ([0.0, -scale], [scale, 0.0]),
    };
    RowLocal::new(None, RowKind::Affine).with_affine([ex, ey, [dx, dy]])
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

/// The target's pixels as an RGBA image.
pub fn read_image(shared: &DeviceShared, target: &RetainedTarget) -> RgbaImage {
    let (width, height) = target.size();
    let pixels = to_rgba(target.read_pixels(shared));
    RgbaImage::from_raw(width, height, pixels).expect("width x height pixels")
}

/// A scene both the renderer and the oracle draw: root rows by index, a
/// palette, and segments in painter's order (keyed by position).
pub struct OracleScene {
    pub width: u32,
    pub height: u32,
    pub rows: Vec<RowLocal>,
    pub palette: Vec<PaletteEntry>,
    pub segments: Vec<Vec<Item>>,
}

impl OracleScene {
    /// An empty `width` × `height` scene whose row 0 is `root`.
    pub fn new(width: u32, height: u32, root: RowLocal, palette: Vec<PaletteEntry>) -> Self {
        Self {
            width,
            height,
            rows: vec![root],
            palette,
            segments: Vec::new(),
        }
    }

    /// Add a segment drawn after every segment so far.
    pub fn push(&mut self, items: impl IntoIterator<Item = Item>) {
        self.segments.push(items.into_iter().collect());
    }

    /// Write segment `index`: each stretch of records of one kind is one
    /// run, in item order.
    pub fn write_segment(&self, delta: &mut FrameDelta, index: usize) {
        let header = SegmentHeader {
            id: SegmentId::new(index as u32, 0).expect("small index"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: index as u64,
            clip_group: 0,
        };
        let mut segment = delta.begin_segment(header);
        let mut quads: Vec<QuadRec> = Vec::new();
        let mut lines: Vec<LineRec> = Vec::new();
        for item in &self.segments[index] {
            match item {
                Item::Quad(quad) => {
                    if !lines.is_empty() {
                        segment.push(&lines);
                        lines.clear();
                    }
                    quads.push(*quad);
                }
                Item::Line(line) => {
                    if !quads.is_empty() {
                        segment.push(&quads);
                        quads.clear();
                    }
                    lines.push(*line);
                }
                Item::Glyph(glyph) => {
                    // A glyph is its own run, its bounds the whole plane:
                    // the scenes here know no raster's size.
                    if !quads.is_empty() {
                        segment.push(&quads);
                        quads.clear();
                    }
                    if !lines.is_empty() {
                        segment.push(&lines);
                        lines.clear();
                    }
                    segment
                        .push_with_bounds(&[*glyph], [-1.0e5, -1.0e5, 1.0e5, 1.0e5], AA_PAD_PX)
                        .expect("one record");
                }
            }
        }
        if !quads.is_empty() {
            segment.push(&quads);
        }
        if !lines.is_empty() {
            segment.push(&lines);
        }
        segment.finish();
    }

    /// Write row `index` as it is now.
    pub fn write_row(&self, delta: &mut FrameDelta, index: usize) {
        let id = PropId::new(index as u32, 0).expect("small index");
        delta.write_row(id, self.rows[index]);
    }

    /// A FULL delta of everything.
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        for index in 0..self.segments.len() {
            self.write_segment(&mut delta, index);
        }
        for index in 0..self.rows.len() {
            self.write_row(&mut delta, index);
        }
        delta.write_palette(0, &self.palette).expect("palette fits");
        delta
    }

    /// The rows as the renderer resolves them: every row here is a root.
    pub fn resolved_rows(&self) -> Vec<RowResolved> {
        self.rows
            .iter()
            .map(|row| {
                assert!(row.parent().is_none(), "the oracle scenes use root rows");
                RowResolved::new(
                    row.affine,
                    row.opacity,
                    RowLocal::NO_CLIP,
                    RowResolved::UNCLIPPED_BOX,
                )
            })
            .collect()
    }

    /// The oracle's frame.
    pub fn oracle(&self) -> OracleFrame {
        let rows = self.resolved_rows();
        let dashes = DashEntry::default_table();
        let items: Vec<Item> = self.segments.concat();
        kui_oracle::render(
            &Scene {
                width: self.width,
                height: self.height,
                clear: [0.0; 4],
                palette: &self.palette,
                rows: &rows,
                dashes: &dashes,
            },
            &items,
        )
    }

    /// A window and target that have drawn the scene once, and the apply's
    /// report.
    pub fn drawn(&self) -> (WindowRenderer, RetainedTarget, ApplyReport) {
        let shared = shared();
        let (mut window, target) = window(&shared, self.width, self.height);
        let report = window.apply(&self.full());
        window.render_full(&target);
        (window, target, report)
    }

    /// The renderer's frame.
    pub fn render(&self) -> RgbaImage {
        let (_window, target, _) = self.drawn();
        read_image(&shared(), &target)
    }

    /// The renderer's frame against the oracle's under `tolerance`. Prints
    /// the report (the calibration evidence with `--nocapture`), and checks
    /// that the oracle's frame is not blank, so a scene that draws nothing
    /// cannot pass.
    pub fn compare(&self, name: &str, tolerance: OracleTolerance) -> OracleReport {
        let oracle = self.oracle();
        assert!(
            oracle.image().pixels().any(|p| p.0[3] > 0),
            "{name}: the oracle's frame is blank"
        );
        let report = oracle.compare(&self.render(), tolerance);
        println!("{name}: {report}");
        report
    }
}
