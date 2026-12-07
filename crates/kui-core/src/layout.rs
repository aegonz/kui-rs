//! Layout's units: [`Size`] and [`Constraints`], on the device grid.
//!
//! A window lays out in logical units (points). Constraints go down,
//! sizes come up (`phase::Body::measure`), and each parent places its
//! children (`phase::Body::place`). The runner rounds every constraint
//! bound, committed size and offset to whole device pixels with [`snap`]:
//! `(v · s).round() / s`, with an infinite bound kept. Hit tests and
//! records therefore see the same rects, and two paths to one size give
//! the same bits, so the size cutoff and the layout cache hold exactly.
//!
//! The rounding is monotone, keeps `min <= max` and infinity, and is
//! idempotent in `f32`. At a fractional scale (1.5) a whole logical
//! coordinate is not a whole device pixel: 1 rounds to 4/3.
//!
//! **The containers** are bodies written here, with no dependency:
//! [`Flex`] (a row or a column, with flex factors, main and cross
//! alignment, baselines among them, and a gap), [`Grid`] (fixed, fraction
//! and auto columns, the auto ones sized by dry queries), [`Stack`],
//! [`Padding`], [`SizedBox`] and [`AlignBox`].
//! Each commits every child once a run, and places from its own size and
//! its children's committed sizes, never from what its measure kept.
//! Space they split (flex shares, the free space of an alignment) is split
//! in whole device pixels, largest remainder first, so
//! adjacent children share an edge exactly. A child tells its container
//! its flex factor through its [`ParentData`]
//! (`BuildCx::set_parent_data`).
//!
//! Alignments and insets are kui-types' [`Align`], [`Align2`] and
//! [`EdgeInsets`], plain values in logical units; the containers apply
//! them on the device grid: an aligned child starts on a whole device
//! pixel ([`Align::Center`] puts the odd pixel before it), and each inset
//! is rounded to whole pixels first. [`device_px`] is that rounding, for a
//! widget that counts its own chrome as the containers do.

#![forbid(unsafe_code)]

#[cfg(not(all(test, loom)))]
mod boxes;
#[cfg(all(test, not(loom)))]
mod container_tests;
#[cfg(not(all(test, loom)))]
mod flex;
#[cfg(not(all(test, loom)))]
mod grid;
#[cfg(not(all(test, loom)))]
mod split;

#[cfg(not(all(test, loom)))]
pub use boxes::{AlignBox, Padding, SizedBox, Stack, StackFit};
#[cfg(not(all(test, loom)))]
pub use flex::{Axis, Cross, Flex, Main, MainSize};
#[cfg(not(all(test, loom)))]
pub use grid::{Grid, Track};
#[cfg(not(all(test, loom)))]
pub use split::device_px;
// Alignment on one axis and on both, and the space inside each edge, are
// kui-types' own, as `Size` is (w-design ruling 12's rule: one type a
// concept), so the core, the text engine, the renderer and the host share
// one of each.
pub use kui_types::{Align, Align2, EdgeInsets};

/// How a flex child takes its share of the free space.
#[repr(u8)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Fit {
    /// All of it: the child is committed under tight main constraints
    /// (Flutter's `Expanded`).
    #[default]
    Tight = 0,
    /// Up to it: the child may be smaller (Flutter's `Flexible`).
    Loose = 1,
}

/// One-axis self-alignment for a child inside a [`Flex`], [`Stack`], or grid.
///
/// Two values pack into one byte of [`SelfAlign`] (`x` in the low 4 bits,
/// `y` in the high 4 bits).
#[repr(u8)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AlignSelf {
    /// Inherit the container's alignment (`Cross` on [`Flex`], `align`/`fit` on [`Stack`]).
    #[default]
    Auto = 0,
    /// Pack to the start edge (left or top in LTR).
    Start = 1,
    /// Centre on the axis (the odd pixel before).
    Center = 2,
    /// Pack to the end edge (right or bottom in LTR).
    End = 3,
    /// Stretch to the line's cross size (CSS line stretch in [`Flex`];
    /// container extent in [`Stack`]).
    Stretch = 4,
    /// Align on the row's shared baseline (honoured only in a
    /// [`Cross::Baseline`] row; treated as [`Self::Start`] elsewhere).
    Baseline = 5,
}

impl AlignSelf {
    #[inline]
    const fn from_nibble(bits: u8) -> Self {
        match bits & 0x0F {
            1 => Self::Start,
            2 => Self::Center,
            3 => Self::End,
            4 => Self::Stretch,
            5 => Self::Baseline,
            _ => Self::Auto,
        }
    }
}

/// Per-child self-alignment on both axes (`x` and `y`, 4 bits each): 1 byte
/// inside [`ParentData`].
#[repr(transparent)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SelfAlign(u8);

const _: () = assert!(size_of::<SelfAlign>() == 1);

impl SelfAlign {
    /// Inherit the container's alignment on both axes.
    pub const AUTO: Self = Self(0);

    /// Whether both axes inherit the container's alignment (`x == Auto && y == Auto`).
    #[inline]
    #[must_use]
    pub const fn is_auto(self) -> bool {
        self.0 == 0
    }

    /// Pack `x` (horizontal) and `y` (vertical) alignments into one byte.
    #[inline]
    #[must_use]
    pub const fn new(x: AlignSelf, y: AlignSelf) -> Self {
        Self((x as u8) | ((y as u8) << 4))
    }

    /// The same alignment on both axes (used by single-axis `.align_self(..)`
    /// calls so a child does not need to know its parent's orientation).
    #[inline]
    #[must_use]
    pub const fn both(align: AlignSelf) -> Self {
        Self::new(align, align)
    }

    /// Horizontal (`x`) alignment.
    #[inline]
    #[must_use]
    pub const fn x(self) -> AlignSelf {
        AlignSelf::from_nibble(self.0)
    }

    /// Vertical (`y`) alignment.
    #[inline]
    #[must_use]
    pub const fn y(self) -> AlignSelf {
        AlignSelf::from_nibble(self.0 >> 4)
    }

    /// Replace the horizontal alignment, keeping `y`.
    #[inline]
    #[must_use]
    pub const fn with_x(self, x: AlignSelf) -> Self {
        Self((self.0 & 0xF0) | (x as u8))
    }

    /// Replace the vertical alignment, keeping `x`.
    #[inline]
    #[must_use]
    pub const fn with_y(self, y: AlignSelf) -> Self {
        Self((self.0 & 0x0F) | ((y as u8) << 4))
    }
}

impl From<AlignSelf> for SelfAlign {
    #[inline]
    fn from(align: AlignSelf) -> Self {
        Self::both(align)
    }
}

impl std::fmt::Debug for SelfAlign {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelfAlign")
            .field("x", &self.x())
            .field("y", &self.y())
            .finish()
    }
}

/// What a child tells the container it is placed in (Flutter's parent data):
/// 8 bytes, compared as one word.
///
/// A container reads only the fields it uses (`Flex` reads `flex`, `fit`, and
/// `align`; `Stack` reads `align`). Reserved fields (`shrink`, `col_span`,
/// `row_span`, `flags`) are parked for `F-430`. Set by
/// `BuildCx::set_parent_data`, `Kids::set_parent_data`,
/// `Lease::set_parent_data` or a reconcile's naming call
/// (`Kids::child_named`, the builder's); a change runs the parent's Measure
/// and Place. A new node has [`ParentData::NONE`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ParentData {
    /// The child's weight in its flex parent's free space; 0 for a child
    /// sized by itself.
    pub flex: u16,
    /// How a flex child takes its share.
    pub fit: Fit,
    /// Per-child self-alignment on both axes (`x` and `y`, 4 bits each).
    pub align: SelfAlign,
    /// Reserved for `F-430` flex shrink factor (`0`: rigid).
    pub shrink: u8,
    /// Reserved for `F-430` grid column span (`0` and `1`: one column).
    pub col_span: u8,
    /// Reserved for `F-430` grid row span (`0` and `1`: one row).
    pub row_span: u8,
    /// Reserved for `F-430` layout flags ([`Self::POSITIONED`], [`Self::BREAK`]).
    pub flags: u8,
}

const _: () = assert!(size_of::<ParentData>() == 8);

impl ParentData {
    /// Reserved flag for an out-of-flow positioned child in `Stack` (`F-430`).
    pub const POSITIONED: u8 = 1 << 0;
    /// Reserved flag to start a new row or wrap line (`F-430`).
    pub const BREAK: u8 = 1 << 1;

    /// No flex and container-default alignment: the child is sized by itself.
    pub const NONE: Self = Self {
        flex: 0,
        fit: Fit::Tight,
        align: SelfAlign::AUTO,
        shrink: 0,
        col_span: 0,
        row_span: 0,
        flags: 0,
    };

    /// A share of `weight`, taken whole ([`Fit::Tight`]).
    #[must_use]
    pub const fn flex(weight: u16) -> Self {
        Self {
            flex: weight,
            fit: Fit::Tight,
            ..Self::NONE
        }
    }

    /// A share of `weight`, taken up to ([`Fit::Loose`]).
    #[must_use]
    pub const fn loose(weight: u16) -> Self {
        Self {
            flex: weight,
            fit: Fit::Loose,
            ..Self::NONE
        }
    }

    /// Self-alignment `align` on both axes, with no flex factor.
    #[must_use]
    pub const fn align(align: SelfAlign) -> Self {
        Self {
            align,
            ..Self::NONE
        }
    }

    /// One-axis self-alignment `align` applied on both axes, with no flex factor.
    #[must_use]
    pub const fn align_self(align: AlignSelf) -> Self {
        Self::align(SelfAlign::both(align))
    }

    /// Set a tight flex factor `weight`, keeping all other fields.
    #[must_use]
    pub const fn with_flex(self, weight: u16) -> Self {
        Self {
            flex: weight,
            fit: Fit::Tight,
            ..self
        }
    }

    /// Set a loose flex factor `weight`, keeping all other fields.
    #[must_use]
    pub const fn with_loose(self, weight: u16) -> Self {
        Self {
            flex: weight,
            fit: Fit::Loose,
            ..self
        }
    }

    /// Set per-child two-axis self-alignment, keeping all other fields.
    #[must_use]
    pub const fn with_align(self, align: SelfAlign) -> Self {
        Self { align, ..self }
    }

    /// Set per-child single-axis self-alignment on both axes, keeping all other fields.
    #[must_use]
    pub const fn with_align_self(self, align: AlignSelf) -> Self {
        self.with_align(SelfAlign::both(align))
    }
}

/// A width and a height; in layout, in logical units. It is kui-types'
/// `Size`, the one the renderer and the host use too, so a size crosses
/// from the core to them with no conversion.
pub use kui_types::Size;

/// The sizes a parent allows a child: from `min` to `max` on each side.
/// `max` may be infinite (unbounded); `min` is finite and at most `max`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Constraints {
    /// The smallest size allowed.
    pub min: Size,
    /// The largest size allowed.
    pub max: Size,
}

impl Constraints {
    /// Any size at all.
    pub const UNBOUNDED: Self = Self::loose(Size::new(f32::INFINITY, f32::INFINITY));

    /// Exactly `size`.
    #[must_use]
    pub const fn tight(size: Size) -> Self {
        Self {
            min: size,
            max: size,
        }
    }

    /// Up to `max`.
    #[must_use]
    pub const fn loose(max: Size) -> Self {
        Self {
            min: Size::ZERO,
            max,
        }
    }

    /// These with no minimum.
    #[must_use]
    pub const fn loosen(self) -> Self {
        Self::loose(self.max)
    }

    /// Whether they allow one size alone: a child under them cannot change
    /// size, so a size change below it climbs no further.
    #[must_use]
    pub fn is_tight(self) -> bool {
        self.min == self.max
    }

    /// Whether `min` is finite and at most `max` on each side.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.min.is_finite()
            && self.min.width <= self.max.width
            && self.min.height <= self.max.height
    }

    /// `size` clamped to these, side by side.
    #[must_use]
    pub fn constrain(self, size: Size) -> Size {
        Size::new(
            size.width.min(self.max.width).max(self.min.width),
            size.height.min(self.max.height).max(self.min.height),
        )
    }

    /// Each bound rounded to the device grid of `scale` ([`snap`]).
    #[must_use]
    pub fn snap(self, scale: f32) -> Self {
        Self {
            min: snap_size(self.min, scale),
            max: snap_size(self.max, scale),
        }
    }
}

/// `value` rounded to the device grid of `scale`, in logical units:
/// `(value · scale).round() / scale`. An infinite value is kept, and so is
/// a NaN.
#[must_use]
pub fn snap(value: f32, scale: f32) -> f32 {
    if value.is_finite() {
        (value * scale).round() / scale
    } else {
        value
    }
}

/// `size` with each side rounded to the device grid of `scale` ([`snap`]).
#[must_use]
pub fn snap_size(size: Size, scale: f32) -> Size {
    Size::new(snap(size.width, scale), snap(size.height, scale))
}

/// `value` rounded up to the device grid of `scale`, in logical units.
///
/// It is the fewest whole device pixels that hold the value, so an inset
/// made to clear a rim still clears it on the grid (a clip box inside a
/// chassis). A product a hair over a whole pixel (float error, a
/// thousandth of one) stays on it. An infinite value is kept, and so is a
/// NaN; so is any value at a scale that is not finite and positive.
#[must_use]
pub fn snap_up(value: f32, scale: f32) -> f32 {
    if value.is_finite() && scale.is_finite() && scale > 0.0 {
        ((value * scale) - 1.0e-3).ceil() / scale
    } else {
        value
    }
}

/// The widest text width, in device pixels, [`text_px`] hands the text
/// engine: past it a width is no width.
pub const MAX_TEXT_PX: u32 = 1 << 20;

/// A maximum width of `width` logical units at `scale`, in the whole
/// device pixels text is shaped at.
///
/// Measure's text verbs and the paint that draws their shape
/// ([`crate::phase::PaintCx::text_width_px`]) ask the engine at the same
/// pixels, so they share one shape.
///
/// - `None` (no width) for a width that is not finite, and for one past
///   [`MAX_TEXT_PX`] device pixels;
/// - 0 for zero or below;
/// - a width on the grid ([`snap`]) gives its own pixel count;
/// - any other is floored, so a maximum never grows.
///
/// Multiplying back by the scale is not exact: at 1.75, 31 px is
/// `17.714285` units, whose product is `30.999998`, so a label that fits
/// would be cut.
#[inline]
#[must_use]
pub fn text_px(width: f32, scale: f32) -> Option<u32> {
    if !width.is_finite() {
        return None;
    }
    if width <= 0.0 {
        return Some(0);
    }
    let pixels = width * scale;
    if pixels > MAX_TEXT_PX as f32 {
        return None;
    }
    let whole = pixels.round();
    let pixels = if whole / scale == width {
        whole
    } else {
        pixels.floor()
    };
    // At most MAX_TEXT_PX and not negative: exact in u32.
    Some(pixels as u32)
}

/// The size a measure that returned `raw` under `c` commits on the grid
/// of `scale`: clamped to `c` and rounded.
///
/// A side that is NaN, or still infinite once clamped (an unbounded
/// measure under an unbounded constraint), takes `c.min`'s side.
#[must_use]
pub fn fit(raw: Size, c: Constraints, scale: f32) -> Size {
    let side = |value: f32, min: f32, max: f32| {
        let clamped = if value.is_nan() {
            min
        } else {
            value.min(max).max(min)
        };
        snap(if clamped.is_finite() { clamped } else { min }, scale)
    };
    Size::new(
        side(raw.width, c.min.width, c.max.width),
        side(raw.height, c.min.height, c.max.height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On the grid of each scale, every rounded value is a whole number of
    /// device pixels, rounding is idempotent, and infinity stays.
    #[test]
    fn values_round_to_whole_device_pixels() {
        for scale in [1.0_f32, 1.5, 2.0] {
            for k in -400..400 {
                let value = k as f32 * 0.37 + 0.011;
                let snapped = snap(value, scale);
                let pixels = snapped * scale;
                assert!(
                    (pixels - pixels.round()).abs() < 1e-3,
                    "{value} at {scale}: {snapped} is {pixels} px"
                );
                assert_eq!(snap(snapped, scale), snapped, "idempotent");
            }
            assert_eq!(snap(f32::INFINITY, scale), f32::INFINITY);
        }
        // A whole logical unit is not a whole device pixel at 1.5.
        assert_eq!(snap(1.0, 1.5), 4.0 / 3.0);
        // Up: 5 points at 1.25 is 6.25 pixels, so 7; 4.8 points is 6 pixels
        // and a hair, which stays 6; a whole pixel stays.
        assert_eq!((snap_up(5.0, 1.25) * 1.25).round(), 7.0);
        assert_eq!((snap_up(4.8, 1.25) * 1.25).round(), 6.0);
        assert_eq!(snap_up(3.0, 2.0), 3.0);
        assert_eq!(snap_up(f32::INFINITY, 2.0), f32::INFINITY);
        assert_eq!(snap_up(3.3, 0.0), 3.3, "no grid at scale 0");
        assert_eq!(snap(-0.2, 1.0), 0.0, "-0.0 equals 0.0");
    }

    /// Every seventh grid width up to `MAX_TEXT_PX`, and the widths the f32
    /// round trip gets wrong at 1.75, give their own pixel count at every
    /// test scale; a limit off the grid floors; non-finite and huge widths
    /// are no width.
    #[test]
    fn text_widths_are_whole_pixels_that_never_grow() {
        for scale in [1.0_f32, 1.1, 1.2, 1.25, 1.4, 1.5, 1.75, 2.0, 2.25, 3.0] {
            for px in (0..=MAX_TEXT_PX).step_by(7).chain([1, 31, 57, MAX_TEXT_PX]) {
                let width = snap(px as f32 / scale, scale);
                assert_eq!(text_px(width, scale), Some(px), "{px} px at {scale}");
            }
        }
        assert_eq!(text_px(30.6, 1.0), Some(30), "floored, not rounded up");
        assert_eq!(text_px(30.995, 1.0), Some(30));
        assert_eq!(text_px(17.0, 1.8), Some(30), "30.6 px at 1.8");
        assert_eq!(text_px(f32::INFINITY, 2.0), None);
        assert_eq!(text_px(f32::NEG_INFINITY, 2.0), None);
        assert_eq!(text_px(f32::NAN, 2.0), None);
        assert_eq!(text_px(-3.0, 2.0), Some(0));
        assert_eq!(text_px(0.0, 2.0), Some(0));
        assert_eq!(text_px((MAX_TEXT_PX + 2) as f32, 1.0), None);
    }

    #[test]
    fn a_measure_is_clamped_rounded_and_never_nan() {
        let c = Constraints {
            min: Size::new(10.0, 0.0),
            max: Size::new(100.0, f32::INFINITY),
        };
        assert_eq!(fit(Size::new(3.2, 7.3), c, 2.0), Size::new(10.0, 7.5));
        assert_eq!(fit(Size::new(240.0, 1e9), c, 1.0), Size::new(100.0, 1e9));
        assert_eq!(
            fit(Size::new(f32::NAN, f32::INFINITY), c, 1.0),
            Size::new(10.0, 0.0),
            "NaN and an unbounded measure take min"
        );
        assert_eq!(c.constrain(Size::ZERO), Size::new(10.0, 0.0));
        assert!(Constraints::tight(Size::new(5.0, 5.0)).is_tight());
        assert!(!c.loosen().is_tight() && c.loosen().min == Size::ZERO);
        assert!(c.is_valid() && !Constraints::tight(Size::new(f32::INFINITY, 1.0)).is_valid());
    }

    /// Layout's `Size`, alignments and insets and input's `Point` are
    /// kui-types' own (w-design ruling 12): each binding below compiles
    /// only if the two names are one type, so a value crosses to the
    /// renderer and the host as it is.
    #[test]
    fn the_geometry_is_kui_types_own() {
        let _: kui_types::Align2 = Align2::new(Align::Center, Align::Max);
        let _: EdgeInsets = kui_types::EdgeInsets::all(2.0);
        let size: kui_types::Size = Size::new(10.5, f32::INFINITY);
        let point: kui_types::Point = crate::input::Point::new(15.0, 22.0);
        let origin: crate::input::Point = kui_types::Point::new(10.0, 20.0);
        assert_eq!(point - origin, kui_types::Point::new(5.0, 2.0));
        // A size snaps side by side, as `snap` rounds one value, and an
        // infinite side stays on either axis.
        assert_eq!(snap(10.5, 1.5), 32.0 / 3.0, "15.75 px rounds to 16");
        assert_eq!(snap_size(size, 1.5), Size::new(32.0 / 3.0, f32::INFINITY));
        assert_eq!(
            snap_size(Size::new(f32::INFINITY, 10.5), 1.5),
            Size::new(f32::INFINITY, 32.0 / 3.0)
        );
        assert_eq!(
            snap_size(Size::new(10.5, 1.0), 1.5),
            Size::new(32.0 / 3.0, 4.0 / 3.0)
        );
        // kui-core's own `is_finite` was a `const fn`; kui-types' is too.
        assert!(const { Size::new(1.0, 2.0).is_finite() } && !size.is_finite());
        // Reserved logical names for PR 20 RTL support (ADR-056 §6.4 / PR 8).
        assert_eq!(Align::START, Align::Min);
        assert_eq!(Align::END, Align::Max);
        assert_eq!(
            EdgeInsets::logical(4.0, 8.0, 12.0, 16.0),
            EdgeInsets {
                left: 4.0,
                top: 8.0,
                right: 12.0,
                bottom: 16.0,
            }
        );
    }

    #[test]
    fn parent_data_is_8_bytes_and_self_align_packs_all_pairs() {
        assert_eq!(size_of::<ParentData>(), 8);
        assert_eq!(size_of::<SelfAlign>(), 1);
        const ALL: [AlignSelf; 6] = [
            AlignSelf::Auto,
            AlignSelf::Start,
            AlignSelf::Center,
            AlignSelf::End,
            AlignSelf::Stretch,
            AlignSelf::Baseline,
        ];
        for x in ALL {
            assert_eq!(SelfAlign::from(x), SelfAlign::both(x));
            assert_eq!((SelfAlign::both(x).x(), SelfAlign::both(x).y()), (x, x));
            for y in ALL {
                let packed = SelfAlign::new(x, y);
                assert_eq!((packed.x(), packed.y()), (x, y));
                assert_eq!(SelfAlign::AUTO.with_x(x).with_y(y), packed);
                assert_eq!(SelfAlign::AUTO.with_y(y).with_x(x), packed);
            }
        }
        let d = ParentData::flex(3).with_align(SelfAlign::new(AlignSelf::Center, AlignSelf::End));
        assert_eq!(d.flex, 3);
        assert_eq!(d.fit, Fit::Tight);
        assert_eq!(d.align.x(), AlignSelf::Center);
        assert_eq!(d.align.y(), AlignSelf::End);
        assert_eq!(d.with_loose(2).fit, Fit::Loose);
        assert_eq!(d.with_loose(2).flex, 2);
        assert_eq!(d.with_loose(2).align, d.align);
        assert_eq!(
            ParentData::NONE.with_align_self(AlignSelf::Stretch),
            ParentData::align_self(AlignSelf::Stretch)
        );
        assert_ne!(ParentData::POSITIONED, ParentData::BREAK);
    }
}
