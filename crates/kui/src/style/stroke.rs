//! Stroke styling for lines and borders.
//!
//! Provides types for configuring how lines and shape borders are rendered.

use super::Color;

/// The shape used to end open stroked paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineCap {
    /// Ends the stroke exactly at the endpoint.
    #[default]
    Butt,
    /// Adds a semicircular cap centered on the endpoint.
    Round,
    /// Extends the stroke by half its width past the endpoint.
    Square,
}

/// The shape used where two stroked path segments meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineJoin {
    /// Extends outside edges until they meet, limited by the miter limit.
    #[default]
    Miter,
    /// Clips the miter at the miter limit.
    MiterClip,
    /// Uses a rounded join.
    Round,
    /// Uses a beveled join.
    Bevel,
}

/// A stroke style for lines and borders.
///
/// The optional [`dash`](Self::dash) field is `None` for an ordinary solid
/// stroke (the default for every constructor). When `Some`, consumers that
/// support dashing — `LinePrimitive`/`PathPrimitive` and the [`RectView`]
/// border path — render the stroke dashed using the embedded
/// [`DashPattern`]. Consumers that do not support dashing (e.g. the
/// shader-side SDF rounded-rect ring) ignore the field and fall back to a
/// solid stroke.
///
/// [`RectView`]: crate::component::RectView
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    /// The color of the stroke.
    pub color: Color,
    /// The width of the stroke in pixels.
    pub width: f32,
    /// The cap applied to open path endpoints.
    pub line_cap: LineCap,
    /// The join applied where path segments meet.
    pub line_join: LineJoin,
    /// The maximum miter length relative to stroke width.
    pub miter_limit: f32,
    /// Optional dash pattern. `None` (the default) = solid stroke.
    pub dash: Option<DashPattern>,
}

impl Stroke {
    /// No stroke (zero width, transparent).
    pub const NONE: Self = Self {
        color: Color::TRANSPARENT,
        width: 0.0,
        line_cap: LineCap::Butt,
        line_join: LineJoin::Miter,
        miter_limit: 4.0,
        dash: None,
    };

    /// Create a new stroke with the given color and width.
    #[inline]
    pub const fn new(color: Color, width: f32) -> Self {
        Self {
            color,
            width,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
            dash: None,
        }
    }

    /// Create a stroke with a specific width and color.
    #[inline]
    pub const fn solid(width: f32, color: Color) -> Self {
        Self::new(color, width)
    }

    /// Create a dashed stroke with `dash`-on / `gap`-off lengths in pixels.
    #[inline]
    pub const fn dashed(color: Color, width: f32, dash: f32, gap: f32) -> Self {
        Self {
            dash: Some(DashPattern::new(dash, gap)),
            ..Self::new(color, width)
        }
    }

    /// Create a dotted stroke (equal dash and gap of `dot_size` pixels).
    #[inline]
    pub const fn dotted(color: Color, width: f32, dot_size: f32) -> Self {
        Self {
            dash: Some(DashPattern::dotted(dot_size)),
            ..Self::new(color, width)
        }
    }

    /// Check if the stroke is effectively invisible.
    #[inline]
    pub fn is_none(&self) -> bool {
        self.width <= 0.0 || self.color.is_transparent()
    }

    /// Create a new stroke with a different color.
    #[inline]
    pub const fn with_color(self, color: Color) -> Self {
        Self { color, ..self }
    }

    /// Create a new stroke with a different width.
    #[inline]
    pub const fn with_width(self, width: f32) -> Self {
        Self { width, ..self }
    }

    /// Create a new stroke with a different line cap.
    #[inline]
    pub const fn with_line_cap(self, line_cap: LineCap) -> Self {
        Self { line_cap, ..self }
    }

    /// Create a new stroke with a different line join.
    #[inline]
    pub const fn with_line_join(self, line_join: LineJoin) -> Self {
        Self { line_join, ..self }
    }

    /// Create a new stroke with a different miter limit.
    #[inline]
    pub fn with_miter_limit(self, miter_limit: f32) -> Self {
        Self {
            miter_limit: miter_limit.max(1.0),
            ..self
        }
    }

    /// Create a new stroke with width multiplied by `scale`.
    #[inline]
    pub fn scaled_width(self, scale: f32) -> Self {
        Self {
            width: self.width * scale,
            ..self
        }
    }

    /// Create a new stroke with a different dash pattern. Pass `None` to
    /// restore a solid stroke.
    #[inline]
    pub const fn with_dash(self, dash: Option<DashPattern>) -> Self {
        Self { dash, ..self }
    }
}

impl Default for Stroke {
    fn default() -> Self {
        Self::NONE
    }
}

impl From<(Color, f32)> for Stroke {
    #[inline]
    fn from((color, width): (Color, f32)) -> Self {
        Self::new(color, width)
    }
}

/// A dash pattern for dashed/dotted lines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DashPattern {
    /// Length of each dash in pixels.
    pub dash: f32,
    /// Length of each gap in pixels.
    pub gap: f32,
    /// Offset into the pattern (for animation).
    pub offset: f32,
}

impl DashPattern {
    /// Solid line (no dashing).
    pub const SOLID: Option<Self> = None;

    /// Create a new dash pattern.
    #[inline]
    pub const fn new(dash: f32, gap: f32) -> Self {
        Self {
            dash,
            gap,
            offset: 0.0,
        }
    }

    /// Create a dotted pattern (equal dash and gap).
    #[inline]
    pub const fn dotted(size: f32) -> Self {
        Self::new(size, size)
    }

    /// Create a dashed pattern (dash is 3x the gap).
    #[inline]
    pub const fn dashed(gap: f32) -> Self {
        Self::new(gap * 3.0, gap)
    }

    /// Set the offset into the pattern.
    #[inline]
    pub const fn with_offset(self, offset: f32) -> Self {
        Self { offset, ..self }
    }

    /// Total length of one dash+gap cycle.
    #[inline]
    pub fn cycle_length(&self) -> f32 {
        self.dash + self.gap
    }

    /// Check if this is effectively a solid line.
    #[inline]
    pub fn is_solid(&self) -> bool {
        self.gap <= 0.0
    }
}

impl Default for DashPattern {
    fn default() -> Self {
        Self::new(4.0, 4.0)
    }
}

/// Complete line style combining stroke and optional dash pattern.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LineStyle {
    /// The stroke (color and width).
    pub stroke: Stroke,
    /// Optional dash pattern. None = solid line.
    pub dash: Option<DashPattern>,
}

impl LineStyle {
    /// Create a solid line style.
    #[inline]
    pub const fn solid(color: Color, width: f32) -> Self {
        Self {
            stroke: Stroke::new(color, width),
            dash: None,
        }
    }

    /// Create a dashed line style.
    #[inline]
    pub const fn dashed(color: Color, width: f32, dash: f32, gap: f32) -> Self {
        Self {
            stroke: Stroke::new(color, width),
            dash: Some(DashPattern::new(dash, gap)),
        }
    }

    /// Create a dotted line style.
    #[inline]
    pub const fn dotted(color: Color, width: f32, dot_size: f32) -> Self {
        Self {
            stroke: Stroke::new(color, width),
            dash: Some(DashPattern::dotted(dot_size)),
        }
    }

    /// Check if this line style is invisible.
    #[inline]
    pub fn is_none(&self) -> bool {
        self.stroke.is_none()
    }

    /// Set the stroke color.
    #[inline]
    pub const fn with_color(self, color: Color) -> Self {
        Self {
            stroke: self.stroke.with_color(color),
            ..self
        }
    }

    /// Set the stroke width.
    #[inline]
    pub const fn with_width(self, width: f32) -> Self {
        Self {
            stroke: self.stroke.with_width(width),
            ..self
        }
    }

    /// Set the dash pattern.
    #[inline]
    pub const fn with_dash(self, dash: Option<DashPattern>) -> Self {
        Self { dash, ..self }
    }
}

impl From<Stroke> for LineStyle {
    #[inline]
    fn from(stroke: Stroke) -> Self {
        Self { stroke, dash: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod stroke_tests {
        use super::*;

        #[test]
        fn test_stroke_creation() {
            let s = Stroke::new(Color::RED, 2.0);
            assert_eq!(s.color, Color::RED);
            assert_eq!(s.width, 2.0);
        }

        #[test]
        fn test_stroke_none() {
            assert!(Stroke::NONE.is_none());
            assert!(Stroke::new(Color::TRANSPARENT, 1.0).is_none());
            assert!(Stroke::new(Color::RED, 0.0).is_none());
            assert!(!Stroke::new(Color::RED, 1.0).is_none());
        }

        #[test]
        fn test_stroke_with_color() {
            let s = Stroke::new(Color::RED, 2.0).with_color(Color::BLUE);
            assert_eq!(s.color, Color::BLUE);
            assert_eq!(s.width, 2.0);
        }

        #[test]
        fn test_stroke_with_width() {
            let s = Stroke::new(Color::RED, 2.0).with_width(5.0);
            assert_eq!(s.color, Color::RED);
            assert_eq!(s.width, 5.0);
        }

        #[test]
        fn test_stroke_from_tuple() {
            let s: Stroke = (Color::RED, 2.0).into();
            assert_eq!(s.color, Color::RED);
            assert_eq!(s.width, 2.0);
        }

        #[test]
        fn test_stroke_default_is_solid() {
            // A plain stroke carries no dash — existing solid behavior.
            assert!(Stroke::new(Color::RED, 2.0).dash.is_none());
            assert!(Stroke::NONE.dash.is_none());
        }

        #[test]
        fn test_stroke_dashed_builder() {
            let s = Stroke::dashed(Color::RED, 2.0, 4.0, 3.0);
            assert_eq!(s.color, Color::RED);
            assert_eq!(s.width, 2.0);
            let dash = s.dash.expect("dash present");
            assert_eq!(dash.dash, 4.0);
            assert_eq!(dash.gap, 3.0);
        }

        #[test]
        fn test_stroke_with_dash() {
            let s = Stroke::new(Color::RED, 2.0).with_dash(Some(DashPattern::new(5.0, 5.0)));
            let dash = s.dash.expect("dash present");
            assert_eq!(dash.dash, 5.0);
            assert_eq!(dash.gap, 5.0);
            // Clearing the dash restores solid.
            assert!(s.with_dash(None).dash.is_none());
        }

        #[test]
        fn test_stroke_dotted_builder() {
            let s = Stroke::dotted(Color::RED, 2.0, 3.0);
            let dash = s.dash.expect("dash present");
            assert_eq!(dash.dash, 3.0);
            assert_eq!(dash.gap, 3.0);
        }

        #[test]
        fn test_stroke_with_dash_preserves_other_fields() {
            let base = Stroke::new(Color::RED, 2.0)
                .with_line_cap(LineCap::Round)
                .with_line_join(LineJoin::Bevel);
            let dashed = base.with_dash(Some(DashPattern::new(4.0, 4.0)));
            assert_eq!(dashed.line_cap, LineCap::Round);
            assert_eq!(dashed.line_join, LineJoin::Bevel);
            assert_eq!(dashed.color, Color::RED);
            assert_eq!(dashed.width, 2.0);
        }
    }

    mod dash_pattern_tests {
        use super::*;

        #[test]
        fn test_dash_pattern_creation() {
            let d = DashPattern::new(4.0, 2.0);
            assert_eq!(d.dash, 4.0);
            assert_eq!(d.gap, 2.0);
            assert_eq!(d.offset, 0.0);
        }

        #[test]
        fn test_dash_pattern_dotted() {
            let d = DashPattern::dotted(3.0);
            assert_eq!(d.dash, 3.0);
            assert_eq!(d.gap, 3.0);
        }

        #[test]
        fn test_dash_pattern_dashed() {
            let d = DashPattern::dashed(2.0);
            assert_eq!(d.dash, 6.0);
            assert_eq!(d.gap, 2.0);
        }

        #[test]
        fn test_dash_pattern_with_offset() {
            let d = DashPattern::new(4.0, 2.0).with_offset(1.5);
            assert_eq!(d.offset, 1.5);
        }

        #[test]
        fn test_dash_pattern_cycle_length() {
            let d = DashPattern::new(4.0, 2.0);
            assert_eq!(d.cycle_length(), 6.0);
        }

        #[test]
        fn test_dash_pattern_is_solid() {
            assert!(DashPattern::new(4.0, 0.0).is_solid());
            assert!(!DashPattern::new(4.0, 2.0).is_solid());
        }
    }

    mod line_style_tests {
        use super::*;

        #[test]
        fn test_line_style_solid() {
            let ls = LineStyle::solid(Color::RED, 2.0);
            assert_eq!(ls.stroke.color, Color::RED);
            assert_eq!(ls.stroke.width, 2.0);
            assert!(ls.dash.is_none());
        }

        #[test]
        fn test_line_style_dashed() {
            let ls = LineStyle::dashed(Color::RED, 2.0, 4.0, 2.0);
            assert_eq!(ls.stroke.color, Color::RED);
            assert!(ls.dash.is_some());
            let dash = ls.dash.unwrap();
            assert_eq!(dash.dash, 4.0);
            assert_eq!(dash.gap, 2.0);
        }

        #[test]
        fn test_line_style_dotted() {
            let ls = LineStyle::dotted(Color::RED, 2.0, 3.0);
            let dash = ls.dash.unwrap();
            assert_eq!(dash.dash, 3.0);
            assert_eq!(dash.gap, 3.0);
        }

        #[test]
        fn test_line_style_is_none() {
            assert!(LineStyle::solid(Color::TRANSPARENT, 1.0).is_none());
            assert!(LineStyle::solid(Color::RED, 0.0).is_none());
            assert!(!LineStyle::solid(Color::RED, 1.0).is_none());
        }

        #[test]
        fn test_line_style_from_stroke() {
            let s = Stroke::new(Color::RED, 2.0);
            let ls: LineStyle = s.into();
            assert_eq!(ls.stroke, s);
            assert!(ls.dash.is_none());
        }
    }
}
