//! The quad record: a rounded rect with a fill and an optional inset
//! border, or a blurred shadow box.

use std::mem::offset_of;

use bytemuck::{Pod, Zeroable};
use kui_types::{CornerRadii, Rect};

use crate::color::{Paint, Paint32};
use crate::handles::RowIndex;
use crate::{f16, flags};

/// A quad, 48 bytes, alignment 16.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `rect` | x0, y0, x1, y1 in the local units of the record's row |
/// | 16 | `radii` | four f16 corner radii: `[0]` = tl, tr; `[1]` = br, bl (low half first) |
/// | 24 | `fill` | colour word 0 |
/// | 28 | `border` | colour word 1 |
/// | 32 | `border_w` | border width in local units, or device px under `PIXEL_FIXED`; 0 is no border. Inset shadow (variant 2, reserved): the offset x and y as two f16 (x low), once the word is retyped to `u32` bits; no writer packs into it yet |
/// | 36 | `aux` | rect: 0, or under [`flags::QUAD_GRADIENT`] (reserved) the end colour word. Shadow and inset shadow: sigma and spread as two f16 (sigma low) |
/// | 40 | `row` | resolved-row index |
/// | 44 | `flags` | common bits; bits 8-9 the [`QuadVariant`]; bit 10 [`flags::QUAD_AUX_LITERAL`] and bit 11 [`flags::QUAD_GRADIENT`] (reserved); bits 16-25 the gradient angle (reserved) |
///
/// The colour words and the flags are private: they change only through
/// the constructors and setters, which keep each `LITn` flag in step with
/// its word and never set a reserved bit.
///
/// How the renderer reads it:
/// - The rect maps through the row: under a row that shears it is a
///   parallelogram along the row's columns. Radii scale by the row's
///   smaller column length, and so does the border unless the record is
///   `PIXEL_FIXED`; both are lengths along the columns, so across a side a
///   row that shears shortens them by the sine of its columns' angle (a
///   pixel-fixed border of 1 is then under a pixel across).
/// - Each radius clamps to half the rect's shorter side; the border is an
///   inset ring whose inner radii are the outer ones less its width.
/// - `SNAP` moves the rect's device edges to whole pixels (halves up) and
///   rounds the border width the same way, to at least 1 px; a snapped rect
///   without radii is drawn without anti-aliasing. A snapped rect keeps at
///   least 1 px on each axis it spans: a hairline under a pixel draws the
///   pixel its centre lies in. `SNAP` applies only under a row of
///   whole quarter turns; under any other turn the rect draws unsnapped.
/// - A shadow's spread grows the rect and its non-zero radii; its sigma and
///   spread scale as the border does and are lengths along the columns
///   too. Under a row that shears it is the row's image of the shape
///   blurred in the frame of the row's unit columns, and it draws only
///   inside the box its footprint holds: a `PIXEL_FIXED` one's footprint
///   pads by its reach times the square root of 2, which holds any turn,
///   so under shear its acute corners, which reach up to twice as far, are
///   cut.
///
/// Reserved meanings, drawn by no renderer yet and set by no constructor
/// here, so no record carries them today:
/// - **Variant 2, the inset shadow:** the shadow cast inside the rounded
///   rect, offset by `border_w`'s two f16 (x low), with sigma and spread in
///   `aux` as the outer shadow has them. Sigma 0 draws the 1 px directional
///   bevel catchlight. Building it retypes `border_w` to `u32` bits (the
///   plain border then reads them as f32), as a packed f16 pair never goes
///   in an `f32` field ([`crate::f16`]).
/// - **Variant 3, the arc:** reserved for arcs (rings, gauges,
///   hold-to-actuate, reticles). Its encoding is not chosen yet.
/// - **The gradient, a flag on variant 0** ([`flags::QUAD_GRADIENT`]), so
///   a square snapped gradient strip stays on the exact-run path. The fill
///   word is the start colour and `aux` the end colour, a literal sRGB8
///   colour under [`flags::QUAD_AUX_LITERAL`] and a palette word otherwise.
///   The angle is flags bits 16-25 ([`flags::QUAD_GRADIENT_ANGLE_MASK`]):
///   n in 0..1024 is n/1024 of a full turn, measured as CSS measures a
///   linear gradient's angle (0 points up, clockwise), so 45°, 90° and
///   135° are exact. Every gradient is dithered by 1 LSB.
/// - **Shadow early-outs:** the renderer skips the hollow part of an outer
///   shadow and the untouched interior of an inset one. They are shader
///   work and add no record field.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct QuadRec {
    /// x0, y0, x1, y1 in the local units of the record's row.
    pub rect: [f32; 4],
    /// The corner radii as f16: tl and tr in word 0, br and bl in word 1,
    /// the first of each pair in the low half.
    pub radii: [u32; 2],
    pub(crate) fill: Paint32,
    pub(crate) border: Paint32,
    /// The border width; 0 is no border. The border is inset, so it never
    /// grows the quad's footprint. The reserved inset shadow will hold its
    /// offset here as two f16 once the word is retyped to `u32` bits; no
    /// writer packs into it yet.
    pub border_w: f32,
    /// Rect variant: 0, or a gradient's end colour word (reserved).
    /// Shadow variant (and the reserved inset shadow): sigma (low) and
    /// spread as f16.
    pub aux: u32,
    /// The resolved-row index.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

const _: () = {
    assert!(size_of::<QuadRec>() == 48);
    assert!(offset_of!(QuadRec, rect) == 0);
    assert!(offset_of!(QuadRec, radii) == 16);
    assert!(offset_of!(QuadRec, fill) == 24);
    assert!(offset_of!(QuadRec, border) == 28);
    assert!(offset_of!(QuadRec, border_w) == 32);
    assert!(offset_of!(QuadRec, aux) == 36);
    assert!(offset_of!(QuadRec, row) == 40);
    assert!(offset_of!(QuadRec, flags) == 44);
};

/// What a quad draws, in its flag bits 8-9.
///
/// Values 2 and 3 are reserved: 2 for the inset shadow and 3 for the arc,
/// which [`QuadRec`]'s doc describes. [`QuadRec::variant`] reads both as
/// `None` until a renderer draws them.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuadVariant {
    /// A rounded rect with a fill and an optional border.
    Rect = 0,
    /// An analytically blurred rounded box: `aux` holds sigma and spread.
    Shadow = 1,
}

impl QuadRec {
    /// A filled rect with square corners and no border, drawn with `row`.
    pub const fn new(rect: [f32; 4], fill: Paint, row: RowIndex) -> Self {
        Self {
            rect,
            radii: [0, 0],
            fill: fill.word(),
            border: Paint32::palette(0, 0),
            border_w: 0.0,
            aux: 0,
            row: row.get(),
            flags: fill.apply_flag(0, 0),
        }
    }

    /// A filled `kui_types::Rect`.
    pub fn from_rect(rect: Rect, fill: Paint, row: RowIndex) -> Self {
        Self::new(
            [
                rect.origin.x,
                rect.origin.y,
                rect.origin.x + rect.size.width,
                rect.origin.y + rect.size.height,
            ],
            fill,
            row,
        )
    }

    /// A shadow box over `rect`, blurred by `sigma` and grown by `spread`
    /// (local units, or device px under `PIXEL_FIXED`).
    pub const fn shadow(
        rect: [f32; 4],
        color: Paint,
        sigma: f32,
        spread: f32,
        row: RowIndex,
    ) -> Self {
        let mut quad = Self::new(rect, color, row);
        quad.aux = f16::pack2(sigma, spread);
        quad.flags |= (QuadVariant::Shadow as u32) << flags::QUAD_VARIANT_SHIFT;
        quad
    }

    /// The same quad with corner radii top-left, top-right, bottom-right
    /// and bottom-left.
    pub const fn with_radii(mut self, [tl, tr, br, bl]: [f32; 4]) -> Self {
        self.radii = [f16::pack2(tl, tr), f16::pack2(br, bl)];
        self
    }

    /// The same quad with `kui_types::CornerRadii`.
    pub const fn with_corner_radii(self, radii: CornerRadii) -> Self {
        self.with_radii([
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ])
    }

    /// The same quad filled with `color`.
    pub const fn with_fill(mut self, color: Paint) -> Self {
        self.fill = color.word();
        self.flags = color.apply_flag(self.flags, 0);
        self
    }

    /// The same quad with an inset border of `width` in `color`.
    pub const fn with_border(mut self, color: Paint, width: f32) -> Self {
        self.border = color.word();
        self.border_w = width;
        self.flags = color.apply_flag(self.flags, 1);
        self
    }

    /// The same quad with the common `bits` added; only
    /// [`flags::SETTABLE`] bits are taken.
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::SETTABLE;
        self
    }

    /// The fill's colour word.
    pub const fn fill(&self) -> Paint32 {
        self.fill
    }

    /// The border's colour word.
    pub const fn border(&self) -> Paint32 {
        self.border
    }

    /// The flags word.
    pub const fn flags(&self) -> u32 {
        self.flags
    }

    /// The fill as paint chose it (`None` for a malformed palette word).
    pub const fn fill_paint(&self) -> Option<Paint> {
        self.fill.decode(self.flags & flags::LIT0 != 0)
    }

    /// The border as paint chose it (`None` for a malformed palette word).
    pub const fn border_paint(&self) -> Option<Paint> {
        self.border.decode(self.flags & flags::LIT1 != 0)
    }

    /// The corner radii as f32: tl, tr, br, bl.
    pub const fn radii_f32(&self) -> [f32; 4] {
        let (tl, tr) = f16::unpack2(self.radii[0]);
        let (br, bl) = f16::unpack2(self.radii[1]);
        [tl, tr, br, bl]
    }

    /// The variant, or `None` for a reserved value.
    pub const fn variant(&self) -> Option<QuadVariant> {
        match (self.flags & flags::QUAD_VARIANT_MASK) >> flags::QUAD_VARIANT_SHIFT {
            0 => Some(QuadVariant::Rect),
            1 => Some(QuadVariant::Shadow),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use kui_types::Color;

    use super::*;

    #[test]
    fn constructors_set_words_and_their_literal_flags() {
        let quad = QuadRec::new([0.0, 0.0, 10.0, 5.0], Paint::slot(9), RowIndex::test(4))
            .with_border(Paint::Literal(Color::RED), 2.0)
            .with_radii([1.0, 2.0, 3.0, 4.0])
            .with_common_flags(flags::SNAP | 0xF00);
        assert_eq!(quad.fill_paint(), Some(Paint::slot(9)));
        assert_eq!(quad.border_paint(), Some(Paint::Literal(Color::RED)));
        assert_eq!(
            quad.flags(),
            flags::LIT1 | flags::SNAP,
            "kind bits are not taken"
        );
        assert_eq!(quad.radii_f32(), [1.0, 2.0, 3.0, 4.0]);
        let named = CornerRadii {
            top_left: 1.0,
            top_right: 2.0,
            bottom_right: 3.0,
            bottom_left: 4.0,
        };
        assert_eq!(
            quad.with_corner_radii(named).radii_f32(),
            [1.0, 2.0, 3.0, 4.0]
        );
        assert_eq!(quad.variant(), Some(QuadVariant::Rect));
        assert_eq!(quad.row, 4);
        let refilled = quad.with_fill(Paint::Literal(Color::BLUE));
        assert_eq!(refilled.fill_paint(), Some(Paint::Literal(Color::BLUE)));
        assert_eq!(refilled.with_fill(Paint::slot(2)).flags() & flags::LIT0, 0);
    }

    #[test]
    fn common_flags_cannot_set_literal_or_reserved_bits() {
        let quad = QuadRec::new([0.0; 4], Paint::slot(9), RowIndex::ZERO)
            .with_common_flags(flags::LIT0 | flags::LIT1 | flags::COMMON_RESERVED);
        assert_eq!(
            quad.flags(),
            0,
            "a palette word cannot be turned into a literal"
        );
        assert_eq!(quad.fill_paint(), Some(Paint::slot(9)));
        let all = quad.with_common_flags(u32::MAX).flags();
        assert_eq!(all, flags::SETTABLE);
    }

    #[test]
    fn shadows_pack_sigma_and_spread() {
        let quad = QuadRec::shadow([0.0; 4], Paint::slot(1), 6.0, -2.0, RowIndex::ZERO);
        assert_eq!(quad.variant(), Some(QuadVariant::Shadow));
        assert_eq!(f16::unpack2(quad.aux), (6.0, -2.0));
        assert_eq!(
            QuadRec {
                flags: 3 << 8,
                ..quad
            }
            .variant(),
            None
        );
    }
}
