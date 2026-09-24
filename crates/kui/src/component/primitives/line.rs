//! Line view for drawing lines.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Size};
use crate::render::RenderContext;
use crate::style::{Color, DashPattern, Stroke};

/// A line view for drawing lines.
///
/// Lines are drawn from (0, 0) to (width, height) within their bounds.
/// For horizontal lines, use `LineView::horizontal()`.
/// For vertical lines, use `LineView::vertical()`.
///
/// # Example
///
/// ```ignore
/// LineView::horizontal(Color::WHITE, 1.0)
/// LineView::new(Point::ZERO, Point::new(100.0, 100.0), Stroke::new(Color::RED, 2.0))
/// ```
#[derive(Debug, Clone)]
pub struct LineView {
    /// Start point (relative to bounds).
    pub start: Point,
    /// End point (relative to bounds).
    pub end: Point,
    /// Stroke style.
    pub stroke: Stroke,
    /// Optional dash pattern.
    pub dash: Option<DashPattern>,
}

impl LineView {
    /// Create a new line from start to end.
    #[inline]
    pub fn new(start: Point, end: Point, stroke: Stroke) -> Self {
        Self {
            start,
            end,
            stroke,
            dash: None,
        }
    }

    /// Create a horizontal line that fills the available width.
    #[inline]
    pub fn horizontal(color: Color, width: f32) -> Self {
        Self {
            start: Point::ZERO,
            end: Point::new(1.0, 0.0), // Will be scaled to actual width
            stroke: Stroke::new(color, width),
            dash: None,
        }
    }

    /// Create a vertical line that fills the available height.
    #[inline]
    pub fn vertical(color: Color, width: f32) -> Self {
        Self {
            start: Point::ZERO,
            end: Point::new(0.0, 1.0), // Will be scaled to actual height
            stroke: Stroke::new(color, width),
            dash: None,
        }
    }

    /// Set the stroke color.
    #[inline]
    pub fn color(mut self, color: Color) -> Self {
        self.stroke.color = color;
        self
    }

    /// Set the stroke width.
    #[inline]
    pub fn width(mut self, width: f32) -> Self {
        self.stroke.width = width;
        self
    }

    /// Set a dash pattern.
    #[inline]
    pub fn dashed(mut self, dash: f32, gap: f32) -> Self {
        self.dash = Some(DashPattern::new(dash, gap));
        self
    }

    /// Set the dash pattern.
    #[inline]
    pub fn dash_pattern(mut self, pattern: DashPattern) -> Self {
        self.dash = Some(pattern);
        self
    }

    /// Check if this is a horizontal line (endpoints have same Y).
    #[inline]
    pub fn is_horizontal(&self) -> bool {
        (self.end.y - self.start.y).abs() < f32::EPSILON
    }

    /// Check if this is a vertical line (endpoints have same X).
    #[inline]
    pub fn is_vertical(&self) -> bool {
        (self.end.x - self.start.x).abs() < f32::EPSILON
    }
}

impl View for LineView {
    type Element = LineElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        LineElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            start: self.start,
            end: self.end,
            stroke: self.stroke,
            dash: self.dash,
            is_horizontal: self.is_horizontal(),
            is_vertical: self.is_vertical(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.start != self.start
            || element.end != self.end
            || element.stroke != self.stroke
            || element.dash != self.dash;

        element.start = self.start;
        element.end = self.end;
        element.stroke = self.stroke;
        element.dash = self.dash;
        element.is_horizontal = self.is_horizontal();
        element.is_vertical = self.is_vertical();
        element.dirty.clear_rebuild();

        changed
    }
}

/// Element backing for [`LineView`].
#[derive(Debug)]
pub struct LineElement {
    id: ElementId,
    dirty: DirtyFlags,
    start: Point,
    end: Point,
    stroke: Stroke,
    dash: Option<DashPattern>,
    is_horizontal: bool,
    is_vertical: bool,
}

impl Element for LineElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Lines are thin - for horizontal lines, use stroke width as height
        // For vertical lines, use stroke width as width
        let desired = if self.is_horizontal {
            // `proposal.width.to_finite(100.0)`: take the bounded width, else 100.
            let width = if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                100.0
            };
            Size::new(width, self.stroke.width)
        } else if self.is_vertical {
            let height = if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                100.0
            };
            Size::new(self.stroke.width, height)
        } else {
            // Diagonal line - compute from endpoints.
            let dx = (self.end.x - self.start.x).abs();
            let dy = (self.end.y - self.start.y).abs();
            Size::new(dx, dy)
        };
        constraints.constrain(desired)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if self.stroke.is_none() || size.width <= 0.0 || size.height <= 0.0 {
            return;
        }

        // Scale line to local bounds (origin at 0,0)
        let start = Point::new(self.start.x * size.width, self.start.y * size.height);
        let end = Point::new(self.end.x * size.width, self.end.y * size.height);

        // Special handling for axis-aligned lines to ensure crisp rendering
        let (start, end) = if self.is_horizontal {
            let y = size.height / 2.0;
            (Point::new(0.0, y), Point::new(size.width, y))
        } else if self.is_vertical {
            let x = size.width / 2.0;
            (Point::new(x, 0.0), Point::new(x, size.height))
        } else {
            (start, end)
        };

        if let Some(dash) = self.dash {
            ctx.draw_dashed_line(start, end, self.stroke, dash);
        } else {
            ctx.draw_line(start, end, self.stroke);
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;

    #[test]
    fn test_line_view_new() {
        let view = LineView::new(
            Point::ZERO,
            Point::new(100.0, 100.0),
            Stroke::new(Color::WHITE, 1.0),
        );
        assert_eq!(view.start, Point::ZERO);
        assert_eq!(view.end, Point::new(100.0, 100.0));
    }

    #[test]
    fn test_line_view_horizontal() {
        let view = LineView::horizontal(Color::WHITE, 1.0);
        assert!(view.is_horizontal());
        assert!(!view.is_vertical());
    }

    #[test]
    fn test_line_view_vertical() {
        let view = LineView::vertical(Color::WHITE, 1.0);
        assert!(!view.is_horizontal());
        assert!(view.is_vertical());
    }

    #[test]
    fn test_line_view_dashed() {
        let view = LineView::horizontal(Color::WHITE, 1.0).dashed(4.0, 4.0);
        assert!(view.dash.is_some());
    }

    #[test]
    fn test_line_view_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = LineView::horizontal(Color::WHITE, 1.0);
        let element = view.build(&mut ctx);
        assert!(element.is_horizontal);
    }

    #[test]
    fn test_line_view_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view1 = LineView::horizontal(Color::WHITE, 1.0);
        let mut element = view1.build(&mut ctx);

        let view2 = LineView::horizontal(Color::RED, 2.0);
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.stroke.color, Color::RED);
    }

    #[test]
    fn test_line_element_layout_horizontal() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = LineElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            start: Point::ZERO,
            end: Point::new(1.0, 0.0),
            stroke: Stroke::new(Color::WHITE, 2.0),
            dash: None,
            is_horizontal: true,
            is_vertical: false,
        };

        let size = element.layout(BoxConstraints::loose(Size::new(200.0, 100.0)), &mut ctx);
        assert_eq!(size.width, 200.0);
        assert_eq!(size.height, 2.0);
    }

    #[test]
    fn test_line_element_layout_vertical() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = LineElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            start: Point::ZERO,
            end: Point::new(0.0, 1.0),
            stroke: Stroke::new(Color::WHITE, 2.0),
            dash: None,
            is_horizontal: false,
            is_vertical: true,
        };

        let size = element.layout(BoxConstraints::loose(Size::new(100.0, 200.0)), &mut ctx);
        assert_eq!(size.width, 2.0);
        assert_eq!(size.height, 200.0);
    }

    #[test]
    fn test_line_element_render() {
        let mut render_ctx = RenderContext::new();
        let element = LineElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            start: Point::ZERO,
            end: Point::new(1.0, 0.0),
            stroke: Stroke::new(Color::WHITE, 1.0),
            dash: None,
            is_horizontal: true,
            is_vertical: false,
        };

        element.render(&mut render_ctx, Size::new(100.0, 10.0));
        assert_eq!(render_ctx.len(), 1);
    }

    #[test]
    fn test_line_element_render_dashed() {
        let mut render_ctx = RenderContext::new();
        let element = LineElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            start: Point::ZERO,
            end: Point::new(1.0, 0.0),
            stroke: Stroke::new(Color::WHITE, 1.0),
            dash: Some(DashPattern::new(4.0, 4.0)),
            is_horizontal: true,
            is_vertical: false,
        };

        element.render(&mut render_ctx, Size::new(100.0, 10.0));
        assert_eq!(render_ctx.len(), 1);
    }
}
