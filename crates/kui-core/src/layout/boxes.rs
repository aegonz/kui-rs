//! The single-box containers: [`Stack`], [`AlignBox`], [`Padding`] and
//! [`SizedBox`]. Each commits every child once a run, under the same
//! constraints, and is as large as its largest child unless it says
//! otherwise.
//!
//! Their alignment and insets are kui-types' [`Align2`] and
//! [`EdgeInsets`]; the device-pixel rules for them are layout's, here.

use kui_types::{Align, Align2, EdgeInsets};

use super::split::device_px;
use super::{Constraints, Size};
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

/// Children on top of one another (the default rule,
/// [`MeasureCx::stack`], with alignment): as large as the largest child
/// (its constraints' min with none), each child placed in that by
/// [`Align2`].
///
/// Children sit on whole device pixels; [`Align::Center`] puts the odd
/// pixel before the child.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Stack {
    /// Where each child sits.
    pub align: Align2,
    /// How its children are constrained.
    pub fit: StackFit,
}

impl Body for Stack {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let inner = match self.fit {
            StackFit::Loose => c.loosen(),
            StackFit::Expand => {
                let side = |max: f32| if max.is_finite() { max } else { 0.0 };
                Constraints {
                    min: Size::new(side(c.max.width), side(c.max.height)),
                    max: c.max,
                }
            }
        };
        let size = largest(cx, inner);
        c.constrain(size)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        place_aligned(cx, self.align);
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
fn inset_pixels(insets: EdgeInsets, scale: f32) -> [u64; 4] {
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
    fn within(self, c: Constraints) -> Constraints {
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
