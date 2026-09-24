//! Viewport for visibility culling during rendering.
//!
//! The [`Viewport`] represents the visible region of the UI and is used
//! to cull elements that are outside the visible area, improving render
//! performance for large UIs or scrolling content.

use super::Rect;

/// Represents the visible viewport for culling decisions.
///
/// Used during rendering to skip elements that are completely outside
/// the visible area. Includes a configurable margin to ensure smooth
/// scrolling (elements are rendered slightly before they become visible).
///
/// # Example
///
/// ```
/// use kui::layout::{Rect, Viewport};
///
/// // Create a viewport for a 800x600 window
/// let viewport = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
///
/// // Check if a rect is visible
/// let element_bounds = Rect::from_xywh(100.0, 100.0, 50.0, 50.0);
/// assert!(viewport.is_visible(element_bounds));
///
/// // Element completely outside is not visible
/// let offscreen = Rect::from_xywh(1000.0, 1000.0, 50.0, 50.0);
/// assert!(!viewport.is_visible(offscreen));
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    /// Visible region in global coordinates.
    pub bounds: Rect,
    /// Additional margin for culling (render elements slightly outside view).
    /// This ensures smooth scrolling by pre-rendering elements before they
    /// become visible.
    pub margin: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self::INFINITE
    }
}

impl Viewport {
    /// An infinite viewport that never culls anything.
    /// Use this when culling is disabled or not needed.
    pub const INFINITE: Self = Self {
        bounds: Rect::INFINITE,
        margin: 0.0,
    };

    /// A zero-sized viewport that culls everything.
    pub const ZERO: Self = Self {
        bounds: Rect::ZERO,
        margin: 0.0,
    };

    /// Default margin for smooth scrolling (50 pixels).
    pub const DEFAULT_MARGIN: f32 = 50.0;

    /// Create a new viewport with default margin.
    ///
    /// # Arguments
    ///
    /// * `bounds` - The visible region in global coordinates
    #[inline]
    pub fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            margin: Self::DEFAULT_MARGIN,
        }
    }

    /// Create a viewport with custom margin.
    ///
    /// # Arguments
    ///
    /// * `bounds` - The visible region in global coordinates
    /// * `margin` - Extra pixels to render outside the visible area
    #[inline]
    pub fn with_margin(bounds: Rect, margin: f32) -> Self {
        Self { bounds, margin }
    }

    /// Create a viewport with no margin (strict culling).
    #[inline]
    pub fn strict(bounds: Rect) -> Self {
        Self {
            bounds,
            margin: 0.0,
        }
    }

    /// Check if a rect is potentially visible (includes margin).
    ///
    /// Returns `true` if any part of the rect might be visible,
    /// accounting for the margin. Use this for render culling.
    #[inline]
    pub fn is_visible(&self, rect: Rect) -> bool {
        // Infinite viewport never culls
        if self.bounds.width().is_infinite() || self.bounds.height().is_infinite() {
            return true;
        }

        // Expand viewport by margin
        let expanded = Rect::from_xywh(
            self.bounds.origin.x - self.margin,
            self.bounds.origin.y - self.margin,
            self.bounds.width() + self.margin * 2.0,
            self.bounds.height() + self.margin * 2.0,
        );

        expanded.intersects(&rect)
    }

    /// Check if a rect is definitely offscreen (no margin).
    ///
    /// Returns `true` if the rect is completely outside the viewport
    /// bounds, ignoring the margin. Use this for strict visibility checks.
    #[inline]
    pub fn is_offscreen(&self, rect: Rect) -> bool {
        // Infinite viewport: nothing is offscreen
        if self.bounds.width().is_infinite() || self.bounds.height().is_infinite() {
            return false;
        }

        rect.max_x() < self.bounds.origin.x
            || rect.max_y() < self.bounds.origin.y
            || rect.origin.x > self.bounds.max_x()
            || rect.origin.y > self.bounds.max_y()
    }

    /// Check if a rect is fully contained within the viewport.
    #[inline]
    pub fn fully_contains(&self, rect: Rect) -> bool {
        self.bounds.contains_rect(&rect)
    }

    /// Intersect this viewport with another rect (e.g., a clip region).
    ///
    /// Returns a new viewport that is the intersection of both,
    /// or None if they don't intersect.
    #[inline]
    pub fn intersect(&self, other: Rect) -> Option<Self> {
        self.bounds.intersection(&other).map(|bounds| Self {
            bounds,
            margin: self.margin,
        })
    }

    /// Translate the viewport by an offset.
    #[inline]
    pub fn translate(&self, dx: f32, dy: f32) -> Self {
        Self {
            bounds: self.bounds.translate(dx, dy),
            margin: self.margin,
        }
    }
}

/// Statistics for visibility culling.
///
/// Use this to monitor culling effectiveness and debug performance issues.
#[derive(Debug, Clone, Copy, Default)]
pub struct CullStats {
    /// Total number of elements processed.
    pub total_elements: u32,
    /// Number of elements culled (not rendered).
    pub culled_elements: u32,
    /// Number of elements actually rendered.
    pub rendered_elements: u32,
}

impl CullStats {
    /// Create new empty stats.
    #[inline]
    pub const fn new() -> Self {
        Self {
            total_elements: 0,
            culled_elements: 0,
            rendered_elements: 0,
        }
    }

    /// Reset all counters to zero.
    #[inline]
    pub fn reset(&mut self) {
        self.total_elements = 0;
        self.culled_elements = 0;
        self.rendered_elements = 0;
    }

    /// Record that an element was processed.
    #[inline]
    pub fn record_element(&mut self, was_rendered: bool) {
        self.total_elements += 1;
        if was_rendered {
            self.rendered_elements += 1;
        } else {
            self.culled_elements += 1;
        }
    }

    /// Get the cull ratio (0.0 = nothing culled, 1.0 = everything culled).
    #[inline]
    pub fn cull_ratio(&self) -> f32 {
        if self.total_elements == 0 {
            0.0
        } else {
            self.culled_elements as f32 / self.total_elements as f32
        }
    }

    /// Get the render ratio (0.0 = nothing rendered, 1.0 = everything rendered).
    #[inline]
    pub fn render_ratio(&self) -> f32 {
        if self.total_elements == 0 {
            0.0
        } else {
            self.rendered_elements as f32 / self.total_elements as f32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Point;

    #[test]
    fn test_viewport_new() {
        let vp = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        assert_eq!(vp.bounds.width(), 800.0);
        assert_eq!(vp.bounds.height(), 600.0);
        assert_eq!(vp.margin, Viewport::DEFAULT_MARGIN);
    }

    #[test]
    fn test_viewport_with_margin() {
        let vp = Viewport::with_margin(Rect::from_xywh(0.0, 0.0, 800.0, 600.0), 100.0);
        assert_eq!(vp.margin, 100.0);
    }

    #[test]
    fn test_viewport_strict() {
        let vp = Viewport::strict(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        assert_eq!(vp.margin, 0.0);
    }

    #[test]
    fn test_viewport_is_visible_inside() {
        let vp = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        let rect = Rect::from_xywh(100.0, 100.0, 50.0, 50.0);
        assert!(vp.is_visible(rect));
    }

    #[test]
    fn test_viewport_is_visible_outside() {
        let vp = Viewport::strict(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        let rect = Rect::from_xywh(1000.0, 1000.0, 50.0, 50.0);
        assert!(!vp.is_visible(rect));
    }

    #[test]
    fn test_viewport_is_visible_with_margin() {
        let vp = Viewport::with_margin(Rect::from_xywh(0.0, 0.0, 800.0, 600.0), 100.0);
        // Just outside bounds but within margin
        let rect = Rect::from_xywh(850.0, 100.0, 50.0, 50.0);
        assert!(vp.is_visible(rect));
    }

    #[test]
    fn test_viewport_is_visible_partial_overlap() {
        let vp = Viewport::strict(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        let rect = Rect::from_xywh(750.0, 550.0, 100.0, 100.0);
        assert!(vp.is_visible(rect));
    }

    #[test]
    fn test_viewport_is_offscreen() {
        let vp = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));

        // Completely to the right
        assert!(vp.is_offscreen(Rect::from_xywh(1000.0, 100.0, 50.0, 50.0)));

        // Completely below
        assert!(vp.is_offscreen(Rect::from_xywh(100.0, 1000.0, 50.0, 50.0)));

        // Completely to the left
        assert!(vp.is_offscreen(Rect::from_xywh(-100.0, 100.0, 50.0, 50.0)));

        // Completely above
        assert!(vp.is_offscreen(Rect::from_xywh(100.0, -100.0, 50.0, 50.0)));
    }

    #[test]
    fn test_viewport_is_offscreen_partial_overlap() {
        let vp = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        let rect = Rect::from_xywh(750.0, 550.0, 100.0, 100.0);
        assert!(!vp.is_offscreen(rect));
    }

    #[test]
    fn test_viewport_infinite_never_culls() {
        let vp = Viewport::INFINITE;
        let rect = Rect::from_xywh(10000.0, 10000.0, 50.0, 50.0);
        assert!(vp.is_visible(rect));
        assert!(!vp.is_offscreen(rect));
    }

    #[test]
    fn test_viewport_fully_contains() {
        let vp = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));

        // Fully inside
        assert!(vp.fully_contains(Rect::from_xywh(100.0, 100.0, 50.0, 50.0)));

        // Partially outside
        assert!(!vp.fully_contains(Rect::from_xywh(750.0, 550.0, 100.0, 100.0)));
    }

    #[test]
    fn test_viewport_intersect() {
        let vp = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));

        // Intersecting clip
        let clip = Rect::from_xywh(100.0, 100.0, 200.0, 200.0);
        let result = vp.intersect(clip).unwrap();
        assert_eq!(result.bounds, clip);
        assert_eq!(result.margin, vp.margin);

        // Non-intersecting clip
        let outside = Rect::from_xywh(1000.0, 1000.0, 50.0, 50.0);
        assert!(vp.intersect(outside).is_none());
    }

    #[test]
    fn test_viewport_translate() {
        let vp = Viewport::new(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        let translated = vp.translate(100.0, 50.0);
        assert_eq!(translated.bounds.origin, Point::new(100.0, 50.0));
        assert_eq!(translated.margin, vp.margin);
    }

    #[test]
    fn test_cull_stats_new() {
        let stats = CullStats::new();
        assert_eq!(stats.total_elements, 0);
        assert_eq!(stats.culled_elements, 0);
        assert_eq!(stats.rendered_elements, 0);
    }

    #[test]
    fn test_cull_stats_record() {
        let mut stats = CullStats::new();

        stats.record_element(true); // rendered
        stats.record_element(true); // rendered
        stats.record_element(false); // culled

        assert_eq!(stats.total_elements, 3);
        assert_eq!(stats.rendered_elements, 2);
        assert_eq!(stats.culled_elements, 1);
    }

    #[test]
    fn test_cull_stats_ratios() {
        let mut stats = CullStats::new();

        stats.record_element(true);
        stats.record_element(false);
        stats.record_element(false);
        stats.record_element(false);

        assert!((stats.cull_ratio() - 0.75).abs() < 0.001);
        assert!((stats.render_ratio() - 0.25).abs() < 0.001);
    }

    #[test]
    fn test_cull_stats_ratios_empty() {
        let stats = CullStats::new();
        assert_eq!(stats.cull_ratio(), 0.0);
        assert_eq!(stats.render_ratio(), 0.0);
    }

    #[test]
    fn test_cull_stats_reset() {
        let mut stats = CullStats::new();
        stats.record_element(true);
        stats.record_element(false);

        stats.reset();

        assert_eq!(stats.total_elements, 0);
        assert_eq!(stats.culled_elements, 0);
        assert_eq!(stats.rendered_elements, 0);
    }
}
