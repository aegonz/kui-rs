//! `StripedFill` — a primitive that paints a repeating diagonal stripe pattern.
//!
//! Used by consumers that want a striped texture (e.g., disabled-state cell
//! decoration for weekend cells in a calendar) without bringing in a custom
//! shader. The primitive renders a tight rectangle filled with parallel lines at
//! a configurable angle, stripe width, and gap.
//!
//! # Implementation strategy
//!
//! Rather than composing rotated `RectView` stripes (which would require a
//! `ZStack` of rotated views and intermediate allocation), `StripedFill` uses
//! a [`CanvasView`] whose draw closure computes each stripe's endpoints by
//! trigonometry at render time. The approach:
//!
//! 1. Convert `angle_degrees` to radians; compute `(dx, dy)` — the unit vector
//!    along the stripe direction — and `(nx, ny)` — the unit normal, along
//!    which successive stripes are offset.
//! 2. The "step" between adjacent stripe centres is `stripe_width + gap_width`.
//! 3. To cover the full cell at any angle we need stripes from roughly `-diag`
//!    to `+diag` (where `diag` is the diagonal of the bounding box) along the
//!    normal direction. We start at a small negative overshoot and walk in
//!    `step` increments.
//! 4. Each stripe is a `LineView`-style line drawn via `ctx.draw_line()` with
//!    the requested `Stroke`.
//!
//! This produces correct output at all angles without any rotation infrastructure
//! beyond `Transform2D::rotate` (already in `kui::layout`).

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::primitives::CanvasView;
use crate::component::traits::{Element, RebuildOutcome, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Size};
use crate::render::RenderContext;
use crate::style::{Color, Stroke};

/// A fill primitive that renders a repeating diagonal stripe pattern.
///
/// # Example
///
/// ```ignore
/// StripedFill::new(Color::rgba(255, 255, 255, 40))
///     .angle_degrees(-42.0)
///     .stripe_width(1.0)
///     .gap_width(4.0)
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct StripedFill {
    color: Color,
    angle_degrees: f32,
    stripe_width: f32,
    gap_width: f32,
}

impl StripedFill {
    /// Create a `StripedFill` with default parameters: angle −42°, 1 px stripe,
    /// 4 px gap — matches the date-picker weekend-cell mockup.
    #[must_use]
    pub fn new(color: Color) -> Self {
        Self {
            color,
            angle_degrees: -42.0,
            stripe_width: 1.0,
            gap_width: 4.0,
        }
    }

    /// Set the stripe angle in degrees (0° = vertical stripes, 90° = horizontal).
    #[must_use]
    pub fn angle_degrees(mut self, deg: f32) -> Self {
        self.angle_degrees = deg;
        self
    }

    /// Set the stripe width in logical pixels. Clamped to ≥ 0.5.
    #[must_use]
    pub fn stripe_width(mut self, w: f32) -> Self {
        self.stripe_width = w.max(0.5);
        self
    }

    /// Set the gap (spacing between stripes) in logical pixels. Clamped to ≥ 0.
    #[must_use]
    pub fn gap_width(mut self, w: f32) -> Self {
        self.gap_width = w.max(0.0);
        self
    }

    /// Construct the underlying [`CanvasView`] that renders the stripe pattern.
    ///
    /// The canvas recomputes the geometry each frame from `(size, angle, stroke)`
    /// — no intermediate elements or allocation once the arc is created.
    fn into_canvas(self) -> CanvasView {
        let color = self.color;
        let angle_degrees = self.angle_degrees;
        let stripe_width = self.stripe_width;
        let gap_width = self.gap_width;

        CanvasView::new(move |ctx: &mut RenderContext, size: Size| {
            draw_stripes(ctx, size, color, angle_degrees, stripe_width, gap_width);
        })
    }
}

/// Draw the stripe pattern for the given parameters.
///
/// Separated from the closure so it can be tested directly (see unit tests).
///
/// Algorithm:
/// - Rotate the coordinate frame by `angle_degrees` to get the stripe direction
///   `(dx, dy)` and its normal `(nx, ny)`.
/// - Walk along the normal in `step = stripe_width + gap_width` increments,
///   starting far enough back to guarantee full coverage of the bounding-box
///   diagonal.
/// - For each stripe centre position `t` along the normal, compute the two
///   endpoint intersections by projecting to infinity along `(dx, dy)`, then
///   clip the resulting segment to the cell rect with Liang-Barsky before
///   emitting. Lines fully outside the rect are skipped.
fn draw_stripes(
    ctx: &mut RenderContext,
    size: Size,
    color: Color,
    angle_degrees: f32,
    stripe_width: f32,
    gap_width: f32,
) {
    let step = stripe_width + gap_width;
    if step <= 0.0 || size.width <= 0.0 || size.height <= 0.0 {
        return;
    }

    // Angle in radians.  We treat 0° as vertical stripes running top→bottom,
    // with positive angles rotating clockwise toward horizontal.
    let angle_rad = angle_degrees.to_radians();

    // `(dx, dy)` — unit vector along the stripe direction (the long axis).
    // `(nx, ny)` — unit normal (perpendicular), the direction we step between
    // stripes.
    //
    // Convention: angle 0° → stripe direction = (0, 1) (top to bottom),
    // normal = (1, 0) (left to right).
    let (sin_a, cos_a) = angle_rad.sin_cos();
    let dx = sin_a;
    let dy = cos_a;
    let nx = cos_a;
    let ny = -sin_a;

    // Half-diagonal of the bounding box — the furthest any corner can be from
    // the centre, measured along any direction.
    let cx = size.width * 0.5;
    let cy = size.height * 0.5;
    let half_diag = (cx * cx + cy * cy).sqrt();

    // Walk stripe centres across the FULL cell along the normal. Every point of
    // the cell projects onto the normal within ±half_diag of the centre (the
    // diagonal corners hit the extremes at any angle), so spanning
    // [-half_diag, +half_diag] guarantees complete coverage.
    //
    // (A prior version offset this range by the top-left corner's projection,
    // which shifted coverage onto the top-left half of the cell and left the
    // bottom-right as a bare triangle.)
    let start_t = -half_diag;
    let end_t = half_diag + step;

    // Align start to a step boundary for a stable periodic pattern.
    let first_t = start_t - start_t.rem_euclid(step);

    let stroke = Stroke::new(color, stripe_width);

    // Extend the line well beyond the cell boundary so the unbounded segment
    // is guaranteed to span the rect at any angle; we clip to the layout slot
    // below before emitting. Using 2× half_diag as the half-length is the
    // tightest bound that still crosses any rotation of the rect.
    let half_len = half_diag * 2.0 + 1.0;

    let mut t = first_t;
    // Float-step loop: termination guarded by the `step <= 0.0` early
    // return above (line ~167) plus the monotonic `t += step` increment
    // below. `step` is the positive stripe period, so `t` strictly
    // increases each iteration until it exceeds `end_t`.
    #[allow(clippy::while_float)]
    while t <= end_t {
        // Centre of this stripe in cell-local coordinates.
        let sx = cx + t * nx;
        let sy = cy + t * ny;

        let x1 = sx - dx * half_len;
        let y1 = sy - dy * half_len;
        let x2 = sx + dx * half_len;
        let y2 = sy + dy * half_len;

        use crate::layout::Point;
        if let Some(((cx1, cy1), (cx2, cy2))) = clip_line_to_rect((x1, y1), (x2, y2), size) {
            ctx.draw_line(Point::new(cx1, cy1), Point::new(cx2, cy2), stroke);
        }

        t += step;
    }
}

/// Clip a line segment to the axis-aligned rect `[0, 0]`-`[size.width,
/// size.height]` using the Liang-Barsky algorithm.
///
/// Returns `Some((p0', p1'))` with the clipped endpoints, or `None` if the
/// segment lies entirely outside the rect.
///
/// Liang-Barsky parameterises the line as `p(u) = p0 + u·(p1 - p0)` for
/// `u ∈ [0, 1]` and progressively tightens the `[u_min, u_max]` interval by
/// considering each of the four edges as a half-plane constraint. The
/// resulting clipped segment is `p(u_min)`-`p(u_max)`, returned in the order
/// the original endpoints were provided so callers can reason about caps if
/// needed. Coordinates exactly on the boundary are kept (a stripe along
/// `y = 0` is still inside `[0, size.height]`).
fn clip_line_to_rect(
    p0: (f32, f32),
    p1: (f32, f32),
    size: Size,
) -> Option<((f32, f32), (f32, f32))> {
    let (x0, y0) = p0;
    let (x1, y1) = p1;
    let dx = x1 - x0;
    let dy = y1 - y0;

    let mut u_min: f32 = 0.0;
    let mut u_max: f32 = 1.0;

    // Each half-plane constraint contributes (p, q): the segment satisfies
    // `p·u <= q`. When `p == 0` the segment is parallel to that edge and only
    // remains inside if `q >= 0`.
    let edges = [
        (-dx, x0),              // x >= 0     →  -dx·u <=  x0
        (dx, size.width - x0),  // x <= width →   dx·u <=  width - x0
        (-dy, y0),              // y >= 0     →  -dy·u <=  y0
        (dy, size.height - y0), // y <= height→   dy·u <=  height - y0
    ];

    for (p, q) in edges {
        if p == 0.0 {
            if q < 0.0 {
                return None; // parallel and outside this edge
            }
            continue;
        }
        let u = q / p;
        if p < 0.0 {
            // Entering: tighten the lower bound.
            if u > u_max {
                return None;
            }
            if u > u_min {
                u_min = u;
            }
        } else {
            // Exiting: tighten the upper bound.
            if u < u_min {
                return None;
            }
            if u < u_max {
                u_max = u;
            }
        }
    }

    if u_min > u_max {
        return None;
    }

    let cx1 = x0 + u_min * dx;
    let cy1 = y0 + u_min * dy;
    let cx2 = x0 + u_max * dx;
    let cy2 = y0 + u_max * dy;
    Some(((cx1, cy1), (cx2, cy2)))
}

impl View for StripedFill {
    type Element = StripedFillElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        StripedFillElement {
            canvas: self.clone().into_canvas().build(ctx),
            params: self.clone(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        if element.params == *self {
            return RebuildOutcome::NoChange;
        }
        self.clone().into_canvas().rebuild(&mut element.canvas, ctx);
        element.params = self.clone();
        RebuildOutcome::ContentChanged
    }
}

/// Retained canvas and parameters backing [`StripedFill`].
pub struct StripedFillElement {
    canvas: <CanvasView as View>::Element,
    params: StripedFill,
}

impl Element for StripedFillElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.canvas.layout(constraints, ctx)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.canvas.render(ctx, size);
    }

    fn element_id(&self) -> ElementId {
        self.canvas.element_id()
    }

    fn participates_in_hit_testing(&self) -> bool {
        self.canvas.participates_in_hit_testing()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Size;
    use crate::render::RenderContext;
    use crate::style::Color;

    #[test]
    fn equal_parameters_keep_element_and_report_no_change() {
        use crate::component::{Element, RebuildOutcome};
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let view = StripedFill::new(Color::RED);
        let mut element = view.build(&mut ctx);
        let id = element.element_id();
        assert_eq!(
            view.clone().rebuild_outcome(&mut element, &mut ctx),
            RebuildOutcome::NoChange
        );
        assert_eq!(element.element_id(), id);
        assert!(element.children().is_empty());
    }

    #[test]
    fn each_changed_parameter_is_content_and_updates_paint() {
        use crate::component::{Element, RebuildOutcome};
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let original = StripedFill::new(Color::RED);
        for changed in [
            StripedFill::new(Color::BLUE),
            original.clone().angle_degrees(20.0),
            original.clone().stripe_width(3.0),
            original.clone().gap_width(8.0),
        ] {
            let mut element = original.build(&mut ctx);
            let id = element.element_id();
            let mut before = RenderContext::new();
            element.render(&mut before, Size::new(40.0, 40.0));
            assert_eq!(
                changed.rebuild_outcome(&mut element, &mut ctx),
                RebuildOutcome::ContentChanged
            );
            assert_eq!(element.element_id(), id);
            let mut after = RenderContext::new();
            element.render(&mut after, Size::new(40.0, 40.0));
            assert_ne!(before.primitives(), after.primitives());
            assert_eq!(
                changed.rebuild_outcome(&mut element, &mut ctx),
                RebuildOutcome::NoChange
            );
        }
    }

    /// Smoke test: builder methods are chainable and the view compiles.
    #[test]
    fn striped_fill_builds() {
        let _view = StripedFill::new(Color::rgba(0, 0, 0, 128))
            .angle_degrees(-42.0)
            .stripe_width(1.0)
            .gap_width(4.0);
    }

    /// Stripe width clamps to 0.5.
    #[test]
    fn stripe_width_clamps_to_minimum() {
        let view = StripedFill::new(Color::WHITE).stripe_width(0.1);
        assert!((view.stripe_width - 0.5).abs() < f32::EPSILON);
    }

    /// Gap width clamps to 0.
    #[test]
    fn gap_width_clamps_to_zero() {
        let view = StripedFill::new(Color::WHITE).gap_width(-3.0);
        assert!((view.gap_width - 0.0).abs() < f32::EPSILON);
    }

    /// At zero size nothing is drawn.
    #[test]
    fn zero_size_emits_no_primitives() {
        let mut ctx = RenderContext::new();
        draw_stripes(&mut ctx, Size::ZERO, Color::WHITE, -42.0, 1.0, 4.0);
        assert!(ctx.is_empty());
    }

    /// Transparent step (stripe+gap ≤ 0) emits no primitives.
    #[test]
    fn zero_step_emits_no_primitives() {
        let mut ctx = RenderContext::new();
        draw_stripes(
            &mut ctx,
            Size::new(40.0, 40.0),
            Color::WHITE,
            -42.0,
            0.0,
            0.0,
        );
        assert!(ctx.is_empty());
    }

    /// A typical calendar cell (38×38) with default params produces at least
    /// one stripe primitive.
    #[test]
    fn typical_cell_emits_at_least_one_stripe() {
        let mut ctx = RenderContext::new();
        draw_stripes(
            &mut ctx,
            Size::new(38.0, 38.0),
            Color::WHITE,
            -42.0,
            1.0,
            4.0,
        );
        assert!(!ctx.is_empty(), "expected at least one line primitive");
    }

    /// The number of stripes is proportional to the diagonal / step.  For a
    /// 100×100 cell with a step of 10, we expect roughly 20–30 stripes
    /// (diagonal ≈ 141, so 2×141/10 ≈ 28 stripes).
    #[test]
    fn stripe_count_scales_with_cell_size() {
        let mut ctx_small = RenderContext::new();
        draw_stripes(
            &mut ctx_small,
            Size::new(10.0, 10.0),
            Color::WHITE,
            0.0,
            1.0,
            4.0,
        );
        let small_count = ctx_small.len();

        let mut ctx_large = RenderContext::new();
        draw_stripes(
            &mut ctx_large,
            Size::new(80.0, 80.0),
            Color::WHITE,
            0.0,
            1.0,
            4.0,
        );
        let large_count = ctx_large.len();

        assert!(
            large_count > small_count,
            "larger cell ({large_count}) should have more stripes than smaller ({small_count})"
        );
    }

    /// Round-trip through the `View` trait (build) using a minimal
    /// BuildContext.  Verifies the `CanvasView` delegation doesn't panic.
    #[test]
    fn view_build_does_not_panic() {
        use crate::environment::Environment;
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let view = StripedFill::new(Color::rgba(0, 0, 0, 80))
            .angle_degrees(-42.0)
            .stripe_width(1.0)
            .gap_width(4.0);
        let _element = view.build(&mut ctx);
    }

    /// Every line emitted for a 38×38 cell with the default −42° angle has
    /// both endpoints inside `[0, 38] × [0, 38]` (the layout rect). This is
    /// the regression guard for the audit finding: previously `half_len ≈
    /// 2 × diag` so each line extended ~108 px past the cell.
    #[test]
    fn typical_cell_endpoints_stay_within_layout_bounds() {
        use crate::render::Primitive;

        let mut ctx = RenderContext::new();
        let size = Size::new(38.0, 38.0);
        draw_stripes(&mut ctx, size, Color::WHITE, -42.0, 1.0, 4.0);

        // Small ε absorbs float round-trip noise from the Liang-Barsky
        // intersection math.
        let eps = 1e-3_f32;
        let mut lines_checked = 0usize;
        for prim in ctx.primitives() {
            let Primitive::Line(line) = prim else {
                panic!("expected only Line primitives, got {prim:?}");
            };
            for pt in [line.start, line.end] {
                assert!(
                    pt.x >= -eps && pt.x <= size.width + eps,
                    "endpoint x={} outside [0, {}] (line {:?}..{:?})",
                    pt.x,
                    size.width,
                    line.start,
                    line.end,
                );
                assert!(
                    pt.y >= -eps && pt.y <= size.height + eps,
                    "endpoint y={} outside [0, {}] (line {:?}..{:?})",
                    pt.y,
                    size.height,
                    line.start,
                    line.end,
                );
            }
            lines_checked += 1;
        }
        assert!(lines_checked > 0, "expected at least one stripe to verify");
    }

    /// Regression: the stripe pattern must cover the FULL cell, not just the
    /// top-left half. A prior version offset the walk range by the top-left
    /// corner's projection, covering only the top-left triangle and leaving the
    /// bottom-right bare. Verify at least one stripe reaches the bottom-right
    /// quadrant.
    #[test]
    fn stripes_cover_bottom_right_not_just_top_left() {
        use crate::render::Primitive;

        let mut ctx = RenderContext::new();
        let size = Size::new(38.0, 38.0);
        draw_stripes(&mut ctx, size, Color::WHITE, -42.0, 1.0, 4.0);

        let mut reaches_bottom_right = false;
        for prim in ctx.primitives() {
            let Primitive::Line(line) = prim else {
                panic!("expected only Line primitives, got {prim:?}");
            };
            for pt in [line.start, line.end] {
                // Bottom-right quadrant of the 38×38 cell.
                if pt.x > 26.0 && pt.y > 26.0 {
                    reaches_bottom_right = true;
                }
            }
        }
        assert!(
            reaches_bottom_right,
            "stripes must cover the bottom-right of the cell, not just the top-left"
        );
    }

    /// Same invariant across a sweep of angles — guards against the clip
    /// regressing for any particular orientation.
    #[test]
    fn endpoints_stay_within_bounds_across_angles() {
        use crate::render::Primitive;

        let size = Size::new(38.0, 38.0);
        let eps = 1e-3_f32;
        for angle in [-90.0_f32, -42.0, 0.0, 17.0, 45.0, 90.0, 137.0] {
            let mut ctx = RenderContext::new();
            draw_stripes(&mut ctx, size, Color::WHITE, angle, 1.0, 4.0);
            for prim in ctx.primitives() {
                let Primitive::Line(line) = prim else {
                    panic!("expected only Line primitives at angle {angle}");
                };
                for pt in [line.start, line.end] {
                    assert!(
                        pt.x >= -eps
                            && pt.x <= size.width + eps
                            && pt.y >= -eps
                            && pt.y <= size.height + eps,
                        "angle {angle}: endpoint ({}, {}) outside cell",
                        pt.x,
                        pt.y,
                    );
                }
            }
        }
    }

    /// `clip_line_to_rect` keeps a fully-interior segment as-is.
    #[test]
    fn clip_interior_line_is_unchanged() {
        let size = Size::new(10.0, 10.0);
        let clipped = clip_line_to_rect((1.0, 2.0), (8.0, 9.0), size).unwrap();
        let ((x1, y1), (x2, y2)) = clipped;
        assert!((x1 - 1.0).abs() < 1e-6);
        assert!((y1 - 2.0).abs() < 1e-6);
        assert!((x2 - 8.0).abs() < 1e-6);
        assert!((y2 - 9.0).abs() < 1e-6);
    }

    /// `clip_line_to_rect` shrinks a line crossing the rect down to the
    /// boundary intersections.
    #[test]
    fn clip_crossing_line_returns_intersections() {
        let size = Size::new(10.0, 10.0);
        // Horizontal line at y=5 from x=-5 to x=15 → clipped to x ∈ [0, 10].
        let ((x1, y1), (x2, y2)) = clip_line_to_rect((-5.0, 5.0), (15.0, 5.0), size).unwrap();
        assert!((x1 - 0.0).abs() < 1e-6);
        assert!((y1 - 5.0).abs() < 1e-6);
        assert!((x2 - 10.0).abs() < 1e-6);
        assert!((y2 - 5.0).abs() < 1e-6);
    }

    /// `clip_line_to_rect` returns `None` for a segment entirely outside the
    /// rect.
    #[test]
    fn clip_exterior_line_is_skipped() {
        let size = Size::new(10.0, 10.0);
        // Line wholly above the rect.
        assert!(clip_line_to_rect((-5.0, -5.0), (15.0, -3.0), size).is_none());
        // Line wholly to the right.
        assert!(clip_line_to_rect((20.0, 0.0), (20.0, 10.0), size).is_none());
    }
}
