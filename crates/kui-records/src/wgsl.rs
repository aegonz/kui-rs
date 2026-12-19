//! The WGSL declarations of every GPU-visible struct and flag.
//!
//! They are the one source for these layouts and binding numbers on the
//! shader side. A kind's shader is built by prepending [`PRELUDE_WGSL`]
//! (the structs, the flag constants and the bindings). Member names equal
//! the Rust field names; the `records_match_wgsl` test checks every size,
//! offset, member type and stride against Rust, and
//! `bindings_match_rust` checks every binding's group, number and element
//! type.
//!
//! The local property row has no declaration: no shader reads it. The
//! frame globals are a uniform, declared at binding 0 with their struct.
//!
//! Glyph and series-draw records and the slot entry have no `vec4` first
//! member, so their first member carries `@align(16)` to give the struct
//! the alignment 16 every record has.

macro_rules! flags_wgsl {
    () => {
        "const FLAG_SNAP: u32 = 0x1u;
const FLAG_PIXEL_FIXED: u32 = 0x2u;
const FLAG_LIT0: u32 = 0x4u;
const FLAG_LIT1: u32 = 0x8u;
const FLAG_OPAQUE: u32 = 0x10u;
const QUAD_VARIANT_SHIFT: u32 = 8u;
const QUAD_VARIANT_MASK: u32 = 0x300u;
const QUAD_AUX_LITERAL: u32 = 0x400u;
const QUAD_GRADIENT: u32 = 0x800u;
const QUAD_INSET_MIRROR: u32 = 0x1000u;
const QUAD_GRADIENT_ANGLE_SHIFT: u32 = 16u;
const QUAD_GRADIENT_ANGLE_MASK: u32 = 0x3ff0000u;
const LINE_CAP_SHIFT: u32 = 8u;
const LINE_CAP_MASK: u32 = 0x300u;
const LINE_SNAP_ON_SCALE: u32 = 0x400u;
const LINE_BASELINE: u32 = 0x800u;
const LINE_DASH_SHIFT: u32 = 16u;
const LINE_DASH_MASK: u32 = 0xff0000u;
const SPRITE_RGBA: u32 = 0x100u;
const SPRITE_LINEAR: u32 = 0x200u;
const EMITTER_KIND_SHIFT: u32 = 8u;
const EMITTER_KIND_MASK: u32 = 0x300u;
const EMITTER_ADD: u32 = 0x400u;
const EMITTER_SPARK: u32 = 0x800u;
const EMITTER_FADE_SHIFT: u32 = 12u;
const EMITTER_FADE_MASK: u32 = 0x3000u;
const EMITTER_EASE_SHIFT: u32 = 14u;
const EMITTER_EASE_MASK: u32 = 0xc000u;
const EMITTER_PALETTE_SHIFT: u32 = 16u;
const EMITTER_PALETTE_MASK: u32 = 0xffff0000u;
const EMITTER_LOOP: u32 = 0x800000u;
const PAINT_SLOT_MASK: u32 = 0xffffu;
const PAINT_ALPHA_SHIFT: u32 = 16u;
"
    };
}

macro_rules! quad_wgsl {
    () => {
        "struct QuadRec {
    rect: vec4<f32>,
    radii: vec2<u32>,
    fill: u32,
    border: u32,
    border_bits: u32,
    aux: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! line_wgsl {
    () => {
        "struct LineRec {
    ab: vec4<f32>,
    width: f32,
    color: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! glyph_wgsl {
    () => {
        "struct GlyphRec {
    @align(16) origin: vec2<f32>,
    slot: u32,
    color: u32,
    reserved: vec2<u32>,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! sprite_wgsl {
    () => {
        "struct SpriteRec {
    rect: vec4<f32>,
    slot: u32,
    tint: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! image_wgsl {
    () => {
        "struct ImageRec {
    rect: vec4<f32>,
    uv: vec4<f32>,
    slot: u32,
    tint: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! effect_wgsl {
    () => {
        "struct EffectRec {
    rect: vec4<f32>,
    params: u32,
    kind: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! series_draw_wgsl {
    () => {
        "const SERIES_MODE_SHIFT: u32 = 8u;
const SERIES_MODE_MASK: u32 = 0x300u;
const SERIES_MODE_LINE: u32 = 0u;
const SERIES_MODE_AREA: u32 = 1u;
const SERIES_MODE_BAND: u32 = 2u;
const SERIES_GRADIENT: u32 = 0x400u;
const SERIES_AREA_LINE: u32 = 0x800u;
const SERIES_STROKE_LITERAL: u32 = 0x1000u;
const SERIES_DASH_SHIFT: u32 = 16u;
const SERIES_DASH_MASK: u32 = 0xff0000u;
const SERIES_NO_RANGE: u32 = 0xffffffffu;
const SERIES_PIPELINE_GENERAL: u32 = 0u;
const SERIES_PIPELINE_LINE: u32 = 1u;
const SERIES_PIPELINE_AREA: u32 = 2u;
const SERIES_COLUMN_SEGMENTS: u32 = 4096u;
struct SeriesDrawRec {
    @align(16) range: u32,
    chunk: u32,
    paint: u32,
    paint2: u32,
    width: f32,
    baseline: f32,
    lower: u32,
    grad_from: f32,
    grad_to: f32,
    stroke: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! emitter_wgsl {
    () => {
        "struct EmitterRec {
    @align(16) anchor: vec2<f32>,
    start_ns: vec2<u32>,
    p0: vec4<f32>,
    p1: vec4<f32>,
    seed: u32,
    timing: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! emitter_globals_wgsl {
    () => {
        "struct EmitterGlobals {
    @align(16) planned_ns: vec2<u32>,
    pad: vec2<u32>,
}
"
    };
}

macro_rules! row_resolved_wgsl {
    () => {
        "struct RowResolved {
    affine: mat3x2<f32>,
    opacity: f32,
    clip: u32,
    clip_box: vec4<f32>,
    flags: u32,
    reserved: array<u32, 3>,
}
"
    };
}

macro_rules! palette_entry_wgsl {
    () => {
        "struct PaletteEntry {
    rgba: vec4<f32>,
}
"
    };
}

macro_rules! dash_entry_wgsl {
    () => {
        "struct DashEntry {
    intervals: vec4<f32>,
}
"
    };
}

macro_rules! slot_entry_wgsl {
    () => {
        "const SLOT_REF_INDEX_MASK: u32 = 0xffffffu;
const SLOT_REF_GENERATION_SHIFT: u32 = 24u;
const SLOT_ENTRY_GENERATION_MASK: u32 = 0xffu;
const SLOT_ENTRY_FORMAT_SHIFT: u32 = 8u;
const SLOT_ENTRY_FORMAT_MASK: u32 = 0xff00u;
const SLOT_ENTRY_FORMAT_COVERAGE: u32 = 0u;
const SLOT_ENTRY_FORMAT_RGBA8: u32 = 1u;
struct SlotEntry {
    @align(16) location: u32,
    size: u32,
    aux: u32,
    info: u32,
}
"
    };
}

macro_rules! frame_globals_wgsl {
    () => {
        "struct FrameGlobals {
    viewport: vec4<f32>,
    scale: vec2<f32>,
    reserved: vec2<f32>,
    clear: vec4<f32>,
}
"
    };
}

macro_rules! bindings_wgsl {
    () => {
        "const KUI_GROUP: u32 = 0u;
const KUI_SLOTTED_GROUP: u32 = 1u;
const KUI_SERIES_GROUP: u32 = 2u;
const BINDING_GLOBALS: u32 = 0u;
const BINDING_ROWS: u32 = 1u;
const BINDING_PALETTE: u32 = 2u;
const BINDING_QUADS: u32 = 3u;
const BINDING_LINES: u32 = 4u;
const BINDING_DASHES: u32 = 5u;
const BINDING_GLYPHS: u32 = 6u;
const BINDING_SPRITES: u32 = 7u;
const BINDING_SLOTS: u32 = 8u;
const BINDING_SERIES_DRAWS: u32 = 9u;
const BINDING_SERIES_BARS: u32 = 10u;
const BINDING_SERIES_POINTS: u32 = 11u;
const BINDING_SERIES_HEADERS: u32 = 12u;
const BINDING_EFFECT_PARAMS: u32 = 13u;
const BINDING_CLIPS: u32 = 14u;
const BINDING_ORDER: u32 = 15u;
const BINDING_IMAGES: u32 = 16u;
const BINDING_SHADOWS: u32 = 17u;
const BINDING_GLYPH_HEAP: u32 = 18u;
const BINDING_FIRST_TEXTURE: u32 = 19u;
@group(KUI_GROUP) @binding(BINDING_GLOBALS) var<uniform> kui_globals: FrameGlobals;
@group(KUI_GROUP) @binding(BINDING_ROWS) var<storage, read> kui_rows: array<RowResolved>;
@group(KUI_GROUP) @binding(BINDING_PALETTE) var<storage, read> kui_palette: array<PaletteEntry>;
@group(KUI_GROUP) @binding(BINDING_QUADS) var<storage, read> kui_quads: array<QuadRec>;
@group(KUI_GROUP) @binding(BINDING_LINES) var<storage, read> kui_lines: array<LineRec>;
@group(KUI_GROUP) @binding(BINDING_DASHES) var<storage, read> kui_dashes: array<DashEntry>;
@group(KUI_SLOTTED_GROUP) @binding(BINDING_GLYPHS) var<storage, read> kui_glyphs: array<GlyphRec>;
@group(KUI_SLOTTED_GROUP) @binding(BINDING_SPRITES) var<storage, read> kui_sprites: array<SpriteRec>;
@group(KUI_SLOTTED_GROUP) @binding(BINDING_SLOTS) var<storage, read> kui_slots: array<SlotEntry>;
@group(KUI_SERIES_GROUP) @binding(BINDING_SERIES_DRAWS) var<storage, read> kui_series_draws: array<SeriesDrawRec>;
@group(KUI_SERIES_GROUP) @binding(BINDING_SERIES_POINTS) var<storage, read> kui_series_points: array<vec2<f32>>;
@group(KUI_SERIES_GROUP) @binding(BINDING_SERIES_HEADERS) var<storage, read> kui_series_headers: array<vec4<u32>>;
@group(KUI_GROUP) @binding(BINDING_ORDER) var<storage, read> kui_order: array<u32>;
@group(KUI_GROUP) @binding(BINDING_IMAGES) var<storage, read> kui_images: array<ImageRec>;
@group(KUI_SLOTTED_GROUP) @binding(BINDING_GLYPH_HEAP) var<storage, read> kui_glyph_heap: array<u32>;
"
    };
}

macro_rules! composite_wgsl {
    () => {
        "const KUI_COMPOSITE_GROUP: u32 = 0u;
const BINDING_COMPOSITE_SOURCE: u32 = 0u;
@group(KUI_COMPOSITE_GROUP) @binding(BINDING_COMPOSITE_SOURCE) var kui_composite_source: texture_2d<f32>;
"
    };
}

macro_rules! emitter_bindings_wgsl {
    () => {
        "const KUI_EMITTER_GROUP: u32 = 0u;
const BINDING_EMITTER_GLOBALS: u32 = 0u;
const BINDING_EMITTER_ROWS: u32 = 1u;
const BINDING_EMITTER_PALETTE: u32 = 2u;
const BINDING_EMITTER_RECS: u32 = 3u;
const BINDING_EMITTER_TIME: u32 = 4u;
@group(KUI_EMITTER_GROUP) @binding(BINDING_EMITTER_GLOBALS) var<uniform> kui_globals: FrameGlobals;
@group(KUI_EMITTER_GROUP) @binding(BINDING_EMITTER_ROWS) var<storage, read> kui_rows: array<RowResolved>;
@group(KUI_EMITTER_GROUP) @binding(BINDING_EMITTER_PALETTE) var<storage, read> kui_palette: array<PaletteEntry>;
@group(KUI_EMITTER_GROUP) @binding(BINDING_EMITTER_RECS) var<storage, read> kui_emitters: array<EmitterRec>;
@group(KUI_EMITTER_GROUP) @binding(BINDING_EMITTER_TIME) var<uniform> kui_emitter_time: EmitterGlobals;
"
    };
}

/// The flag bits and colour-word fields as WGSL constants.
pub const RECORD_FLAGS_WGSL: &str = flags_wgsl!();
/// `struct QuadRec`.
pub const QUAD_REC_WGSL: &str = quad_wgsl!();
/// `struct LineRec`.
pub const LINE_REC_WGSL: &str = line_wgsl!();
/// `struct GlyphRec`.
pub const GLYPH_REC_WGSL: &str = glyph_wgsl!();
/// `struct SpriteRec`.
pub const SPRITE_REC_WGSL: &str = sprite_wgsl!();
/// `struct ImageRec`.
pub const IMAGE_REC_WGSL: &str = image_wgsl!();
/// `struct EffectRec`.
pub const EFFECT_REC_WGSL: &str = effect_wgsl!();
/// `struct SeriesDrawRec` and the constants of its flags word.
pub const SERIES_DRAW_REC_WGSL: &str = series_draw_wgsl!();
/// `struct EmitterRec`.
pub const EMITTER_REC_WGSL: &str = emitter_wgsl!();
/// `struct EmitterGlobals`.
pub const EMITTER_GLOBALS_WGSL: &str = emitter_globals_wgsl!();
/// `struct RowResolved`.
pub const ROW_RESOLVED_WGSL: &str = row_resolved_wgsl!();
/// `struct PaletteEntry`.
pub const PALETTE_ENTRY_WGSL: &str = palette_entry_wgsl!();
/// `struct DashEntry`.
pub const DASH_ENTRY_WGSL: &str = dash_entry_wgsl!();
/// `struct SlotEntry`, the constants of its `info` word, and those that
/// unpack a record's `SlotRef` word.
pub const SLOT_ENTRY_WGSL: &str = slot_entry_wgsl!();
/// `struct FrameGlobals`.
pub const FRAME_GLOBALS_WGSL: &str = frame_globals_wgsl!();

/// The binding numbers as WGSL constants, and the typed bindings.
///
/// The frame globals are declared as a `var<uniform>`, and a
/// `var<storage, read>` for every binding whose element type exists: rows,
/// palette, quads, lines, the dash table, glyphs, sprites, the slot table,
/// series draws, series points and range headers, the order ring, images
/// and the glyph heap. Series bars, effect parameters, the clip table and
/// the reserved shadow slab are declared by the PRs that define their
/// element types.
/// Needs [`RECORDS_WGSL`] before it.
pub const BINDINGS_WGSL: &str = bindings_wgsl!();

/// The composite's binding numbers and its one binding.
///
/// The binding is the layer's texture it reads, the retained target
/// ([`crate::bindings::composite`]). The composite's shader starts with
/// it; it needs nothing before it.
pub const COMPOSITE_WGSL: &str = composite_wgsl!();

/// The overlay-band emitter pipeline's binding numbers and typed bindings
/// ([`crate::bindings::emitter`]). Needs [`RECORDS_WGSL`] before it.
pub const EMITTER_BINDINGS_WGSL: &str = emitter_bindings_wgsl!();

/// The flag constants and every struct, in one string.
pub const RECORDS_WGSL: &str = concat!(
    flags_wgsl!(),
    quad_wgsl!(),
    line_wgsl!(),
    glyph_wgsl!(),
    sprite_wgsl!(),
    image_wgsl!(),
    effect_wgsl!(),
    series_draw_wgsl!(),
    emitter_wgsl!(),
    emitter_globals_wgsl!(),
    row_resolved_wgsl!(),
    palette_entry_wgsl!(),
    dash_entry_wgsl!(),
    slot_entry_wgsl!(),
    frame_globals_wgsl!(),
);

/// [`RECORDS_WGSL`] then [`BINDINGS_WGSL`]: what every retained kind's shader
/// starts with.
pub const PRELUDE_WGSL: &str = concat!(
    flags_wgsl!(),
    quad_wgsl!(),
    line_wgsl!(),
    glyph_wgsl!(),
    sprite_wgsl!(),
    image_wgsl!(),
    effect_wgsl!(),
    series_draw_wgsl!(),
    emitter_wgsl!(),
    emitter_globals_wgsl!(),
    row_resolved_wgsl!(),
    palette_entry_wgsl!(),
    dash_entry_wgsl!(),
    slot_entry_wgsl!(),
    frame_globals_wgsl!(),
    bindings_wgsl!(),
);

/// [`RECORDS_WGSL`] then [`EMITTER_BINDINGS_WGSL`]: what the overlay-band
/// emitter shader starts with.
pub const EMITTER_PRELUDE_WGSL: &str = concat!(
    flags_wgsl!(),
    quad_wgsl!(),
    line_wgsl!(),
    glyph_wgsl!(),
    sprite_wgsl!(),
    image_wgsl!(),
    effect_wgsl!(),
    series_draw_wgsl!(),
    emitter_wgsl!(),
    emitter_globals_wgsl!(),
    row_resolved_wgsl!(),
    palette_entry_wgsl!(),
    dash_entry_wgsl!(),
    slot_entry_wgsl!(),
    frame_globals_wgsl!(),
    emitter_bindings_wgsl!(),
);
