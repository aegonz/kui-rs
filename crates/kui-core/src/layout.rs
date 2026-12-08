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
mod wrap;

#[cfg(not(all(test, loom)))]
pub use boxes::{AlignBox, Padding, SizedBox, Stack, StackFit};
#[cfg(not(all(test, loom)))]
pub(crate) use flex::ShrinkItem;
#[cfg(not(all(test, loom)))]
pub use flex::{Axis, Cross, Flex, Main, MainSize};
#[cfg(not(all(test, loom)))]
pub use grid::{Grid, Track};
#[cfg(not(all(test, loom)))]
pub use split::device_px;
#[cfg(not(all(test, loom)))]
pub use wrap::Wrap;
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
/// A container reads only the fields it uses: `Flex` reads `flex`, `fit`,
/// `align` and `shrink`; `Stack` reads `align` and the
/// [`Self::POSITIONED`] flag; [`Wrap`] reads `align` and the [`Self::BREAK`]
/// flag. `col_span` and `row_span` are kept for the grid and no container
/// reads them yet. Set by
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
    /// The child's weight when its `Flex` row overflows: it gives up room
    /// in proportion to this times its natural size (`0`: rigid).
    pub shrink: u8,
    /// Grid column span (`0` and `1`: one column); no container reads it yet.
    pub col_span: u8,
    /// Grid row span (`0` and `1`: one row); no container reads it yet.
    pub row_span: u8,
    /// Layout flags: [`Self::POSITIONED`] and [`Self::BREAK`].
    pub flags: u8,
}

const _: () = assert!(size_of::<ParentData>() == 8);

impl ParentData {
    /// Flag: an out-of-flow child of a [`Stack`], placed by its
    /// [`BoxProps`] insets and left out of the stack's size.
    pub const POSITIONED: u8 = 1 << 0;
    /// Flag: the child starts a new line of a [`Wrap`].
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

    /// Opt-in flex shrink weight (`0`: rigid) with no flex factor.
    #[must_use]
    pub const fn shrink(factor: u8) -> Self {
        Self {
            shrink: factor,
            ..Self::NONE
        }
    }

    /// Set opt-in flex shrink weight (`0`: rigid), keeping all other fields.
    #[must_use]
    pub const fn with_shrink(self, factor: u8) -> Self {
        Self {
            shrink: factor,
            ..self
        }
    }

    /// Out-of-flow positioned child inside a [`Stack`], placed by its [`BoxProps`] insets.
    #[must_use]
    pub const fn positioned() -> Self {
        Self {
            flags: Self::POSITIONED,
            ..Self::NONE
        }
    }

    /// Mark this child as out-of-flow positioned inside a [`Stack`], keeping all other fields.
    #[must_use]
    pub const fn with_positioned(self) -> Self {
        Self {
            flags: self.flags | Self::POSITIONED,
            ..self
        }
    }

    /// Force a new line before this child inside a [`Wrap`].
    #[must_use]
    pub const fn line_break() -> Self {
        Self {
            flags: Self::BREAK,
            ..Self::NONE
        }
    }

    /// Force a new line before this child inside a [`Wrap`], keeping all other fields.
    #[must_use]
    pub const fn with_break(self) -> Self {
        Self {
            flags: self.flags | Self::BREAK,
            ..self
        }
    }

    /// Whether [`Self::POSITIONED`] is set.
    #[inline]
    #[must_use]
    pub const fn is_positioned(self) -> bool {
        (self.flags & Self::POSITIONED) != 0
    }

    /// Whether [`Self::BREAK`] is set.
    #[inline]
    #[must_use]
    pub const fn is_break(self) -> bool {
        (self.flags & Self::BREAK) != 0
    }
}

/// Sanitize a minimum bound: NaN, negative and `-0.0` become `+0.0`; `+∞`
/// stays, and [`BoxProps::within`] reads it as "fill the parent's maximum",
/// as [`SizedBox`] does.
#[inline]
const fn clean_min(v: f32) -> f32 {
    if v > 0.0 { v } else { 0.0 }
}

/// Sanitize a maximum bound (NaN becomes `+∞`; negative or `-0.0` becomes `+0.0`).
#[inline]
const fn clean_max(v: f32) -> f32 {
    if v.is_nan() {
        f32::INFINITY
    } else if v <= 0.0 {
        0.0
    } else {
        v
    }
}

/// Sanitize an aspect ratio (NaN, non-finite, or `<= 0.0` becomes `0.0`).
#[inline]
const fn clean_aspect(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Sanitize a single positioned inset (unset or non-finite becomes `0.0`; `-0.0` becomes `+0.0`).
#[inline]
const fn clean_inset(v: f32, active: bool) -> f32 {
    if active && v.is_finite() {
        if v == 0.0 { 0.0 } else { v }
    } else {
        0.0
    }
}

/// A node's own size bounds, applied by the Measure runner around the body's
/// measure without wrapping the node in a [`SizedBox`].
///
/// Every stored field is NaN-free (unset `inset` slots are `0.0`, `aspect` is
/// `0.0` when unset, `min` and `max` are `>= 0.0` or `+∞`), so `PartialEq` is
/// reflexive and an equal box marks nothing. A `+∞` minimum, such as
/// `BoxProps::width(f32::INFINITY)`, fills the parent's maximum on that axis
/// and is no minimum when the parent is unbounded there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxProps {
    /// Minimum logical size (`Size::ZERO` = no minimum).
    pub min: Size,
    /// Maximum logical size (`f32::INFINITY` = no maximum).
    pub max: Size,
    /// Target `width / height` ratio (`0.0` = none; applied when `> 0.0`).
    pub aspect: f32,
    /// A positioned child's `[left, top, right, bottom]` insets (`0.0` when unset).
    pub inset: [f32; 4],
    /// Bitmask of which `inset` edges are set (`INSET_*`).
    pub set: u8,
}

impl Default for BoxProps {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

impl BoxProps {
    /// No size bounds, no aspect ratio, and no positioned insets.
    pub const NONE: Self = Self {
        min: Size::ZERO,
        max: Size::new(f32::INFINITY, f32::INFINITY),
        aspect: 0.0,
        inset: [0.0; 4],
        set: 0,
    };

    /// Bit in [`Self::set`] indicating `inset[0]` (`left`) is set.
    pub const INSET_LEFT: u8 = 1 << 0;
    /// Bit in [`Self::set`] indicating `inset[1]` (`top`) is set.
    pub const INSET_TOP: u8 = 1 << 1;
    /// Bit in [`Self::set`] indicating `inset[2]` (`right`) is set.
    pub const INSET_RIGHT: u8 = 1 << 2;
    /// Bit in [`Self::set`] indicating `inset[3]` (`bottom`) is set.
    pub const INSET_BOTTOM: u8 = 1 << 3;

    /// Exactly `w` wide (clamped into parent constraints), any height.
    #[inline]
    #[must_use]
    pub const fn width(w: f32) -> Self {
        let w = clean_min(w);
        Self {
            min: Size::new(w, 0.0),
            max: Size::new(w, f32::INFINITY),
            ..Self::NONE
        }
    }

    /// Exactly `h` tall (clamped into parent constraints), any width.
    #[inline]
    #[must_use]
    pub const fn height(h: f32) -> Self {
        let h = clean_min(h);
        Self {
            min: Size::new(0.0, h),
            max: Size::new(f32::INFINITY, h),
            ..Self::NONE
        }
    }

    /// Exactly `size` (clamped into parent constraints).
    #[inline]
    #[must_use]
    pub const fn fixed(size: Size) -> Self {
        let s = Size::new(clean_min(size.width), clean_min(size.height));
        Self {
            min: s,
            max: s,
            ..Self::NONE
        }
    }

    /// At least `min`.
    #[inline]
    #[must_use]
    pub const fn min_size(min: Size) -> Self {
        Self {
            min: Size::new(clean_min(min.width), clean_min(min.height)),
            ..Self::NONE
        }
    }

    /// At most `max`.
    #[inline]
    #[must_use]
    pub const fn max_size(max: Size) -> Self {
        Self {
            max: Size::new(clean_max(max.width), clean_max(max.height)),
            ..Self::NONE
        }
    }

    /// Target `width / height` aspect ratio (`<= 0.0` or non-finite means none).
    #[inline]
    #[must_use]
    pub const fn aspect(ratio: f32) -> Self {
        Self {
            aspect: clean_aspect(ratio),
            ..Self::NONE
        }
    }

    /// Set exact width `w`, keeping height bounds, aspect, and insets.
    #[inline]
    #[must_use]
    pub const fn with_width(self, w: f32) -> Self {
        let w = clean_min(w);
        Self {
            min: Size::new(w, self.min.height),
            max: Size::new(w, self.max.height),
            ..self
        }
    }

    /// Set exact height `h`, keeping width bounds, aspect, and insets.
    #[inline]
    #[must_use]
    pub const fn with_height(self, h: f32) -> Self {
        let h = clean_min(h);
        Self {
            min: Size::new(self.min.width, h),
            max: Size::new(self.max.width, h),
            ..self
        }
    }

    /// Set minimum size `min`, keeping maximum, aspect, and insets.
    #[inline]
    #[must_use]
    pub const fn with_min_size(self, min: Size) -> Self {
        Self {
            min: Size::new(clean_min(min.width), clean_min(min.height)),
            ..self
        }
    }

    /// Set maximum size `max`, keeping minimum, aspect, and insets.
    #[inline]
    #[must_use]
    pub const fn with_max_size(self, max: Size) -> Self {
        Self {
            max: Size::new(clean_max(max.width), clean_max(max.height)),
            ..self
        }
    }

    /// Set target aspect ratio `ratio`, keeping size bounds and insets.
    #[inline]
    #[must_use]
    pub const fn with_aspect(self, ratio: f32) -> Self {
        Self {
            aspect: clean_aspect(ratio),
            ..self
        }
    }

    /// Positioned insets on all four edges (`[left, top, right, bottom] = v`).
    #[inline]
    #[must_use]
    pub const fn inset_all(v: f32) -> Self {
        let v = clean_inset(v, true);
        Self {
            inset: [v, v, v, v],
            set: Self::INSET_LEFT | Self::INSET_TOP | Self::INSET_RIGHT | Self::INSET_BOTTOM,
            ..Self::NONE
        }
    }

    /// Positioned insets from optional `(left, top, right, bottom)` edge offsets.
    #[inline]
    #[must_use]
    pub const fn inset_edges(
        left: Option<f32>,
        top: Option<f32>,
        right: Option<f32>,
        bottom: Option<f32>,
    ) -> Self {
        let mut out = Self::NONE;
        if let Some(v) = left {
            out = out.with_left(v);
        }
        if let Some(v) = top {
            out = out.with_top(v);
        }
        if let Some(v) = right {
            out = out.with_right(v);
        }
        if let Some(v) = bottom {
            out = out.with_bottom(v);
        }
        out
    }

    /// Set positioned left inset (`inset[0]`) and mark [`Self::INSET_LEFT`].
    #[inline]
    #[must_use]
    pub const fn with_left(self, left: f32) -> Self {
        let mut inset = self.inset;
        inset[0] = clean_inset(left, true);
        Self {
            inset,
            set: self.set | Self::INSET_LEFT,
            ..self
        }
    }

    /// Set positioned top inset (`inset[1]`) and mark [`Self::INSET_TOP`].
    #[inline]
    #[must_use]
    pub const fn with_top(self, top: f32) -> Self {
        let mut inset = self.inset;
        inset[1] = clean_inset(top, true);
        Self {
            inset,
            set: self.set | Self::INSET_TOP,
            ..self
        }
    }

    /// Set positioned right inset (`inset[2]`) and mark [`Self::INSET_RIGHT`].
    #[inline]
    #[must_use]
    pub const fn with_right(self, right: f32) -> Self {
        let mut inset = self.inset;
        inset[2] = clean_inset(right, true);
        Self {
            inset,
            set: self.set | Self::INSET_RIGHT,
            ..self
        }
    }

    /// Set positioned bottom inset (`inset[3]`) and mark [`Self::INSET_BOTTOM`].
    #[inline]
    #[must_use]
    pub const fn with_bottom(self, bottom: f32) -> Self {
        let mut inset = self.inset;
        inset[3] = clean_inset(bottom, true);
        Self {
            inset,
            set: self.set | Self::INSET_BOTTOM,
            ..self
        }
    }

    /// Whether [`Self::INSET_LEFT`] is set.
    #[inline]
    #[must_use]
    pub const fn has_left(self) -> bool {
        (self.set & Self::INSET_LEFT) != 0
    }

    /// Whether [`Self::INSET_TOP`] is set.
    #[inline]
    #[must_use]
    pub const fn has_top(self) -> bool {
        (self.set & Self::INSET_TOP) != 0
    }

    /// Whether [`Self::INSET_RIGHT`] is set.
    #[inline]
    #[must_use]
    pub const fn has_right(self) -> bool {
        (self.set & Self::INSET_RIGHT) != 0
    }

    /// Whether [`Self::INSET_BOTTOM`] is set.
    #[inline]
    #[must_use]
    pub const fn has_bottom(self) -> bool {
        (self.set & Self::INSET_BOTTOM) != 0
    }

    /// Whether this record sets any size bound or aspect ratio (`min`, `max`, or `aspect`).
    #[inline]
    #[must_use]
    pub const fn has_bounds(&self) -> bool {
        self.min.width != 0.0
            || self.min.height != 0.0
            || self.max.width.is_finite()
            || self.max.height.is_finite()
            || self.aspect != 0.0
    }

    /// Whether this record sets no size bounds, no aspect ratio, and no insets.
    #[inline]
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }

    /// Return a NaN-free canonical copy (used when storing in the layout slab
    /// so `PartialEq` is guaranteed reflexive even if fields were written directly).
    #[inline]
    #[must_use]
    pub const fn sanitized(self) -> Self {
        let set = self.set & 0x0F;
        Self {
            min: Size::new(clean_min(self.min.width), clean_min(self.min.height)),
            max: Size::new(clean_max(self.max.width), clean_max(self.max.height)),
            aspect: clean_aspect(self.aspect),
            inset: [
                clean_inset(self.inset[0], set & Self::INSET_LEFT != 0),
                clean_inset(self.inset[1], set & Self::INSET_TOP != 0),
                clean_inset(self.inset[2], set & Self::INSET_RIGHT != 0),
                clean_inset(self.inset[3], set & Self::INSET_BOTTOM != 0),
            ],
            set,
        }
    }

    /// The constraints the body measures under: these bounds clamped into `c`
    /// (matching [`SizedBox`]'s `enforce` rule), then the aspect ratio if set.
    ///
    /// Parent constraints always win (Flutter semantics): the returned
    /// constraints are always valid and contained within `c`.
    #[must_use]
    pub fn within(&self, c: Constraints) -> Constraints {
        let clamp = |value: f32, min: f32, max: f32| value.max(min).min(max);
        let max_w = clamp(clean_max(self.max.width), c.min.width, c.max.width);
        let max_h = clamp(clean_max(self.max.height), c.min.height, c.max.height);
        // A `+∞` minimum clamps to a finite parent maximum (fill it, as
        // `SizedBox` does); under an unbounded one it is the parent's minimum,
        // never an infinite one.
        let finite_or =
            |value: f32, fallback: f32| if value.is_finite() { value } else { fallback };
        let min_w = finite_or(
            clamp(clean_min(self.min.width), c.min.width, c.max.width).min(max_w),
            c.min.width,
        );
        let min_h = finite_or(
            clamp(clean_min(self.min.height), c.min.height, c.max.height).min(max_h),
            c.min.height,
        );
        let inner = Constraints {
            min: Size::new(min_w, min_h),
            max: Size::new(max_w, max_h),
        };
        let ratio = clean_aspect(self.aspect);
        if ratio == 0.0 || inner.is_tight() {
            return inner;
        }
        apply_aspect(inner, ratio)
    }

    /// Whether `c`'s tight bounds completely override every size hint declared
    /// on this record (used by debug builds to count inert hints in
    /// `Visits::overridden_boxes`).
    #[cfg(debug_assertions)]
    #[must_use]
    pub(crate) fn overridden_by_tight(&self, c: Constraints) -> bool {
        let has_w = self.min.width > 0.0 || self.max.width.is_finite();
        let has_h = self.min.height > 0.0 || self.max.height.is_finite();
        let has_aspect = self.aspect.is_finite() && self.aspect > 0.0;
        if !(has_w || has_h || has_aspect) {
            return false;
        }
        let tight_w = c.min.width == c.max.width;
        let tight_h = c.min.height == c.max.height;
        (!has_w || tight_w) && (!has_h || tight_h) && (!has_aspect || (tight_w && tight_h))
    }
}

/// Apply a positive finite `width / height` aspect `ratio` inside `inner`
/// (Flutter `RenderAspectRatio` cascade, clamped to `inner` so parent
/// constraints always win).
fn apply_aspect(inner: Constraints, ratio: f32) -> Constraints {
    let (mut w, mut h) = if inner.max.width.is_finite() {
        (inner.max.width, inner.max.width / ratio)
    } else if inner.max.height.is_finite() {
        (inner.max.height * ratio, inner.max.height)
    } else if inner.min.width > 0.0 {
        (inner.min.width, inner.min.width / ratio)
    } else if inner.min.height > 0.0 {
        (inner.min.height * ratio, inner.min.height)
    } else {
        // Completely unbounded (0..∞ on both axes): leave constraints loose
        // rather than collapsing to 0×0.
        return inner;
    };
    if w > inner.max.width {
        w = inner.max.width;
        h = w / ratio;
    }
    if h > inner.max.height {
        h = inner.max.height;
        w = h * ratio;
    }
    if w < inner.min.width {
        w = inner.min.width;
        h = w / ratio;
    }
    if h < inner.min.height {
        h = inner.min.height;
        w = h * ratio;
    }
    let size = inner.constrain(Size::new(
        if w.is_finite() { w } else { inner.min.width },
        if h.is_finite() { h } else { inner.min.height },
    ));
    Constraints::tight(size)
}

/// What a naming call gives besides the props: optional key, parent data, and
/// optional node-level [`BoxProps`].
///
/// `has_box` lets the common unboxed naming call test one byte and one index
/// instead of comparing `BoxProps`'s 37 bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hints {
    /// Optional explicit reconcile key.
    pub key: Option<u64>,
    /// Per-child parent layout data (8 bytes).
    pub data: ParentData,
    /// Whether `boxp` carries a box record.
    pub has_box: bool,
    /// Node-level size bounds, aspect ratio, and positioned insets.
    pub boxp: BoxProps,
}

impl Default for Hints {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

impl Hints {
    /// No key, [`ParentData::NONE`], and no box record.
    pub const NONE: Self = Self {
        key: None,
        data: ParentData::NONE,
        has_box: false,
        boxp: BoxProps::NONE,
    };

    /// Set the reconcile key.
    #[inline]
    #[must_use]
    pub const fn with_key(self, key: u64) -> Self {
        Self {
            key: Some(key),
            ..self
        }
    }

    /// Set the parent data.
    #[inline]
    #[must_use]
    pub const fn with_data(self, data: ParentData) -> Self {
        Self { data, ..self }
    }

    /// Set the box props (`has_box = true`).
    #[inline]
    #[must_use]
    pub const fn with_box(self, boxp: BoxProps) -> Self {
        Self {
            has_box: true,
            boxp,
            ..self
        }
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

    #[test]
    fn box_props_within_matches_sized_box_across_random_constraints_and_scales() {
        let mut seed = 0x4270_9a01_u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed
        };
        let pick_dim = |raw: u64, allow_inf: bool| -> f32 {
            if allow_inf && raw.is_multiple_of(5) {
                f32::INFINITY
            } else {
                (raw % 401) as f32 * 0.5
            }
        };
        for scale in [1.0_f32, 1.5, 2.0] {
            for _ in 0..500 {
                let c_min_w = pick_dim(next(), false);
                let c_max_w = pick_dim(next(), true).max(c_min_w);
                let c_min_h = pick_dim(next(), false);
                let c_max_h = pick_dim(next(), true).max(c_min_h);
                let c = Constraints {
                    min: Size::new(c_min_w, c_min_h),
                    max: Size::new(c_max_w, c_max_h),
                }
                .snap(scale);

                let b_min_w = pick_dim(next(), false);
                let b_max_w = pick_dim(next(), true).max(b_min_w);
                let b_min_h = pick_dim(next(), false);
                let b_max_h = pick_dim(next(), true).max(b_min_h);

                let sb = SizedBox::new(Size::new(b_min_w, b_min_h), Size::new(b_max_w, b_max_h));
                let bp = BoxProps::min_size(Size::new(b_min_w, b_min_h))
                    .with_max_size(Size::new(b_max_w, b_max_h));

                let expected = sb.within(c).snap(scale);
                let actual = bp.within(c).snap(scale);
                assert_eq!(actual, expected, "scale={scale} c={c:?} bp={bp:?}");
                assert!(actual.is_valid(), "actual={actual:?}");
            }
        }
    }

    #[test]
    fn box_props_sanitize_and_aspect_ratio_obey_parent_constraints() {
        // NaN fields sanitize to a reflexive NaN-free record.
        let dirty = BoxProps {
            min: Size::new(f32::NAN, -5.0),
            max: Size::new(f32::NAN, -0.0),
            aspect: f32::NAN,
            inset: [f32::NAN, 4.0, -0.0, 8.0],
            set: BoxProps::INSET_TOP | BoxProps::INSET_RIGHT,
        }
        .sanitized();
        assert_eq!(dirty, dirty);
        assert_eq!(dirty.min, Size::ZERO);
        assert_eq!(dirty.max, Size::new(f32::INFINITY, 0.0));
        assert_eq!(dirty.aspect, 0.0);
        assert_eq!(dirty.inset, [0.0, 4.0, 0.0, 0.0]);
        assert_eq!(dirty.set, BoxProps::INSET_TOP | BoxProps::INSET_RIGHT);

        // Aspect ratio derives tight size inside loose constraints.
        let wide = BoxProps::aspect(2.0).within(Constraints::loose(Size::new(200.0, 300.0)));
        assert_eq!(wide, Constraints::tight(Size::new(200.0, 100.0)));
        // Height-capped aspect shrinks width to keep 2:1 ratio.
        let capped = BoxProps::aspect(2.0).within(Constraints::loose(Size::new(200.0, 60.0)));
        assert_eq!(capped, Constraints::tight(Size::new(120.0, 60.0)));
        // Tight parent wins over aspect ratio (Flutter rule).
        let tight = Constraints::tight(Size::new(100.0, 100.0));
        assert_eq!(BoxProps::aspect(2.0).within(tight), tight);
        // Unbounded on both axes stays loose (no collapse to 0x0).
        assert_eq!(
            BoxProps::aspect(2.0).within(Constraints::UNBOUNDED),
            Constraints::UNBOUNDED
        );
    }
}
