//! The single-box containers: [`Stack`], [`AlignBox`], [`Padding`] and
//! [`SizedBox`]. Each commits every child once a run, under the same
//! constraints, and is as large as its largest child unless it says
//! otherwise.
//!
//! Their alignment and insets are kui-types' [`Align2`] and
//! [`EdgeInsets`]; the device-pixel rules for them are layout's, here.

use kui_types::{Align, Align2, EdgeInsets};

use super::split::device_px;
use super::{AlignSelf, Constraints, SelfAlign, Size};
use crate::phase::{Body, MeasureCx, PlaceCx, Rd, lane};

/// The device pixels before a child aligned by `align` on one axis, in
/// `free` of them: none at the start, all at the end, and in the middle
/// the odd pixel before.
const fn lead(align: Align, free: u64) -> u64 {
    match align {
        Align::Min => 0,
        Align::Center => free - free / 2,
        Align::Max => free,
    }
}

/// Resolve a child's one-axis [`AlignSelf`] against a container default [`Align`].
#[inline]
const fn resolve_align(default: Align, self_align: AlignSelf) -> Align {
    match self_align {
        AlignSelf::Auto => default,
        AlignSelf::Start | AlignSelf::Stretch | AlignSelf::Baseline => Align::Min,
        AlignSelf::Center => Align::Center,
        AlignSelf::End => Align::Max,
    }
}

/// Whether a [`Stack`] child stretches on one axis.
#[inline]
const fn stack_stretches(fit: StackFit, self_align: AlignSelf) -> bool {
    match self_align {
        AlignSelf::Stretch => true,
        AlignSelf::Auto => matches!(fit, StackFit::Expand),
        AlignSelf::Start | AlignSelf::Center | AlignSelf::End | AlignSelf::Baseline => false,
    }
}

/// Each child placed by `alignment` in the node's size, in whole device
/// pixels.
fn place_aligned(cx: &mut PlaceCx<'_>, alignment: Align2) {
    let (size, scale) = (cx.size(), cx.scale());
    let (width, height) = (device_px(size.width, scale), device_px(size.height, scale));
    let mut next = cx.first_child();
    while let Some(child) = next {
        next = cx.next_sibling(child);
        let child_size = cx.child_size(child);
        let x = lead(
            alignment.horizontal,
            width.saturating_sub(device_px(child_size.width, scale)),
        );
        let y = lead(
            alignment.vertical,
            height.saturating_sub(device_px(child_size.height, scale)),
        );
        cx.place(child, x as f32 / scale, y as f32 / scale);
    }
}

/// Every child committed under `c`; the largest size on each side.
fn largest(cx: &mut MeasureCx<'_>, c: Constraints) -> Size {
    let mut size = Size::ZERO;
    let mut next = cx.first_child();
    while let Some(child) = next {
        next = cx.next_sibling(child);
        let measured = cx.measure(child, c);
        size = Size::new(
            size.width.max(measured.width),
            size.height.max(measured.height),
        );
    }
    size
}

/// Shrink `c` by `(pad_x, pad_y)` device pixels on each finite bound.
pub(super) fn shrink_constraints(
    c: Constraints,
    pad_x: u64,
    pad_y: u64,
    scale: f32,
) -> Constraints {
    let less = |value: f32, inset: u64| {
        if value.is_finite() {
            device_px(value, scale).saturating_sub(inset) as f32 / scale
        } else {
            value
        }
    };
    Constraints {
        min: Size::new(less(c.min.width, pad_x), less(c.min.height, pad_y)),
        max: Size::new(less(c.max.width, pad_x), less(c.max.height, pad_y)),
    }
}

/// How a [`Stack`] constrains its children.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum StackFit {
    /// Its own constraints, loosened (the default rule).
    #[default]
    Loose,
    /// Tight to its constraints' max on each side that has one (loose on
    /// an unbounded side).
    Expand,
}

/// Children on top of one another with alignment, per-child [`SelfAlign`],
/// and [`EdgeInsets`] padding.
///
/// Sized to the largest child plus padding (its constraints' min with none),
/// with each child placed by its own [`SelfAlign`] or the stack's [`Align2`].
///
/// Children sit on whole device pixels; [`Align::Center`] puts the odd
/// pixel before the child. A child that stretches on an axis (via
/// [`AlignSelf::Stretch`] or [`StackFit::Expand`]) commits tight to the
/// inner axis when tight, to the largest non-stretching child when mixed
/// under loose constraints, or to the bounded inner max when every child
/// stretches on that axis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stack {
    /// Where each child sits when its [`SelfAlign`] is [`AlignSelf::Auto`].
    pub align: Align2,
    /// How its children are constrained when their [`SelfAlign`] is [`AlignSelf::Auto`].
    pub fit: StackFit,
    /// The space inside each edge, in logical units (not negative).
    pub padding: EdgeInsets,
}

impl Stack {
    /// A loose top-left stack with no padding.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            align: Align2::LEFT_TOP,
            fit: StackFit::Loose,
            padding: EdgeInsets::ZERO,
        }
    }

    /// With `align` as the default child alignment.
    #[must_use]
    pub const fn align(self, align: Align2) -> Self {
        Self { align, ..self }
    }

    /// With `fit` as the default child sizing rule.
    #[must_use]
    pub const fn fit(self, fit: StackFit) -> Self {
        Self { fit, ..self }
    }

    /// With `padding` inside each edge.
    #[must_use]
    pub const fn padding(self, padding: EdgeInsets) -> Self {
        Self { padding, ..self }
    }
}

/// Signed whole device pixels for positioned insets (negative offsets allowed).
#[inline]
fn signed_px(value: f32, scale: f32) -> i64 {
    let pixels = (value * scale).round();
    if pixels.is_finite() { pixels as i64 } else { 0 }
}

struct StackDeferred {
    inner: Constraints,
    tight_x: bool,
    tight_y: bool,
    dry_single: bool,
    non_stretch_x: usize,
    non_stretch_y: usize,
    max_w: f32,
    max_h: f32,
}

impl Stack {
    #[cold]
    #[inline(never)]
    fn measure_deferred(&self, cx: &mut MeasureCx<'_>, mut state: StackDeferred) -> (f32, f32) {
        let (inner, tight_x, tight_y) = (state.inner, state.tight_x, state.tight_y);
        if state.dry_single {
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                let data = cx.parent_data(child);
                if data.is_positioned() {
                    continue;
                }
                let align = data.align;
                let sx = stack_stretches(self.fit, align.x());
                let sy = stack_stretches(self.fit, align.y());
                let def_x = sx && !tight_x;
                let def_y = sy && !tight_y;
                if def_x == def_y {
                    continue;
                }
                let min_w = if sx && tight_x { inner.max.width } else { 0.0 };
                let min_h = if sy && tight_y { inner.max.height } else { 0.0 };
                let dry = cx.size_of(
                    child,
                    Constraints {
                        min: Size::new(min_w, min_h),
                        max: inner.max,
                    },
                );
                if !sx {
                    state.non_stretch_x += 1;
                    state.max_w = state.max_w.max(dry.width);
                }
                if !sy {
                    state.non_stretch_y += 1;
                    state.max_h = state.max_h.max(dry.height);
                }
            }
        }

        let stretch_axis = |non_stretch: usize, largest: f32, min: f32, max: f32| {
            if non_stretch > 0 {
                let target = largest.max(min).min(max);
                (target, target)
            } else if max.is_finite() {
                (max, max)
            } else {
                (0.0, max)
            }
        };
        let width_bounds = stretch_axis(
            state.non_stretch_x,
            state.max_w,
            inner.min.width,
            inner.max.width,
        );
        let height_bounds = stretch_axis(
            state.non_stretch_y,
            state.max_h,
            inner.min.height,
            inner.max.height,
        );
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            if data.is_positioned() {
                continue;
            }
            let align: SelfAlign = data.align;
            let sx = stack_stretches(self.fit, align.x());
            let sy = stack_stretches(self.fit, align.y());
            if (tight_x || !sx) && (tight_y || !sy) {
                continue;
            }
            let (min_w, limit_w) = if sx {
                if tight_x {
                    (inner.max.width, inner.max.width)
                } else {
                    width_bounds
                }
            } else {
                (0.0, inner.max.width)
            };
            let (min_h, limit_h) = if sy {
                if tight_y {
                    (inner.max.height, inner.max.height)
                } else {
                    height_bounds
                }
            } else {
                (0.0, inner.max.height)
            };
            let measured = cx.measure(
                child,
                Constraints {
                    min: Size::new(min_w, min_h),
                    max: Size::new(limit_w, limit_h),
                },
            );
            state.max_w = state.max_w.max(measured.width);
            state.max_h = state.max_h.max(measured.height);
        }
        (state.max_w, state.max_h)
    }

    #[cold]
    #[inline(never)]
    fn measure_positioned(
        cx: &mut MeasureCx<'_>,
        stack_size: Size,
        pad_x: u64,
        pad_y: u64,
        scale: f32,
    ) {
        let inner_w = device_px(stack_size.width, scale).saturating_sub(pad_x) as i64;
        let inner_h = device_px(stack_size.height, scale).saturating_sub(pad_y) as i64;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            if !cx.parent_data(child).is_positioned() {
                continue;
            }
            let bp = cx.box_props(child);
            let (min_w, max_w) = if bp.has_left() && bp.has_right() {
                let span = inner_w
                    .saturating_sub(signed_px(bp.inset[0], scale))
                    .saturating_sub(signed_px(bp.inset[2], scale))
                    .max(0) as f32
                    / scale;
                (span, span)
            } else {
                (0.0, f32::INFINITY)
            };
            let (min_h, max_h) = if bp.has_top() && bp.has_bottom() {
                let span = inner_h
                    .saturating_sub(signed_px(bp.inset[1], scale))
                    .saturating_sub(signed_px(bp.inset[3], scale))
                    .max(0) as f32
                    / scale;
                (span, span)
            } else {
                (0.0, f32::INFINITY)
            };
            let _ = cx.measure(
                child,
                Constraints {
                    min: Size::new(min_w, min_h),
                    max: Size::new(max_w, max_h),
                },
            );
        }
    }
}

impl Body for Stack {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (c, scale) = (cx.constraints(), cx.scale());
        let (inner, pad_x, pad_y) = if self.padding.is_zero() {
            (c, 0, 0)
        } else {
            let [left, top, right, bottom] = inset_pixels(self.padding, scale);
            let (pad_x, pad_y) = (left + right, top + bottom);
            (shrink_constraints(c, pad_x, pad_y, scale), pad_x, pad_y)
        };
        let tight_x = inner.min.width == inner.max.width;
        let tight_y = inner.min.height == inner.max.height;
        let (mut max_w, mut max_h) = (0.0_f32, 0.0_f32);
        let (mut non_stretch_x, mut non_stretch_y) = (0_usize, 0_usize);
        let mut deferred = 0_usize;
        let (mut has_def_x, mut has_def_y) = (false, false);
        let mut single_axis_deferred = false;
        let mut has_positioned = false;

        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let data = cx.parent_data(child);
            if data.is_positioned() {
                has_positioned = true;
                continue;
            }
            let align: SelfAlign = data.align;
            let sx = stack_stretches(self.fit, align.x());
            let sy = stack_stretches(self.fit, align.y());
            let def_x = sx && !tight_x;
            let def_y = sy && !tight_y;
            if def_x || def_y {
                deferred += 1;
                has_def_x |= def_x;
                has_def_y |= def_y;
                if def_x != def_y {
                    single_axis_deferred = true;
                }
                continue;
            }
            let min_w = if sx { inner.max.width } else { 0.0 };
            let min_h = if sy { inner.max.height } else { 0.0 };
            let measured = cx.measure(
                child,
                Constraints {
                    min: Size::new(min_w, min_h),
                    max: inner.max,
                },
            );
            if !sx {
                non_stretch_x += 1;
            }
            if !sy {
                non_stretch_y += 1;
            }
            max_w = max_w.max(measured.width);
            max_h = max_h.max(measured.height);
        }

        if deferred > 0 {
            (max_w, max_h) = self.measure_deferred(
                cx,
                StackDeferred {
                    inner,
                    tight_x,
                    tight_y,
                    dry_single: single_axis_deferred && has_def_x && has_def_y,
                    non_stretch_x,
                    non_stretch_y,
                    max_w,
                    max_h,
                },
            );
        }

        let size = Size::new(max_w, max_h);
        let stack_size = if pad_x == 0 && pad_y == 0 {
            c.constrain(size)
        } else {
            let more = |value: f32, inset: u64| (device_px(value, scale) + inset) as f32 / scale;
            c.constrain(Size::new(more(size.width, pad_x), more(size.height, pad_y)))
        };

        if has_positioned {
            Self::measure_positioned(cx, stack_size, pad_x, pad_y, scale);
        }

        stack_size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let (size, scale) = (cx.size(), cx.scale());
        let (left, top, width, height) = if self.padding.is_zero() {
            (
                0_u64,
                0_u64,
                device_px(size.width, scale),
                device_px(size.height, scale),
            )
        } else {
            let [left, top, right, bottom] = inset_pixels(self.padding, scale);
            (
                left,
                top,
                device_px(size.width, scale).saturating_sub(left + right),
                device_px(size.height, scale).saturating_sub(top + bottom),
            )
        };
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let child_size = cx.child_size(child);
            let data = cx.parent_data(child);
            let align = data.align;
            let ax = resolve_align(self.align.horizontal, align.x());
            let ay = resolve_align(self.align.vertical, align.y());
            if !data.is_positioned() {
                let x = left + lead(ax, width.saturating_sub(device_px(child_size.width, scale)));
                let y = top
                    + lead(
                        ay,
                        height.saturating_sub(device_px(child_size.height, scale)),
                    );
                cx.place(child, x as f32 / scale, y as f32 / scale);
                continue;
            }
            let bp = cx.box_props(child);
            let cw = device_px(child_size.width, scale);
            let ch = device_px(child_size.height, scale);
            let x = if bp.has_left() {
                (left as i64).saturating_add(signed_px(bp.inset[0], scale))
            } else if bp.has_right() {
                (left as i64)
                    .saturating_add(width as i64)
                    .saturating_sub(signed_px(bp.inset[2], scale))
                    .saturating_sub(cw as i64)
            } else {
                (left + lead(ax, width.saturating_sub(cw))) as i64
            };
            let y = if bp.has_top() {
                (top as i64).saturating_add(signed_px(bp.inset[1], scale))
            } else if bp.has_bottom() {
                (top as i64)
                    .saturating_add(height as i64)
                    .saturating_sub(signed_px(bp.inset[3], scale))
                    .saturating_sub(ch as i64)
            } else {
                (top + lead(ay, height.saturating_sub(ch))) as i64
            };
            cx.place(child, x as f32 / scale, y as f32 / scale);
        }
    }
}

/// Its children placed by [`Align2`] in all the space it may take
/// (Flutter's `Align`; named after its job, as [`SizedBox`] is, since
/// [`Align`] is the one-axis alignment).
///
/// Each child is committed under the loosened constraints, and the node is
/// its constraints' max on each bounded side, the largest child's on an
/// unbounded one. Children sit on whole device pixels; [`Align::Center`]
/// puts the odd pixel before the child.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AlignBox {
    /// Where each child sits.
    pub align: Align2,
}

impl Body for AlignBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let children = largest(cx, c.loosen());
        let side = |max: f32, child: f32| if max.is_finite() { max } else { child };
        c.constrain(Size::new(
            side(c.max.width, children.width),
            side(c.max.height, children.height),
        ))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        place_aligned(cx, self.align);
    }
}

/// Each of `insets` (left, top, right, bottom) in whole device pixels at
/// `scale`.
pub(super) fn inset_pixels(insets: EdgeInsets, scale: f32) -> [u64; 4] {
    [insets.left, insets.top, insets.right, insets.bottom].map(|inset| device_px(inset, scale))
}

/// Its children inside [`EdgeInsets`], in logical units (Flutter's
/// `Padding`).
///
/// Each inset is rounded to whole device pixels first, and a negative one
/// counts as 0. Each child is
/// committed under the node's constraints less the insets (never below 0),
/// the node is as large as the largest child plus the insets, and each
/// child sits at the top left inset, so a child that fills its constraints
/// ends the right inset before the node's edge.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Padding {
    /// The space inside each edge.
    pub insets: EdgeInsets,
}

impl Body for Padding {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (c, scale) = (cx.constraints(), cx.scale());
        let [left, top, right, bottom] = inset_pixels(self.insets, scale);
        let (across, down) = (left + right, top + bottom);
        let less = |value: f32, inset: u64| {
            if value.is_finite() {
                device_px(value, scale).saturating_sub(inset) as f32 / scale
            } else {
                value
            }
        };
        let inner = Constraints {
            min: Size::new(less(c.min.width, across), less(c.min.height, down)),
            max: Size::new(less(c.max.width, across), less(c.max.height, down)),
        };
        let size = largest(cx, inner);
        let more = |value: f32, inset: u64| (device_px(value, scale) + inset) as f32 / scale;
        c.constrain(Size::new(more(size.width, across), more(size.height, down)))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let scale = cx.scale();
        let [left, top, ..] = inset_pixels(self.insets, scale);
        let (x, y) = (left as f32 / scale, top as f32 / scale);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, x, y);
        }
    }
}

/// Constraints of its own, within its parent's (Flutter's `SizedBox` and
/// `ConstrainedBox`).
///
/// Its `min` and `max` are clamped into the incoming constraints, its
/// children committed under the result unloosened, and the node is the
/// largest child within it (its min with no child). Each child sits at its
/// origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SizedBox {
    /// The smallest size it allows.
    pub min: Size,
    /// The largest (infinite: no limit of its own).
    pub max: Size,
}

impl Default for SizedBox {
    fn default() -> Self {
        Self::new(Size::ZERO, Size::new(f32::INFINITY, f32::INFINITY))
    }
}

impl SizedBox {
    /// From `min` to `max`.
    #[must_use]
    pub const fn new(min: Size, max: Size) -> Self {
        Self { min, max }
    }

    /// Exactly `size`.
    #[must_use]
    pub const fn fixed(size: Size) -> Self {
        Self::new(size, size)
    }

    /// Exactly `width` across, any height.
    #[must_use]
    pub const fn width(width: f32) -> Self {
        Self::new(Size::new(width, 0.0), Size::new(width, f32::INFINITY))
    }

    /// Exactly `height` down, any width.
    #[must_use]
    pub const fn height(height: f32) -> Self {
        Self::new(Size::new(0.0, height), Size::new(f32::INFINITY, height))
    }

    /// At least `min`.
    #[must_use]
    pub const fn at_least(min: Size) -> Self {
        Self::new(min, Size::new(f32::INFINITY, f32::INFINITY))
    }

    /// At most `max`.
    #[must_use]
    pub const fn at_most(max: Size) -> Self {
        Self::new(Size::ZERO, max)
    }

    /// Its own bounds clamped into `c` (Flutter's `enforce`).
    pub(super) fn within(self, c: Constraints) -> Constraints {
        let clamp = |value: f32, min: f32, max: f32| value.max(min).min(max);
        Constraints {
            min: Size::new(
                clamp(self.min.width, c.min.width, c.max.width),
                clamp(self.min.height, c.min.height, c.max.height),
            ),
            max: Size::new(
                clamp(self.max.width, c.min.width, c.max.width),
                clamp(self.max.height, c.min.height, c.max.height),
            ),
        }
    }
}

impl Body for SizedBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let inner = self.within(cx.constraints());
        let size = largest(cx, inner);
        inner.constrain(size)
    }
}
