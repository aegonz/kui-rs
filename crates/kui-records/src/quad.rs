//! The quad record: a rounded rect with a fill and an optional inset
//! border, or a blurred shadow box.

use bytemuck::{Pod, Zeroable};
use kui_types::{CornerRadii, Rect};

use crate::color::{Paint, Paint32};
use crate::{f16, flags};

/// A quad, 48 bytes, alignment 16.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `rect` | x0, y0, x1, y1 in the segment's local units |
/// | 16 | `radii` | four f16 corner radii: `[0]` = tl, tr; `[1]` = br, bl (low half first) |
/// | 24 | `fill` | colour word 0 |
/// | 28 | `border` | colour word 1 |
/// | 32 | `border_w` | border width in local units, or device px under `PIXEL_FIXED`; 0 is no border |
/// | 36 | `aux` | rect: 0. Shadow: sigma and spread as two f16 (sigma low) |
/// | 40 | `row` | resolved-row index |
/// | 44 | `flags` | common bits; bits 8-9 the [`QuadVariant`] |
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct QuadRec {
    /// x0, y0, x1, y1 in the segment's local units.
    pub rect: [f32; 4],
    /// The corner radii as f16: tl and tr in word 0, br and bl in word 1,
    /// the first of each pair in the low half.
    pub radii: [u32; 2],
    /// The fill colour (colour word 0).
    pub fill: Paint32,
    /// The border colour (colour word 1).
    pub border: Paint32,
    /// The border width; 0 is no border.
    pub border_w: f32,
    /// Rect variant: 0. Shadow variant: sigma (low) and spread as f16.
    pub aux: u32,
    /// The resolved-row index.
    pub row: u32,
    /// Common bits and the variant.
    pub flags: u32,
}

/// What a quad draws, in its flag bits 8-9. Values 2 and 3 are reserved.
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
    pub const fn new(rect: [f32; 4], fill: Paint, row: u32) -> Self {
        Self {
            rect,
            radii: [0, 0],
            fill: fill.word(),
            border: Paint32::palette(0, 0),
            border_w: 0.0,
            aux: 0,
            row,
            flags: fill.apply_flag(0, 0),
        }
    }

    /// A filled `kui_types::Rect`.
    pub fn from_rect(rect: Rect, fill: Paint, row: u32) -> Self {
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

    /// A shadow box over `rect`, blurred by `sigma` and grown by `spread`.
    pub const fn shadow(rect: [f32; 4], color: Paint, sigma: f32, spread: f32, row: u32) -> Self {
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

    /// The same quad with an inset border of `width` in `color`.
    pub const fn with_border(mut self, color: Paint, width: f32) -> Self {
        self.border = color.word();
        self.border_w = width;
        self.flags = color.apply_flag(self.flags, 1);
        self
    }

    /// The same quad with the common `bits` added (for example
    /// [`flags::SNAP`]); only bits 0-7 are taken.
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::COMMON_MASK;
        self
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
        let quad = QuadRec::new([0.0, 0.0, 10.0, 5.0], Paint::slot(9), 4)
            .with_border(Paint::Literal(Color::RED), 2.0)
            .with_radii([1.0, 2.0, 3.0, 4.0])
            .with_common_flags(flags::SNAP | 0xF00);
        assert_eq!(quad.fill.decode(false), Some(Paint::slot(9)));
        assert_eq!(quad.border.decode(true), Some(Paint::Literal(Color::RED)));
        assert_eq!(
            quad.flags,
            flags::LIT1 | flags::SNAP,
            "kind bits are not taken"
        );
        assert_eq!(quad.radii_f32(), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(quad.variant(), Some(QuadVariant::Rect));
        assert_eq!(quad.row, 4);
    }

    #[test]
    fn shadows_pack_sigma_and_spread() {
        let quad = QuadRec::shadow([0.0; 4], Paint::slot(1), 6.0, -2.0, 0);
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
