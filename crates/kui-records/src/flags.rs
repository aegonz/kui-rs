//! The bits of every record's `flags` word.
//!
//! Bits 0-7 mean the same in every kind. Bits 8-31 belong to the kind;
//! the ranges each kind uses so far are below. The same values are
//! exported to WGSL in [`crate::wgsl::RECORD_FLAGS_WGSL`].

/// Snap the record's edges to device pixels after the row transform. Paint
/// sets it only on records that stay axis-aligned under their row; the
/// renderer never snaps a record without it.
///
/// A snapped edge or line centre moves by up to half a device pixel, so a
/// snapped run's footprint pad grows by 0.5 px.
pub const SNAP: u32 = 1 << 0;
/// Widths (a border, a line) are in device pixels whatever the row's
/// scale, and so are a shadow quad's sigma and spread.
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
/// The common bits paint code may set directly through a record's
/// `with_common_flags`. The literal-colour bits are set only together with
/// their colour word, and the reserved bits only by this crate.
pub const SETTABLE: u32 = SNAP | PIXEL_FIXED | OPAQUE;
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
/// Quad: `aux` is a literal sRGB8 colour, not a palette word.
/// Read only with [`QUAD_GRADIENT`].
pub const QUAD_AUX_LITERAL: u32 = 1 << 10;
/// Quad: a variant-0 quad fills with a linear gradient from its fill colour
/// to the colour in `aux` (see [`crate::QuadRec`]).
pub const QUAD_GRADIENT: u32 = 1 << 11;
/// Quad: a variant-2 inset shadow draws a mirrored pair.
///
/// The second inset shadow has the same sigma and spread at the negated
/// offset, in colour word 1, over the first (see
/// [`crate::QuadRec::inset_shadow_pair`]).
pub const QUAD_INSET_MIRROR: u32 = 1 << 12;
/// Quad: the bits that put a record in the full quad pipeline.
///
/// They are the variant's high bit (an inset shadow, variant 2, or the
/// reserved variant 3) and [`QUAD_GRADIENT`]. A record with none (a flat
/// rect, or an outer shadow) draws with the slim one (see
/// [`crate::Run::SLIM`]).
pub const QUAD_FULL: u32 = (0b10 << QUAD_VARIANT_SHIFT) | QUAD_GRADIENT;
/// Quad: the gradient's angle, bits 16-25, in 1024ths of a full turn
/// (CSS convention: 0 points up, clockwise).
pub const QUAD_GRADIENT_ANGLE_SHIFT: u32 = 16;
/// Quad: the mask of the gradient angle bits.
pub const QUAD_GRADIENT_ANGLE_MASK: u32 = 0x3FF << QUAD_GRADIENT_ANGLE_SHIFT;

/// Line: the cap, bits 8-9 (see [`crate::LineCap`]).
pub const LINE_CAP_SHIFT: u32 = 8;
/// Line: the mask of the cap bits.
pub const LINE_CAP_MASK: u32 = 0b11 << LINE_CAP_SHIFT;
/// Line: snap (`SNAP`) only under a row on the window's scale, its affine
/// the scale times the identity within a relative 1e-5, as a glyph run
/// snaps: a text decoration's line follows its glyphs.
pub const LINE_SNAP_ON_SCALE: u32 = 1 << 10;
/// Line: a text decoration hung from its text's baseline (a hairline).
///
/// `a` is its left end on the baseline, `b` its right end at the line's
/// centre, and it is drawn horizontal at `b`'s height. Snapped, the
/// baseline snaps as a glyph origin does and the centre keeps its device
/// distance from it; its width is exact, never rounded.
pub const LINE_BASELINE: u32 = 1 << 11;
/// Line: the dash id, bits 16-23; 0 is a solid line.
pub const LINE_DASH_SHIFT: u32 = 16;
/// Line: the mask of the dash id bits.
pub const LINE_DASH_MASK: u32 = 0xFF << LINE_DASH_SHIFT;

/// Sprite: set for an RGBA sprite, clear for a mask tinted by its colour.
pub const SPRITE_RGBA: u32 = 1 << 8;
/// Sprite: set for linear filtering, clear for nearest.
pub const SPRITE_LINEAR: u32 = 1 << 9;

/// Emitter: geometry kind, bits 8-9 (see [`crate::EmitterKind`]).
pub const EMITTER_KIND_SHIFT: u32 = 8;
/// Emitter: mask of the kind bits.
pub const EMITTER_KIND_MASK: u32 = 0b11 << EMITTER_KIND_SHIFT;
/// Emitter: set for additive blending (alpha-0 output), clear for source-over.
pub const EMITTER_ADD: u32 = 1 << 10;
/// Emitter: set for velocity-aligned sparks, clear for discs (`Burst` only).
pub const EMITTER_SPARK: u32 = 1 << 11;
/// Emitter: fade curve code, bits 12-13 (see [`crate::EmitterCurve`]).
pub const EMITTER_FADE_SHIFT: u32 = 12;
/// Emitter: mask of the fade curve bits.
pub const EMITTER_FADE_MASK: u32 = 0b11 << EMITTER_FADE_SHIFT;
/// Emitter: ease curve code, bits 14-15 (`Ring` radius interpolation).
pub const EMITTER_EASE_SHIFT: u32 = 14;
/// Emitter: mask of the ease curve bits.
pub const EMITTER_EASE_MASK: u32 = 0b11 << EMITTER_EASE_SHIFT;
/// Emitter: palette slot index, bits 16-31 (palette references only, no literals).
pub const EMITTER_PALETTE_SHIFT: u32 = 16;
/// Emitter: mask of the palette slot bits.
pub const EMITTER_PALETTE_MASK: u32 = 0xFFFF << EMITTER_PALETTE_SHIFT;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_bits_are_disjoint_and_kind_ranges_start_at_bit_8() {
        let common = [SNAP, PIXEL_FIXED, LIT0, LIT1, OPAQUE, COMMON_RESERVED];
        let mut seen = 0;
        for bits in common {
            assert_eq!(seen & bits, 0, "{bits:#x} overlaps another common bit");
            seen |= bits;
        }
        assert_eq!(
            seen, COMMON_MASK,
            "the common bits and the reserved ones fill bits 0-7"
        );
        assert_eq!(SETTABLE & (LIT0 | LIT1 | COMMON_RESERVED), 0);
        // Each kind's own fields are disjoint from each other and from the
        // common byte.
        let kinds: [&[u32]; 4] = [
            &[
                QUAD_VARIANT_MASK,
                QUAD_AUX_LITERAL,
                QUAD_GRADIENT,
                QUAD_INSET_MIRROR,
                QUAD_GRADIENT_ANGLE_MASK,
            ],
            &[
                LINE_CAP_MASK,
                LINE_SNAP_ON_SCALE,
                LINE_BASELINE,
                LINE_DASH_MASK,
            ],
            &[SPRITE_RGBA, SPRITE_LINEAR],
            &[
                EMITTER_KIND_MASK,
                EMITTER_ADD,
                EMITTER_SPARK,
                EMITTER_FADE_MASK,
                EMITTER_EASE_MASK,
                EMITTER_PALETTE_MASK,
            ],
        ];
        for fields in kinds {
            let mut kind = 0;
            for &field in fields {
                assert_eq!(field & COMMON_MASK, 0, "{field:#x} is in the common byte");
                assert_eq!(
                    kind & field,
                    0,
                    "{field:#x} overlaps another field of its kind"
                );
                kind |= field;
            }
            assert_eq!(kind >> KIND_SHIFT << KIND_SHIFT, kind);
        }
    }
}
