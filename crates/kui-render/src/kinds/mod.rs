//! Record kinds: the window's bind group layouts and each kind's
//! pipeline. Every kind reads its records by vertex pulling from its
//! storage slab: no vertex buffers, no per-draw uniforms, no dynamic
//! offsets. Every pipeline has the main group; a kind drawn through the
//! slot table or the series ranges ([`SLOTTED`]) also has the slotted
//! group, and series draws also have the series group (bind group 2), each
//! set by a pass only when it draws such a kind. The other kinds have a
//! second pair of pipelines over the main and slotted groups, which a pass
//! draws them with once it has set the slotted group.

pub(crate) mod emitter;
pub(crate) mod glyph;
pub(crate) mod line;
pub(crate) mod quad;

use std::num::NonZeroU64;
use std::sync::OnceLock;

use kui_records::{
    DashEntry, FrameGlobals, GlyphRec, KindId, LineRec, PaletteEntry, QuadRec, RowResolved, Run,
    SeriesDrawRec, SlotEntry, bindings, wgsl,
};

/// The format of the retained target: sRGB storage, linear blending, in
/// the byte order of a window's drawable (`CAMetalLayer`'s native
/// `Bgra8UnormSrgb`), so a target and a drawable share pipelines.
pub(crate) const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// The kinds the store keeps and the window draws, each with its own slab;
/// a kind's position here is its slot in the store's per-kind tables.
pub(crate) const DRAWN: [KindId; 4] = [
    KindId::Quad,
    KindId::Line,
    KindId::Glyph,
    KindId::SeriesDraw,
];

/// Quads' slot in [`DRAWN`].
pub(crate) const QUAD_SLOT: u8 = match slot(KindId::Quad) {
    Some(slot) => slot as u8,
    None => panic!("quads are drawn"),
};

/// `kind`'s slot in [`DRAWN`], or `None` when it is not drawn yet.
pub(crate) const fn slot(kind: KindId) -> Option<usize> {
    slot_in::<ALL_KINDS>(kind)
}

/// `kind`'s slot among the first `K` kinds of [`DRAWN`], or `None`. The
/// chart-free kinds' slots are their ids, so over [`CHART_FREE`] it is one
/// compare a run, and the series kind's one more over every kind: a
/// search through [`DRAWN`] compiles to a branch a kind, which the store
/// pays on every run it classifies.
#[inline]
pub(crate) const fn slot_in<const K: usize>(kind: KindId) -> Option<usize> {
    const {
        assert!(
            K == CHART_FREE || K == ALL_KINDS,
            "slot_in takes CHART_FREE or ALL_KINDS"
        );
    }
    let id = kind as usize;
    if id < CHART_FREE {
        Some(id)
    } else if K > CHART_FREE && kind as u8 == KindId::SeriesDraw as u8 {
        Some(SERIES as usize)
    } else {
        None
    }
}

const _: () = {
    let mut slot = 0;
    while slot < CHART_FREE {
        assert!(
            DRAWN[slot] as usize == slot,
            "a chart-free kind's slot is its id"
        );
        slot += 1;
    }
};

/// Every drawn kind: the kinds a window that holds series draws walks.
pub(crate) const ALL_KINDS: usize = DRAWN.len();

/// The kinds a window with no series draw walks: every drawn kind before
/// the series draws, which come last in [`DRAWN`]. Its per-kind loops,
/// strides and bucket counts stop there, so a window with no chart pays
/// nothing for the series kind.
pub(crate) const CHART_FREE: usize = SERIES as usize;

const _: () = assert!(
    CHART_FREE + 1 == ALL_KINDS,
    "series draws are the last drawn kind"
);

/// The series draws' slot in [`DRAWN`]: the last.
pub(crate) const SERIES: u8 = (DRAWN.len() - 1) as u8;

const _: () = assert!(
    DRAWN[SERIES as usize] as u8 == KindId::SeriesDraw as u8,
    "series draws are the last drawn kind"
);

/// A series run's pipeline, by index: the general one, which draws every
/// record by its own flags (a run whose records differ, a dashed line, a
/// gradient, an area with a line on top, a run built by hand). These
/// indexes are not the record's modes ([`SeriesDrawRec::MODE_LINE`] and
/// so on); a pipeline's shader reads its own as `SERIES_PIPELINE`.
pub(crate) const PIPE_GENERAL: u8 = SeriesDrawRec::PIPELINE_GENERAL as u8;
/// A series run's pipeline: plain lines only ([`Run::SERIES_LINE`]).
pub(crate) const PIPE_LINE: u8 = SeriesDrawRec::PIPELINE_LINE as u8;
/// A series run's pipeline: flat areas with no line on top
/// ([`Run::SERIES_AREA`]).
pub(crate) const PIPE_AREA: u8 = SeriesDrawRec::PIPELINE_AREA as u8;
/// The series pipelines, one per index.
const SERIES_PIPES: usize = 3;

/// The override constant that gives each series pipeline its index.
const PIPELINE_OVERRIDE: &str = "SERIES_PIPELINE";

/// The pipeline a series run with `flags` draws with: its index.
pub(crate) const fn series_pipe(flags: u8) -> u8 {
    match flags & Run::SERIES_PIPE {
        Run::SERIES_LINE => PIPE_LINE,
        Run::SERIES_AREA => PIPE_AREA,
        _ => PIPE_GENERAL,
    }
}

/// The vertices of a series record's strip, by pipeline: a line's 16
/// columns take 17 pairs, 34 vertices; an area's take the same 34 and 6
/// more for the solid quad inside it (a chunk whose line crosses its
/// baseline draws its columns alone). A line run never pays an area's
/// vertices.
const SERIES_VERTICES: [u32; SERIES_PIPES] = [40, 34, 40];

/// The vertices of one record's strip of the kind in `slot` drawn by
/// pipeline `pipe` (a series run's [`series_pipe`]): 4 for every kind but
/// series draws.
pub(crate) const fn vertices(slot: u8, pipe: u8) -> u32 {
    if slot == SERIES {
        SERIES_VERTICES[pipe as usize]
    } else {
        4
    }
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

/// `entry` seen by the vertex stage alone: a series binding, which the
/// series shader reads only to hand its pixel stage what it draws.
const fn vertex_only(entry: wgpu::BindGroupLayoutEntry) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        visibility: wgpu::ShaderStages::VERTEX,
        ..entry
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
/// glyph slab, the window's slot table and the device's glyph heap. Kept
/// apart from [`SERIES_ENTRIES`] so glyphs and the overlay band track only
/// these three buffers.
const SLOTTED_ENTRIES: [wgpu::BindGroupLayoutEntry; 3] = [
    entry(bindings::GLYPHS, STORAGE, size_of::<GlyphRec>()),
    entry(bindings::SLOTS, STORAGE, size_of::<SlotEntry>()),
    entry(bindings::GLYPH_HEAP, STORAGE, size_of::<u32>()),
];

/// The series resources' bindings, in [`bindings::SERIES_GROUP`]: the
/// series-draw slab and the ranges' points and headers, which the vertex
/// stage alone sees (the series pixel stage reads no buffer).
const SERIES_ENTRIES: [wgpu::BindGroupLayoutEntry; 3] = [
    vertex_only(entry(
        bindings::SERIES_DRAWS,
        STORAGE,
        size_of::<SeriesDrawRec>(),
    )),
    vertex_only(entry(
        bindings::SERIES_POINTS,
        STORAGE,
        size_of::<[f32; 2]>(),
    )),
    vertex_only(entry(
        bindings::SERIES_HEADERS,
        STORAGE,
        size_of::<[u32; 4]>(),
    )),
];

/// Whether `kind` reads the slotted group: drawn through the slot table,
/// or drawn after glyphs without dropping the slotted group.
const fn slotted(kind: KindId) -> bool {
    matches!(kind, KindId::Glyph | KindId::Sprite | KindId::SeriesDraw)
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
/// slotted one for a slotted kind, and the series group for series draws.
const fn groups(kind: KindId) -> usize {
    if matches!(kind, KindId::SeriesDraw) {
        3
    } else if slotted(kind) {
        2
    } else {
        1
    }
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

/// The storage buffers all three groups bind (a series pipeline has them
/// all), each visible to the vertex stage: the floor counts them there.
/// The series bindings are hidden from the fragment stage, which so binds
/// fewer.
const STORAGE_BINDINGS: u32 = count_buffers(&ENTRIES, true)
    + count_buffers(&SLOTTED_ENTRIES, true)
    + count_buffers(&SERIES_ENTRIES, true);

/// Every buffer all three groups bind, the uniform and the storage
/// buffers, each visible to the vertex stage.
const BUFFER_BINDINGS: u32 = count_buffers(&ENTRIES, false)
    + count_buffers(&SLOTTED_ENTRIES, false)
    + count_buffers(&SERIES_ENTRIES, false);

/// The bind groups a series pipeline has.
const BIND_GROUPS: u32 = bindings::SERIES_GROUP + 1;

/// Why an adapter with `downlevel` flags and `limits` cannot run the
/// renderer, or `None` when it can.
///
/// These are hard requirements, with no other path: every kind pulls its
/// records from storage buffers in the vertex stage (no vertex buffers),
/// and every binding is visible to the vertex stage, so the adapter must
/// allow storage buffers in vertex shaders, [`STORAGE_BINDINGS`] of them in
/// one stage, [`BUFFER_BINDINGS`] buffers of any kind in one stage (a limit
/// wgpu-core checks beside the storage one), and [`BIND_GROUPS`] bind
/// groups. These are the floor for every app, with charts or without: an
/// adapter below it is refused at startup, with a message that names the
/// limit and what the adapter offers, never a silent fallback. GLES and
/// WebGL2 adapters, strict WebGPU ones (8 storage buffers a stage), and
/// some downlevel Vulkan ones fail this. Without the check wgpu would
/// refuse the layout or a pipeline at creation, a panic in its default
/// error handler.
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
            "it allows {offered} storage buffers in one shader stage, and the renderer needs \
             {STORAGE_BINDINGS} storage buffers a stage (every app, with charts or without)"
        ));
    }
    let offered = limits.max_buffers_and_acceleration_structures_per_shader_stage;
    if offered < BUFFER_BINDINGS {
        return Some(format!(
            "it allows {offered} buffers in one shader stage, and the renderer needs \
             {BUFFER_BINDINGS} buffers a stage (every app, with charts or without)"
        ));
    }
    let offered = limits.max_bind_groups;
    (offered < BIND_GROUPS).then(|| {
        format!("it allows {offered} bind groups, and the series pipelines have {BIND_GROUPS}")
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
/// `vs_ordered` and `fragment`, a triangle strip per record (of [`vertices`];
/// a full quad draw holding an inset shadow takes 10, the inset strip),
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
    layouts: (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
    label: &str,
    entries: [&str; 3],
) -> KindPipelines {
    pipelines_with(device, module, layouts, label, entries, &[])
}

/// [`pipelines_in`] with the module's override `constants`.
fn pipelines_with(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    (layout, beside_slotted): (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
    label: &str,
    [direct, ordered, fragment]: [&str; 3],
    constants: &[(&str, f64)],
) -> KindPipelines {
    let blend = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
    let stages = |vertex| Stages {
        module,
        vertex,
        fragment,
        constants,
    };
    let over = |layout: &wgpu::PipelineLayout| {
        [direct, ordered].map(|entry| pipeline(device, &stages(entry), layout, label, blend))
    };
    let dimmed = |layout: &wgpu::PipelineLayout| {
        pipeline(device, &stages(direct), layout, label, DIMMED_BLEND)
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

/// A pipeline's shader stages: its module, entry points and override
/// constants.
struct Stages<'a> {
    module: &'a wgpu::ShaderModule,
    vertex: &'a str,
    fragment: &'a str,
    constants: &'a [(&'a str, f64)],
}

fn pipeline(
    device: &wgpu::Device,
    stages: &Stages<'_>,
    layout: &wgpu::PipelineLayout,
    label: &str,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    let options = wgpu::PipelineCompilationOptions {
        constants: stages.constants,
        ..wgpu::PipelineCompilationOptions::default()
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: stages.module,
            entry_point: Some(stages.vertex),
            buffers: &[],
            compilation_options: options.clone(),
        },
        fragment: Some(wgpu::FragmentState {
            module: stages.module,
            entry_point: Some(stages.fragment),
            targets: &[Some(wgpu::ColorTargetState {
                format: TARGET_FORMAT,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: options,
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

/// The series draws' shader (`shaders/series.wgsl`): each record draws 16
/// device columns of its range under its plot row. The override constant
/// `SERIES_PIPELINE` gives each pipeline its index (one of
/// [`PIPE_GENERAL`], [`PIPE_LINE`], [`PIPE_AREA`], which the prelude names
/// `SERIES_PIPELINE_GENERAL` and so on); with no default, a pipeline made
/// without it fails. Each pipeline has its own entry points
/// ([`SERIES_ENTRY_POINTS`]), which hand on only what its mode reads.
pub(crate) const SERIES_WGSL: &str = include_str!("../shaders/series.wgsl");

/// The series pipelines' entry points `[direct, ordered, fragment]`, by
/// index.
const SERIES_ENTRY_POINTS: [[&str; 3]; SERIES_PIPES] = [
    [bindings::VS_DIRECT, bindings::VS_ORDERED, "fs_series"],
    ["vs_direct_line", "vs_ordered_line", "fs_series_line"],
    ["vs_direct_area", "vs_ordered_area", "fs_series_area"],
];

/// A fragment that adds a fixed 0.25 of red with no coverage (so the
/// premultiplied blend adds it), whatever the series: with it a frame counts
/// the fragments each pixel ran, the pixels a strip reaches. kui-render's
/// own tests only ([`series_pipelines`]' `cover`).
#[cfg(feature = "series-cover")]
const SERIES_COVER_WGSL: &str = "
@fragment
fn fs_series_cover(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4(0.25, 0.0, 0.0, 0.0);
}
";

/// The series pipelines from one module, by index ([`PIPE_GENERAL`],
/// [`PIPE_LINE`], [`PIPE_AREA`]), each with the override value it was made
/// with. All are slim: the full one comes with gradients. With `cover`
/// (`series-cover`) they count fragments ([`SERIES_COVER_WGSL`]); the vertex
/// shaders are the same.
fn series_pipelines(
    device: &wgpu::Device,
    over: (&wgpu::PipelineLayout, Option<&wgpu::PipelineLayout>),
    #[cfg(feature = "series-cover")] cover: bool,
) -> ([KindPipelines; SERIES_PIPES], [f64; SERIES_PIPES]) {
    #[cfg(feature = "series-cover")]
    let module = if cover {
        module(
            device,
            "kui series",
            &format!("{SERIES_WGSL}{SERIES_COVER_WGSL}"),
        )
    } else {
        module(device, "kui series", SERIES_WGSL)
    };
    #[cfg(not(feature = "series-cover"))]
    let module = module(device, "kui series", SERIES_WGSL);
    let mut values = [0.0; SERIES_PIPES];
    let pipelines = std::array::from_fn(|pipe| {
        let constants = [(PIPELINE_OVERRIDE, pipe as f64)];
        values[pipe] = constants[0].1;
        let entries = SERIES_ENTRY_POINTS[pipe];
        #[cfg(feature = "series-cover")]
        let entries = if cover {
            [entries[0], entries[1], "fs_series_cover"]
        } else {
            entries
        };
        pipelines_with(device, &module, over, "kui series", entries, &constants)
    });
    (pipelines, values)
}

/// The series bindings' stand-in: the bytes of one series record, the
/// largest element the three bindings read.
const STAND_IN_BYTES: u64 = size_of::<SeriesDrawRec>() as u64;

/// A zeroed buffer the series bind group binds, once a window draws series,
/// for each range binding whose slab it has not made yet (wgpu zeroes a
/// buffer at creation, and nothing writes this one): every index reads
/// zeros, so a range that is not live reads as no points. It is made with
/// the device's first chart ([`Kinds::stand_in`]): a device with no chart
/// holds no buffer for series, and each frame's buffer tracking stays the
/// size it was without them.
fn stand_in(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kui series stand-in"),
        size: STAND_IN_BYTES,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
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
    /// [`bindings::SERIES_GROUP`]: bound when drawing series runs. Made
    /// lazily once the window makes its series-draw slab, so chart-free
    /// windows create and track no series bind group.
    pub(crate) series: Option<wgpu::BindGroup>,
    /// [`bindings::emitter::GROUP`]: bound in the composite pass when drawing
    /// overlay-band emitters (`KindId::Emitter`). Allocated lazily on the
    /// window's first emitter write so non-emitter windows create no extra
    /// GPU buffers or bind groups.
    pub(crate) emitter: Option<wgpu::BindGroup>,
    /// The buffers `series` binds for series draws: their records, the
    /// ranges' points and headers (test builds).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) series_bound: Option<[wgpu::Buffer; 3]>,
}

/// The pipelines every window draws with, built once per device.
pub(crate) struct Kinds {
    /// The main group's layout ([`bindings::GROUP`]): every pipeline has it.
    pub(crate) layout: wgpu::BindGroupLayout,
    /// The slotted group's layout ([`bindings::SLOTTED_GROUP`]): the
    /// [`SLOTTED`] kinds' pipelines have it, and the other kinds'
    /// `beside_slotted` ones.
    pub(crate) slotted: wgpu::BindGroupLayout,
    /// The series group's layout ([`bindings::SERIES_GROUP`]): series
    /// pipelines alone have it.
    pub(crate) series_layout: wgpu::BindGroupLayout,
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
    /// The series pipelines, by index ([`series_pipe`]).
    pub(crate) series: [KindPipelines; SERIES_PIPES],
    /// The override value each series pipeline was made with (unit
    /// tests).
    #[cfg(test)]
    pub(crate) series_constants: [f64; SERIES_PIPES],
    /// The series bindings' zeroed stand-in ([`stand_in`]), once made.
    stand_in: OnceLock<wgpu::Buffer>,
    /// Closed-form overlay-band emitter pipeline (`Burst` & `Ring`, `Over` & `Add`).
    pub(crate) emitter: wgpu::RenderPipeline,
    /// The same with [`DIMMED_BLEND`]: an emitter under a modal.
    pub(crate) emitter_dimmed: wgpu::RenderPipeline,
    /// The damaged rects' fill.
    pub(crate) fill: wgpu::RenderPipeline,
}

impl Kinds {
    /// The pipelines on `device`; with `quad_cover` (tests only) the full
    /// quad pipelines count fragments ([`quad::pipelines`]), with
    /// `series_cover` (`series-cover`) the series pipelines
    /// ([`series_pipelines`]).
    pub(crate) fn new(
        device: &wgpu::Device,
        quad_cover: bool,
        #[cfg(feature = "series-cover")] series_cover: bool,
    ) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui window"),
            entries: &ENTRIES,
        });
        let slotted = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui slotted"),
            entries: &SLOTTED_ENTRIES,
        });
        let series_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui series"),
            entries: &SERIES_ENTRIES,
        });
        let (emitter_layout, [emitter, emitter_dimmed]) = emitter::layout_and_pipelines(device);
        // One pipeline layout for each group set, which every pipeline over
        // it shares: wgpu passes over a switch between two such pipelines
        // without comparing their groups.
        let all = [Some(&layout), Some(&slotted), Some(&series_layout)];
        let [main_only, with_slotted, with_series] = [
            (1, "kui main"),
            (2, "kui main and slotted"),
            (3, "kui main, slotted and series"),
        ]
        .map(|(groups, label)| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &all[..groups],
                immediate_size: 0,
            })
        });
        let over = |kind: KindId| match groups(kind) {
            1 => (&main_only, Some(&with_slotted)),
            2 => (&with_slotted, None),
            _ => (&with_series, None),
        };
        let [quad_slim, quad] = quad::pipelines(device, over(KindId::Quad), quad_cover);
        let line = line::pipelines(device, over(KindId::Line));
        let [glyph, glyph_color] = glyph::pipelines(device, over(KindId::Glyph));
        #[cfg(not(feature = "series-cover"))]
        let (series, _series_constants) = series_pipelines(device, over(KindId::SeriesDraw));
        #[cfg(feature = "series-cover")]
        let (series, _series_constants) =
            series_pipelines(device, over(KindId::SeriesDraw), series_cover);
        let fill = fill_pipeline(device, &main_only);
        Self {
            layout,
            slotted,
            series_layout,
            emitter_layout,
            quad,
            quad_slim,
            line,
            glyph,
            glyph_color,
            series,
            #[cfg(test)]
            series_constants: _series_constants,
            stand_in: OnceLock::new(),
            emitter,
            emitter_dimmed,
            fill,
        }
    }

    /// The series bindings' zeroed stand-in ([`stand_in`]), made on its
    /// first use: the device's first window that draws series.
    #[cold]
    pub(crate) fn stand_in(&self, device: &wgpu::Device) -> &wgpu::Buffer {
        self.stand_in.get_or_init(|| stand_in(device))
    }

    /// Whether the series stand-in is made (tests).
    #[cfg(feature = "testing")]
    pub(crate) fn stand_in_made(&self) -> bool {
        self.stand_in.get().is_some()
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

    /// The pipeline that draws the kind in `slot` of [`DRAWN`] with index
    /// `pipe` (series draws: [`series_pipe`]; the other kinds have one), through
    /// the order ring or directly, `full` or slim (quads: the full or slim
    /// quad pipeline; glyphs: the colour or plain glyph pipeline; lines and
    /// series draws have one), in a pass that has set the slotted group or
    /// not (`slotted`).
    pub(crate) fn pipeline(
        &self,
        slot: usize,
        pipe: u8,
        ordered: bool,
        full: bool,
        slotted: bool,
    ) -> &wgpu::RenderPipeline {
        let kind = self.kind(slot, pipe, full);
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
        pipe: u8,
        full: bool,
        slotted: bool,
    ) -> &wgpu::RenderPipeline {
        let kind = self.kind(slot, pipe, full);
        match &kind.dimmed_beside_slotted {
            Some(both) if slotted => both,
            _ => &kind.dimmed,
        }
    }

    /// The pipelines of the kind in `slot` of [`DRAWN`], with index `pipe`,
    /// `full` or slim.
    fn kind(&self, slot: usize, pipe: u8, full: bool) -> &KindPipelines {
        match DRAWN[slot] {
            KindId::Quad if full => &self.quad,
            KindId::Quad => &self.quad_slim,
            KindId::Line => &self.line,
            KindId::Glyph if full => &self.glyph_color,
            KindId::Glyph => &self.glyph,
            KindId::SeriesDraw => &self.series[pipe as usize],
            kind => unreachable!("{kind:?} is not drawn"),
        }
    }

    /// The bind groups `pipeline`, one of these, lays out: 3 for series
    /// pipelines, 2 when it has the slotted group, else 1. Test builds
    /// only: the draw loop counts a pass's switches between group sets with
    /// it ([`crate::EncodeStats::group_switches`]).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn groups_of(&self, pipeline: &wgpu::RenderPipeline) -> usize {
        let kinds = [
            (KindId::Quad, &self.quad),
            (KindId::Quad, &self.quad_slim),
            (KindId::Line, &self.line),
            (KindId::Glyph, &self.glyph),
            (KindId::Glyph, &self.glyph_color),
        ]
        .into_iter()
        .chain(
            self.series
                .iter()
                .map(|series| (KindId::SeriesDraw, series)),
        );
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
    use kui_records::{GlyphRec, KindId, Run, SeriesDrawRec, SlotEntry, bindings};

    use super::{
        BIND_GROUPS, BUFFER_BINDINGS, DRAWN, ENTRIES, KindSet, PIPE_AREA, PIPE_GENERAL, PIPE_LINE,
        SERIES, SERIES_ENTRIES, SLOTTED, SLOTTED_ENTRIES, STORAGE_BINDINGS, groups, series_pipe,
        slot, unmet_requirement, vertices,
    };
    use crate::{DeviceOptions, DeviceShared};

    /// The series bindings are seen by the vertex stage alone (the series
    /// pixel stage reads no buffer); every other binding by both stages.
    /// The floor stays twelve storage buffers a stage: the vertex stage
    /// binds them all.
    #[test]
    fn the_series_bindings_are_seen_by_the_vertex_stage_alone() {
        for entry in ENTRIES.iter().chain(&SLOTTED_ENTRIES) {
            assert_eq!(
                entry.visibility,
                wgpu::ShaderStages::VERTEX_FRAGMENT,
                "binding {}",
                entry.binding
            );
        }
        for entry in &SERIES_ENTRIES {
            assert_eq!(
                entry.visibility,
                wgpu::ShaderStages::VERTEX,
                "binding {}",
                entry.binding
            );
        }
    }

    #[test]
    fn the_bind_groups_bind_twelve_storage_buffers_and_thirteen_in_all() {
        assert_eq!(
            STORAGE_BINDINGS, 12,
            "rows, palette, quads, lines, dashes, the order ring; glyphs, the slot table, \
             the glyph heap; series draws, their points and their headers; the globals are \
             a uniform"
        );
        assert_eq!(
            BUFFER_BINDINGS, 13,
            "the twelve storage buffers and the globals"
        );
        assert_eq!(BIND_GROUPS, 3);
        let numbers = |entries: &[wgpu::BindGroupLayoutEntry]| -> Vec<u32> {
            entries.iter().map(|entry| entry.binding).collect()
        };
        assert_eq!(
            numbers(&SLOTTED_ENTRIES),
            [bindings::GLYPHS, bindings::SLOTS, bindings::GLYPH_HEAP,],
            "the slotted group holds only what glyphs read through the slot table"
        );
        assert_eq!(
            numbers(&SERIES_ENTRIES),
            [
                bindings::SERIES_DRAWS,
                bindings::SERIES_POINTS,
                bindings::SERIES_HEADERS,
            ],
            "the series group holds only series draws and their ranges"
        );
        let main = numbers(&ENTRIES);
        let slotted = numbers(&SLOTTED_ENTRIES);
        let series = numbers(&SERIES_ENTRIES);
        assert!(
            main.iter()
                .all(|n| !slotted.contains(n) && !series.contains(n))
        );
        assert!(slotted.iter().all(|n| !series.contains(n)));
    }

    #[test]
    fn each_series_pipeline_has_its_vertices() {
        assert_eq!(slot(KindId::SeriesDraw), Some(SERIES as usize));
        let pipes = [
            (Run::SERIES_LINE, PIPE_LINE, 34),
            (Run::SERIES_AREA, PIPE_AREA, 40),
            (0, PIPE_GENERAL, 40),
            (Run::SERIES_PIPE, PIPE_GENERAL, 40),
        ];
        for (flags, pipe, strip) in pipes {
            assert_eq!(series_pipe(flags), pipe, "flags {flags:#b}");
            // The other bits of a run's flags choose no pipeline.
            assert_eq!(series_pipe(flags | Run::SLIM | Run::WIDE), pipe);
            assert_eq!(vertices(SERIES, pipe), strip, "pipe {pipe}");
        }
        for slot in 0..DRAWN.len() as u8 {
            if slot != SERIES {
                assert_eq!(vertices(slot, 0), 4, "{:?}", DRAWN[slot as usize]);
            }
        }
        // A record line-only or area-only by its flags gives its run the bit.
        let row = kui_records::RowIndex::ZERO;
        let paint = kui_records::Paint::slot(1);
        let line = SeriesDrawRec::line(0, 0, paint, 1.0, row);
        let area = SeriesDrawRec::area(0, 0, paint, 0.0, row);
        assert_eq!(series_pipe(line.run_class()), PIPE_LINE);
        assert_eq!(series_pipe(area.run_class()), PIPE_AREA);
        let topped = area.with_line(paint, 1.0);
        assert_eq!(series_pipe(topped.run_class()), PIPE_GENERAL);
    }

    #[test]
    fn each_series_pipeline_index_has_its_own_pipelines_and_needs_its_constant() {
        let shared = DeviceShared::new(&DeviceOptions::default()).expect("a GPU adapter");
        let series = &shared.kinds.series;
        for a in 0..series.len() {
            for b in a + 1..series.len() {
                assert!(
                    series[a].direct != series[b].direct && series[a].ordered != series[b].ordered,
                    "indexes {a} and {b} share a pipeline"
                );
            }
            for full in [false, true] {
                let kinds = &shared.kinds;
                let pipe = a as u8;
                assert!(
                    *kinds.pipeline(SERIES as usize, pipe, false, full, true) == series[a].direct
                );
                assert!(
                    *kinds.pipeline(SERIES as usize, pipe, true, full, true) == series[a].ordered
                );
                assert!(
                    *kinds.dimmed_pipeline(SERIES as usize, pipe, full, true) == series[a].dimmed
                );
            }
        }
        // Each pipeline is made with its own index, as the prelude names
        // them.
        assert_eq!(
            shared.kinds.series_constants,
            [PIPE_GENERAL, PIPE_LINE, PIPE_AREA].map(f64::from)
        );
        assert_eq!(
            [PIPE_GENERAL, PIPE_LINE, PIPE_AREA].map(u32::from),
            [
                SeriesDrawRec::PIPELINE_GENERAL,
                SeriesDrawRec::PIPELINE_LINE,
                SeriesDrawRec::PIPELINE_AREA
            ]
        );
        // The module's override constant has no default: a pipeline made
        // without it is refused, so no pipeline draws as another.
        let device = shared.device();
        let module = super::module(device, "kui series", super::SERIES_WGSL);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[
                Some(&shared.kinds.layout),
                Some(&shared.kinds.slotted),
                Some(&shared.kinds.series_layout),
            ],
            immediate_size: 0,
        });
        let stages = super::Stages {
            module: &module,
            vertex: bindings::VS_DIRECT,
            fragment: "fs_series",
            constants: &[],
        };
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        drop(super::pipeline(
            device,
            &stages,
            &layout,
            "kui series",
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        ));
        assert!(
            pollster::block_on(scope.pop()).is_some(),
            "a series pipeline made without its index"
        );
    }

    #[test]
    fn only_slotted_kinds_have_the_slotted_group() {
        let glyph = slot(KindId::Glyph).expect("glyphs are drawn");
        let mut slotted = KindSet::one(glyph);
        slotted.insert(SERIES as usize);
        assert_eq!(SLOTTED, slotted);
        for &kind in &DRAWN {
            let wanted = if kind == KindId::SeriesDraw {
                3
            } else if kind == KindId::Glyph {
                2
            } else {
                1
            };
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
        let slotted_buffers = [
            (bindings::GLYPHS, buffer(size_of::<GlyphRec>())),
            (bindings::SLOTS, buffer(size_of::<SlotEntry>())),
            (bindings::GLYPH_HEAP, buffer(size_of::<u32>())),
        ];
        let series_buffers = [
            (bindings::SERIES_DRAWS, buffer(size_of::<SeriesDrawRec>())),
            (bindings::SERIES_POINTS, buffer(size_of::<[f32; 2]>())),
            (bindings::SERIES_HEADERS, buffer(size_of::<[u32; 4]>())),
        ];
        let takes_group =
            |pipeline: &wgpu::RenderPipeline, group: u32, buffers: &[(u32, wgpu::Buffer)]| {
                let layout = pipeline.get_bind_group_layout(group);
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
        let takes_slotted = |pipeline: &wgpu::RenderPipeline| {
            takes_group(pipeline, bindings::SLOTTED_GROUP, &slotted_buffers)
        };
        let takes_series = |pipeline: &wgpu::RenderPipeline| {
            takes_group(pipeline, bindings::SERIES_GROUP, &series_buffers)
        };
        let kinds = &shared.kinds;
        for (name, pipelines, slotted, series) in [
            ("quad", &kinds.quad, false, false),
            ("quad slim", &kinds.quad_slim, false, false),
            ("line", &kinds.line, false, false),
            ("glyph", &kinds.glyph, true, false),
            ("glyph colour", &kinds.glyph_color, true, false),
            ("series area and line", &kinds.series[0], true, true),
            ("series line", &kinds.series[1], true, true),
            ("series area", &kinds.series[2], true, true),
        ] {
            for pipeline in [&pipelines.direct, &pipelines.ordered] {
                assert_eq!(takes_slotted(pipeline), slotted, "{name}");
                assert_eq!(takes_series(pipeline), series, "{name} series");
            }
            // A kind without the slotted group has the same over both.
            let beside = pipelines.beside_slotted.as_ref();
            assert_eq!(beside.is_none(), slotted, "{name}");
            for pipeline in beside.into_iter().flatten() {
                assert!(takes_slotted(pipeline), "{name} beside slotted kinds");
                assert!(
                    !takes_series(pipeline),
                    "{name} beside slotted has no series"
                );
            }
            // The band's dimmed pipelines likewise (C-dim).
            assert_eq!(takes_slotted(&pipelines.dimmed), slotted, "{name} dimmed");
            assert_eq!(
                takes_series(&pipelines.dimmed),
                series,
                "{name} dimmed series"
            );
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
            for (pipe, full) in [0, 1, 2]
                .into_iter()
                .flat_map(|pipe| [(pipe, false), (pipe, true)])
            {
                let beside = kinds.dimmed_pipeline(index, pipe, full, true);
                let want_beside = if kind == KindId::SeriesDraw { 3 } else { 2 };
                assert_eq!(kinds.groups_of(beside), want_beside, "{kind:?} full {full}");
                assert!(takes_slotted(beside), "{kind:?} full {full}");
                let alone = kinds.dimmed_pipeline(index, pipe, full, false);
                assert_eq!(kinds.groups_of(alone), groups(kind), "{kind:?} full {full}");
            }
        }
        assert!(!takes_slotted(&kinds.fill), "fill");
        assert!(!takes_series(&kinds.fill), "fill series");
    }

    #[test]
    fn an_adapter_is_refused_without_vertex_storage_or_enough_storage_bindings() {
        let all = wgpu::DownlevelFlags::all();
        // The device asks for the adapter's own limits, not wgpu's
        // defaults: the defaults' 8 storage buffers a stage are too few.
        let limits = |offered| wgpu::Limits {
            max_storage_buffers_per_shader_stage: offered,
            ..wgpu::Limits::default()
        };
        assert_eq!(unmet_requirement(all, &limits(STORAGE_BINDINGS)), None);
        assert!(unmet_requirement(all, &wgpu::Limits::default()).is_some());
        let short = unmet_requirement(all, &limits(STORAGE_BINDINGS - 1))
            .expect("one storage binding short is refused");
        assert!(
            short.contains("allows 11 storage buffers in one shader stage")
                && short.contains("needs 12 storage buffers a stage"),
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
            few.contains("allows 12 buffers in one shader stage")
                && few.contains("needs 13 buffers a stage"),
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
            one.contains("allows 2 bind groups") && one.contains("have 3"),
            "{one}"
        );
    }
}
