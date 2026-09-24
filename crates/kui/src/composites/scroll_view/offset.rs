//! Scroll offset value type.

/// Scroll offset for both axes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScrollOffset {
    /// Horizontal scroll offset (pixels from left).
    pub x: f32,
    /// Vertical scroll offset (pixels from top).
    pub y: f32,
}

impl ScrollOffset {
    /// Create a new scroll offset.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Zero offset.
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };
}
