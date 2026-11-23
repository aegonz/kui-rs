//! The record kinds whose size and fixed fields are set now and whose
//! drawing comes later. Their reserved bytes are private and 0, so a later
//! kind can give them a meaning without changing a size or an offset.
//! Colour words and flags are private, as in the quad and the line: the
//! constructors set each `LITn` flag from its colour.

use std::mem::offset_of;

use bytemuck::{Pod, Zeroable};

use crate::color::{Paint, Paint32};
use crate::flags;
use crate::handles::{RowIndex, SlotRef};

/// A glyph, 32 bytes, alignment 16.
///
/// `origin` @0, `slot` @8, `color` @12, 8 reserved bytes @16, `row` @24,
/// `flags` @28. The glyph's extent is not in the record (it comes from the
/// slot's entry), so paint gives a glyph run's bounds itself, with
/// [`crate::SegmentRecorder::push_with_bounds`]: the union of each glyph's
/// atlas box placed at its origin.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct GlyphRec {
    /// The glyph's origin in the local units of the record's row.
    pub origin: [f32; 2],
    /// The glyph's slot in the window's slot table, a glyph slot below
    /// [`crate::GLYPH_SLOTS`]; its [`crate::SlotEntry`] says where the
    /// raster is.
    pub slot: SlotRef,
    pub(crate) color: Paint32,
    pub(crate) reserved: [u32; 2],
    /// The resolved-row index.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

impl GlyphRec {
    /// The glyph in `slot` at `origin`.
    pub const fn new(origin: [f32; 2], slot: SlotRef, color: Paint, row: RowIndex) -> Self {
        Self {
            origin,
            slot,
            color: color.word(),
            reserved: [0; 2],
            row: row.get(),
            flags: color.apply_flag(0, 0),
        }
    }

    /// The same glyph with the common `bits` added; only
    /// [`flags::SETTABLE`] bits are taken. With [`flags::SNAP`] the glyph's
    /// device origin snaps to the nearest pixel edge before its raster is
    /// placed. A glyph run's footprint is the bounds and pad paint gives
    /// ([`crate::SegmentRecorder::push_with_bounds`]), with no pad of the
    /// record's own. That pad is the whole pad, floored at
    /// [`crate::AA_PAD_PX`], not added to it, so a run of snapped glyphs
    /// passes at least `AA_PAD_PX + SNAP_PAD_PX` ([`crate::SNAP_PAD_PX`]).
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::SETTABLE;
        self
    }

    /// The colour word.
    pub const fn color(&self) -> Paint32 {
        self.color
    }

    /// The flags word.
    pub const fn flags(&self) -> u32 {
        self.flags
    }
}

/// A sprite, 32 bytes, alignment 16.
///
/// `rect` @0, `slot` @16, `tint` @20, `row` @24, `flags` @28. Flag bit 8
/// set: RGBA, clear: a mask tinted by `tint`. Bit 9 set: linear filtering,
/// clear: nearest.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct SpriteRec {
    /// x0, y0, x1, y1 in the local units of the record's row.
    pub rect: [f32; 4],
    /// The sprite's slot.
    pub slot: SlotRef,
    pub(crate) tint: Paint32,
    /// The resolved-row index.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

impl SpriteRec {
    /// A mask sprite from `slot` over `rect`, tinted `tint`, filtered
    /// nearest.
    pub const fn new(rect: [f32; 4], slot: SlotRef, tint: Paint, row: RowIndex) -> Self {
        Self {
            rect,
            slot,
            tint: tint.word(),
            row: row.get(),
            flags: tint.apply_flag(0, 0),
        }
    }

    /// The same sprite as an RGBA image (`true`) or a tinted mask.
    pub const fn with_rgba(mut self, rgba: bool) -> Self {
        self.flags = if rgba {
            self.flags | flags::SPRITE_RGBA
        } else {
            self.flags & !flags::SPRITE_RGBA
        };
        self
    }

    /// The same sprite filtered linearly (`true`) or nearest.
    pub const fn with_linear(mut self, linear: bool) -> Self {
        self.flags = if linear {
            self.flags | flags::SPRITE_LINEAR
        } else {
            self.flags & !flags::SPRITE_LINEAR
        };
        self
    }

    /// The same sprite with the common `bits` added; only
    /// [`flags::SETTABLE`] bits are taken.
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::SETTABLE;
        self
    }

    /// The tint's colour word.
    pub const fn tint(&self) -> Paint32 {
        self.tint
    }

    /// The flags word.
    pub const fn flags(&self) -> u32 {
        self.flags
    }
}

/// An image, 48 bytes, alignment 16.
///
/// `rect` @0, `uv` @16, `slot` @32, `tint` @36, `row` @40, `flags` @44.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct ImageRec {
    /// x0, y0, x1, y1 in the local units of the record's row.
    pub rect: [f32; 4],
    /// u0, v0, u1, v1 of the source.
    pub uv: [f32; 4],
    /// The image's slot.
    pub slot: SlotRef,
    pub(crate) tint: Paint32,
    /// The resolved-row index.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

impl ImageRec {
    /// The `uv` part of the image in `slot`, drawn over `rect` and
    /// multiplied by `tint`.
    pub const fn new(
        rect: [f32; 4],
        uv: [f32; 4],
        slot: SlotRef,
        tint: Paint,
        row: RowIndex,
    ) -> Self {
        Self {
            rect,
            uv,
            slot,
            tint: tint.word(),
            row: row.get(),
            flags: tint.apply_flag(0, 0),
        }
    }

    /// The same image with the common `bits` added; only
    /// [`flags::SETTABLE`] bits are taken.
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::SETTABLE;
        self
    }

    /// The tint's colour word.
    pub const fn tint(&self) -> Paint32 {
        self.tint
    }

    /// The flags word.
    pub const fn flags(&self) -> u32 {
        self.flags
    }
}

/// An effect marker, 32 bytes, alignment 16.
///
/// `rect` @0, `params` @16, `kind` @20, `row` @24, `flags` @28. It has no
/// colour word, so no `LITn` flag.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct EffectRec {
    /// The area the effect covers, in the local units of the record's row.
    pub rect: [f32; 4],
    /// The index of the effect's parameters in the effect-parameter buffer.
    /// Each entry has one fixed size, whatever the effect (a blur's radius
    /// and its source reach among them), written through an
    /// effect-parameter stream of the frame delta.
    pub params: u32,
    /// Which effect (blur, backdrop); the values are assigned with the
    /// effects.
    pub kind: u32,
    /// The resolved-row index.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

impl EffectRec {
    /// Effect `kind` over `rect` with parameters `params`.
    pub const fn new(rect: [f32; 4], params: u32, kind: u32, row: RowIndex) -> Self {
        Self {
            rect,
            params,
            kind,
            row: row.get(),
            flags: 0,
        }
    }

    /// The same effect with the common `bits` added; only
    /// [`flags::SETTABLE`] bits are taken.
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::SETTABLE;
        self
    }

    /// The flags word.
    pub const fn flags(&self) -> u32 {
        self.flags
    }
}

/// One draw of a series range, 32 bytes, alignment 16.
///
/// `range` @0, `mode` @4, `pal` @8, `params_row` @16, 4 reserved bytes
/// @20, `row` @24 (the range's affine), `flags` @28. Its instance count does
/// not come from a record count: it is the bars in view, or one per device
/// column. Its footprint comes from the range, so paint gives a series
/// run's bounds itself.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct SeriesDrawRec {
    /// The series range's index. It carries no generation: a range write
    /// and the draws that read it arrive in the same delta, and the drawing
    /// thread checks the range's generation on its own table.
    pub range: u32,
    /// How the range is drawn; the values are assigned with the series
    /// kinds.
    pub mode: u32,
    /// Four palette slots. WGSL reads them as `vec2<u32>`: `pal[0]` is the
    /// low half of `.x`, `pal[1]` its high half, `pal[2]` and `pal[3]` the
    /// halves of `.y`.
    pub pal: [u16; 4],
    /// The row holding the draw's parameters.
    pub(crate) params_row: u32,
    /// Reserved, 0: the room for a band's second (lower) range.
    pub(crate) reserved: u32,
    /// The resolved-row index of the range's affine.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

impl SeriesDrawRec {
    /// A draw of `range` in `mode` with palette slots `pal`.
    pub const fn new(
        range: u32,
        mode: u32,
        pal: [u16; 4],
        params_row: RowIndex,
        row: RowIndex,
    ) -> Self {
        Self {
            range,
            mode,
            pal,
            params_row: params_row.get(),
            reserved: 0,
            row: row.get(),
            flags: 0,
        }
    }

    /// The row holding the draw's parameters.
    pub const fn params_row(&self) -> u32 {
        self.params_row
    }

    /// The flags word.
    pub const fn flags(&self) -> u32 {
        self.flags
    }
}

// The plan's fixed fields, offset by offset.
const _: () = {
    assert!(offset_of!(GlyphRec, origin) == 0);
    assert!(offset_of!(GlyphRec, slot) == 8);
    assert!(offset_of!(GlyphRec, color) == 12);
    assert!(offset_of!(GlyphRec, reserved) == 16);
    assert!(offset_of!(GlyphRec, row) == 24);
    assert!(offset_of!(GlyphRec, flags) == 28);
    assert!(offset_of!(SpriteRec, rect) == 0);
    assert!(offset_of!(SpriteRec, slot) == 16);
    assert!(offset_of!(SpriteRec, tint) == 20);
    assert!(offset_of!(SpriteRec, row) == 24);
    assert!(offset_of!(SpriteRec, flags) == 28);
    assert!(offset_of!(ImageRec, rect) == 0);
    assert!(offset_of!(ImageRec, uv) == 16);
    assert!(offset_of!(ImageRec, slot) == 32);
    assert!(offset_of!(ImageRec, tint) == 36);
    assert!(offset_of!(ImageRec, row) == 40);
    assert!(offset_of!(ImageRec, flags) == 44);
    assert!(offset_of!(EffectRec, rect) == 0);
    assert!(offset_of!(EffectRec, params) == 16);
    assert!(offset_of!(EffectRec, kind) == 20);
    assert!(offset_of!(EffectRec, row) == 24);
    assert!(offset_of!(EffectRec, flags) == 28);
    assert!(offset_of!(SeriesDrawRec, range) == 0);
    assert!(offset_of!(SeriesDrawRec, mode) == 4);
    assert!(offset_of!(SeriesDrawRec, pal) == 8);
    assert!(offset_of!(SeriesDrawRec, params_row) == 16);
    assert!(offset_of!(SeriesDrawRec, reserved) == 20);
    assert!(offset_of!(SeriesDrawRec, row) == 24);
    assert!(offset_of!(SeriesDrawRec, flags) == 28);
};

#[cfg(test)]
mod tests {
    use kui_types::Color;

    use super::*;

    #[test]
    fn tinted_kinds_set_their_literal_flag_from_the_tint() {
        let slot = SlotRef::new(3, 1).unwrap();
        let lit = Paint::Literal(Color::RED);
        let sprite = SpriteRec::new([0.0; 4], slot, lit, RowIndex::ZERO)
            .with_rgba(true)
            .with_linear(true);
        assert_eq!(
            sprite.flags(),
            flags::LIT0 | flags::SPRITE_RGBA | flags::SPRITE_LINEAR
        );
        assert_eq!(sprite.tint().decode(true), Some(lit));
        assert_eq!(sprite.with_rgba(false).flags() & flags::SPRITE_RGBA, 0);
        assert_eq!(
            SpriteRec::new([0.0; 4], slot, Paint::slot(4), RowIndex::ZERO).flags(),
            0
        );
        let image = ImageRec::new([0.0; 4], [0.0, 0.0, 1.0, 1.0], slot, lit, RowIndex::test(2));
        assert_eq!(image.flags(), flags::LIT0);
        let glyph = GlyphRec::new([1.0, 2.0], slot, Paint::slot(5), RowIndex::ZERO);
        assert_eq!(glyph.flags(), 0);
        assert_eq!(glyph.color().decode(false), Some(Paint::slot(5)));
        let snapped =
            GlyphRec::new([1.0, 2.0], slot, lit, RowIndex::ZERO).with_common_flags(u32::MAX);
        assert_eq!(
            snapped.flags(),
            flags::LIT0 | flags::SETTABLE,
            "only the settable bits join the literal flag"
        );
        let effect = EffectRec::new([0.0; 4], 1, 0, RowIndex::ZERO).with_common_flags(u32::MAX);
        assert_eq!(effect.flags(), flags::SETTABLE);
    }

    #[test]
    fn a_glyph_takes_the_settable_common_flags_and_keeps_its_literal() {
        let slot = SlotRef::new(3, 1).unwrap();
        let lit = GlyphRec::new([0.0; 2], slot, Paint::Literal(Color::RED), RowIndex::ZERO);
        let snapped = lit.with_common_flags(u32::MAX);
        assert_eq!(snapped.flags(), flags::SETTABLE | flags::LIT0);
        let plain = GlyphRec::new([0.0; 2], slot, Paint::slot(5), RowIndex::ZERO);
        assert_eq!(plain.with_common_flags(flags::SNAP).flags(), flags::SNAP);
    }
}
