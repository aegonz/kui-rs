//! Core geometry types for layout calculations.
//!
//! This module provides the fundamental types used throughout the layout system:
//! - [`Point`] - A 2D coordinate
//! - [`Size`] - Width and height dimensions
//! - [`Rect`] - A rectangle defined by origin and size
//! - [`Align`] - Single-axis alignment (Min/Center/Max)
//! - [`Align2`] - Two-axis alignment for anchoring
//! - [`EdgeInsets`] - Padding/margin on all four edges
//! - [`CornerRadii`] - Border radius for each corner

use std::ops::{Add, Sub};

use smallvec::SmallVec;

/// A point in 2D space.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    /// Origin point (0, 0).
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// Create a new point.
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Create a point from a tuple.
    #[inline]
    pub const fn from_tuple((x, y): (f32, f32)) -> Self {
        Self { x, y }
    }

    /// Convert to tuple.
    #[inline]
    pub const fn to_tuple(self) -> (f32, f32) {
        (self.x, self.y)
    }

    /// Distance to another point.
    #[inline]
    pub fn distance(self, other: Self) -> f32 {
        let dx = other.x - self.x;
        let dy = other.y - self.y;
        (dx * dx + dy * dy).sqrt()
    }

    /// Linear interpolation between two points.
    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }

    /// Offset by a vector.
    #[inline]
    pub fn offset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }
}

impl Add for Point {
    type Output = Self;

    #[inline]
    fn add(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }
}

impl Sub for Point {
    type Output = Self;

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }
}

impl From<(f32, f32)> for Point {
    #[inline]
    fn from((x, y): (f32, f32)) -> Self {
        Self { x, y }
    }
}

impl From<Point> for (f32, f32) {
    #[inline]
    fn from(p: Point) -> Self {
        (p.x, p.y)
    }
}

/// A 2D size with width and height.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    /// Zero size.
    pub const ZERO: Self = Self {
        width: 0.0,
        height: 0.0,
    };

    /// Infinite size (for unconstrained layouts).
    pub const INFINITY: Self = Self {
        width: f32::INFINITY,
        height: f32::INFINITY,
    };

    /// Create a new size.
    #[inline]
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    /// Create a square size.
    #[inline]
    pub const fn square(side: f32) -> Self {
        Self {
            width: side,
            height: side,
        }
    }

    /// Check if the size is zero.
    #[inline]
    pub fn is_zero(self) -> bool {
        self.width == 0.0 && self.height == 0.0
    }

    /// Check if the size is finite (not infinite or NaN).
    #[inline]
    pub fn is_finite(self) -> bool {
        self.width.is_finite() && self.height.is_finite()
    }

    /// Area of the size.
    #[inline]
    pub fn area(self) -> f32 {
        self.width * self.height
    }

    /// Component-wise minimum.
    #[inline]
    pub fn min(self, other: Self) -> Self {
        Self {
            width: self.width.min(other.width),
            height: self.height.min(other.height),
        }
    }

    /// Component-wise maximum.
    #[inline]
    pub fn max(self, other: Self) -> Self {
        Self {
            width: self.width.max(other.width),
            height: self.height.max(other.height),
        }
    }

    /// Clamp size between min and max.
    #[inline]
    pub fn clamp(self, min: Self, max: Self) -> Self {
        Self {
            width: self.width.clamp(min.width, max.width),
            height: self.height.clamp(min.height, max.height),
        }
    }

    /// Expand by edge insets (add padding).
    #[inline]
    pub fn expand(self, insets: EdgeInsets) -> Self {
        Self {
            width: self.width + insets.horizontal(),
            height: self.height + insets.vertical(),
        }
    }

    /// Shrink by edge insets (subtract padding).
    #[inline]
    pub fn shrink(self, insets: EdgeInsets) -> Self {
        Self {
            width: (self.width - insets.horizontal()).max(0.0),
            height: (self.height - insets.vertical()).max(0.0),
        }
    }
}

impl From<(f32, f32)> for Size {
    #[inline]
    fn from((width, height): (f32, f32)) -> Self {
        Self { width, height }
    }
}

impl From<Size> for (f32, f32) {
    #[inline]
    fn from(s: Size) -> Self {
        (s.width, s.height)
    }
}

/// A rectangle defined by its origin (top-left) and size.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    /// Zero rectangle at origin.
    pub const ZERO: Self = Self {
        origin: Point::ZERO,
        size: Size::ZERO,
    };

    /// Infinite rectangle (covers all space, never culls).
    ///
    /// Represented with large-FINITE coordinates (±1e30, the same trick
    /// as the GPU batcher's `EVERYTHING_BOUNDS`) rather than IEEE
    /// infinities: with `origin = -inf` and `size = +inf`,
    /// [`Rect::right`] evaluates `-inf + inf = NaN`, every comparison
    /// against NaN is false, and `intersects`/`contains`/`contains_rect`
    /// all answer "never" — the exact inverse of the documented
    /// semantics (audit J13). 1e30 dwarfs any real layout coordinate
    /// while keeping all edge math finite.
    pub const INFINITE: Self = Self {
        origin: Point::new(-1.0e30, -1.0e30),
        size: Size::new(2.0e30, 2.0e30),
    };

    /// Create a new rectangle.
    #[inline]
    pub const fn new(origin: Point, size: Size) -> Self {
        Self { origin, size }
    }

    /// Create from position and size values.
    #[inline]
    pub const fn from_xywh(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            origin: Point::new(x, y),
            size: Size::new(width, height),
        }
    }

    /// Create from two corner points.
    #[inline]
    pub fn from_points(p1: Point, p2: Point) -> Self {
        let min_x = p1.x.min(p2.x);
        let min_y = p1.y.min(p2.y);
        let max_x = p1.x.max(p2.x);
        let max_y = p1.y.max(p2.y);
        Self {
            origin: Point::new(min_x, min_y),
            size: Size::new(max_x - min_x, max_y - min_y),
        }
    }

    /// Create from center point and size.
    #[inline]
    pub fn from_center(center: Point, size: Size) -> Self {
        Self {
            origin: Point::new(center.x - size.width / 2.0, center.y - size.height / 2.0),
            size,
        }
    }

    /// Left edge x-coordinate.
    #[inline]
    pub fn left(&self) -> f32 {
        self.origin.x
    }

    /// Right edge x-coordinate.
    #[inline]
    pub fn right(&self) -> f32 {
        self.origin.x + self.size.width
    }

    /// Top edge y-coordinate.
    #[inline]
    pub fn top(&self) -> f32 {
        self.origin.y
    }

    /// Bottom edge y-coordinate.
    #[inline]
    pub fn bottom(&self) -> f32 {
        self.origin.y + self.size.height
    }

    /// Width of the rectangle.
    #[inline]
    pub fn width(&self) -> f32 {
        self.size.width
    }

    /// Height of the rectangle.
    #[inline]
    pub fn height(&self) -> f32 {
        self.size.height
    }

    /// Top-left corner.
    #[inline]
    pub fn top_left(&self) -> Point {
        self.origin
    }

    /// Top-right corner.
    #[inline]
    pub fn top_right(&self) -> Point {
        Point::new(self.right(), self.top())
    }

    /// Bottom-left corner.
    #[inline]
    pub fn bottom_left(&self) -> Point {
        Point::new(self.left(), self.bottom())
    }

    /// Bottom-right corner.
    #[inline]
    pub fn bottom_right(&self) -> Point {
        Point::new(self.right(), self.bottom())
    }

    /// Center point of the rectangle.
    #[inline]
    pub fn center(&self) -> Point {
        Point::new(
            self.origin.x + self.size.width / 2.0,
            self.origin.y + self.size.height / 2.0,
        )
    }

    /// Check if the rectangle is empty (zero area).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.size.width <= 0.0 || self.size.height <= 0.0
    }

    /// Check if a point is inside the rectangle.
    #[inline]
    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.left()
            && point.x <= self.right()
            && point.y >= self.top()
            && point.y <= self.bottom()
    }

    /// Check if this rectangle fully contains another rectangle.
    #[inline]
    pub fn contains_rect(&self, other: &Rect) -> bool {
        other.left() >= self.left()
            && other.right() <= self.right()
            && other.top() >= self.top()
            && other.bottom() <= self.bottom()
    }

    /// Check if this rectangle intersects with another.
    #[inline]
    pub fn intersects(&self, other: &Rect) -> bool {
        self.left() < other.right()
            && self.right() > other.left()
            && self.top() < other.bottom()
            && self.bottom() > other.top()
    }

    /// Return the intersection of two rectangles, or None if they don't intersect.
    #[inline]
    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let left = self.left().max(other.left());
        let top = self.top().max(other.top());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());

        if left < right && top < bottom {
            Some(Rect::from_xywh(left, top, right - left, bottom - top))
        } else {
            None
        }
    }

    /// Return the bounding rectangle that contains both rectangles.
    #[inline]
    pub fn union(&self, other: &Rect) -> Rect {
        let left = self.left().min(other.left());
        let top = self.top().min(other.top());
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Rect::from_xywh(left, top, right - left, bottom - top)
    }

    /// Return up to 4 axis-aligned rectangles representing `self - other`.
    ///
    /// Result semantics:
    /// - If `other` fully contains `self`, returns an empty `SmallVec` —
    ///   nothing remains.
    /// - If `self` and `other` don't overlap, returns `[self]` — `other`
    ///   removes nothing.
    /// - Otherwise returns 1–4 sub-rectangles whose union exactly equals
    ///   the uncovered portion of `self` (the part of `self` not inside
    ///   `other`).
    ///
    /// The sub-rectangles tile the uncovered region as up to four strips
    /// (top / bottom / left / right of the intersection). Used by the
    /// CPU occlusion-cull pass
    /// (`crates/kui/src/render/gpu/unified/occlusion.rs`) which walks
    /// query rects through a set of opaque region rects to decide whether
    /// to drop occluded primitives.
    #[inline]
    pub fn subtract(&self, other: Rect) -> SmallVec<[Rect; 4]> {
        let mut out: SmallVec<[Rect; 4]> = SmallVec::new();
        // Degenerate self (empty area): nothing to keep, return empty —
        // matches the "fully covered" branch (an empty rect is trivially
        // "covered" by anything, including itself).
        if self.is_empty() {
            return out;
        }
        let Some(inter) = self.intersection(&other) else {
            // No overlap: nothing is removed.
            out.push(*self);
            return out;
        };
        // Top strip: from self.top to inter.top, spanning self's full width.
        if inter.top() > self.top() {
            out.push(Rect::from_xywh(
                self.left(),
                self.top(),
                self.width(),
                inter.top() - self.top(),
            ));
        }
        // Bottom strip: from inter.bottom to self.bottom.
        if inter.bottom() < self.bottom() {
            out.push(Rect::from_xywh(
                self.left(),
                inter.bottom(),
                self.width(),
                self.bottom() - inter.bottom(),
            ));
        }
        // Left strip: between top and bottom strips, x from self.left to inter.left.
        if inter.left() > self.left() {
            out.push(Rect::from_xywh(
                self.left(),
                inter.top(),
                inter.left() - self.left(),
                inter.height(),
            ));
        }
        // Right strip: x from inter.right to self.right.
        if inter.right() < self.right() {
            out.push(Rect::from_xywh(
                inter.right(),
                inter.top(),
                self.right() - inter.right(),
                inter.height(),
            ));
        }
        out
    }

    /// Offset the rectangle by a delta.
    #[inline]
    pub fn offset(&self, dx: f32, dy: f32) -> Self {
        Self {
            origin: self.origin.offset(dx, dy),
            size: self.size,
        }
    }

    /// Translate the rectangle by a delta (alias for offset).
    #[inline]
    pub fn translate(&self, dx: f32, dy: f32) -> Self {
        self.offset(dx, dy)
    }

    /// Maximum x-coordinate (alias for right).
    #[inline]
    pub fn max_x(&self) -> f32 {
        self.right()
    }

    /// Maximum y-coordinate (alias for bottom).
    #[inline]
    pub fn max_y(&self) -> f32 {
        self.bottom()
    }

    /// Inset the rectangle by edge insets (shrink).
    #[inline]
    pub fn inset(&self, insets: EdgeInsets) -> Self {
        Self {
            origin: Point::new(self.origin.x + insets.left, self.origin.y + insets.top),
            size: self.size.shrink(insets),
        }
    }

    /// Outset the rectangle by edge insets (expand).
    #[inline]
    pub fn outset(&self, insets: EdgeInsets) -> Self {
        Self {
            origin: Point::new(self.origin.x - insets.left, self.origin.y - insets.top),
            size: self.size.expand(insets),
        }
    }

    /// Get a point within the rectangle based on alignment.
    #[inline]
    pub fn point_at(&self, align: Align2) -> Point {
        Point::new(
            match align.horizontal() {
                Align::Min => self.left(),
                Align::Center => self.center().x,
                Align::Max => self.right(),
            },
            match align.vertical() {
                Align::Min => self.top(),
                Align::Center => self.center().y,
                Align::Max => self.bottom(),
            },
        )
    }

    /// Align a size within this rectangle, returning the positioned rect.
    #[inline]
    pub fn align_size(&self, size: Size, align: Align2) -> Rect {
        let x = match align.horizontal() {
            Align::Min => self.left(),
            Align::Center => self.center().x - size.width / 2.0,
            Align::Max => self.right() - size.width,
        };
        let y = match align.vertical() {
            Align::Min => self.top(),
            Align::Center => self.center().y - size.height / 2.0,
            Align::Max => self.bottom() - size.height,
        };
        Rect::new(Point::new(x, y), size)
    }

    /// Check that bounds are LOCAL (relative to parent), reporting overflow
    /// via the structured [`crate::layout::overflow_sink`] sink rather than
    /// panicking.
    ///
    /// Two distinct conditions are evaluated:
    ///
    /// 1. **Impossible value** — if `|origin|` exceeds `1e6` on either axis,
    ///    a `debug_assert!` panics in debug builds. That magnitude only
    ///    happens when an absolute screen coordinate (or worse, an
    ///    uninitialised value) has leaked into a local-bounds slot.
    /// 2. **Suspicious overflow** — if `|origin|` exceeds
    ///    `max(2 × container_dim, 100)` on either axis, a
    ///    [`LayoutOverflowEvent`](crate::layout::LayoutOverflowEvent) is
    ///    recorded on the optional thread-local sink and a `tracing::warn!`
    ///    is emitted. This is a *report*, not an error — small viewports
    ///    with natural-width children legitimately produce this shape, and
    ///    a panic would be too aggressive.
    ///
    /// In release builds the function is a no-op.
    ///
    /// # Arguments
    ///
    /// * `container_size` — the size of the parent container.
    /// * `context` — name of the container (`"Stack"`, `"Padding"`, …).
    #[cfg(debug_assertions)]
    pub fn check_local_bounds(&self, container_size: Size, context: &'static str) {
        // True invariant: any local-bounds value > ABSOLUTE_PANIC_THRESHOLD
        // is almost certainly an absolute screen coordinate (or NaN/inf)
        // accidentally stored in a local-bounds slot.
        const ABSOLUTE_PANIC_THRESHOLD: f32 = 1.0e6;
        debug_assert!(
            self.origin.x.is_finite() && self.origin.x.abs() <= ABSOLUTE_PANIC_THRESHOLD,
            "[{context}] Child bounds origin.x ({:.1}) is not a plausible local coordinate (container width: {:.1})",
            self.origin.x,
            container_size.width,
        );
        debug_assert!(
            self.origin.y.is_finite() && self.origin.y.abs() <= ABSOLUTE_PANIC_THRESHOLD,
            "[{context}] Child bounds origin.y ({:.1}) is not a plausible local coordinate (container height: {:.1})",
            self.origin.y,
            container_size.height,
        );

        // Soft heuristic: report (don't panic) when the local origin sits
        // outside the viewport-relative comfort zone. Reports flow through
        // the overflow sink so tests can assert on them and prod can read
        // the `tracing::warn!` log.
        let x_threshold = (container_size.width * 2.0).max(100.0);
        let y_threshold = (container_size.height * 2.0).max(100.0);
        if self.origin.x.abs() > x_threshold || self.origin.y.abs() > y_threshold {
            crate::layout::overflow_sink::record_overflow(crate::layout::LayoutOverflowEvent {
                container_type: context,
                container_origin: crate::layout::Point::ZERO,
                container_size,
                local_origin: self.origin,
                child_size: self.size,
            });
        }
    }

    /// No-op in release builds.
    #[cfg(not(debug_assertions))]
    #[inline]
    pub fn check_local_bounds(&self, _container_size: Size, _context: &'static str) {}
}

/// Single-axis alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Align {
    /// Align to the minimum edge (left or top).
    #[default]
    Min,
    /// Align to center.
    Center,
    /// Align to the maximum edge (right or bottom).
    Max,
}

impl Align {
    /// Left alignment (alias for Min).
    pub const LEFT: Self = Self::Min;
    /// Right alignment (alias for Max).
    pub const RIGHT: Self = Self::Max;
    /// Top alignment (alias for Min).
    pub const TOP: Self = Self::Min;
    /// Bottom alignment (alias for Max).
    pub const BOTTOM: Self = Self::Max;

    /// Convert to a factor: 0.0 for Min, 0.5 for Center, 1.0 for Max.
    #[inline]
    pub fn to_factor(self) -> f32 {
        match self {
            Self::Min => 0.0,
            Self::Center => 0.5,
            Self::Max => 1.0,
        }
    }

    /// Convert to a sign: -1.0 for Min, 0.0 for Center, 1.0 for Max.
    #[inline]
    pub fn to_sign(self) -> f32 {
        match self {
            Self::Min => -1.0,
            Self::Center => 0.0,
            Self::Max => 1.0,
        }
    }

    /// Flip the alignment (Min <-> Max, Center stays).
    #[inline]
    pub fn flip(self) -> Self {
        match self {
            Self::Min => Self::Max,
            Self::Center => Self::Center,
            Self::Max => Self::Min,
        }
    }

    /// Align a size within a range, returning the start position.
    #[inline]
    pub fn align_in_range(self, size: f32, range_start: f32, range_end: f32) -> f32 {
        let range_size = range_end - range_start;
        match self {
            Self::Min => range_start,
            Self::Center => range_start + (range_size - size) / 2.0,
            Self::Max => range_end - size,
        }
    }
}

/// Two-dimensional alignment for anchoring content.
///
/// Combines horizontal and vertical alignment into a single type.
/// Used for positioning text, anchoring overlays, and aligning content within containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Align2 {
    pub horizontal: Align,
    pub vertical: Align,
}

impl Align2 {
    // All 9 alignment combinations
    pub const LEFT_TOP: Self = Self {
        horizontal: Align::Min,
        vertical: Align::Min,
    };
    pub const CENTER_TOP: Self = Self {
        horizontal: Align::Center,
        vertical: Align::Min,
    };
    pub const RIGHT_TOP: Self = Self {
        horizontal: Align::Max,
        vertical: Align::Min,
    };
    pub const LEFT_CENTER: Self = Self {
        horizontal: Align::Min,
        vertical: Align::Center,
    };
    pub const CENTER_CENTER: Self = Self {
        horizontal: Align::Center,
        vertical: Align::Center,
    };
    pub const RIGHT_CENTER: Self = Self {
        horizontal: Align::Max,
        vertical: Align::Center,
    };
    pub const LEFT_BOTTOM: Self = Self {
        horizontal: Align::Min,
        vertical: Align::Max,
    };
    pub const CENTER_BOTTOM: Self = Self {
        horizontal: Align::Center,
        vertical: Align::Max,
    };
    pub const RIGHT_BOTTOM: Self = Self {
        horizontal: Align::Max,
        vertical: Align::Max,
    };

    /// Create a new alignment.
    #[inline]
    pub const fn new(horizontal: Align, vertical: Align) -> Self {
        Self {
            horizontal,
            vertical,
        }
    }

    /// Get horizontal alignment.
    #[inline]
    pub const fn horizontal(&self) -> Align {
        self.horizontal
    }

    /// Get vertical alignment.
    #[inline]
    pub const fn vertical(&self) -> Align {
        self.vertical
    }

    /// Flip horizontally (left <-> right).
    #[inline]
    pub fn flip_horizontal(self) -> Self {
        Self {
            horizontal: self.horizontal.flip(),
            vertical: self.vertical,
        }
    }

    /// Flip vertically (top <-> bottom).
    #[inline]
    pub fn flip_vertical(self) -> Self {
        Self {
            horizontal: self.horizontal,
            vertical: self.vertical.flip(),
        }
    }

    /// Flip both axes.
    #[inline]
    pub fn flip(self) -> Self {
        Self {
            horizontal: self.horizontal.flip(),
            vertical: self.vertical.flip(),
        }
    }

    /// Anchor a rectangle at a position.
    ///
    /// The alignment determines which point of the rectangle is placed at the position.
    /// For example, `RIGHT_TOP` means the right-top corner of the rect will be at `pos`.
    #[inline]
    pub fn anchor_rect(self, pos: Point, size: Size) -> Rect {
        let x = match self.horizontal {
            Align::Min => pos.x,
            Align::Center => pos.x - size.width / 2.0,
            Align::Max => pos.x - size.width,
        };
        let y = match self.vertical {
            Align::Min => pos.y,
            Align::Center => pos.y - size.height / 2.0,
            Align::Max => pos.y - size.height,
        };
        Rect::new(Point::new(x, y), size)
    }
}

/// Padding/margin values for all four edges.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeInsets {
    /// Zero insets.
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    /// Create uniform insets on all edges.
    #[inline]
    pub const fn all(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// Create symmetric insets (horizontal and vertical).
    #[inline]
    pub const fn symmetric(horizontal: f32, vertical: f32) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }

    /// Create insets with specific values for each edge.
    #[inline]
    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Create horizontal-only insets.
    #[inline]
    pub const fn horizontal_only(value: f32) -> Self {
        Self {
            top: 0.0,
            right: value,
            bottom: 0.0,
            left: value,
        }
    }

    /// Create vertical-only insets.
    #[inline]
    pub const fn vertical_only(value: f32) -> Self {
        Self {
            top: value,
            right: 0.0,
            bottom: value,
            left: 0.0,
        }
    }

    /// Total horizontal insets (left + right).
    #[inline]
    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }

    /// Total vertical insets (top + bottom).
    #[inline]
    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }

    /// Check if all insets are zero.
    #[inline]
    pub fn is_zero(&self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
}

/// Border radius for each corner of a rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CornerRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl CornerRadii {
    /// No rounding (sharp corners).
    pub const ZERO: Self = Self {
        top_left: 0.0,
        top_right: 0.0,
        bottom_right: 0.0,
        bottom_left: 0.0,
    };

    /// Create uniform corner radii.
    #[inline]
    pub const fn all(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// Create corner radii with specific values.
    #[inline]
    pub const fn new(top_left: f32, top_right: f32, bottom_right: f32, bottom_left: f32) -> Self {
        Self {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    /// Create top-only rounded corners.
    #[inline]
    pub const fn top(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: 0.0,
            bottom_left: 0.0,
        }
    }

    /// Create bottom-only rounded corners.
    #[inline]
    pub const fn bottom(radius: f32) -> Self {
        Self {
            top_left: 0.0,
            top_right: 0.0,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// Create left-only rounded corners.
    #[inline]
    pub const fn left(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: 0.0,
            bottom_right: 0.0,
            bottom_left: radius,
        }
    }

    /// Create right-only rounded corners.
    #[inline]
    pub const fn right(radius: f32) -> Self {
        Self {
            top_left: 0.0,
            top_right: radius,
            bottom_right: radius,
            bottom_left: 0.0,
        }
    }

    /// Check if all corners are zero (no rounding).
    #[inline]
    pub fn is_zero(&self) -> bool {
        self.top_left == 0.0
            && self.top_right == 0.0
            && self.bottom_right == 0.0
            && self.bottom_left == 0.0
    }

    /// Check if all corners have the same radius.
    #[inline]
    pub fn is_uniform(&self) -> bool {
        self.top_left == self.top_right
            && self.top_right == self.bottom_right
            && self.bottom_right == self.bottom_left
    }

    /// Get uniform radius if all corners are the same, None otherwise.
    #[inline]
    pub fn uniform(&self) -> Option<f32> {
        if self.is_uniform() {
            Some(self.top_left)
        } else {
            None
        }
    }

    /// Clamp radii to fit within a size (prevents overlapping corners).
    #[inline]
    pub fn clamp_to_size(&self, size: Size) -> Self {
        let max_horizontal = size.width / 2.0;
        let max_vertical = size.height / 2.0;
        let max_radius = max_horizontal.min(max_vertical);

        Self {
            top_left: self.top_left.min(max_radius),
            top_right: self.top_right.min(max_radius),
            bottom_right: self.bottom_right.min(max_radius),
            bottom_left: self.bottom_left.min(max_radius),
        }
    }
}

impl From<f32> for CornerRadii {
    #[inline]
    fn from(radius: f32) -> Self {
        Self::all(radius)
    }
}

#[cfg(test)]
mod tests;
