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

/// One series draw: 16 device columns of a series range, 48 bytes,
/// alignment 16.
///
/// `range` @0, `chunk` @4, `paint` @8, `paint2` @12, `width` @16,
/// `baseline` @20, `lower` @24, `grad_from` @28, `grad_to` @32, `stroke`
/// @36, `row` @40, `flags` @44.
///
/// A series is drawn one device column at a time, sixteen columns to a
/// record: a plot `w` device pixels wide takes `ceil((w + 1) / 16)`
/// records, whose chunks count from the column at the floor of the plot
/// row's clip box's left edge. The record names its range by index only:
/// a range write and the draws that read it arrive in the same delta, and
/// the drawing thread checks the range's generation on its own table. Its
/// footprint is not in the record, so paint gives a series run's bounds
/// itself.
///
/// The flags word holds the mode, bits 8-9 ([`Self::MODE_LINE`],
/// [`Self::MODE_AREA`], [`Self::MODE_BAND`]), [`Self::GRADIENT`],
/// [`Self::AREA_LINE`], [`Self::STROKE_LITERAL`] and the dash id, bits
/// 16-23. `LIT0` follows `paint` and `LIT1` `paint2`, as in the quad.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct SeriesDrawRec {
    /// The series range's index.
    pub range: u32,
    /// Which sixteen columns of the plot: columns `16 * chunk` to
    /// `16 * chunk + 15`, counted from the plot's first column.
    pub chunk: u32,
    /// The line's colour (a line), or the fill's (an area).
    pub(crate) paint: Paint32,
    /// A gradient's end colour ([`Self::GRADIENT`]).
    pub(crate) paint2: Paint32,
    /// The stroke's width in points, times the window's scale on the
    /// device; the row does not stretch it.
    pub width: f32,
    /// An area's baseline, in data units.
    pub baseline: f32,
    /// A band fill's second (lower) range, or [`Self::NO_RANGE`].
    pub(crate) lower: u32,
    /// A gradient's first y position, in data units.
    pub(crate) grad_from: f32,
    /// A gradient's second y position, in data units.
    pub(crate) grad_to: f32,
    /// The colour of an area's line ([`Self::AREA_LINE`]).
    pub(crate) stroke: Paint32,
    /// The resolved-row index of the plot row.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

impl SeriesDrawRec {
    /// A stroked line.
    pub const MODE_LINE: u32 = 0;
    /// A filled area down to its baseline.
    pub const MODE_AREA: u32 = 1;
    /// A band fill between two ranges (drawn by a later pipeline).
    pub const MODE_BAND: u32 = 2;
    /// The mode's first bit in the flags word.
    pub const MODE_SHIFT: u32 = 8;
    /// The mode's bits in the flags word.
    pub const MODE_MASK: u32 = 0b11 << Self::MODE_SHIFT;
    /// The fill mixes from `paint` to `paint2` between `grad_from` and
    /// `grad_to`.
    pub const GRADIENT: u32 = 1 << 10;
    /// An area with a line on top, in `stroke`, `width` wide: one record
    /// and one blend.
    pub const AREA_LINE: u32 = 1 << 11;
    /// `stroke` is a literal sRGB8 colour, not a palette reference.
    pub const STROKE_LITERAL: u32 = 1 << 12;
    /// The dash id's first bit in the flags word; 0 is a solid line.
    pub const DASH_SHIFT: u32 = 16;
    /// The dash id's bits in the flags word.
    pub const DASH_MASK: u32 = 0xFF << Self::DASH_SHIFT;
    /// `lower` when the draw reads one range only.
    pub const NO_RANGE: u32 = u32::MAX;
    /// The series pipeline that draws every record by its own flags: a
    /// run whose records differ, a dashed line, a gradient fill. Its
    /// shader's `SERIES_PIPELINE` override has this value.
    pub const PIPELINE_GENERAL: u32 = 0;
    /// The series pipeline for a run of plain lines
    /// ([`crate::Run::SERIES_LINE`]).
    pub const PIPELINE_LINE: u32 = 1;
    /// The series pipeline for a run of flat areas with no line on top
    /// ([`crate::Run::SERIES_AREA`]).
    pub const PIPELINE_AREA: u32 = 2;
    /// The segments the series shader reads for one pixel column, at
    /// most. A column reads every segment within its reach: the line's
    /// width plus 4 pixels, centred on the column. They all fit while no
    /// 4,096 points in a row of the range lie closer together than that
    /// reach (about 680 points a pixel for a 2 px line). A column whose
    /// reach holds more stops after the first 4,096 and may draw without
    /// the ink of the rest: kui-core counts such a series
    /// (`RangeStats::dense`; a debug build panics), and F-1300 is the
    /// scheduled fix. A series thinned to 4 points a pixel is far from it.
    pub const COLUMN_SEGMENTS: u32 = 4096;

    const fn with_mode(range: u32, chunk: u32, paint: Paint, mode: u32, row: RowIndex) -> Self {
        Self {
            range,
            chunk,
            paint: paint.word(),
            paint2: Paint32::from_bits(0),
            width: 0.0,
            baseline: 0.0,
            lower: Self::NO_RANGE,
            grad_from: 0.0,
            grad_to: 0.0,
            stroke: Paint32::from_bits(0),
            row: row.get(),
            flags: paint.apply_flag(mode << Self::MODE_SHIFT, 0),
        }
    }

    /// Chunk `chunk` of `range` as a line `width` points wide in `color`,
    /// under plot row `row`.
    pub const fn line(range: u32, chunk: u32, color: Paint, width: f32, row: RowIndex) -> Self {
        let mut draw = Self::with_mode(range, chunk, color, Self::MODE_LINE, row);
        draw.width = width;
        draw
    }

    /// Chunk `chunk` of `range` as an area filled with `fill` down to
    /// `baseline` (data units), under plot row `row`.
    pub const fn area(range: u32, chunk: u32, fill: Paint, baseline: f32, row: RowIndex) -> Self {
        let mut draw = Self::with_mode(range, chunk, fill, Self::MODE_AREA, row);
        draw.baseline = baseline;
        draw
    }

    /// The same area with a line on top, `width` points wide in `color`.
    /// A line is left as it is.
    pub const fn with_line(mut self, color: Paint, width: f32) -> Self {
        if self.mode() != Self::MODE_AREA {
            return self;
        }
        self.stroke = color.word();
        self.width = width;
        self.flags |= Self::AREA_LINE;
        self.flags = if color.is_literal() {
            self.flags | Self::STROKE_LITERAL
        } else {
            self.flags & !Self::STROKE_LITERAL
        };
        self
    }

    /// The same draw with its fill mixed from its colour at `from` to
    /// `end` at `to` (y in data units).
    pub const fn with_gradient(mut self, end: Paint, from: f32, to: f32) -> Self {
        self.paint2 = end.word();
        self.grad_from = from;
        self.grad_to = to;
        self.flags = end.apply_flag(self.flags | Self::GRADIENT, 1);
        self
    }

    /// The same draw dashed with dash `id` (0: solid).
    pub const fn with_dash(mut self, id: u8) -> Self {
        self.flags = (self.flags & !Self::DASH_MASK) | ((id as u32) << Self::DASH_SHIFT);
        self
    }

    /// The same draw with the common `bits` added; only
    /// [`flags::SETTABLE`] bits are taken.
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::SETTABLE;
        self
    }

    /// The mode: [`Self::MODE_LINE`], [`Self::MODE_AREA`] or
    /// [`Self::MODE_BAND`] (3 is reserved).
    pub const fn mode(&self) -> u32 {
        (self.flags & Self::MODE_MASK) >> Self::MODE_SHIFT
    }

    /// The bit of a run's flags that this record allows its run to carry:
    /// [`crate::Run::SERIES_LINE`] for a plain line,
    /// [`crate::Run::SERIES_AREA`] for a flat area with no line on top,
    /// none otherwise (a dashed line, a gradient, a band, an area with a
    /// line). A run whose every record has the same bit may carry it, and
    /// the renderer then draws it with that pipeline
    /// ([`Self::PIPELINE_LINE`], [`Self::PIPELINE_AREA`]); a run with
    /// neither draws with [`Self::PIPELINE_GENERAL`].
    pub const fn run_class(&self) -> u8 {
        if self.flags & (Self::GRADIENT | Self::DASH_MASK) != 0 {
            return 0;
        }
        match self.mode() {
            Self::MODE_LINE => crate::Run::SERIES_LINE,
            Self::MODE_AREA if self.flags & Self::AREA_LINE == 0 => crate::Run::SERIES_AREA,
            _ => 0,
        }
    }

    /// The colour word: the line's, or the fill's.
    pub const fn paint(&self) -> Paint32 {
        self.paint
    }

    /// A gradient's end colour word.
    pub const fn paint2(&self) -> Paint32 {
        self.paint2
    }

    /// The colour word of an area's line.
    pub const fn stroke(&self) -> Paint32 {
        self.stroke
    }

    /// A band fill's second range, or [`Self::NO_RANGE`].
    pub const fn lower(&self) -> u32 {
        self.lower
    }

    /// A gradient's two y positions, in data units.
    pub const fn grad(&self) -> [f32; 2] {
        [self.grad_from, self.grad_to]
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
    assert!(offset_of!(SeriesDrawRec, chunk) == 4);
    assert!(offset_of!(SeriesDrawRec, paint) == 8);
    assert!(offset_of!(SeriesDrawRec, paint2) == 12);
    assert!(offset_of!(SeriesDrawRec, width) == 16);
    assert!(offset_of!(SeriesDrawRec, baseline) == 20);
    assert!(offset_of!(SeriesDrawRec, lower) == 24);
    assert!(offset_of!(SeriesDrawRec, grad_from) == 28);
    assert!(offset_of!(SeriesDrawRec, grad_to) == 32);
    assert!(offset_of!(SeriesDrawRec, stroke) == 36);
    assert!(offset_of!(SeriesDrawRec, row) == 40);
    assert!(offset_of!(SeriesDrawRec, flags) == 44);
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
    fn series_builders_set_their_flags_and_class() {
        let lit = Paint::Literal(Color::RED);
        let row = RowIndex::test(2);
        let line = SeriesDrawRec::line(3, 1, Paint::slot(4), 1.5, row);
        assert_eq!(
            (line.mode(), line.flags(), line.lower()),
            (SeriesDrawRec::MODE_LINE, 0, SeriesDrawRec::NO_RANGE)
        );
        assert_eq!(line.run_class(), crate::Run::SERIES_LINE);
        assert_eq!(
            line.with_line(lit, 2.0),
            line,
            "a line takes no line on top"
        );
        let area = SeriesDrawRec::area(3, 1, lit, 0.5, row);
        assert_eq!(
            area.flags(),
            (SeriesDrawRec::MODE_AREA << SeriesDrawRec::MODE_SHIFT) | flags::LIT0
        );
        assert_eq!(area.run_class(), crate::Run::SERIES_AREA);
        // A literal stroke sets its own bit; a palette one clears it.
        let stroked = area.with_line(lit, 2.0);
        let want = area.flags() | SeriesDrawRec::AREA_LINE | SeriesDrawRec::STROKE_LITERAL;
        assert_eq!((stroked.flags(), stroked.width), (want, 2.0));
        assert_eq!(stroked.stroke().decode(true), Some(lit));
        let restroked = stroked.with_line(Paint::slot(6), 1.0);
        assert_eq!(restroked.flags(), want & !SeriesDrawRec::STROKE_LITERAL);
        assert_eq!(restroked.stroke().decode(false), Some(Paint::slot(6)));
        assert_eq!(
            stroked.run_class(),
            0,
            "an area with a line draws in general"
        );
        // A gradient's end colour takes LIT1.
        let graded = area.with_gradient(lit, 1.0, 9.0);
        assert_eq!(
            graded.flags(),
            area.flags() | SeriesDrawRec::GRADIENT | flags::LIT1
        );
        assert_eq!(
            (graded.paint2().decode(true), graded.grad()),
            (Some(lit), [1.0, 9.0])
        );
        assert_eq!(
            area.with_gradient(Paint::slot(2), 0.0, 1.0).flags() & flags::LIT1,
            0
        );
        assert_eq!(graded.run_class(), 0, "a gradient draws in general");
        // A dash id holds 8 bits; 0 is solid again.
        let dashed = line.with_dash(0xAB);
        assert_eq!(dashed.flags() >> SeriesDrawRec::DASH_SHIFT, 0xAB);
        assert_eq!(dashed.with_dash(7).flags() >> SeriesDrawRec::DASH_SHIFT, 7);
        assert_eq!(dashed.run_class(), 0, "a dashed line draws in general");
        assert_eq!(dashed.with_dash(0), line);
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
