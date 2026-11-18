//! The WGSL declarations of every GPU-visible struct and flag.
//!
//! They are the one source for these layouts on the shader side. A kind's shader is built
//! by prepending [`RECORDS_WGSL`] (or the pieces it needs). Member names
//! equal the Rust field names, and the `records_match_wgsl` test checks
//! every size, alignment and offset against Rust.
//!
//! Glyph and series-draw records have no `vec4` first member, so their
//! first member carries `@align(16)` to give the struct the alignment 16
//! every record has.

macro_rules! flags_wgsl {
    () => {
        "const FLAG_SNAP: u32 = 0x1u;
const FLAG_PIXEL_FIXED: u32 = 0x2u;
const FLAG_LIT0: u32 = 0x4u;
const FLAG_LIT1: u32 = 0x8u;
const FLAG_OPAQUE: u32 = 0x10u;
const QUAD_VARIANT_SHIFT: u32 = 8u;
const QUAD_VARIANT_MASK: u32 = 0x300u;
const LINE_CAP_SHIFT: u32 = 8u;
const LINE_CAP_MASK: u32 = 0x300u;
const LINE_DASH_SHIFT: u32 = 16u;
const LINE_DASH_MASK: u32 = 0xff0000u;
const SPRITE_RGBA: u32 = 0x100u;
const SPRITE_LINEAR: u32 = 0x200u;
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
    border_w: f32,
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
        "struct SeriesDrawRec {
    @align(16) range: u32,
    mode: u32,
    pal: vec2<u32>,
    params_row: u32,
    reserved: u32,
    row: u32,
    flags: u32,
}
"
    };
}

macro_rules! row_local_wgsl {
    () => {
        "struct RowLocal {
    parent: u32,
    kind: u32,
    affine: mat3x2<f32>,
    opacity: f32,
    clip: u32,
    params: array<f32, 4>,
    curve: vec2<u32>,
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
/// `struct SeriesDrawRec`.
pub const SERIES_DRAW_REC_WGSL: &str = series_draw_wgsl!();
/// `struct RowLocal` (read on the CPU today; declared so a GPU resolve
/// would read the same layout).
pub const ROW_LOCAL_WGSL: &str = row_local_wgsl!();
/// `struct RowResolved`.
pub const ROW_RESOLVED_WGSL: &str = row_resolved_wgsl!();
/// `struct PaletteEntry`.
pub const PALETTE_ENTRY_WGSL: &str = palette_entry_wgsl!();

/// Every declaration above, in one string.
pub const RECORDS_WGSL: &str = concat!(
    flags_wgsl!(),
    quad_wgsl!(),
    line_wgsl!(),
    glyph_wgsl!(),
    sprite_wgsl!(),
    image_wgsl!(),
    effect_wgsl!(),
    series_draw_wgsl!(),
    row_local_wgsl!(),
    row_resolved_wgsl!(),
    palette_entry_wgsl!(),
);
