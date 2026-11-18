//! The bits of every record's `flags` word.
//!
//! Bits 0-7 mean the same in every kind. Bits 8-31 belong to the kind;
//! the ranges each kind uses so far are below. The same values are
//! exported to WGSL in [`crate::wgsl::RECORD_FLAGS_WGSL`].

/// Snap the record's edges to device pixels after the row transform. Paint
/// sets it only on records that stay axis-aligned under their row; the
/// renderer never snaps a record without it.
pub const SNAP: u32 = 1 << 0;
/// Widths (a border, a line) are in device pixels whatever the row's scale.
pub const PIXEL_FIXED: u32 = 1 << 1;
/// Colour word 0 is a literal sRGB8 colour, not a palette reference.
pub const LIT0: u32 = 1 << 2;
/// Colour word 1 is a literal sRGB8 colour, not a palette reference.
pub const LIT1: u32 = 1 << 3;
/// The record covers its rect opaquely: an occlusion hint.
pub const OPAQUE: u32 = 1 << 4;
/// The common bits not yet assigned; they are 0.
pub const COMMON_RESERVED: u32 = 0b1110_0000;
/// Every common bit.
pub const COMMON_MASK: u32 = 0xFF;
/// The first bit that belongs to the kind.
pub const KIND_SHIFT: u32 = 8;

/// The literal flag for colour word `index` (0 or 1).
pub const fn lit(index: u32) -> u32 {
    LIT0 << index
}

/// Quad: the variant, bits 8-9 (see [`crate::QuadVariant`]).
pub const QUAD_VARIANT_SHIFT: u32 = 8;
/// Quad: the mask of the variant bits.
pub const QUAD_VARIANT_MASK: u32 = 0b11 << QUAD_VARIANT_SHIFT;

/// Line: the cap, bits 8-9 (see [`crate::LineCap`]).
pub const LINE_CAP_SHIFT: u32 = 8;
/// Line: the mask of the cap bits.
pub const LINE_CAP_MASK: u32 = 0b11 << LINE_CAP_SHIFT;
/// Line: the dash id, bits 16-23; 0 is a solid line.
pub const LINE_DASH_SHIFT: u32 = 16;
/// Line: the mask of the dash id bits.
pub const LINE_DASH_MASK: u32 = 0xFF << LINE_DASH_SHIFT;

/// Sprite: set for an RGBA sprite, clear for a mask tinted by its colour.
pub const SPRITE_RGBA: u32 = 1 << 8;
/// Sprite: set for linear filtering, clear for nearest.
pub const SPRITE_LINEAR: u32 = 1 << 9;
