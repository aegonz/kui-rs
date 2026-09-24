use super::super::*;
use crate::layout::Transform2D;
use crate::render::PathCommand;

#[test]
fn test_render_context_draw_path() {
    let mut ctx = RenderContext::new();
    let points = vec![
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Point::new(50.0, 100.0),
    ];
    ctx.draw_path(&points, false, Some(Stroke::new(Color::WHITE, 1.0)));
    assert_eq!(ctx.len(), 1);
    let [Primitive::Path(path)] = ctx.primitives() else {
        panic!("expected path primitive");
    };
    assert!(matches!(
        path.commands.as_slice(),
        [
            PathCommand::MoveTo(_),
            PathCommand::LineTo(_),
            PathCommand::LineTo(_)
        ]
    ));
}

#[test]
fn test_render_context_draw_path_closed() {
    let mut ctx = RenderContext::new();
    let points = vec![
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Point::new(50.0, 100.0),
    ];
    ctx.draw_path(&points, true, Some(Stroke::new(Color::WHITE, 1.0)));
    assert_eq!(ctx.len(), 1);
    let [Primitive::Path(path)] = ctx.primitives() else {
        panic!("expected path primitive");
    };
    assert!(path.is_closed());
}

#[test]
fn test_render_context_draw_path_too_few_points() {
    let mut ctx = RenderContext::new();
    ctx.draw_path(&[Point::ZERO], false, Some(Stroke::new(Color::WHITE, 1.0)));
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_draw_path_no_stroke() {
    let mut ctx = RenderContext::new();
    let points = vec![Point::new(0.0, 0.0), Point::new(100.0, 0.0)];
    ctx.draw_path(&points, false, None);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_fill_polygon() {
    let mut ctx = RenderContext::new();
    let points = vec![
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Point::new(50.0, 100.0),
    ];
    ctx.fill_polygon(&points, Color::RED);
    assert_eq!(ctx.len(), 1);
    let [Primitive::Path(path)] = ctx.primitives() else {
        panic!("expected path primitive");
    };
    assert_eq!(path.fill, Some(Color::RED));
    assert!(path.is_closed());
}

#[test]
fn test_render_context_fill_polygon_too_few_points() {
    let mut ctx = RenderContext::new();
    ctx.fill_polygon(&[Point::ZERO, Point::new(1.0, 0.0)], Color::RED);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_fill_polygon_transparent() {
    let mut ctx = RenderContext::new();
    let points = vec![
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        Point::new(50.0, 100.0),
    ];
    ctx.fill_polygon(&points, Color::TRANSPARENT);
    assert!(ctx.is_empty());
}

// ── R2: fill_path ─────────────────────────────────────────────────────────────

#[test]
fn fill_path_emits_one_path_with_fill_and_stroke() {
    let mut ctx = RenderContext::new();
    let commands = vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(100.0, 0.0)),
        PathCommand::LineTo(Point::new(100.0, 50.0)),
        PathCommand::LineTo(Point::new(0.0, 50.0)),
        PathCommand::Close,
    ];
    ctx.fill_path(
        &commands,
        Some(Color::RED),
        Some(Stroke::new(Color::WHITE, 1.0)),
    );
    assert_eq!(ctx.len(), 1);
    let [Primitive::Path(path)] = ctx.primitives() else {
        panic!("expected one path")
    };
    assert_eq!(path.fill, Some(Color::RED));
    assert_eq!(path.stroke, Some(Stroke::new(Color::WHITE, 1.0)));
    assert_eq!(path.fill_rule, crate::render::FillRule::NonZero);
    assert!(path.is_closed());
    assert_eq!(path.commands, commands);
}

#[test]
fn fill_path_applies_current_transform() {
    let mut ctx = RenderContext::new();
    let commands = vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 10.0)),
        PathCommand::Close,
    ];
    ctx.with_transform(Transform2D::translate(5.0, 7.0), |ctx| {
        ctx.fill_path(&commands, Some(Color::BLUE), None);
    });
    let [Primitive::Path(path)] = ctx.primitives() else {
        panic!("expected one path")
    };
    assert_eq!(
        path.world_bounds(),
        Some(Rect::from_xywh(5.0, 7.0, 10.0, 10.0))
    );
}

#[test]
fn fill_path_no_fill_no_stroke_is_culled() {
    let mut ctx = RenderContext::new();
    let commands = vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 0.0)),
        PathCommand::LineTo(Point::new(10.0, 10.0)),
        PathCommand::Close,
    ];
    ctx.fill_path(&commands, None, None);
    assert!(ctx.is_empty());
}

/// `draw_path_primitive` must compose the path's LOCAL transform with
/// the context's current (world) transform local-FIRST — the same
/// convention as `push_transform` (`current.then(&new)`). The previous
/// `path.transform.then(&current)` ran the WORLD transform first, so a
/// scaled local transform multiplied the element's world offset:
/// client-app's embedded-lock glyph (`translate(o).then_scale(0.8125)`
/// emitted inside an element at x≈564) rendered ~90 px off to the left,
/// i.e. invisibly outside its own element.
#[test]
fn draw_path_primitive_composes_local_transform_before_world() {
    let mut ctx = RenderContext::new();
    let local = Transform2D::translate(21.5, 28.5).then_scale(0.8125, 0.8125);
    let path = crate::render::PathPrimitive::new(vec![
        PathCommand::MoveTo(Point::new(0.0, 0.0)),
        PathCommand::LineTo(Point::new(16.0, 0.0)),
        PathCommand::LineTo(Point::new(16.0, 16.0)),
        PathCommand::Close,
    ])
    .transform(local)
    .fill(Color::WHITE);

    ctx.with_transform(Transform2D::translate(564.0, 12.0), |ctx| {
        ctx.draw_path_primitive(&path);
    });

    let [Primitive::Path(p)] = ctx.primitives() else {
        panic!("expected one path")
    };
    // The glyph's local origin lands at element offset + local inset —
    // the world translation must NOT be scaled by the glyph's 0.8125.
    let origin = p.transform.transform_point(Point::ZERO);
    assert!(
        (origin.x - (564.0 + 21.5)).abs() < 0.01 && (origin.y - (12.0 + 28.5)).abs() < 0.01,
        "glyph local origin must map to world (585.5, 40.5), got ({}, {}) — \
         a value near (479.9, 38.2) means the world offset was composed \
         THROUGH the glyph scale (world-first compose order)",
        origin.x,
        origin.y,
    );
    // And the glyph's scale still applies to its extent.
    let corner = p.transform.transform_point(Point::new(16.0, 16.0));
    assert!(
        (corner.x - (564.0 + 21.5 + 13.0)).abs() < 0.01,
        "glyph 16px extent must scale to 13px in world space, got x={}",
        corner.x,
    );
}

// ── R3: draw_silhouette_shadow ────────────────────────────────────────────────

#[test]
fn draw_silhouette_shadow_sharp_emits_shadow_primitive() {
    use crate::layout::CornerRadii;
    use crate::style::Shadow;
    let mut ctx = RenderContext::new();
    let body = Rect::from_xywh(10.0, 20.0, 200.0, 120.0);
    let radii = CornerRadii::all(10.0);
    let shadow = Shadow::new(0.0, 6.0, 0.0, Color::rgba(0, 0, 0, 115)); // blur<1 => sharp
    ctx.draw_silhouette_shadow(body, radii, shadow);
    let [Primitive::Shadow(s)] = ctx.primitives() else {
        panic!("expected shadow, got {:?}", ctx.primitives())
    };
    assert_eq!(s.bounds, body);
    assert_eq!(s.corner_radii, radii);
    assert_eq!(s.shadow, shadow);
}

#[test]
fn draw_silhouette_shadow_blurred_routes_through_blur_group() {
    use crate::layout::CornerRadii;
    use crate::style::Shadow;
    let mut ctx = RenderContext::new();
    let body = Rect::from_xywh(0.0, 0.0, 200.0, 120.0);
    let shadow = Shadow::new(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 115)); // blur>=1 => group
    ctx.draw_silhouette_shadow(body, CornerRadii::all(10.0), shadow);
    assert_eq!(ctx.len(), 1);
    assert!(
        matches!(ctx.primitives()[0], Primitive::Group(_)),
        "blurred body shadow must route through blur-group, got {:?}",
        ctx.primitives()[0]
    );
}

#[test]
fn draw_silhouette_shadow_none_is_culled() {
    use crate::layout::CornerRadii;
    use crate::style::Shadow;
    let mut ctx = RenderContext::new();
    ctx.draw_silhouette_shadow(
        Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
        CornerRadii::all(8.0),
        Shadow::NONE,
    );
    assert!(ctx.is_empty());
}

#[test]
fn draw_silhouette_shadow_applies_current_transform() {
    use crate::layout::CornerRadii;
    use crate::style::Shadow;
    let mut ctx = RenderContext::new();
    let body = Rect::from_xywh(0.0, 0.0, 100.0, 60.0);
    let shadow = Shadow::new(0.0, 4.0, 0.0, Color::rgba(0, 0, 0, 100));
    ctx.with_transform(Transform2D::translate(8.0, 9.0), |ctx| {
        ctx.draw_silhouette_shadow(body, CornerRadii::all(6.0), shadow);
    });
    let [Primitive::Shadow(s)] = ctx.primitives() else {
        panic!("expected shadow")
    };
    assert_eq!(s.world_bounds(), Rect::from_xywh(8.0, 9.0, 100.0, 60.0));
}
