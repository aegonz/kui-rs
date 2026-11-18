//! The record kinds whose size and fixed fields are set now and whose
//! drawing comes later. Their reserved bytes are private and 0, so a later
//! kind can give them a meaning without changing a size or an offset.

use bytemuck::{Pod, Zeroable};

use crate::color::{Paint, Paint32};
use crate::handles::SlotRef;

/// A glyph, 32 bytes, alignment 16: `origin` @0, `slot` @8, `color` @12,
/// 8 reserved bytes @16, `row` @24, `flags` @28.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct GlyphRec {
    /// The glyph's origin in local units.
    pub origin: [f32; 2],
    /// The glyph's atlas slot.
    pub slot: SlotRef,
    /// The colour (colour word 0).
    pub color: Paint32,
    pub(crate) reserved: [u32; 2],
    /// The resolved-row index.
    pub row: u32,
    /// Common bits; the kind's bits are not yet assigned.
    pub flags: u32,
}

impl GlyphRec {
    /// The glyph in `slot` at `origin`.
    pub const fn new(origin: [f32; 2], slot: SlotRef, color: Paint, row: u32) -> Self {
        Self {
            origin,
            slot,
            color: color.word(),
            reserved: [0; 2],
            row,
            flags: color.apply_flag(0, 0),
        }
    }
}

/// A sprite, 32 bytes, alignment 16: `rect` @0, `slot` @16, `tint` @20,
/// `row` @24, `flags` @28. Flag bit 8 set: RGBA, clear: a mask tinted by
/// `tint`. Bit 9 set: linear filtering, clear: nearest.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct SpriteRec {
    /// x0, y0, x1, y1 in local units.
    pub rect: [f32; 4],
    /// The sprite's slot.
    pub slot: SlotRef,
    /// The tint (colour word 0).
    pub tint: Paint32,
    /// The resolved-row index.
    pub row: u32,
    /// Common bits, RGBA and filtering.
    pub flags: u32,
}

/// An image, 48 bytes, alignment 16: `rect` @0, `uv` @16, `slot` @32,
/// `tint` @36, `row` @40, `flags` @44.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct ImageRec {
    /// x0, y0, x1, y1 in local units.
    pub rect: [f32; 4],
    /// u0, v0, u1, v1 of the source.
    pub uv: [f32; 4],
    /// The image's slot.
    pub slot: SlotRef,
    /// The tint (colour word 0).
    pub tint: Paint32,
    /// The resolved-row index.
    pub row: u32,
    /// Common bits; the kind's bits are not yet assigned.
    pub flags: u32,
}

/// An effect marker, 32 bytes, alignment 16: `rect` @0, `params` @16,
/// `kind` @20, `row` @24, `flags` @28.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct EffectRec {
    /// The area the effect covers, in local units.
    pub rect: [f32; 4],
    /// The index of the effect's parameters in the effect-parameter buffer.
    pub params: u32,
    /// Which effect (blur, backdrop); the values are assigned with the
    /// effects.
    pub kind: u32,
    /// The resolved-row index.
    pub row: u32,
    /// Common bits; the kind's bits are not yet assigned.
    pub flags: u32,
}

/// One draw of a series range, 32 bytes, alignment 16.
///
/// `range` @0, `mode` @4, `pal` @8, `params_row` @16, 4 reserved bytes @20, `row` @24 (the
/// range's affine), `flags` @28. Its instance count does not come from a
/// record count: it is the bars in view, or one per device column.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct SeriesDrawRec {
    /// The series range's index.
    pub range: u32,
    /// How the range is drawn; the values are assigned with the series
    /// kinds.
    pub mode: u32,
    /// Four palette slots.
    pub pal: [u16; 4],
    /// The row holding the draw's parameters.
    pub params_row: u32,
    pub(crate) reserved: u32,
    /// The resolved-row index of the range's affine.
    pub row: u32,
    /// Common bits; the kind's bits are not yet assigned.
    pub flags: u32,
}

impl SeriesDrawRec {
    /// A draw of `range` in `mode` with palette slots `pal`.
    pub const fn new(range: u32, mode: u32, pal: [u16; 4], params_row: u32, row: u32) -> Self {
        Self {
            range,
            mode,
            pal,
            params_row,
            reserved: 0,
            row,
            flags: 0,
        }
    }
}
