use super::super::*;
use crate::style::DashPattern;

#[test]
fn test_render_context_draw_line() {
    let mut ctx = RenderContext::new();
    ctx.draw_line(
        Point::new(0.0, 0.0),
        Point::new(100.0, 100.0),
        Stroke::new(Color::WHITE, 1.0),
    );
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_draw_line_none() {
    let mut ctx = RenderContext::new();
    ctx.draw_line(Point::new(0.0, 0.0), Point::new(100.0, 100.0), Stroke::NONE);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_draw_dashed_line() {
    let mut ctx = RenderContext::new();
    ctx.draw_dashed_line(
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Stroke::new(Color::WHITE, 1.0),
        DashPattern::new(4.0, 4.0),
    );
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_draw_dashed_line_none() {
    let mut ctx = RenderContext::new();
    ctx.draw_dashed_line(
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Stroke::NONE,
        DashPattern::new(4.0, 4.0),
    );
    assert!(ctx.is_empty());
}

#[test]
fn draw_dashed_path_open_emits_one_line_per_segment() {
    let mut ctx = RenderContext::new();
    ctx.draw_dashed_path(
        &[
            Point::new(0.0, 0.0),
            Point::new(100.0, 0.0),
            Point::new(100.0, 100.0),
            Point::new(0.0, 100.0),
        ],
        false,
        Stroke::new(Color::WHITE, 1.0),
        DashPattern::new(4.0, 4.0),
    );
    // 4 points, 3 segments.
    assert_eq!(ctx.len(), 3);
}

#[test]
fn draw_dashed_path_closed_includes_wraparound_segment() {
    let mut ctx = RenderContext::new();
    ctx.draw_dashed_path(
        &[
            Point::new(0.0, 0.0),
            Point::new(100.0, 0.0),
            Point::new(100.0, 100.0),
            Point::new(0.0, 100.0),
        ],
        true,
        Stroke::new(Color::WHITE, 1.0),
        DashPattern::new(4.0, 4.0),
    );
    // 4 points, 3 open segments + 1 close = 4 segments.
    assert_eq!(ctx.len(), 4);
}

#[test]
fn draw_dashed_path_no_stroke_emits_nothing() {
    let mut ctx = RenderContext::new();
    ctx.draw_dashed_path(
        &[Point::new(0.0, 0.0), Point::new(100.0, 0.0)],
        false,
        Stroke::NONE,
        DashPattern::new(4.0, 4.0),
    );
    assert!(ctx.is_empty());
}

#[test]
fn draw_dashed_path_single_point_emits_nothing() {
    let mut ctx = RenderContext::new();
    ctx.draw_dashed_path(
        &[Point::new(0.0, 0.0)],
        false,
        Stroke::new(Color::WHITE, 1.0),
        DashPattern::new(4.0, 4.0),
    );
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_lines() {
    let mut ctx = RenderContext::new();
    let stroke = Stroke::new(Color::WHITE, 1.0);

    ctx.draw_hline(50.0, 0.0, 100.0, stroke);
    ctx.draw_vline(50.0, 0.0, 100.0, stroke);

    assert_eq!(ctx.len(), 2);
}
