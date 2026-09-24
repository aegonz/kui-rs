use super::super::*;
use crate::interaction::ElementId;
use crate::render::PrimitiveScope;

#[test]
fn test_render_context_fill_rect() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), Color::RED);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn render_context_records_root_primitive_ids() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);

    let ids = ctx.primitive_ids();

    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].scope(), PrimitiveScope::Root);
    assert_eq!(ids[0].local_key(), 0);
    assert_eq!(ids[1].local_key(), 1);
}

#[test]
fn render_context_records_element_scoped_ids() {
    let mut ctx = RenderContext::new();
    let first = ElementId::new();
    let second = ElementId::new();

    ctx.with_element_scope(first, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });
    ctx.with_element_scope(second, |ctx| {
        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);
    });

    let ids = ctx.primitive_ids();

    assert_eq!(ids[0].scope(), PrimitiveScope::Element(first));
    assert_eq!(ids[0].local_key(), 0);
    assert_eq!(ids[1].scope(), PrimitiveScope::Element(second));
    assert_eq!(ids[1].local_key(), 0);
}

#[test]
fn render_context_explicit_primitive_key_is_stable_across_position_changes() {
    let mut first = RenderContext::new();
    first.with_primitive_key(10, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });
    first.with_primitive_key(20, |ctx| {
        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);
    });

    let mut second = RenderContext::new();
    second.with_primitive_key(20, |ctx| {
        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);
    });
    second.with_primitive_key(10, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });

    assert_eq!(first.primitive_ids()[0], second.primitive_ids()[1]);
    assert_eq!(first.primitive_ids()[1], second.primitive_ids()[0]);
}

#[test]
fn test_render_context_multiplies_opacity_from_index() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    let start = ctx.primitive_count();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);

    ctx.multiply_opacity_from(start, 0.5);

    let [Primitive::Rect(first), Primitive::Rect(second)] = ctx.primitives() else {
        panic!("expected two rects");
    };
    assert_eq!(first.fill, Some(crate::style::Paint::Solid(Color::RED)));
    assert_eq!(
        second.fill,
        Some(crate::style::Paint::Solid(Color::rgba(255, 255, 255, 127)))
    );
}

#[test]
fn test_render_context_transparent_culled() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), Color::TRANSPARENT);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_stroke_rect() {
    let mut ctx = RenderContext::new();
    ctx.stroke_rect(
        Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        Stroke::new(Color::WHITE, 2.0),
    );
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_stroke_none_culled() {
    let mut ctx = RenderContext::new();
    ctx.stroke_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), Stroke::NONE);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_draw_rect() {
    let mut ctx = RenderContext::new();
    ctx.draw_rect(
        Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        &BoxStyle::new().fill(Color::RED),
    );
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_draw_rect_invisible() {
    let mut ctx = RenderContext::new();
    ctx.draw_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), &BoxStyle::new());
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_fill_rounded_rect() {
    let mut ctx = RenderContext::new();
    ctx.fill_rounded_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), 8.0, Color::BLUE);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_fill_circle() {
    let mut ctx = RenderContext::new();
    ctx.fill_circle(Point::new(50.0, 50.0), 25.0, Color::GREEN);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_fill_circle_transparent() {
    let mut ctx = RenderContext::new();
    ctx.fill_circle(Point::new(50.0, 50.0), 25.0, Color::TRANSPARENT);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_stroke_circle() {
    let mut ctx = RenderContext::new();
    ctx.stroke_circle(Point::new(50.0, 50.0), 25.0, Stroke::new(Color::WHITE, 1.0));
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_stroke_circle_none() {
    let mut ctx = RenderContext::new();
    ctx.stroke_circle(Point::new(50.0, 50.0), 25.0, Stroke::NONE);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_fill_ellipse() {
    let mut ctx = RenderContext::new();
    ctx.fill_ellipse(Point::new(50.0, 50.0), 30.0, 20.0, Color::YELLOW);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_fill_ellipse_transparent() {
    let mut ctx = RenderContext::new();
    ctx.fill_ellipse(Point::new(50.0, 50.0), 30.0, 20.0, Color::TRANSPARENT);
    assert!(ctx.is_empty());
}
