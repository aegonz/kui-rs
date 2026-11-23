//! Record kinds: the window's one bind group layout and each kind's
//! pipeline. Every kind reads its records by vertex pulling from its
//! storage slab: no vertex buffers, no per-draw uniforms, no dynamic
//! offsets.

pub(crate) mod glyph;
pub(crate) mod line;
pub(crate) mod quad;

use std::num::NonZeroU64;

use kui_records::{
    DashEntry, FrameGlobals, GlyphRec, KindId, LineRec, PaletteEntry, QuadRec, RowResolved,
    SlotEntry, bindings, wgsl,
};

/// The format of the retained target: sRGB storage, linear blending, in
/// the byte order of a window's drawable (`CAMetalLayer`'s native
/// `Bgra8UnormSrgb`), so a target and a drawable share pipelines.
pub(crate) const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// The kinds the store keeps and the window draws, each with its own slab;
/// a kind's position here is its slot in the store's per-kind tables.
pub(crate) const DRAWN: [KindId; 3] = [KindId::Quad, KindId::Line, KindId::Glyph];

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
            // Sized bindings spare wgpu-core its per-draw late-size check.
            min_binding_size: sized(min),
        },
        count: None,
    }
}

/// The window's bindings: globals, rows, palette, quads, lines, dashes,
/// glyphs, the slot table, the order ring and the device's glyph heap.
/// Later kinds add their bindings at the numbers `kui_records::bindings`
/// fixes.
const ENTRIES: [wgpu::BindGroupLayoutEntry; 10] = {
    let storage = wgpu::BufferBindingType::Storage { read_only: true };
    [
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
        entry(bindings::GLYPHS, storage, size_of::<GlyphRec>()),
        entry(bindings::SLOTS, storage, size_of::<SlotEntry>()),
        entry(bindings::ORDER, storage, size_of::<u32>()),
        entry(bindings::GLYPH_HEAP, storage, size_of::<u32>()),
    ]
};

/// The buffers [`ENTRIES`] binds: all of them with `storage_only` false,
/// the storage buffers alone with it true.
const fn buffers(storage_only: bool) -> u32 {
    let mut count = 0;
    let mut at = 0;
    while at < ENTRIES.len() {
        let counted = match ENTRIES[at].ty {
            wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { .. },
                ..
            } => true,
            wgpu::BindingType::Buffer { .. } => !storage_only,
            _ => false,
        };
        if counted {
            count += 1;
        }
        at += 1;
    }
    count
}

/// The storage buffers [`ENTRIES`] binds, each visible to the vertex and
/// the fragment stage.
const STORAGE_BINDINGS: u32 = buffers(true);

/// Every buffer [`ENTRIES`] binds, the uniform and the storage buffers,
/// each visible to both stages.
const BUFFER_BINDINGS: u32 = buffers(false);

/// The window's bind group layout, from [`ENTRIES`].
pub(crate) fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kui window"),
        entries: &ENTRIES,
    })
}

/// Why an adapter with `downlevel` flags and `limits` cannot run the
/// renderer, or `None` when it can.
///
/// These are hard requirements, with no other path: every kind pulls its
/// records from storage buffers in the vertex stage (no vertex buffers),
/// and every binding is visible to both stages, so the adapter must allow
/// storage buffers in vertex shaders, [`STORAGE_BINDINGS`] of them in one
/// stage, and [`BUFFER_BINDINGS`] buffers of any kind in one stage (a
/// limit wgpu-core checks beside the storage one). GLES and WebGL2
/// adapters, and some downlevel Vulkan ones, fail this. Without the check
/// wgpu would refuse the layout or a pipeline at creation, a panic in its
/// default error handler.
pub(crate) fn unmet_requirement(
    downlevel: wgpu::DownlevelFlags,
    limits: &wgpu::Limits,
) -> Option<String> {
    if !downlevel.contains(wgpu::DownlevelFlags::VERTEX_STORAGE) {
        return Some(
            "it has no storage buffers in vertex shaders, which every kind reads its records from"
                .to_owned(),
        );
    }
    let offered = limits.max_storage_buffers_per_shader_stage;
    if offered < STORAGE_BINDINGS {
        return Some(format!(
            "it allows {offered} storage buffers in one shader stage, and the window's bind \
             group binds {STORAGE_BINDINGS}"
        ));
    }
    let offered = limits.max_buffers_and_acceleration_structures_per_shader_stage;
    (offered < BUFFER_BINDINGS).then(|| {
        format!(
            "it allows {offered} buffers in one shader stage, and the window's bind group \
             binds {BUFFER_BINDINGS}"
        )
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

/// The fill's shader.
const FILL_WGSL: &str = include_str!("../shaders/fill.wgsl");

/// The fill: a triangle over the whole target in the frame globals' clear
/// colour, written with no blending, so a damaged rect (its scissor) is
/// left as a full redraw's clear leaves it.
fn fill_pipeline(device: &wgpu::Device, layout: &wgpu::BindGroupLayout) -> wgpu::RenderPipeline {
    let mut source = String::with_capacity(wgsl::PRELUDE_WGSL.len() + FILL_WGSL.len());
    source.push_str(wgsl::PRELUDE_WGSL);
    source.push_str(FILL_WGSL);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kui fill"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kui fill"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("kui fill"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_fill"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_fill"),
            targets: &[Some(wgpu::ColorTargetState {
                format: TARGET_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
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
    pub(crate) glyph: KindPipelines,
    /// The damaged rects' fill.
    pub(crate) fill: wgpu::RenderPipeline,
}

impl Kinds {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = layout(device);
        let quad = quad::pipelines(device, &layout);
        let line = line::pipelines(device, &layout);
        let glyph = glyph::pipelines(device, &layout);
        let fill = fill_pipeline(device, &layout);
        Self {
            layout,
            quad,
            line,
            glyph,
            fill,
        }
    }

    /// Whether any drawn kind samples a texture or the dash table, so a
    /// write to one changes what that kind's runs draw. Lines read the
    /// dash table, which only the window writes (its first frame, and the
    /// first after a loss: both full redraws); no kind samples a texture
    /// yet. Glyphs read the glyph heap through the slot table: a raster
    /// goes into a block no entry names yet, so it changes no pixel, and a
    /// window that writes its slot table damages everything. A kind that
    /// comes to sample a texture or the dash table names its runs' damage
    /// for such a write, or a texture write takes full damage.
    pub(crate) const SAMPLES_TEXTURES: bool = false;

    /// The pipeline that draws the kind in `slot` of [`DRAWN`], through the
    /// order ring or directly.
    pub(crate) fn pipeline(&self, slot: usize, ordered: bool) -> &wgpu::RenderPipeline {
        let kind = match DRAWN[slot] {
            KindId::Quad => &self.quad,
            KindId::Line => &self.line,
            KindId::Glyph => &self.glyph,
            kind => unreachable!("{kind:?} is not drawn"),
        };
        if ordered { &kind.ordered } else { &kind.direct }
    }
}

#[cfg(test)]
mod tests {
    use super::{BUFFER_BINDINGS, STORAGE_BINDINGS, unmet_requirement};

    #[test]
    fn the_bind_group_binds_nine_storage_buffers_and_ten_in_all() {
        assert_eq!(
            STORAGE_BINDINGS, 9,
            "rows, palette, quads, lines, dashes, glyphs, the slot table, the order ring and \
             the glyph heap; the globals are a uniform"
        );
        assert_eq!(
            BUFFER_BINDINGS, 10,
            "the nine storage buffers and the globals"
        );
    }

    #[test]
    fn an_adapter_is_refused_without_vertex_storage_or_enough_storage_bindings() {
        let all = wgpu::DownlevelFlags::all();
        // The device asks for the adapter's own limits, not wgpu's
        // defaults: the defaults' 8 storage buffers a stage are one short.
        let limits = |offered| wgpu::Limits {
            max_storage_buffers_per_shader_stage: offered,
            ..wgpu::Limits::default()
        };
        assert_eq!(unmet_requirement(all, &limits(STORAGE_BINDINGS)), None);
        assert!(unmet_requirement(all, &wgpu::Limits::default()).is_some());
        let short = unmet_requirement(all, &limits(STORAGE_BINDINGS - 1))
            .expect("one storage binding short is refused");
        assert!(
            short.contains("allows 8 storage buffers") && short.contains("binds 9"),
            "{short}"
        );
        let flat = unmet_requirement(
            all - wgpu::DownlevelFlags::VERTEX_STORAGE,
            &limits(STORAGE_BINDINGS),
        )
        .expect("no vertex-stage storage is refused");
        assert!(flat.contains("vertex shaders"), "{flat}");
        let buffers = |offered| wgpu::Limits {
            max_buffers_and_acceleration_structures_per_shader_stage: offered,
            ..limits(STORAGE_BINDINGS)
        };
        assert_eq!(unmet_requirement(all, &buffers(BUFFER_BINDINGS)), None);
        let few = unmet_requirement(all, &buffers(BUFFER_BINDINGS - 1))
            .expect("one buffer short in all is refused");
        assert!(
            few.contains("allows 9 buffers") && few.contains("binds 10"),
            "{few}"
        );
    }
}
