//! The quad record: a rounded rect with a solid or gradient fill and an
//! optional inset border, an outer blurred shadow box, or an inset shadow.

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
/// | 24 | `fill` | colour word 0 (start colour under [`flags::QUAD_GRADIENT`]) |
/// | 28 | `border` | colour word 1: a rect's border, or under [`flags::QUAD_INSET_MIRROR`] the mirrored inset shadow's colour |
/// | 32 | `border_bits` | rect (variant 0): border width as `f32::to_bits` in local units, or device px under `PIXEL_FIXED` (`0` is no border). Inset shadow (variant 2): offset x and y as two f16 (x low) |
/// | 36 | `aux` | rect: 0, or under [`flags::QUAD_GRADIENT`] the end colour word. Shadow and inset shadow: sigma and spread as two f16 (sigma low) |
/// | 40 | `row` | resolved-row index |
/// | 44 | `flags` | common bits; bits 8-9 the [`QuadVariant`]; bit 10 [`flags::QUAD_AUX_LITERAL`], bit 11 [`flags::QUAD_GRADIENT`] and bit 12 [`flags::QUAD_INSET_MIRROR`]; bits 16-25 the gradient angle |
///
/// The colour words and the flags are private: they change only through
/// the constructors and setters, which keep each `LITn` / `QUAD_AUX_LITERAL`
/// flag in step with its word and never set a reserved bit.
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
/// - **Gradient ([`flags::QUAD_GRADIENT`] on variant 0):** `fill` is the
///   start colour and `aux` the end colour, a literal sRGB8 colour under
///   [`flags::QUAD_AUX_LITERAL`] and a palette word otherwise. The angle is
///   flags bits 16-25 ([`flags::QUAD_GRADIENT_ANGLE_MASK`]): `n` in
///   `0..1024` is `n/1024` of a full turn measured as CSS measures a linear
///   gradient's angle (`0` points up, clockwise), so `45°`, `90°`, `135°`
///   and `180°` are exact. The direction is taken in the device-scaled
///   frame, so under a row scaled unequally on its two axes it is not the
///   scaled image of the local one, as CSS would draw it. The two stops
///   are mixed as linear premultiplied colours, so in linear light: CSS
///   and most design tools mix the sRGB-encoded values, and a
///   mid-gradient colour can differ slightly from theirs. Square snapped
///   gradient strips stay on the exact-run path. Every gradient is
///   dithered by about half an sRGB code each way (never a whole one) in
///   the fragment shader.
/// - **Outer shadow (variant 1):** spread grows the rect and its non-zero
///   radii; sigma and spread scale as the border does and are lengths along
///   the columns too. Under a row that shears it is the row's image of the
///   shape blurred in the frame of the row's unit columns, and it draws
///   only inside the box its footprint holds: a `PIXEL_FIXED` one's
///   footprint pads by its reach times the square root of 2, which holds
///   any turn, so under shear its acute corners, which reach up to twice as
///   far, are cut.
/// - **Inset shadow (variant 2):** cast strictly inside the rounded rect
///   (never grows its footprint), offset by `border_bits`'s two f16
///   (`dx` low, `dy` high), with `sigma` and `spread` in `aux` as the outer
///   shadow has them. Positive `spread` shrinks the inner cutout (thickening
///   the shadow inward). `sigma == 0` draws a crisp directional bevel
///   catchlight. Storing the packed f16 pair in a `u32` field preserves
///   bitwise equality and prevents FTZ/NaN corruption when `dy == 0`
///   ([`crate::f16`]). The fragment shader skips the untouched interior
///   outside the shadow's reach.
/// - **Mirrored inset pair ([`flags::QUAD_INSET_MIRROR`] on variant 2):**
///   one record draws two inset shadows of the same sigma and spread, the
///   first at `(dx, dy)` in `fill`, the second at `(-dx, -dy)` in `border`
///   over it, as two inset records in that order would (a neumorphic key's
///   lift and shade). The fragment composes them before the one blend, so
///   it matches the two blends to their 8-bit rounding. At a pixel a clip
///   edge covers in part (coverage `k`), it is not the two records' result:
///   the pair scales its composite by `k` once, where each record takes
///   `k`, and the two differ by `k (1 - k) a2 (s1 - dst a1)` (`s1` and `a1`
///   the first shadow's premultiplied colour and alpha, `a2` the second's
///   alpha). The pair's is the exact coverage of the two drawn as a group.
///
/// Reserved meaning, drawn by no renderer yet:
/// - **Variant 3, the arc:** reserved for arcs (rings, gauges,
///   hold-to-actuate, reticles). Its encoding is not chosen yet.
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
    /// Variant 0 (rect): border width as `f32::to_bits` (`0` is no border;
    /// read via [`Self::border_width`]). The border is inset, so it never
    /// grows the quad's footprint.
    /// Variant 2 (inset shadow): offset `(dx, dy)` packed as two f16
    /// (`dx` low; read via [`Self::inset_offset`]).
    pub border_bits: u32,
    /// Rect variant: 0, or a gradient's end colour word under
    /// [`flags::QUAD_GRADIENT`].
    /// Shadow and inset shadow variants: sigma (low) and spread as f16.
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
    assert!(offset_of!(QuadRec, border_bits) == 32);
    assert!(offset_of!(QuadRec, aux) == 36);
    assert!(offset_of!(QuadRec, row) == 40);
    assert!(offset_of!(QuadRec, flags) == 44);
};

/// What a quad draws, in its flag bits 8-9.
///
/// Value 3 is reserved for the arc. [`QuadRec::variant`] reads it as `None`
/// until a renderer draws it.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuadVariant {
    /// A rounded rect with a solid or gradient fill and an optional border.
    Rect = 0,
    /// An analytically blurred outer shadow box: `aux` holds sigma and spread.
    Shadow = 1,
    /// An inset shadow clipped inside the rounded rect: `border_bits` holds
    /// `(dx, dy)` as two f16 and `aux` holds `(sigma, spread)` as two f16.
    InsetShadow = 2,
}

/// Encode a CSS linear-gradient angle in degrees (`0` up, clockwise) into the
/// 10-bit `0..1024` turn representation.
///
/// Matches [`flags::QUAD_GRADIENT_ANGLE_MASK`]. Non-finite values encode as
/// `0`. A `const` ([`GradientAngle::deg`]) encodes at compile time.
pub const fn encode_gradient_angle(angle_deg: f32) -> u16 {
    if !angle_deg.is_finite() {
        return 0;
    }
    // `rem_euclid(360.0)`, which is not a `const fn`, as std computes it.
    let r = angle_deg % 360.0;
    let norm = if r < 0.0 { r + 360.0 } else { r };
    ((norm * (1024.0 / 360.0)).round() as u32 & 0x3FF) as u16
}

/// A CSS linear-gradient angle as a quad record stores it: `n / 1024` of a
/// full turn, `0` up, clockwise ([`flags::QUAD_GRADIENT_ANGLE_MASK`]).
///
/// Encoding degrees takes a float remainder and a round; a `const` built
/// with [`Self::deg`] does it at compile time, so a static look's records
/// take the bits as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GradientAngle(u16);

impl GradientAngle {
    /// `degrees` encoded ([`encode_gradient_angle`]): `0` up, clockwise,
    /// rounded to the nearest 1024th of a turn; non-finite is `0`.
    pub const fn deg(degrees: f32) -> Self {
        Self(encode_gradient_angle(degrees))
    }

    /// `n / 1024` of a full turn (its low 10 bits).
    pub const fn from_turn(n: u16) -> Self {
        Self(n & 0x3FF)
    }

    /// Its 1024ths of a full turn, `0..1024`.
    pub const fn turn(self) -> u16 {
        self.0
    }

    /// Its angle in degrees, as the record stores it.
    pub fn degrees(self) -> f32 {
        f32::from(self.0) * (360.0 / 1024.0)
    }
}

/// A quad's corner radii as its record stores them.
///
/// Four f16: top-left and top-right in word 0, bottom-right and
/// bottom-left in word 1, the first of each pair in the low half.
///
/// Packing four radii takes four software f16 conversions; a `const`
/// built with [`Self::new`] or [`Self::from_corners`] does it at compile
/// time, so a static look's records take the words as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct QuadRadii([u32; 2]);

impl QuadRadii {
    /// Square corners.
    pub const ZERO: Self = Self([0, 0]);

    /// Radii top-left, top-right, bottom-right and bottom-left.
    pub const fn new([tl, tr, br, bl]: [f32; 4]) -> Self {
        Self([f16::pack2(tl, tr), f16::pack2(br, bl)])
    }

    /// `radii`, packed.
    pub const fn from_corners(radii: CornerRadii) -> Self {
        Self::new([
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ])
    }

    /// The two words, as [`QuadRec::radii`] holds them.
    pub const fn words(self) -> [u32; 2] {
        self.0
    }

    /// The radii as f32: tl, tr, br, bl.
    pub const fn to_f32(self) -> [f32; 4] {
        let (tl, tr) = f16::unpack2(self.0[0]);
        let (br, bl) = f16::unpack2(self.0[1]);
        [tl, tr, br, bl]
    }

    /// Keep the corners whose flag is `true` and zero the rest without
    /// repacking (two bitwise ANDs).
    #[must_use]
    #[allow(clippy::fn_params_excessive_bools)]
    pub const fn keep(self, tl: bool, tr: bool, br: bool, bl: bool) -> Self {
        let m0 = (if tl { 0x0000_FFFF } else { 0 }) | (if tr { 0xFFFF_0000 } else { 0 });
        let m1 = (if br { 0x0000_FFFF } else { 0 }) | (if bl { 0xFFFF_0000 } else { 0 });
        Self([self.0[0] & m0, self.0[1] & m1])
    }
}

impl From<CornerRadii> for QuadRadii {
    fn from(radii: CornerRadii) -> Self {
        Self::from_corners(radii)
    }
}

/// A shadow's geometry as a quad record stores it, normalised once.
///
/// It holds its offset (as f32, for an outer shadow's moved rect, and as
/// two f16, for an inset one's `border_bits`), and its sigma and spread as
/// two f16 (`aux`). A sigma not above 0 (NaN included) is 0, and -0 is 0,
/// so equal shadows give equal bits.
///
/// Packing takes four software f16 conversions; a `const` built with
/// [`Self::new`] does them at compile time, so a static look's shadow
/// records take the words as they are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowShape {
    offset: [f32; 2],
    sigma: f32,
    spread: f32,
    offset_bits: u32,
    mirror_bits: u32,
    aux: u32,
}

/// `v`, with -0 as +0.
const fn plus_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

impl ShadowShape {
    /// A shadow moved by `offset` (x, y), blurred by `sigma` and grown by
    /// `spread` (shrunk when negative), in the record's units.
    pub const fn new(offset: [f32; 2], sigma: f32, spread: f32) -> Self {
        let [dx, dy] = [plus_zero(offset[0]), plus_zero(offset[1])];
        // A select, not `max`: -0 and NaN record +0's bits too.
        let blur = if sigma > 0.0 { sigma } else { 0.0 };
        Self {
            offset,
            sigma,
            spread,
            offset_bits: f16::pack2(dx, dy),
            mirror_bits: f16::pack2(plus_zero(-dx), plus_zero(-dy)),
            aux: f16::pack2(blur, plus_zero(spread)),
        }
    }

    /// Its offset, as given.
    pub const fn offset(&self) -> [f32; 2] {
        self.offset
    }

    /// Its sigma, as given.
    pub const fn sigma(&self) -> f32 {
        self.sigma
    }

    /// Its spread, as given.
    pub const fn spread(&self) -> f32 {
        self.spread
    }

    /// Whether `other` is this shadow mirrored, to the record's bits: the
    /// same sigma and spread at the negated offset. An inset shadow and its
    /// mirror draw as one record ([`QuadRec::inset_shadow_pair_of`]).
    pub const fn mirrors(&self, other: &Self) -> bool {
        // Our offset negated is its offset, and the blur is the same.
        let negated = self.mirror_bits;
        negated == other.offset_bits && self.aux == other.aux
    }

    /// Whether `other` has the same geometry as this shadow, to the record's
    /// packed bits (offset, sigma and spread).
    #[must_use]
    pub const fn same(&self, other: &Self) -> bool {
        self.offset_bits == other.offset_bits && self.aux == other.aux
    }
}

impl QuadRec {
    /// A filled rect with square corners and no border, drawn with `row`.
    pub const fn new(rect: [f32; 4], fill: Paint, row: RowIndex) -> Self {
        // A copy of an all-zero record with the four fields that vary set
        // after: the same bytes as a field-by-field literal, but the pinned
        // toolchain's LLVM then stores the zero words through the zero
        // register. From the literal it pairs the zero `u32`s (`radii`, and
        // `border` with `border_bits`) into two vector stores of one zero
        // register, which it makes again after each call: one instruction
        // more on every quad `PaintCx::fill_rect` records (core/paint_equal,
        // +1.07 %). Nothing in the language holds this; the core/paint_equal
        // timing row notices if a compiler change undoes it.
        const BLANK: QuadRec = QuadRec {
            rect: [0.0; 4],
            radii: [0, 0],
            fill: Paint32::palette(0, 0),
            border: Paint32::palette(0, 0),
            border_bits: 0,
            aux: 0,
            row: 0,
            flags: 0,
        };
        let mut quad = BLANK;
        quad.rect = rect;
        quad.fill = fill.word();
        quad.row = row.get();
        quad.flags = fill.apply_flag(0, 0);
        quad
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

    /// An outer shadow box over `rect`, blurred by `sigma` and grown by
    /// `spread` (local units, or device px under `PIXEL_FIXED`).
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

    /// An inset shadow clipped inside `rect`, shifted by `offset` (`[dx, dy]`),
    /// blurred by `sigma` (`0.0` draws a crisp directional bevel catchlight),
    /// and thickened inward by `spread` (local units, or device px under
    /// `PIXEL_FIXED`).
    pub const fn inset_shadow(
        rect: [f32; 4],
        color: Paint,
        offset: [f32; 2],
        sigma: f32,
        spread: f32,
        row: RowIndex,
    ) -> Self {
        let mut quad = Self::new(rect, color, row);
        quad.border_bits = f16::pack2(offset[0], offset[1]);
        quad.aux = f16::pack2(sigma, spread);
        quad.flags |= (QuadVariant::InsetShadow as u32) << flags::QUAD_VARIANT_SHIFT;
        quad
    }

    /// An outer shadow box over `rect` (already moved by `shape`'s offset)
    /// of `shape`'s sigma and spread, packed: no conversion.
    pub const fn shadow_of(
        rect: [f32; 4],
        color: Paint,
        shape: &ShadowShape,
        row: RowIndex,
    ) -> Self {
        let mut quad = Self::new(rect, color, row);
        quad.aux = shape.aux;
        quad.flags |= (QuadVariant::Shadow as u32) << flags::QUAD_VARIANT_SHIFT;
        quad
    }

    /// An inset shadow clipped inside `rect` of `shape`'s offset, sigma and
    /// spread, packed: no conversion.
    pub const fn inset_shadow_of(
        rect: [f32; 4],
        color: Paint,
        shape: &ShadowShape,
        row: RowIndex,
    ) -> Self {
        let mut quad = Self::new(rect, color, row);
        quad.border_bits = shape.offset_bits;
        quad.aux = shape.aux;
        quad.flags |= (QuadVariant::InsetShadow as u32) << flags::QUAD_VARIANT_SHIFT;
        quad
    }

    /// [`Self::inset_shadow_pair`] of `shape`, packed: no conversion.
    pub const fn inset_shadow_pair_of(
        rect: [f32; 4],
        color: Paint,
        mirror: Paint,
        shape: &ShadowShape,
        row: RowIndex,
    ) -> Self {
        Self::inset_shadow_of(rect, color, shape, row).with_mirror(mirror)
    }

    /// A mirrored inset pair clipped inside `rect`: [`Self::inset_shadow`]'s
    /// shadow in `color` at `offset`, and over it a second one in `mirror`
    /// at `-offset` with the same `sigma` and `spread`: what the two
    /// records would draw, in one.
    pub const fn inset_shadow_pair(
        rect: [f32; 4],
        color: Paint,
        mirror: Paint,
        offset: [f32; 2],
        sigma: f32,
        spread: f32,
        row: RowIndex,
    ) -> Self {
        Self::inset_shadow(rect, color, offset, sigma, spread, row).with_mirror(mirror)
    }

    /// The same inset shadow drawn as a mirrored pair, the second shadow in
    /// `mirror`. Any other variant is returned unchanged (debug builds
    /// assert).
    const fn with_mirror(mut self, mirror: Paint) -> Self {
        let inset = (QuadVariant::InsetShadow as u32) << flags::QUAD_VARIANT_SHIFT;
        debug_assert!(
            self.flags & flags::QUAD_VARIANT_MASK == inset,
            "a mirror on a record that is not an inset shadow"
        );
        if self.flags & flags::QUAD_VARIANT_MASK != inset {
            return self;
        }
        self.border = mirror.word();
        self.flags = mirror.apply_flag(self.flags, 1) | flags::QUAD_INSET_MIRROR;
        self
    }

    /// The same quad with corner radii top-left, top-right, bottom-right
    /// and bottom-left.
    pub const fn with_radii(self, radii: [f32; 4]) -> Self {
        self.with_quad_radii(QuadRadii::new(radii))
    }

    /// The same quad with `kui_types::CornerRadii`.
    pub const fn with_corner_radii(self, radii: CornerRadii) -> Self {
        self.with_quad_radii(QuadRadii::from_corners(radii))
    }

    /// The same quad with radii already packed: no conversion.
    pub const fn with_quad_radii(mut self, radii: QuadRadii) -> Self {
        self.radii = radii.words();
        self
    }

    /// The same quad filled with `color`.
    pub const fn with_fill(mut self, color: Paint) -> Self {
        self.fill = color.word();
        self.flags = color.apply_flag(self.flags, 0);
        self
    }

    /// The same variant-0 rect with an inset border of `width` in `color`.
    /// Any other variant is returned unchanged: its `border` and
    /// `border_bits` words hold its own fields (debug builds assert).
    pub const fn with_border(mut self, color: Paint, width: f32) -> Self {
        debug_assert!(
            self.flags & flags::QUAD_VARIANT_MASK == 0,
            "with_border on a shadow record"
        );
        if self.flags & flags::QUAD_VARIANT_MASK != 0 {
            return self;
        }
        self.border = color.word();
        self.border_bits = width.to_bits();
        self.flags = color.apply_flag(self.flags, 1);
        self
    }

    /// The same variant-0 rect filled with a CSS linear gradient from its
    /// `fill` colour to `end` at `angle_1024 / 1024` of a full turn
    /// (`0` points up, clockwise). Any other variant is returned unchanged:
    /// its `aux` holds its sigma and spread (debug builds assert).
    pub const fn with_gradient_turn(mut self, end: Paint, angle_1024: u16) -> Self {
        debug_assert!(
            self.flags & flags::QUAD_VARIANT_MASK == 0,
            "with_gradient_turn on a shadow record"
        );
        if self.flags & flags::QUAD_VARIANT_MASK != 0 {
            return self;
        }
        self.aux = end.word().bits();
        let angle_bits = ((angle_1024 as u32) & 0x3FF) << flags::QUAD_GRADIENT_ANGLE_SHIFT;
        let cleared = self.flags & !(flags::QUAD_AUX_LITERAL | flags::QUAD_GRADIENT_ANGLE_MASK);
        let lit = if end.is_literal() {
            flags::QUAD_AUX_LITERAL
        } else {
            0
        };
        self.flags = cleared | flags::QUAD_GRADIENT | lit | angle_bits;
        self
    }

    /// The same variant-0 rect filled with a CSS linear gradient from its
    /// `fill` colour to `end` at `angle_deg` degrees (`0` points up,
    /// clockwise).
    pub const fn with_gradient(self, end: Paint, angle_deg: f32) -> Self {
        self.with_gradient_turn(end, encode_gradient_angle(angle_deg))
    }

    /// [`Self::with_gradient`] at an angle already encoded: no conversion.
    pub const fn with_gradient_angle(self, end: Paint, angle: GradientAngle) -> Self {
        self.with_gradient_turn(end, angle.turn())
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

    /// The border width decoded from `border_bits` (meaningful for
    /// [`QuadVariant::Rect`]).
    pub const fn border_width(&self) -> f32 {
        f32::from_bits(self.border_bits)
    }

    /// The inset shadow's `(dx, dy)` offset unpacked from `border_bits`
    /// (meaningful for [`QuadVariant::InsetShadow`]).
    pub const fn inset_offset(&self) -> [f32; 2] {
        [
            f16::to_f32(self.border_bits as u16),
            f16::to_f32((self.border_bits >> 16) as u16),
        ]
    }

    /// The shadow's `(sigma, spread)` unpacked from `aux` (meaningful for
    /// [`QuadVariant::Shadow`] and [`QuadVariant::InsetShadow`]).
    pub const fn shadow_params(&self) -> (f32, f32) {
        f16::unpack2(self.aux)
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

    /// Whether this record is a variant-0 rect with a linear gradient fill.
    pub const fn is_gradient(&self) -> bool {
        (self.flags & flags::QUAD_VARIANT_MASK) == 0 && (self.flags & flags::QUAD_GRADIENT) != 0
    }

    /// The gradient's end colour as paint chose it (`None` when not a
    /// gradient or for a malformed palette word).
    pub const fn gradient_end_paint(&self) -> Option<Paint> {
        if !self.is_gradient() {
            return None;
        }
        Paint32::from_bits(self.aux).decode(self.flags & flags::QUAD_AUX_LITERAL != 0)
    }

    /// Whether this record is a mirrored inset pair
    /// ([`Self::inset_shadow_pair`]).
    pub const fn is_inset_pair(&self) -> bool {
        (self.flags & flags::QUAD_VARIANT_MASK)
            == (QuadVariant::InsetShadow as u32) << flags::QUAD_VARIANT_SHIFT
            && (self.flags & flags::QUAD_INSET_MIRROR) != 0
    }

    /// The mirrored inset shadow's colour as paint chose it (`None` when
    /// not a mirrored pair or for a malformed palette word).
    pub const fn mirror_paint(&self) -> Option<Paint> {
        if !self.is_inset_pair() {
            return None;
        }
        self.border_paint()
    }

    /// The gradient's angle in 1024ths of a full turn (`0..1024`).
    pub const fn gradient_angle_turn(&self) -> u16 {
        ((self.flags & flags::QUAD_GRADIENT_ANGLE_MASK) >> flags::QUAD_GRADIENT_ANGLE_SHIFT) as u16
    }

    /// The gradient's angle in radians (CSS convention: `0` up, clockwise).
    pub fn gradient_angle_rad(&self) -> f32 {
        f32::from(self.gradient_angle_turn()) * (std::f32::consts::TAU / 1024.0)
    }

    /// The corner radii as f32: tl, tr, br, bl.
    pub const fn radii_f32(&self) -> [f32; 4] {
        QuadRadii(self.radii).to_f32()
    }

    /// The variant, or `None` for a reserved value.
    pub const fn variant(&self) -> Option<QuadVariant> {
        match (self.flags & flags::QUAD_VARIANT_MASK) >> flags::QUAD_VARIANT_SHIFT {
            0 => Some(QuadVariant::Rect),
            1 => Some(QuadVariant::Shadow),
            2 => Some(QuadVariant::InsetShadow),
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
        assert_eq!(quad.border_width(), 2.0);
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

    /// [`QuadRec::new`] copies a blank record and sets four fields (for its
    /// codegen); its bytes are the field-by-field literal's, at run time
    /// and in a `const`. A literal one word apart is told apart.
    #[test]
    fn new_writes_the_literal_bytes() {
        let literal = |rect, fill: Paint, row: RowIndex| QuadRec {
            rect,
            radii: [0, 0],
            fill: fill.word(),
            border: Paint32::palette(0, 0),
            border_bits: 0,
            aux: 0,
            row: row.get(),
            flags: fill.apply_flag(0, 0),
        };
        let rects = [
            [0.0, 0.0, 10.0, 5.0],
            [-0.0, f32::NAN, f32::INFINITY, -3.5],
            [0.0; 4],
        ];
        let fills = [
            Paint::slot(0),
            Paint::slot(9),
            Paint::Literal(Color::RED),
            Paint::Literal(Color::TRANSPARENT),
        ];
        let mut cases = 0;
        for rect in rects {
            for fill in fills {
                for row in [RowIndex::ZERO, RowIndex::test(4)] {
                    assert_eq!(
                        bytemuck::bytes_of(&QuadRec::new(rect, fill, row)),
                        bytemuck::bytes_of(&literal(rect, fill, row)),
                        "{rect:?} {fill:?} {row:?}"
                    );
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 24);
        const AT_COMPILE: QuadRec =
            QuadRec::new([1.0, 2.0, 3.0, 4.0], Paint::slot(3), RowIndex::ZERO);
        let at_run = literal([1.0, 2.0, 3.0, 4.0], Paint::slot(3), RowIndex::ZERO);
        assert_eq!(bytemuck::bytes_of(&AT_COMPILE), bytemuck::bytes_of(&at_run));
        let apart = QuadRec { aux: 1, ..at_run };
        assert_ne!(bytemuck::bytes_of(&AT_COMPILE), bytemuck::bytes_of(&apart));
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
        assert_eq!(quad.shadow_params(), (6.0, -2.0));
        assert_eq!(
            QuadRec {
                flags: 3 << 8,
                ..quad
            }
            .variant(),
            None
        );
    }

    #[test]
    fn inset_shadows_preserve_subnormal_and_nan_like_f16_bit_patterns() {
        // dy == 0 puts 0x0000 in the high half (exponent 0 as f32: subnormal).
        let horizontal = QuadRec::inset_shadow(
            [0.0, 0.0, 40.0, 20.0],
            Paint::slot(2),
            [1.0, 0.0],
            0.0,
            0.0,
            RowIndex::ZERO,
        );
        assert_eq!(horizontal.variant(), Some(QuadVariant::InsetShadow));
        assert_eq!(horizontal.border_bits, 0x0000_3c00);
        assert_eq!(horizontal.inset_offset(), [1.0, 0.0]);
        assert_eq!(horizontal.shadow_params(), (0.0, 0.0));
        assert!(
            f32::from_bits(horizontal.border_bits).is_subnormal(),
            "control: raw bits form an f32 subnormal that f32 FTZ would corrupt"
        );
        assert_eq!(horizontal, horizontal);

        // Positive/negative offsets and spread, including a bit pattern
        // (dy = f16 0x7F80 -> f32 exponent 0xFF with non-zero mantissa 0x3C00)
        // that would be an f32 NaN (breaking PartialEq if stored as f32).
        let nan_pattern = QuadRec::inset_shadow(
            [0.0, 0.0, 40.0, 20.0],
            Paint::slot(3),
            [1.0, f32::from_bits(0x7FF0_0000)],
            4.0,
            -1.0,
            RowIndex::ZERO,
        );
        assert!(
            f32::from_bits(nan_pattern.border_bits).is_nan(),
            "control: raw bits form an f32 NaN"
        );
        assert_eq!(
            nan_pattern, nan_pattern,
            "u32 border_bits preserves PartialEq for every packed f16 pair"
        );
        let typical = QuadRec::inset_shadow(
            [0.0, 0.0, 64.0, 32.0],
            Paint::slot(4),
            [5.0, -3.5],
            6.5,
            1.5,
            RowIndex::ZERO,
        );
        assert_eq!(typical.inset_offset(), [5.0, -3.5]);
        assert_eq!(typical.shadow_params(), (6.5, 1.5));
    }

    #[test]
    fn shadow_shapes_pack_as_the_f32_constructors_do() {
        const LIFT: ShadowShape = ShadowShape::new([1.5, 1.5], 1.5, 0.0);
        const SHADE: ShadowShape = ShadowShape::new([-1.5, -1.5], 1.5, 0.0);
        let rect = [0.0, 0.0, 40.0, 20.0];
        assert_eq!(
            QuadRec::inset_shadow_of(rect, Paint::slot(2), &LIFT, RowIndex::ZERO),
            QuadRec::inset_shadow(rect, Paint::slot(2), [1.5, 1.5], 1.5, 0.0, RowIndex::ZERO)
        );
        assert_eq!(
            QuadRec::shadow_of(rect, Paint::slot(2), &SHADE, RowIndex::ZERO),
            QuadRec::shadow(rect, Paint::slot(2), 1.5, 0.0, RowIndex::ZERO)
        );
        assert_eq!(
            QuadRec::inset_shadow_pair_of(
                rect,
                Paint::slot(2),
                Paint::slot(3),
                &LIFT,
                RowIndex::ZERO
            ),
            QuadRec::inset_shadow_pair(
                rect,
                Paint::slot(2),
                Paint::slot(3),
                [1.5, 1.5],
                1.5,
                0.0,
                RowIndex::ZERO
            )
        );
        assert!(LIFT.mirrors(&SHADE) && SHADE.mirrors(&LIFT));
        assert!(!LIFT.mirrors(&LIFT));
        // A zero component mirrors itself, whatever its sign.
        let down = ShadowShape::new([0.0, 1.0], 0.0, 0.0);
        assert!(down.mirrors(&ShadowShape::new([-0.0, -1.0], -1.0, -0.0)));
        // Sigma, spread or offset off by anything: two records.
        assert!(!LIFT.mirrors(&ShadowShape::new([-1.5, -1.5], 2.0, 0.0)));
        assert!(!LIFT.mirrors(&ShadowShape::new([-1.5, -1.5], 1.5, 0.5)));
        assert!(!LIFT.mirrors(&ShadowShape::new([-1.5, -1.0], 1.5, 0.0)));
        // NaN sigma is a hard edge: 0's bits, as the verbs record it.
        let nan = ShadowShape::new([-0.0, 1.0], f32::NAN, -0.0);
        assert_eq!(nan.aux, f16::pack2(0.0, 0.0));
        assert_eq!(nan.offset_bits, f16::pack2(0.0, 1.0));
        assert_eq!(nan.offset(), [-0.0, 1.0]);
        assert!(nan.sigma().is_nan());
    }

    #[test]
    fn packed_radii_are_the_records_words() {
        const KEY: QuadRadii = QuadRadii::new([13.0, 13.0, 6.5, 0.0]);
        let quad = QuadRec::new([0.0; 4], Paint::slot(1), RowIndex::ZERO);
        assert_eq!(
            quad.with_quad_radii(KEY),
            quad.with_radii([13.0, 13.0, 6.5, 0.0])
        );
        assert_eq!(KEY.to_f32(), [13.0, 13.0, 6.5, 0.0]);
        assert_eq!(
            QuadRadii::from(CornerRadii::all(2.0)),
            QuadRadii::new([2.0; 4])
        );
        assert_eq!(QuadRadii::ZERO.words(), [0, 0]);
    }

    #[test]
    fn inset_pairs_carry_the_mirror_colour_in_word_1() {
        let single = QuadRec::inset_shadow(
            [0.0, 0.0, 40.0, 20.0],
            Paint::slot(2),
            [1.5, 1.5],
            1.5,
            0.0,
            RowIndex::ZERO,
        );
        let pair = QuadRec::inset_shadow_pair(
            [0.0, 0.0, 40.0, 20.0],
            Paint::slot(2),
            Paint::Literal(Color::rgba(0, 0, 0, 90)),
            [1.5, 1.5],
            1.5,
            0.0,
            RowIndex::ZERO,
        );
        assert!(!single.is_inset_pair());
        assert_eq!(single.mirror_paint(), None);
        assert!(pair.is_inset_pair());
        assert_eq!(pair.variant(), Some(QuadVariant::InsetShadow));
        assert_eq!(pair.fill_paint(), Some(Paint::slot(2)));
        assert_eq!(
            pair.mirror_paint(),
            Some(Paint::Literal(Color::rgba(0, 0, 0, 90)))
        );
        assert_eq!(pair.flags() & flags::LIT1, flags::LIT1);
        // The pair keeps the single record's geometry words.
        assert_eq!(pair.border_bits, single.border_bits);
        assert_eq!(pair.aux, single.aux);
        assert_eq!(pair.radii, single.radii);
        assert_eq!(
            pair.flags() & !(flags::LIT1 | flags::QUAD_INSET_MIRROR),
            single.flags()
        );
        // The mirror bit means nothing on a rect.
        let rect = QuadRec::new([0.0; 4], Paint::slot(1), RowIndex::ZERO);
        assert!(
            !QuadRec {
                flags: rect.flags | flags::QUAD_INSET_MIRROR,
                ..rect
            }
            .is_inset_pair()
        );
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn rect_setters_leave_shadow_words_alone() {
        let inset = QuadRec::inset_shadow(
            [0.0, 0.0, 40.0, 20.0],
            Paint::slot(2),
            [1.5, -1.5],
            1.5,
            0.5,
            RowIndex::ZERO,
        );
        assert_eq!(inset.with_border(Paint::slot(3), 2.0), inset);
        assert_eq!(inset.with_gradient_turn(Paint::slot(3), 100), inset);
        let shadow = QuadRec::shadow([0.0; 4], Paint::slot(1), 6.0, -2.0, RowIndex::ZERO);
        assert_eq!(shadow.with_gradient(Paint::slot(3), 90.0), shadow);
        assert_eq!(shadow.with_border(Paint::slot(3), 1.0), shadow);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "with_border on a shadow record")]
    fn with_border_on_an_inset_shadow_asserts() {
        let inset = QuadRec::inset_shadow(
            [0.0, 0.0, 40.0, 20.0],
            Paint::slot(2),
            [1.5, -1.5],
            1.5,
            0.5,
            RowIndex::ZERO,
        );
        let _ = inset.with_border(Paint::slot(3), 2.0);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "with_gradient_turn on a shadow record")]
    fn with_gradient_on_a_shadow_asserts() {
        let shadow = QuadRec::shadow([0.0; 4], Paint::slot(1), 6.0, -2.0, RowIndex::ZERO);
        let _ = shadow.with_gradient(Paint::slot(3), 90.0);
    }

    #[test]
    fn gradients_encode_end_paint_literal_bit_and_10bit_css_angles() {
        let palette = QuadRec::new([0.0, 0.0, 100.0, 40.0], Paint::slot(1), RowIndex::ZERO)
            .with_gradient(Paint::slot(2), 180.0);
        assert!(palette.is_gradient());
        assert_eq!(palette.variant(), Some(QuadVariant::Rect));
        assert_eq!(palette.fill_paint(), Some(Paint::slot(1)));
        assert_eq!(palette.gradient_end_paint(), Some(Paint::slot(2)));
        assert_eq!(palette.flags() & flags::QUAD_AUX_LITERAL, 0);
        assert_eq!(palette.gradient_angle_turn(), 512);

        let lit = palette.with_gradient(Paint::Literal(Color::rgb(10, 20, 30)), 135.0);
        assert_eq!(
            lit.gradient_end_paint(),
            Some(Paint::Literal(Color::rgb(10, 20, 30)))
        );
        assert_ne!(lit.flags() & flags::QUAD_AUX_LITERAL, 0);
        assert_eq!(lit.gradient_angle_turn(), 384);

        // Overwriting a literal end colour with a palette slot clears QUAD_AUX_LITERAL.
        let back = lit.with_gradient(Paint::slot(7), 45.0);
        assert_eq!(back.flags() & flags::QUAD_AUX_LITERAL, 0);
        assert_eq!(back.gradient_end_paint(), Some(Paint::slot(7)));
        assert_eq!(back.gradient_angle_turn(), 128);

        // Exact cardinal/diagonal CSS angles and wrapping.
        for (deg, want) in [
            (0.0, 0),
            (45.0, 128),
            (90.0, 256),
            (135.0, 384),
            (180.0, 512),
            (270.0, 768),
            (360.0, 0),
            (-90.0, 768),
            (f32::NAN, 0),
        ] {
            assert_eq!(encode_gradient_angle(deg), want, "{deg} deg");
        }

        // The const encoding is the old `rem_euclid` + `round` one, bit for
        // bit, over a sweep of angles (negative, past a turn, fractional).
        for i in -4000..4000 {
            let deg = i as f32 * 0.37 + 0.011;
            let old = (deg.rem_euclid(360.0) * (1024.0 / 360.0)).round() as u32 & 0x3FF;
            assert_eq!(u32::from(encode_gradient_angle(deg)), old, "{deg} deg");
        }
        const STEEP: GradientAngle = GradientAngle::deg(145.0);
        assert_eq!(STEEP.turn(), encode_gradient_angle(145.0));
        assert_eq!(
            palette.with_gradient_angle(Paint::slot(2), STEEP),
            palette.with_gradient(Paint::slot(2), 145.0)
        );
        assert_eq!(GradientAngle::from_turn(1024 + 7).turn(), 7);
        assert_eq!(GradientAngle::deg(90.0).degrees(), 90.0);

        // Plain rect is not a gradient.
        let plain = QuadRec::new([0.0; 4], Paint::slot(1), RowIndex::ZERO);
        assert!(!plain.is_gradient());
        assert_eq!(plain.gradient_end_paint(), None);
    }

    #[test]
    fn quad_radii_keep_matches_zeroed_corners_for_every_mask() {
        for corners in [
            CornerRadii {
                top_left: 12.0,
                top_right: 12.0,
                bottom_right: 12.0,
                bottom_left: 12.0,
            },
            CornerRadii {
                top_left: 2.5,
                top_right: 5.25,
                bottom_right: 8.75,
                bottom_left: 13.0,
            },
            CornerRadii {
                top_left: 0.0,
                top_right: 13.0,
                bottom_right: 0.5,
                bottom_left: 0.0,
            },
        ] {
            let packed = QuadRadii::from_corners(corners);
            for mask in 0u8..16 {
                let (tl, tr, br, bl) = (
                    (mask & 1) != 0,
                    (mask & 2) != 0,
                    (mask & 4) != 0,
                    (mask & 8) != 0,
                );
                let zeroed = CornerRadii {
                    top_left: if tl { corners.top_left } else { 0.0 },
                    top_right: if tr { corners.top_right } else { 0.0 },
                    bottom_right: if br { corners.bottom_right } else { 0.0 },
                    bottom_left: if bl { corners.bottom_left } else { 0.0 },
                };
                assert_eq!(
                    packed.keep(tl, tr, br, bl),
                    QuadRadii::from_corners(zeroed),
                    "corners={corners:?} mask={mask:#06b}"
                );
            }
        }
    }

    #[test]
    fn shadow_shape_same_compares_packed_geometry() {
        let a = ShadowShape::new([2.0, -3.5], 4.0, -1.0);
        let b = ShadowShape::new([2.0, -3.5], 4.0, -1.0);
        let neg_zero = ShadowShape::new([-0.0, 0.0], -1.0, -0.0);
        let pos_zero = ShadowShape::new([0.0, 0.0], 0.0, 0.0);
        let diff_off = ShadowShape::new([-2.0, -3.5], 4.0, -1.0);
        let diff_sigma = ShadowShape::new([2.0, -3.5], 4.5, -1.0);
        let diff_spread = ShadowShape::new([2.0, -3.5], 4.0, 0.0);
        assert!(a.same(&b));
        assert!(neg_zero.same(&pos_zero));
        assert!(!a.same(&diff_off));
        assert!(!a.same(&diff_sigma));
        assert!(!a.same(&diff_spread));
    }
}
