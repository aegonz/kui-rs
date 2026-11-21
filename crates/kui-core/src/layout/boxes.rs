//! The single-box containers: [`Stack`], [`Align`], [`Padding`] and
//! [`SizedBox`]. Each commits every child once a run, under the same
//! constraints, and is as large as its largest child unless it says
//! otherwise.

use super::split::pixels;
use super::{Constraints, Size};
use crate::phase::{Body, MeasureCx, PlaceCx, Rd, lane};

/// Where a child sits along one axis of the space it leaves free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Anchor {
    /// At the start (left, top).
    #[default]
    Start,
    /// In the middle, the odd device pixel before.
    Center,
    /// At the end (right, bottom).
    End,
}

impl Anchor {
    /// The device pixels before a child, in `free` of them.
    const fn lead(self, free: u64) -> u64 {
        match self {
            Self::Start => 0,
            Self::Center => free - free / 2,
            Self::End => free,
        }
    }
}

/// Where a child sits in its container: an [`Anchor`] across and one down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Alignment {
    /// Across.
    pub x: Anchor,
    /// Down.
    pub y: Anchor,
}

impl Alignment {
    /// The top left corner.
    pub const TOP_LEFT: Self = Self::new(Anchor::Start, Anchor::Start);
    /// The top edge's middle.
    pub const TOP: Self = Self::new(Anchor::Center, Anchor::Start);
    /// The top right corner.
    pub const TOP_RIGHT: Self = Self::new(Anchor::End, Anchor::Start);
    /// The left edge's middle.
    pub const LEFT: Self = Self::new(Anchor::Start, Anchor::Center);
    /// The middle.
    pub const CENTER: Self = Self::new(Anchor::Center, Anchor::Center);
    /// The right edge's middle.
    pub const RIGHT: Self = Self::new(Anchor::End, Anchor::Center);
    /// The bottom left corner.
    pub const BOTTOM_LEFT: Self = Self::new(Anchor::Start, Anchor::End);
    /// The bottom edge's middle.
    pub const BOTTOM: Self = Self::new(Anchor::Center, Anchor::End);
    /// The bottom right corner.
    pub const BOTTOM_RIGHT: Self = Self::new(Anchor::End, Anchor::End);

    /// `x` across and `y` down.
    pub const fn new(x: Anchor, y: Anchor) -> Self {
        Self { x, y }
    }
}

/// Each child placed by `alignment` in the node's size, in whole device
/// pixels.
fn place_aligned(cx: &mut PlaceCx<'_>, alignment: Alignment) {
    let (size, scale) = (cx.size(), cx.scale());
    let (width, height) = (pixels(size.width, scale), pixels(size.height, scale));
    let mut next = cx.first_child();
    while let Some(child) = next {
        next = cx.next_sibling(child);
        let child_size = cx.child_size(child);
        let x = alignment
            .x
            .lead(width.saturating_sub(pixels(child_size.width, scale)));
        let y = alignment
            .y
            .lead(height.saturating_sub(pixels(child_size.height, scale)));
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
/// [`Alignment`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Stack {
    /// Where each child sits.
    pub align: Alignment,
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

/// Its children placed by [`Alignment`] in all the space it may take
/// (Flutter's `Align`).
///
/// Each child is committed under the loosened constraints, and the node is
/// its constraints' max on each bounded side, the largest child's on an
/// unbounded one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Align {
    /// Where each child sits.
    pub align: Alignment,
}

impl Body for Align {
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

/// Space inside each edge, in logical units (not negative).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Insets {
    /// Inside the left edge.
    pub left: f32,
    /// Inside the top edge.
    pub top: f32,
    /// Inside the right edge.
    pub right: f32,
    /// Inside the bottom edge.
    pub bottom: f32,
}

impl Insets {
    /// `value` inside every edge.
    pub const fn all(value: f32) -> Self {
        Self::new(value, value, value, value)
    }

    /// `left`, `top`, `right` and `bottom`.
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Each inset (left, top, right, bottom) in whole device pixels at
    /// `scale`.
    fn pixels(self, scale: f32) -> [u64; 4] {
        [self.left, self.top, self.right, self.bottom].map(|inset| pixels(inset, scale))
    }
}

/// Its children inside [`Insets`] (Flutter's `Padding`).
///
/// Each inset is rounded to whole device pixels first. Each child is
/// committed under the node's constraints less the insets (never below 0),
/// the node is as large as the largest child plus the insets, and each
/// child sits at the top left inset, so a child that fills its constraints
/// ends the right inset before the node's edge.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Padding {
    /// The space inside each edge.
    pub insets: Insets,
}

impl Body for Padding {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (c, scale) = (cx.constraints(), cx.scale());
        let [left, top, right, bottom] = self.insets.pixels(scale);
        let (across, down) = (left + right, top + bottom);
        let less = |value: f32, inset: u64| {
            if value.is_finite() {
                pixels(value, scale).saturating_sub(inset) as f32 / scale
            } else {
                value
            }
        };
        let inner = Constraints {
            min: Size::new(less(c.min.width, across), less(c.min.height, down)),
            max: Size::new(less(c.max.width, across), less(c.max.height, down)),
        };
        let size = largest(cx, inner);
        let more = |value: f32, inset: u64| (pixels(value, scale) + inset) as f32 / scale;
        c.constrain(Size::new(more(size.width, across), more(size.height, down)))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let scale = cx.scale();
        let [left, top, ..] = self.insets.pixels(scale);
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
    pub const fn new(min: Size, max: Size) -> Self {
        Self { min, max }
    }

    /// Exactly `size`.
    pub const fn fixed(size: Size) -> Self {
        Self::new(size, size)
    }

    /// Exactly `width` across, any height.
    pub const fn width(width: f32) -> Self {
        Self::new(Size::new(width, 0.0), Size::new(width, f32::INFINITY))
    }

    /// Exactly `height` down, any width.
    pub const fn height(height: f32) -> Self {
        Self::new(Size::new(0.0, height), Size::new(f32::INFINITY, height))
    }

    /// At least `min`.
    pub const fn at_least(min: Size) -> Self {
        Self::new(min, Size::new(f32::INFINITY, f32::INFINITY))
    }

    /// At most `max`.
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
