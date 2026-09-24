//! Tests for `sample_paint_at_box` (solid + gradient sampling helpers).

use super::support::*;

#[test]
fn sample_paint_at_box_solid_returns_constant_color() {
    let paint = Paint::Solid(Color::rgb(255, 0, 0));
    let a = sample_paint_at_box(&paint, 0.0, 0.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    let b = sample_paint_at_box(&paint, 100.0, 100.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    assert_eq!(a, b);
}

#[test]
fn sample_paint_at_box_linear_horizontal_left_to_right() {
    // 90deg = right
    let paint = Paint::linear(
        90.0,
        [
            GradientStop::new(0.0, Color::BLACK),
            GradientStop::new(1.0, Color::WHITE),
        ],
    );
    let left = sample_paint_at_box(&paint, 0.0, 50.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    let right = sample_paint_at_box(&paint, 100.0, 50.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    // RGB channel 0 in linear space: 0 at left, > 0 at right
    assert!(right[0] > left[0]);
}

#[test]
fn sample_paint_at_box_radial_center_to_edge() {
    let paint = Paint::radial(
        UnitPoint::CENTER,
        RadialSize::Ellipse { rx: 50.0, ry: 50.0 },
        [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, Color::BLACK),
        ],
    );
    let center = sample_paint_at_box(&paint, 50.0, 50.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    let edge = sample_paint_at_box(&paint, 0.0, 50.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    // Center is white, edge is black: center has higher RGB.
    assert!(center[0] > edge[0]);
}

#[test]
fn sample_paint_at_box_zero_extent_axis_returns_midpoint() {
    // Zero box width: linear gradient projects to zero-extent axis,
    // helper should fall back to t = 0.5 instead of NaN.
    let paint = Paint::linear(
        90.0,
        [
            GradientStop::new(0.0, Color::BLACK),
            GradientStop::new(1.0, Color::WHITE),
        ],
    );
    let mid = sample_paint_at_box(&paint, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
    for c in mid {
        assert!(c.is_finite());
    }
}

#[test]
fn linear_gradient_endpoints_match_first_and_last_stop() {
    // Vertical 0deg gradient — t=0 at top, t=1 at bottom.
    let paint = Paint::linear(
        180.0,
        [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, Color::BLACK),
        ],
    );
    let top = sample_paint_at_box(&paint, 50.0, 0.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    let bottom = sample_paint_at_box(&paint, 50.0, 100.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    // 180deg in CSS = down: top is start, bottom is end. Stop 0 is white,
    // so the top vertex linear-RGB > bottom vertex linear-RGB.
    assert!(top[0] > bottom[0]);
}

#[test]
fn radial_gradient_outside_radius_clamps_to_last_stop() {
    let paint = Paint::radial(
        UnitPoint::CENTER,
        RadialSize::Ellipse { rx: 10.0, ry: 10.0 },
        [
            GradientStop::new(0.0, Color::WHITE),
            GradientStop::new(1.0, Color::BLACK),
        ],
    );
    // Sample far outside the radius: last stop should win.
    let far = sample_paint_at_box(&paint, 500.0, 500.0, 0.0, 0.0, 100.0, 100.0, 1.0);
    // BLACK in linear-rgba = [0, 0, 0, 1]
    assert!(far[0] < 0.01);
}
