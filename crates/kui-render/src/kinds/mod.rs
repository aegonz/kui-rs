//! Record kinds: the window's one bind group layout and each kind's
//! pipeline. Every kind reads its records by vertex pulling from its
//! storage slab: no vertex buffers, no per-draw uniforms, no dynamic
//! offsets.

pub(crate) mod line;
pub(crate) mod quad;

use std::num::NonZeroU64;

use kui_records::{
    DashEntry, FrameGlobals, KindId, LineRec, PaletteEntry, QuadRec, RowResolved, bindings, wgsl,
};

/// The format of the retained target: sRGB storage, linear blending, in
/// the byte order of a window's drawable (`CAMetalLayer`'s native
/// `Bgra8UnormSrgb`), so a target and a drawable share pipelines.
pub(crate) const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// The kinds the store keeps and the window draws, each with its own slab;
/// a kind's position here is its slot in the store's per-kind tables.
pub(crate) const DRAWN: [KindId; 2] = [KindId::Quad, KindId::Line];

/// `kind`'s slot in [`DRAWN`], or `None` when it is not drawn yet.
pub(crate) const fn slot(kind: KindId) -> Option<usize> {
    let mut slot = 0;
    while slot < DRAWN.len() {
        if DRAWN[slot] as u8 == kind as u8 {
            return Some(slot);
        }
        slot += 1;
    }
    None
}

/// The shared shader source.
const COMMON_WGSL: &str = include_str!("../shaders/common.wgsl");

/// The shared box-filter anti-aliasing.
const AA_WGSL: &str = include_str!("../shaders/aa.wgsl");

/// A kind's shader: the records' prelude, the shared functions, the kind.
pub(crate) fn shader_source(kind: &str) -> String {
    let mut source = String::with_capacity(
        wgsl::PRELUDE_WGSL.len() + COMMON_WGSL.len() + AA_WGSL.len() + kind.len(),
    );
    source.push_str(wgsl::PRELUDE_WGSL);
    source.push_str(COMMON_WGSL);
    source.push_str(AA_WGSL);
    source.push_str(kind);
    source
}

fn sized(size: usize) -> Option<NonZeroU64> {
    NonZeroU64::new(size as u64)
}

fn entry(binding: u32, ty: wgpu::BufferBindingType, min: usize) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            // Sized bindings spare wgpu-core its per-draw late-size check.
            min_binding_size: sized(min),
        },
        count: None,
    }
}

/// The window's bind group layout: globals, rows, palette, quads, lines,
/// dashes and the order ring. Later kinds add their bindings at the
/// numbers `kui_records::bindings` fixes.
pub(crate) fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let storage = wgpu::BufferBindingType::Storage { read_only: true };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kui window"),
        entries: &[
            entry(
                bindings::GLOBALS,
                wgpu::BufferBindingType::Uniform,
                size_of::<FrameGlobals>(),
            ),
            entry(bindings::ROWS, storage, size_of::<RowResolved>()),
            entry(bindings::PALETTE, storage, size_of::<PaletteEntry>()),
            entry(bindings::QUADS, storage, size_of::<QuadRec>()),
            entry(bindings::LINES, storage, size_of::<LineRec>()),
            entry(bindings::DASHES, storage, size_of::<DashEntry>()),
            entry(bindings::ORDER, storage, size_of::<u32>()),
        ],
    })
}

/// A kind's two pipelines, direct and ordered.
pub(crate) struct KindPipelines {
    /// `vs_direct`: instance i draws record i.
    pub(crate) direct: wgpu::RenderPipeline,
    /// `vs_ordered`: instance i draws the record the order ring names at i.
    pub(crate) ordered: wgpu::RenderPipeline,
}

/// A kind's pipelines: its shader's `vs_direct` or `vs_ordered` and
/// `fragment`, a 4-vertex strip per record, premultiplied blending into
/// the sRGB target.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    label: &str,
    kind_source: &str,
    fragment: &str,
) -> KindPipelines {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(shader_source(kind_source).into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    let pipeline =
        |entry: &str| pipeline(device, &module, &pipeline_layout, label, entry, fragment);
    KindPipelines {
        direct: pipeline(bindings::VS_DIRECT),
        ordered: pipeline(bindings::VS_ORDERED),
    }
}

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    label: &str,
    vertex: &str,
    fragment: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(vertex),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment),
            targets: &[Some(wgpu::ColorTargetState {
                format: TARGET_FORMAT,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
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
}

/// The pipelines every window draws with, built once per device.
pub(crate) struct Kinds {
    pub(crate) layout: wgpu::BindGroupLayout,
    pub(crate) quad: KindPipelines,
    pub(crate) line: KindPipelines,
}

impl Kinds {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = layout(device);
        let quad = quad::pipelines(device, &layout);
        let line = line::pipelines(device, &layout);
        Self { layout, quad, line }
    }

    /// The pipeline that draws the kind in `slot` of [`DRAWN`], through the
    /// order ring or directly.
    pub(crate) fn pipeline(&self, slot: usize, ordered: bool) -> &wgpu::RenderPipeline {
        let kind = match DRAWN[slot] {
            KindId::Quad => &self.quad,
            KindId::Line => &self.line,
            kind => unreachable!("{kind:?} is not drawn"),
        };
        if ordered { &kind.ordered } else { &kind.direct }
    }
}
