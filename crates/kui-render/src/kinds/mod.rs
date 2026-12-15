//! Record kinds: the window's bind group layouts and each kind's
//! pipeline. Every kind reads its records by vertex pulling from its
//! storage slab: no vertex buffers, no per-draw uniforms, no dynamic
//! offsets. Every pipeline has the main group; a kind drawn through the
//! slot table ([`SLOTTED`]) also has the slotted group, which a pass sets
//! only when it draws such a kind. The other kinds have a second pair of
//! pipelines over both groups, which a pass draws them with once it has
//! set the slotted group.

pub(crate) mod emitter;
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

/// Some of the drawn kinds, by slot in [`DRAWN`]: the slotted ones
/// ([`SLOTTED`]), or the kinds whose slabs a frame grew.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct KindSet(u8);

const _: () = assert!(DRAWN.len() <= 8, "a KindSet holds 8 slots");

impl KindSet {
    /// No kind.
    pub(crate) const EMPTY: Self = Self(0);

    /// The kind in `slot` alone.
    #[cfg(test)]
    pub(crate) const fn one(slot: usize) -> Self {
        Self(1 << slot)
    }

    pub(crate) const fn insert(&mut self, slot: usize) {
        self.0 |= 1 << slot;
    }

    pub(crate) const fn contains(self, slot: usize) -> bool {
        slot < 8 && self.0 & (1 << slot) != 0
    }

    pub(crate) const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// The kinds in it and not in `other`.
    pub(crate) const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }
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

const STORAGE: wgpu::BufferBindingType = wgpu::BufferBindingType::Storage { read_only: true };

/// The window's main bindings, in [`bindings::GROUP`]: globals, rows,
/// palette, quads, lines, dashes and the order ring. Later kinds add
/// their bindings at the numbers `kui_records::bindings` fixes.
const ENTRIES: [wgpu::BindGroupLayoutEntry; 7] = [
    entry(
        bindings::GLOBALS,
        wgpu::BufferBindingType::Uniform,
        size_of::<FrameGlobals>(),
    ),
    entry(bindings::ROWS, STORAGE, size_of::<RowResolved>()),
    entry(bindings::PALETTE, STORAGE, size_of::<PaletteEntry>()),
    entry(bindings::QUADS, STORAGE, size_of::<QuadRec>()),
    entry(bindings::LINES, STORAGE, size_of::<LineRec>()),
    entry(bindings::DASHES, STORAGE, size_of::<DashEntry>()),
    entry(bindings::ORDER, STORAGE, size_of::<u32>()),
];

/// The slotted resources' bindings, in [`bindings::SLOTTED_GROUP`]: the
/// glyph slab, the window's slot table and the device's glyph heap.
const SLOTTED_ENTRIES: [wgpu::BindGroupLayoutEntry; 3] = [
    entry(bindings::GLYPHS, STORAGE, size_of::<GlyphRec>()),
    entry(bindings::SLOTS, STORAGE, size_of::<SlotEntry>()),
    entry(bindings::GLYPH_HEAP, STORAGE, size_of::<u32>()),
];

/// Whether `kind` is drawn through the slot table: its pipelines read the
/// slotted group.
const fn slotted(kind: KindId) -> bool {
    matches!(kind, KindId::Glyph | KindId::Sprite)
}

/// The drawn kinds whose pipelines have the slotted group: a pass sets
/// it before its first draw of one, and a pass with none never does.
pub(crate) const SLOTTED: KindSet = {
    let mut kinds = KindSet::EMPTY;
    let mut slot = 0;
    while slot < DRAWN.len() {
        if slotted(DRAWN[slot]) {
            kinds.insert(slot);
        }
        slot += 1;
    }
    kinds
};

/// The bind groups `kind`'s pipelines have: the main group, then the
/// slotted one for a slotted kind.
const fn groups(kind: KindId) -> usize {
    if slotted(kind) { 2 } else { 1 }
}

/// The buffers `entries` binds: all of them with `storage_only` false,
/// the storage buffers alone with it true.
const fn count_buffers(entries: &[wgpu::BindGroupLayoutEntry], storage_only: bool) -> u32 {
    let mut count = 0;
    let mut at = 0;
    while at < entries.len() {
        let counted = match entries[at].ty {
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

/// The storage buffers both groups bind (a slotted kind's pipeline has
/// them all), each visible to the vertex and the fragment stage.
const STORAGE_BINDINGS: u32 = count_buffers(&ENTRIES, true) + count_buffers(&SLOTTED_ENTRIES, true);

/// Every buffer both groups bind, the uniform and the storage buffers,
/// each visible to both stages.
const BUFFER_BINDINGS: u32 =
    count_buffers(&ENTRIES, false) + count_buffers(&SLOTTED_ENTRIES, false);

/// The bind groups a slotted kind's pipeline has.
const BIND_GROUPS: u32 = bindings::SLOTTED_GROUP + 1;

/// Why an adapter with `downlevel` flags and `limits` cannot run the
/// renderer, or `None` when it can.
///
/// These are hard requirements, with no other path: every kind pulls its
/// records from storage buffers in the vertex stage (no vertex buffers),
/// and every binding is visible to both stages, so the adapter must allow
/// storage buffers in vertex shaders, [`STORAGE_BINDINGS`] of them in one
/// stage, [`BUFFER_BINDINGS`] buffers of any kind in one stage (a limit
/// wgpu-core checks beside the storage one), and [`BIND_GROUPS`] bind
/// groups. GLES and WebGL2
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
             groups bind {STORAGE_BINDINGS}"
        ));
    }
    let offered = limits.max_buffers_and_acceleration_structures_per_shader_stage;
    if offered < BUFFER_BINDINGS {
        return Some(format!(
            "it allows {offered} buffers in one shader stage, and the window's bind groups \
             bind {BUFFER_BINDINGS}"
        ));
    }
    let offered = limits.max_bind_groups;
    (offered < BIND_GROUPS).then(|| {
        format!("it allows {offered} bind groups, and the glyph pipelines have {BIND_GROUPS}")
    })
}

/// A kind's pipelines: direct and ordered, and for a kind outside
/// [`SLOTTED`] the same two over both groups.
pub(crate) struct KindPipelines {
    /// `vs_direct`: instance i draws record i.
    pub(crate) direct: wgpu::RenderPipeline,
    /// `vs_ordered`: instance i draws the record the order ring names at i.
    pub(crate) ordered: wgpu::RenderPipeline,
    /// A kind outside [`SLOTTED`]: the same two over both groups, direct
    /// then ordered, which a pass draws it with once it has set the
    /// slotted group. A switch between pipelines over the same groups
    /// keeps them bound. One from a pipeline without the slotted group to
    /// one with it makes wgpu bind that group again: on Metal the lacking
    /// pipeline's buffer sizes take the slot of the group's first buffer.
    pub(crate) beside_slotted: Option<[wgpu::RenderPipeline; 2]>,
    /// `vs_direct` with [`DIMMED_BLEND`]: the overlay band's items under a
    /// modal, which draw directly only.
    pub(crate) dimmed: wgpu::RenderPipeline,
    /// The same over both groups, for a kind outside [`SLOTTED`] (as
    /// `beside_slotted`).
    pub(crate) dimmed_beside_slotted: Option<wgpu::RenderPipeline>,
}

/// The blend of a band item under a modal: its colour times the pass's
/// blend constant, `1 - dim`, over what is under it (already dimmed), with
/// its coverage unchanged: `(1 - dim) src + (1 - a) dst`, the dim of `src`
/// over `dst`. Alpha blends as everywhere else.
///
/// The one limit: the identity holds where the undimmed sum stays at or
/// below 1. Premultiplied `Over` content never passes it; an `Add`
/// emitter (alpha 0) over bright content can, and there the dimmed glow
/// clamps later, so it reads up to `1 / (1 - dim)` brighter than the dim
/// of the clamped undimmed pixel.
pub(crate) const DIMMED_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Constant,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING.alpha,
};

/// A kind's pipelines over `layout`, and over `beside_slotted` too when
/// the kind lacks the slotted group: its shader's `vs_direct` or
/// `vs_ordered` and `fragment`, a 4-vertex strip per record,
/// premultiplied blending into the sRGB target.
pub(crate) fn pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    beside_slotted: Option<&wgpu::PipelineLayout>,
    label: &str,
    kind_source: &str,
    fragment: &str,
) -> KindPipelines {
    let module = module(device, label, kind_source);
    pipelines_in(
        device,
        &module,
        (layout, beside_slotted),
        label,
        [bindings::VS_DIRECT, bindings::VS_ORDERED, fragment],
    )
}

/// A kind's shader module: the prelude, the common functions, the
/// anti-aliasing and `kind_source`.
pub(crate) fn module(device: &wgpu::Device, label: &str, kind_source: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(shader_source(kind_source).into()),
    })
}

/// [`pipelines`] of `module`'s entry points `[direct, ordered, fragment]`:
/// a kind with more than one set (quads) builds each from one module.
pub(crate) fn pipelines_in(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    (layout, beside_slotted): (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
    label: &str,
    [direct, ordered, fragment]: [&str; 3],
) -> KindPipelines {
    let blend = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
    let over = |layout: &wgpu::PipelineLayout| {
        [direct, ordered]
            .map(|entry| pipeline(device, module, layout, label, entry, fragment, blend))
    };
    let dimmed = |layout: &wgpu::PipelineLayout| {
        pipeline(
            device,
            module,
            layout,
            label,
            direct,
            fragment,
            DIMMED_BLEND,
        )
    };
    let [direct_pipeline, ordered_pipeline] = over(layout);
    KindPipelines {
        direct: direct_pipeline,
        ordered: ordered_pipeline,
        beside_slotted: beside_slotted.map(over),
        dimmed: dimmed(layout),
        dimmed_beside_slotted: beside_slotted.map(dimmed),
    }
}

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    label: &str,
    vertex: &str,
    fragment: &str,
    blend: wgpu::BlendState,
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
}

/// The fill's shader.
const FILL_WGSL: &str = include_str!("../shaders/fill.wgsl");

/// The fill: a triangle over the whole target in the frame globals' clear
/// colour, written with no blending, so a damaged rect (its scissor) is
/// left as a full redraw's clear leaves it.
fn fill_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout) -> wgpu::RenderPipeline {
    let mut source = String::with_capacity(wgsl::PRELUDE_WGSL.len() + FILL_WGSL.len());
    source.push_str(wgsl::PRELUDE_WGSL);
    source.push_str(FILL_WGSL);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kui fill"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("kui fill"),
        layout: Some(layout),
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

/// A window's bind groups, one for each layout of [`Kinds`].
pub(crate) struct Groups {
    /// [`bindings::GROUP`]: a pass sets it with its first pipeline.
    pub(crate) main: wgpu::BindGroup,
    /// [`bindings::SLOTTED_GROUP`]: a pass sets it before its first draw of
    /// a [`SLOTTED`] kind, once; a pass with none never sets it.
    pub(crate) slotted: wgpu::BindGroup,
    /// [`bindings::emitter::GROUP`]: bound in the composite pass when drawing
    /// overlay-band emitters (`KindId::Emitter`). Allocated lazily on the
    /// window's first emitter write so non-emitter windows create no extra
    /// GPU buffers or bind groups.
    pub(crate) emitter: Option<wgpu::BindGroup>,
}

/// The pipelines every window draws with, built once per device.
pub(crate) struct Kinds {
    /// The main group's layout ([`bindings::GROUP`]): every pipeline has it.
    pub(crate) layout: wgpu::BindGroupLayout,
    /// The slotted group's layout ([`bindings::SLOTTED_GROUP`]): the
    /// [`SLOTTED`] kinds' pipelines have it, and the other kinds'
    /// `beside_slotted` ones.
    pub(crate) slotted: wgpu::BindGroupLayout,
    /// The overlay-band emitter group's layout ([`bindings::emitter::GROUP`]).
    pub(crate) emitter_layout: wgpu::BindGroupLayout,
    /// The full quad pipelines, which draw every quad.
    pub(crate) quad: KindPipelines,
    /// The slim quad pipelines: rects with a flat fill and outer shadows
    /// (`kui_records::Run::SLIM`), with fewer registers and varyings.
    pub(crate) quad_slim: KindPipelines,
    pub(crate) line: KindPipelines,
    /// The plain glyph pipelines: coverage rasters, nothing for an RGBA one.
    pub(crate) glyph: KindPipelines,
    /// The colour glyph pipelines: RGBA rasters as well as coverage ones.
    pub(crate) glyph_color: KindPipelines,
    /// Closed-form overlay-band emitter pipeline (`Burst` & `Ring`, `Over` & `Add`).
    pub(crate) emitter: wgpu::RenderPipeline,
    /// The same with [`DIMMED_BLEND`]: an emitter under a modal.
    pub(crate) emitter_dimmed: wgpu::RenderPipeline,
    /// The damaged rects' fill.
    pub(crate) fill: wgpu::RenderPipeline,
}

impl Kinds {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui window"),
            entries: &ENTRIES,
        });
        let slotted = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui slotted"),
            entries: &SLOTTED_ENTRIES,
        });
        let (emitter_layout, [emitter, emitter_dimmed]) = emitter::layout_and_pipelines(device);
        // One pipeline layout for each group set, which every pipeline over
        // it shares: wgpu passes over a switch between two such pipelines
        // without comparing their groups.
        let both = [Some(&layout), Some(&slotted)];
        let [main_only, with_slotted] =
            [(1, "kui main"), (2, "kui main and slotted")].map(|(groups, label)| {
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some(label),
                    bind_group_layouts: &both[..groups],
                    immediate_size: 0,
                })
            });
        let over = |kind: KindId| match groups(kind) {
            1 => (&main_only, Some(&with_slotted)),
            _ => (&with_slotted, None),
        };
        let [quad_slim, quad] = quad::pipelines(device, over(KindId::Quad));
        let line = line::pipelines(device, over(KindId::Line));
        let [glyph, glyph_color] = glyph::pipelines(device, over(KindId::Glyph));
        let fill = fill_pipeline(device, &main_only);
        Self {
            layout,
            slotted,
            emitter_layout,
            quad,
            quad_slim,
            line,
            glyph,
            glyph_color,
            emitter,
            emitter_dimmed,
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
    /// order ring or directly, `full` or slim (quads: the full or slim quad
    /// pipeline; glyphs: the colour or plain glyph pipeline; lines have
    /// one), in a pass that has set the slotted group or not (`slotted`).
    pub(crate) fn pipeline(
        &self,
        slot: usize,
        ordered: bool,
        full: bool,
        slotted: bool,
    ) -> &wgpu::RenderPipeline {
        let kind = self.kind(slot, full);
        match &kind.beside_slotted {
            Some(both) if slotted => &both[usize::from(ordered)],
            _ if ordered => &kind.ordered,
            _ => &kind.direct,
        }
    }

    /// As [`Self::pipeline`] for a direct draw, with [`DIMMED_BLEND`]: an
    /// overlay-band item under a modal.
    pub(crate) fn dimmed_pipeline(
        &self,
        slot: usize,
        full: bool,
        slotted: bool,
    ) -> &wgpu::RenderPipeline {
        let kind = self.kind(slot, full);
        match &kind.dimmed_beside_slotted {
            Some(both) if slotted => both,
            _ => &kind.dimmed,
        }
    }

    /// The pipelines of the kind in `slot` of [`DRAWN`], `full` or slim.
    fn kind(&self, slot: usize, full: bool) -> &KindPipelines {
        match DRAWN[slot] {
            KindId::Quad if full => &self.quad,
            KindId::Quad => &self.quad_slim,
            KindId::Line => &self.line,
            KindId::Glyph if full => &self.glyph_color,
            KindId::Glyph => &self.glyph,
            kind => unreachable!("{kind:?} is not drawn"),
        }
    }

    /// The bind groups `pipeline`, one of these, lays out: 2 when it has
    /// the slotted group, else 1. Test builds only: the draw loop counts
    /// a pass's switches between group sets with it
    /// ([`crate::EncodeStats::group_switches`]).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn groups_of(&self, pipeline: &wgpu::RenderPipeline) -> usize {
        let kinds = [
            (KindId::Quad, &self.quad),
            (KindId::Quad, &self.quad_slim),
            (KindId::Line, &self.line),
            (KindId::Glyph, &self.glyph),
            (KindId::Glyph, &self.glyph_color),
        ];
        for (kind, pipelines) in kinds {
            if [&pipelines.direct, &pipelines.ordered, &pipelines.dimmed]
                .into_iter()
                .any(|own| std::ptr::eq(own, pipeline))
            {
                return groups(kind);
            }
            if pipelines
                .beside_slotted
                .iter()
                .flatten()
                .chain(&pipelines.dimmed_beside_slotted)
                .any(|both| std::ptr::eq(both, pipeline))
            {
                return 2;
            }
        }
        assert!(
            std::ptr::eq(std::ptr::from_ref(&self.fill), pipeline),
            "not a kinds pipeline"
        );
        1
    }
}

#[cfg(test)]
mod tests {
    use kui_records::{GlyphRec, KindId, SlotEntry, bindings};

    use super::{
        BIND_GROUPS, BUFFER_BINDINGS, DRAWN, ENTRIES, KindSet, SLOTTED, SLOTTED_ENTRIES,
        STORAGE_BINDINGS, groups, slot, unmet_requirement,
    };
    use crate::{DeviceOptions, DeviceShared};

    #[test]
    fn the_bind_groups_bind_nine_storage_buffers_and_ten_in_all() {
        assert_eq!(
            STORAGE_BINDINGS, 9,
            "rows, palette, quads, lines, dashes, the order ring; glyphs, the slot table and \
             the glyph heap; the globals are a uniform"
        );
        assert_eq!(
            BUFFER_BINDINGS, 10,
            "the nine storage buffers and the globals"
        );
        assert_eq!(BIND_GROUPS, 2);
        let numbers = |entries: &[wgpu::BindGroupLayoutEntry]| -> Vec<u32> {
            entries.iter().map(|entry| entry.binding).collect()
        };
        assert_eq!(
            numbers(&SLOTTED_ENTRIES),
            [bindings::GLYPHS, bindings::SLOTS, bindings::GLYPH_HEAP],
            "the slotted group holds what the glyph kind reads through the slot table"
        );
        assert!(
            numbers(&ENTRIES)
                .iter()
                .all(|number| !numbers(&SLOTTED_ENTRIES).contains(number)),
            "no binding is in both groups"
        );
    }

    #[test]
    fn only_slotted_kinds_have_the_slotted_group() {
        let glyph = slot(KindId::Glyph).expect("glyphs are drawn");
        assert_eq!(SLOTTED, KindSet::one(glyph));
        for &kind in &DRAWN {
            let wanted = if kind == KindId::Glyph { 2 } else { 1 };
            assert_eq!(groups(kind), wanted, "{kind:?}");
        }
        // The pipelines as built. A pipeline's group past its layout reads
        // as an empty layout, which a group of the slotted bindings does
        // not fit: wgpu refuses it.
        let shared = DeviceShared::new(&DeviceOptions::default()).expect("a GPU adapter");
        let device = shared.device();
        let buffer = |size: usize| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: size as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        let buffers = [
            (bindings::GLYPHS, buffer(size_of::<GlyphRec>())),
            (bindings::SLOTS, buffer(size_of::<SlotEntry>())),
            (bindings::GLYPH_HEAP, buffer(size_of::<u32>())),
        ];
        let takes_slotted = |pipeline: &wgpu::RenderPipeline| {
            let layout = pipeline.get_bind_group_layout(bindings::SLOTTED_GROUP);
            let entries: Vec<_> = buffers
                .iter()
                .map(|(binding, buffer)| wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: buffer.as_entire_binding(),
                })
                .collect();
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            drop(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout,
                entries: &entries,
            }));
            pollster::block_on(scope.pop()).is_none()
        };
        let kinds = &shared.kinds;
        for (name, pipelines, slotted) in [
            ("quad", &kinds.quad, false),
            ("quad slim", &kinds.quad_slim, false),
            ("line", &kinds.line, false),
            ("glyph", &kinds.glyph, true),
            ("glyph colour", &kinds.glyph_color, true),
        ] {
            for pipeline in [&pipelines.direct, &pipelines.ordered] {
                assert_eq!(takes_slotted(pipeline), slotted, "{name}");
            }
            // A kind without the slotted group has the same over both.
            let beside = pipelines.beside_slotted.as_ref();
            assert_eq!(beside.is_none(), slotted, "{name}");
            for pipeline in beside.into_iter().flatten() {
                assert!(takes_slotted(pipeline), "{name} beside slotted kinds");
            }
            // The band's dimmed pipelines likewise (C-dim).
            assert_eq!(takes_slotted(&pipelines.dimmed), slotted, "{name} dimmed");
            let dimmed_beside = pipelines.dimmed_beside_slotted.as_ref();
            assert_eq!(dimmed_beside.is_none(), slotted, "{name} dimmed");
            if let Some(pipeline) = dimmed_beside {
                assert!(takes_slotted(pipeline), "{name} dimmed beside slotted");
            }
        }
        // The band's dimmed prefix asks by slot: once a pass has set the
        // slotted group, a kind outside SLOTTED draws over both groups, so
        // no switch drops the group (wgpu would bind it again itself, so
        // the pixels cannot tell; the count of groups can).
        for (index, &kind) in DRAWN.iter().enumerate() {
            for full in [false, true] {
                let beside = kinds.dimmed_pipeline(index, full, true);
                assert_eq!(kinds.groups_of(beside), 2, "{kind:?} full {full}");
                assert!(takes_slotted(beside), "{kind:?} full {full}");
                let alone = kinds.dimmed_pipeline(index, full, false);
                assert_eq!(kinds.groups_of(alone), groups(kind), "{kind:?} full {full}");
            }
        }
        assert!(!takes_slotted(&kinds.fill), "fill");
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
            short.contains("allows 8 storage buffers") && short.contains("bind 9"),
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
            few.contains("allows 9 buffers") && few.contains("bind 10"),
            "{few}"
        );
        let groups = |offered| wgpu::Limits {
            max_bind_groups: offered,
            ..buffers(BUFFER_BINDINGS)
        };
        assert_eq!(unmet_requirement(all, &groups(BIND_GROUPS)), None);
        let one = unmet_requirement(all, &groups(BIND_GROUPS - 1))
            .expect("one bind group short is refused");
        assert!(
            one.contains("allows 1 bind groups") && one.contains("have 2"),
            "{one}"
        );
    }
}
